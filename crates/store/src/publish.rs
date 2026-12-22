//! Immutable generation publication and process-lifetime run ownership.
use std::{
    cell::Cell,
    ffi::OsStr,
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::Serialize;

use crate::{
    ResidentStore,
    codec::{
        AVERAGING_DIRECTORY, AverageBlob, CheckpointCodec, CodecError, MANIFEST_MAX_BYTES,
        ParentIdentity, PinnedDirectory, admitted_scratch, average_blob_identity,
        baseline_persistence, forecast_bytes_with_codec, read_manifest_in, validate_average_blobs,
        verify_average_blobs_in, verify_integrity_in, verify_segments_with_digest_in,
        write_manifest_in, write_segments_in,
    },
};

use crate::restore::{generation_name, highest_generation_in, read_generation_in, read_pointer_in};

const POINTER_ALLOWANCE: u64 = 512;
// Conservative allowance for rounding each new file/directory and metadata
// allocation to filesystem blocks up to 64 KiB. Existing generations already
// contribute to used space and must not be reserved a second time.
const STAGING_ALLOCATION_ALLOWANCE: u64 = 8 * 64 * 1024;
pub(crate) const POINTER_MAX_BYTES: u64 = POINTER_ALLOWANCE;
const POINTER_VERSION: &str = "resident-current-v1";

/// Keep the same lock inode throughout the lifetime of a run. Ownership is
/// established by the OS lock, never by the PID written for diagnostics.
pub struct WriterLock {
    run: PathBuf,
    directory: PinnedDirectory,
    file: Option<File>,
    exclusive: bool,
}

impl WriterLock {
    pub fn acquire(run: &Path) -> Result<Self, CodecError> {
        let run = std::path::absolute(run)?;
        let directory = PinnedDirectory::open(&run)?;
        let (mut file, created) = directory.open_lock_file(OsStr::new("writer.lock"))?;
        file.try_lock().map_err(lock_error)?;
        // Existing metadata is diagnostic only. Never truncate a preexisting
        // regular file, which may be an abandoned lock or an unexpected alias.
        if created {
            writeln!(file, "pid={}", std::process::id())?;
            file.flush()?;
        }
        Ok(Self {
            run,
            directory,
            file: Some(file),
            exclusive: true,
        })
    }

    /// Read-only callers do not create or modify any lock metadata. Older
    /// legacy runs may predate the stable lock file.
    pub fn acquire_reader(run: &Path) -> Result<Self, CodecError> {
        let run = std::path::absolute(run)?;
        let directory = PinnedDirectory::open(&run)?;
        let file = match directory.open_file(OsStr::new("writer.lock")) {
            Ok(file) => {
                file.try_lock_shared().map_err(lock_error)?;
                Some(file)
            }
            Err(CodecError::Io(error)) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        Ok(Self {
            run,
            directory,
            file,
            exclusive: false,
        })
    }
}

fn lock_error(error: std::fs::TryLockError) -> CodecError {
    match error {
        std::fs::TryLockError::WouldBlock => {
            CodecError::Incompatible("run writer is already active")
        }
        std::fs::TryLockError::Error(error) => CodecError::Io(error),
    }
}

#[derive(Debug, Serialize)]
pub struct PublishReceipt {
    pub identity: ParentIdentity,
    pub next_pass: u64,
    pub bytes_written: u64,
    pub forecast_bytes: u64,
    pub free_before: u64,
    pub free_after: Option<u64>,
    pub elapsed_nanos: u64,
    pub sync_nanos: u64,
    pub verify_nanos: u64,
    pub parent_verify_nanos: u64,
    pub segment_write_nanos: u64,
    pub segment_sync_nanos: u64,
    pub segment_io_nanos: u64,
    pub segment_encoding_nanos: u64,
    pub segment_offset_order_nanos: u64,
    pub segment_offset_windows: u64,
    pub retention_nanos: u64,
    pub retention_sync_nanos: u64,
    pub physical_digest: String,
    pub directory_sync_supported: bool,
    pub cleanup_warning: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub average_inventory: Option<AverageInventory>,
}

/// Immutable blobs are retained independently of generation pruning. The
/// unreferenced-by-current total includes valid fallback dependencies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct AverageInventory {
    pub referenced_bytes: u64,
    pub sealed_bytes: u64,
    pub sealed_files: u64,
    pub staged_bytes: u64,
    pub staged_files: u64,
    pub other_bytes: u64,
    pub other_files: u64,
    pub sealed_bytes_not_in_current: u64,
}

fn elapsed(started: Instant) -> u64 {
    started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64
}

pub(crate) fn pointer_bytes(identity: &ParentIdentity) -> Vec<u8> {
    format!(
        "{POINTER_VERSION}\n{}\n{}\n",
        generation_name(identity.generation),
        identity.manifest_digest
    )
    .into_bytes()
}

pub(crate) fn pointer_version() -> &'static str {
    POINTER_VERSION
}

/// Wait for a supervisor to terminate this process at a named durability
/// boundary. An errorpoint instead returns a deterministic I/O error.
pub fn environment_boundary(name: &str) -> Result<(), CodecError> {
    if let Ok(specification) = std::env::var("RINNEGAN_CHECKPOINT_ERRORPOINT") {
        let (point, failure) = specification
            .split_once(':')
            .unwrap_or((&specification, "io"));
        if point == name {
            if failure == "controlled-interruption" {
                return Err(CodecError::Interrupted {
                    boundary: name.to_owned(),
                });
            }
            let kind = match failure {
                "disk-full" => io::ErrorKind::StorageFull,
                "short-write" => io::ErrorKind::WriteZero,
                "denied-rename" => io::ErrorKind::PermissionDenied,
                _ => io::ErrorKind::Other,
            };
            return Err(CodecError::Io(io::Error::new(
                kind,
                format!("injected checkpoint {failure} failure at {name}"),
            )));
        }
    }
    if std::env::var("RINNEGAN_CHECKPOINT_FAILPOINT").as_deref() == Ok(name) {
        let mut stderr = io::stderr().lock();
        writeln!(stderr, "CHECKPOINT_FAILPOINT {name}")?;
        stderr.flush()?;
        drop(stderr);
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }
    Ok(())
}

fn unique_name(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let serial = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{}-{elapsed}-{serial}", std::process::id())
}

const AVERAGE_STAGE_PREFIX: &str = ".stage-average";

fn average_directory(lock: &WriterLock, create: bool) -> Result<PinnedDirectory, CodecError> {
    let name = OsStr::new(AVERAGING_DIRECTORY);
    match lock.directory.open_child_dir(name) {
        Ok(directory) => Ok(directory),
        Err(CodecError::Io(error)) if create && error.kind() == io::ErrorKind::NotFound => {
            lock.directory.create_child_dir(name)?;
            lock.directory.sync()?;
            lock.directory.open_child_dir(name)
        }
        Err(error) => Err(error),
    }
}

fn require_writer(lock: &WriterLock) -> Result<(), CodecError> {
    if !lock.exclusive || lock.file.is_none() {
        return Err(CodecError::Invalid(
            "publication requires exclusive run ownership",
        ));
    }
    Ok(())
}

/// Publish a small pointer to an already verified immutable artifact in a
/// direct child directory of the owned run. The caller has flushed the
/// artifact file; sync its directory before making the pointer authoritative.
pub fn publish_run_pointer(
    lock: &WriterLock,
    subdir: &str,
    name: &str,
    bytes: &[u8],
) -> Result<(), CodecError> {
    require_writer(lock)?;
    if bytes.is_empty() || bytes.len() > MANIFEST_MAX_BYTES {
        return Err(CodecError::Invalid("artifact pointer extent"));
    }
    let directory = lock.directory.open_child_dir(OsStr::new(subdir))?;
    directory.sync()?;
    lock.directory.sync()?;
    let temporary_name = unique_name(".artifact-pointer");
    let temporary_name = OsStr::new(&temporary_name);
    let mut temporary = lock.directory.create_file(temporary_name)?;
    temporary.write_all(bytes)?;
    temporary.flush()?;
    temporary.sync_all()?;
    drop(temporary);
    lock.directory.rename(temporary_name, OsStr::new(name))?;
    lock.directory.sync()?;
    Ok(())
}

/// Persist authenticated targeting metadata before publishing its manifest.
/// Open and rename through the pinned run directory and retain old payloads
/// independently of generation pruning for fallback recovery.
pub fn seal_targeted_payload(lock: &WriterLock, bytes: &[u8]) -> Result<String, CodecError> {
    require_writer(lock)?;
    if bytes.is_empty() || bytes.len() > (16 << 20) {
        return Err(CodecError::Invalid("targeted payload extent"));
    }
    let digest = blake3::hash(bytes).to_hex().to_string();
    let name = format!("targeted-state-{digest}.json");
    let name = OsStr::new(&name);
    match lock.directory.open_file(name) {
        Ok(file) => {
            if file.metadata()?.len() != bytes.len() as u64
                || average_blob_identity(&file)?.digest != digest
            {
                return Err(CodecError::Invalid("existing targeted payload differs"));
            }
        }
        Err(CodecError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            let temporary = unique_name(".targeted-state");
            let temporary = OsStr::new(&temporary);
            let mut file = lock.directory.create_file(temporary)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            lock.directory
                .rename_generation_noreplace(temporary, name)?;
        }
        Err(error) => return Err(error),
    }
    lock.directory.sync()?;
    Ok(digest)
}

/// Read an exact bounded payload through a pinned directory and authenticate
/// its complete bytes before deserialization.
pub fn read_targeted_payload(run: &Path, digest: &str, size: usize) -> Result<Vec<u8>, CodecError> {
    if blake3::Hash::from_hex(digest).is_err() || size == 0 || size > (16 << 20) {
        return Err(CodecError::Invalid("targeted payload identity"));
    }
    let directory = PinnedDirectory::open(run)?;
    let name = format!("targeted-state-{digest}.json");
    let file = directory.open_file(OsStr::new(&name))?;
    if file.metadata()?.len() != size as u64 {
        return Err(CodecError::Invalid("targeted payload extent"));
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(size + 1)
        .map_err(|_| crate::StoreError::Allocation)?;
    file.take(size as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() != size || blake3::hash(&bytes).to_hex().as_str() != digest {
        return Err(CodecError::Invalid("targeted payload authentication"));
    }
    Ok(bytes)
}

/// Allocate a private, nonexistent staging pathname. The estimator opens it
/// with create-new, owns its bounded writes and sync, and calls seal only on
/// a complete contribution.
pub fn average_stage_path(lock: &WriterLock) -> Result<PathBuf, CodecError> {
    require_writer(lock)?;
    average_directory(lock, true)?;
    Ok(lock
        .run
        .join(AVERAGING_DIRECTORY)
        .join(unique_name(AVERAGE_STAGE_PREFIX)))
}

/// Seal a single complete contribution under its BLAKE3 identity. Existing
/// exact contents can be reused after interruption; a mismatched blob is
/// never overwritten. The checkpoint manifest remains the commit point.
pub fn seal_average_blob(
    lock: &WriterLock,
    staged: &Path,
    min_free_bytes: u64,
    mut free_space: impl FnMut(&Path) -> io::Result<u64>,
) -> Result<AverageBlob, CodecError> {
    require_writer(lock)?;
    let root = lock.run.join(AVERAGING_DIRECTORY);
    if staged.parent() != Some(root.as_path()) {
        return Err(CodecError::Invalid("average stage path"));
    }
    let stage_name = staged
        .file_name()
        .filter(|name| {
            name.to_str()
                .is_some_and(|name| name.starts_with(AVERAGE_STAGE_PREFIX))
        })
        .ok_or(CodecError::Invalid("average stage name"))?;
    let directory = average_directory(lock, false)?;
    check_floor(free_space(&root)?, min_free_bytes)?;
    let file = directory.open_file_write(stage_name)?;
    environment_boundary("before-average-blob-sync")?;
    file.sync_all()?;
    environment_boundary("after-average-blob-sync")?;
    let blob = average_blob_identity(&file)?;
    drop(file);
    let sealed_name = blob.file_name()?;
    let sealed_name = OsStr::new(&sealed_name);
    match directory.open_file(sealed_name) {
        Ok(existing) => {
            if average_blob_identity(&existing)? != blob {
                return Err(CodecError::Invalid("existing average blob differs"));
            }
            drop(existing);
            directory.unlink_file(stage_name)?;
        }
        Err(CodecError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            environment_boundary("before-average-blob-rename")?;
            directory.rename_generation_noreplace(stage_name, sealed_name)?;
            environment_boundary("after-average-blob-rename")?;
        }
        Err(error) => return Err(error),
    }
    environment_boundary("before-average-directory-sync")?;
    directory.sync()?;
    environment_boundary("after-average-directory-sync")?;
    check_floor(free_space(&root)?, min_free_bytes)?;
    Ok(blob)
}

/// Count current references and physical averaging files without building a
/// generation-sized inventory. Files not in the current manifest remain on
/// disk to protect fallback generations and interrupted publications.
pub fn average_inventory(
    run: &Path,
    blobs: &[AverageBlob],
) -> Result<AverageInventory, CodecError> {
    let run = PinnedDirectory::open(run)?;
    average_inventory_in(&run, blobs)
}

fn average_inventory_in(
    run: &PinnedDirectory,
    blobs: &[AverageBlob],
) -> Result<AverageInventory, CodecError> {
    let mut inventory = AverageInventory {
        referenced_bytes: validate_average_blobs(blobs)?,
        ..AverageInventory::default()
    };
    let directory = match run.open_child_dir(OsStr::new(AVERAGING_DIRECTORY)) {
        Ok(directory) => directory,
        Err(CodecError::Io(error))
            if blobs.is_empty() && error.kind() == io::ErrorKind::NotFound =>
        {
            return Ok(inventory);
        }
        Err(error) => return Err(error),
    };
    directory.for_each_entry(|entry| {
        let file = directory.open_file(entry)?;
        let bytes = file.metadata()?.len();
        let name = entry.to_str().unwrap_or_default();
        let (byte_count, file_count) = if name.strip_suffix(".bin").is_some_and(|digest| {
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        }) {
            (&mut inventory.sealed_bytes, &mut inventory.sealed_files)
        } else if name.starts_with(AVERAGE_STAGE_PREFIX) {
            (&mut inventory.staged_bytes, &mut inventory.staged_files)
        } else {
            (&mut inventory.other_bytes, &mut inventory.other_files)
        };
        *byte_count = byte_count
            .checked_add(bytes)
            .ok_or(CodecError::Invalid("average inventory bytes overflow"))?;
        *file_count = file_count
            .checked_add(1)
            .ok_or(CodecError::Invalid("average inventory files overflow"))?;
        Ok(())
    })?;
    inventory.sealed_bytes_not_in_current = inventory
        .sealed_bytes
        .checked_sub(inventory.referenced_bytes)
        .ok_or(CodecError::Invalid(
            "average inventory below referenced extent",
        ))?;
    Ok(inventory)
}

#[allow(clippy::too_many_arguments)]
pub fn publish(
    lock: &WriterLock,
    store: &ResidentStore,
    trainer: serde_json::Value,
    logical_digest: String,
    parent: Option<ParentIdentity>,
    keep_generations: usize,
    min_free_bytes: u64,
    free_space: impl FnMut(&Path) -> io::Result<u64>,
) -> Result<PublishReceipt, CodecError> {
    publish_with_boundary(
        lock,
        store,
        trainer,
        logical_digest,
        parent,
        keep_generations,
        min_free_bytes,
        free_space,
        environment_boundary,
    )
}

/// Publish one complete generation with its immutable average contributions.
#[allow(clippy::too_many_arguments)]
pub fn publish_with_average_blobs(
    lock: &WriterLock,
    store: &ResidentStore,
    trainer: serde_json::Value,
    logical_digest: String,
    parent: Option<ParentIdentity>,
    keep_generations: usize,
    min_free_bytes: u64,
    free_space: impl FnMut(&Path) -> io::Result<u64>,
    blobs: &[AverageBlob],
) -> Result<PublishReceipt, CodecError> {
    publish_with_boundary_and_average_blobs(
        lock,
        store,
        trainer,
        logical_digest,
        parent,
        keep_generations,
        min_free_bytes,
        free_space,
        blobs,
        environment_boundary,
    )
}

/// Explicit boundary injection keeps deterministic unit tests separate from
/// external process interruption tests.
#[allow(clippy::too_many_arguments)]
pub fn publish_with_boundary(
    lock: &WriterLock,
    store: &ResidentStore,
    trainer: serde_json::Value,
    logical_digest: String,
    parent: Option<ParentIdentity>,
    keep_generations: usize,
    min_free_bytes: u64,
    free_space: impl FnMut(&Path) -> io::Result<u64>,
    boundary: impl FnMut(&str) -> Result<(), CodecError>,
) -> Result<PublishReceipt, CodecError> {
    publish_with_boundary_and_average_blobs(
        lock,
        store,
        trainer,
        logical_digest,
        parent,
        keep_generations,
        min_free_bytes,
        free_space,
        &[],
        boundary,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn publish_with_boundary_and_average_blobs(
    lock: &WriterLock,
    store: &ResidentStore,
    trainer: serde_json::Value,
    logical_digest: String,
    parent: Option<ParentIdentity>,
    keep_generations: usize,
    min_free_bytes: u64,
    free_space: impl FnMut(&Path) -> io::Result<u64>,
    blobs: &[AverageBlob],
    boundary: impl FnMut(&str) -> Result<(), CodecError>,
) -> Result<PublishReceipt, CodecError> {
    if keep_generations < 2 {
        return Err(CodecError::Invalid(
            "resident retention requires two generations",
        ));
    }
    publish_with_boundary_and_options(
        lock,
        store,
        trainer,
        logical_digest,
        parent,
        keep_generations,
        min_free_bytes,
        free_space,
        blobs,
        CheckpointCodec::Uncompressed,
        boundary,
    )
}

/// Explicit experimental retention and codec. Legacy entry points retain their minimum
/// of two generations.
#[allow(clippy::too_many_arguments)]
pub fn publish_with_options(
    lock: &WriterLock,
    store: &ResidentStore,
    trainer: serde_json::Value,
    logical_digest: String,
    parent: Option<ParentIdentity>,
    keep_generations: usize,
    min_free_bytes: u64,
    free_space: impl FnMut(&Path) -> io::Result<u64>,
    blobs: &[AverageBlob],
    codec: CheckpointCodec,
) -> Result<PublishReceipt, CodecError> {
    publish_with_boundary_and_options(
        lock,
        store,
        trainer,
        logical_digest,
        parent,
        keep_generations,
        min_free_bytes,
        free_space,
        blobs,
        codec,
        environment_boundary,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn publish_with_boundary_and_options(
    lock: &WriterLock,
    store: &ResidentStore,
    trainer: serde_json::Value,
    logical_digest: String,
    parent: Option<ParentIdentity>,
    keep_generations: usize,
    min_free_bytes: u64,
    mut free_space: impl FnMut(&Path) -> io::Result<u64>,
    blobs: &[AverageBlob],
    codec: CheckpointCodec,
    mut boundary: impl FnMut(&str) -> Result<(), CodecError>,
) -> Result<PublishReceipt, CodecError> {
    let started = Instant::now();
    let sync_nanos = Cell::new(0u64);
    require_writer(lock)?;
    validate_average_blobs(blobs)?;
    let averaging = !blobs.is_empty() || trainer.get("averaging_window").is_some();
    if averaging && store.regret_format() != crate::RegretFormat::F64 {
        return Err(CodecError::Incompatible(
            "averaging requires f64 regret storage",
        ));
    }
    if keep_generations == 0 {
        return Err(CodecError::Invalid(
            "resident retention requires at least one generation",
        ));
    }
    if keep_generations == 1 && averaging {
        return Err(CodecError::Incompatible(
            "latest-only retention excludes averaging",
        ));
    }
    if codec != CheckpointCodec::Uncompressed
        && (averaging || store.regret_format() != crate::RegretFormat::F64)
    {
        return Err(CodecError::Incompatible(
            "compressed checkpoint requires non-averaged f64 regrets",
        ));
    }
    admitted_scratch(store, codec)?;
    let checkpoints = lock.run.join("checkpoints");
    let checkpoint_name = OsStr::new("checkpoints");
    let directory = match lock.directory.open_child_dir(checkpoint_name) {
        Ok(directory) => directory,
        Err(CodecError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            lock.directory.create_child_dir(checkpoint_name)?;
            let sync_started = Instant::now();
            lock.directory.sync()?;
            sync_nanos.set(elapsed(sync_started));
            lock.directory.open_child_dir(checkpoint_name)?
        }
        Err(error) => return Err(error),
    };

    // Existing retained files already reduce available space. Only newly
    // written bytes are forecast here, with manifest and pointer allowances.
    // The generation receipt duplicates the bounded manifest and includes
    // two shard-indexed arrays. Reserve both it and filesystem rounding.
    let receipt_allowance = (MANIFEST_MAX_BYTES as u64)
        .checked_add(64 * 1024)
        .and_then(|bytes| bytes.checked_add((store.limits.shard_count as u64).checked_mul(64)?))
        .ok_or(CodecError::Invalid("generation receipt forecast overflow"))?;
    let forecast = forecast_bytes_with_codec(store, codec)?
        .checked_add(receipt_allowance)
        .and_then(|bytes| bytes.checked_add(POINTER_ALLOWANCE))
        .and_then(|bytes| bytes.checked_add(STAGING_ALLOCATION_ALLOWANCE))
        .ok_or(CodecError::Invalid("checkpoint disk forecast overflow"))?;
    let required = forecast
        .checked_add(min_free_bytes)
        .ok_or(CodecError::Invalid("checkpoint disk floor overflow"))?;
    let free_before = free_space(&checkpoints)?;
    if free_before < required {
        return Err(CodecError::DiskFloor {
            required,
            available: free_before,
        });
    }

    let parent_verify_started = Instant::now();
    if !blobs.is_empty() {
        boundary("before-average-blob-verification")?;
        verify_average_blobs_in(&lock.directory, blobs)?;
        boundary("after-average-blob-verification")?;
    }
    if let Some(previous) = &parent {
        if keep_generations == 1 && read_pointer_in(&directory)? != *previous {
            return Err(CodecError::Invalid("latest-only parent is not CURRENT"));
        }
        let (parent_dir, manifest, digest) = read_generation_in(&directory, previous.generation)?;
        if previous.manifest_digest != digest || manifest.next_pass > store.next_pass() {
            return Err(CodecError::Invalid(
                "checkpoint parent identity or progress mismatch",
            ));
        }
        admitted_scratch(store, manifest.checkpoint_codec())?;
        verify_integrity_in(&parent_dir, &manifest)?;
        // Parent blobs also remain complete. Shared immutable references have
        // just been verified together with the proposed generation.
        for blob in &manifest.average_blobs {
            if !blobs.contains(blob) {
                verify_average_blobs_in(&lock.directory, std::slice::from_ref(blob))?;
            }
        }
        if manifest.regret_format() != store.regret_format() {
            return Err(CodecError::Incompatible("checkpoint parent regret format"));
        }
    } else if highest_generation_in(&directory, u64::MAX)?.is_some() {
        return Err(CodecError::Invalid(
            "existing run requires a verified checkpoint parent",
        ));
    }
    let parent_verify_nanos = elapsed(parent_verify_started);

    // Persist the recovery policy independently of CURRENT. Interrupted cleanup
    // can leave older complete files which must not become fallback candidates.
    let latest_only = OsStr::new("LATEST_ONLY");
    match directory.open_file(latest_only) {
        Ok(_) if keep_generations != 1 => {
            return Err(CodecError::Incompatible(
                "latest-only run requires single retention",
            ));
        }
        Ok(_) => {}
        Err(CodecError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            if keep_generations == 1 {
                boundary("before-latest-only-marker")?;
                let mut marker = directory.create_file(latest_only)?;
                marker.write_all(b"resident-latest-only-v1\n")?;
                marker.sync_all()?;
                directory.sync()?;
                boundary("after-latest-only-marker")?;
            }
        }
        Err(error) => return Err(error),
    }

    let mut latest_generation = highest_generation_in(&directory, u64::MAX)?.unwrap_or(0);
    // Receipts outlive generation directories. Never reuse their storage IDs,
    // even if an operator has removed a damaged generation before resuming.
    lock.directory.for_each_entry(|entry| {
        if let Some(generation) = entry.to_str().and_then(|name| {
            name.strip_prefix("generation-receipt-")?
                .strip_suffix(".json")?
                .parse::<u64>()
                .ok()
        }) {
            latest_generation = latest_generation.max(generation);
        }
        Ok(())
    })?;
    let generation = latest_generation
        .checked_add(1)
        .ok_or(CodecError::Invalid("storage generation overflow"))?;
    // Names are exclusive and private to this publication attempt. Failed
    // stages remain invisible to recovery and retain the failing evidence.
    let stage_name = unique_name(".stage");
    directory.create_child_dir(OsStr::new(&stage_name))?;
    let stage = directory.open_child_dir(OsStr::new(&stage_name))?;
    // Take timestamps immediately around sync calls. External failpoint
    // callbacks run outside those timestamps so their pauses are excluded.
    let mut sync_started = None;
    let mut boundary = |name: &str| {
        if name.starts_with("after-")
            && name.ends_with("-sync")
            && let Some(start) = sync_started.take()
        {
            sync_nanos.set(sync_nanos.get().saturating_add(elapsed(start)));
        }
        boundary(name)?;
        if name.starts_with("before-") && name.ends_with("-sync") {
            sync_started = Some(Instant::now());
        }
        Ok(())
    };
    let segment_started = Instant::now();
    let segment_sync_before = sync_nanos.get();
    let (mut manifest, segment_timings) = write_segments_in(
        &stage,
        store,
        generation,
        parent.clone(),
        trainer,
        logical_digest,
        codec,
        &mut boundary,
    )?;
    let segment_write_nanos = elapsed(segment_started);
    let segment_sync_nanos = sync_nanos.get().saturating_sub(segment_sync_before);
    let segment_encoding_nanos = segment_write_nanos
        .saturating_sub(segment_sync_nanos)
        .saturating_sub(segment_timings.io_nanos);
    if averaging {
        manifest.minor = 1;
        manifest.average_blobs = blobs.to_vec();
    }
    let manifest_digest = write_manifest_in(&stage, &manifest, &mut boundary)?;
    let generation_bytes = generation_bytes(&stage)?;
    check_floor(free_space(&checkpoints)?, min_free_bytes)?;
    boundary("before-staging-sync")?;
    stage.sync()?;
    boundary("after-staging-sync")?;

    // For single-generation retention, validate the staged bytes before
    // changing CURRENT. The normal reader verifies them again after rename.
    if keep_generations == 1 || codec != CheckpointCodec::Uncompressed {
        boundary("before-staged-verification")?;
        let (staged_manifest, staged_digest) = read_manifest_in(&stage)?;
        if staged_digest != manifest_digest {
            return Err(CodecError::Invalid("staged manifest digest mismatch"));
        }
        verify_segments_with_digest_in(
            &stage,
            &staged_manifest,
            store,
            Some(&manifest.physical_digest),
        )?;
        boundary("after-staged-verification")?;
    }
    let completed_name = generation_name(generation);

    // Release the child handle before rename on Windows, keeping every
    // containing directory pinned. Rename must never replace a generation.
    drop(stage);
    boundary("before-generation-rename")?;
    directory.rename_generation_noreplace(OsStr::new(&stage_name), OsStr::new(&completed_name))?;
    boundary("after-generation-rename")?;
    boundary("before-generation-directory-sync")?;
    directory.sync()?;
    boundary("after-generation-directory-sync")?;

    let identity = ParentIdentity {
        generation,
        manifest_digest,
    };
    let bytes = pointer_bytes(&identity);
    let temporary_name = unique_name(".current");
    boundary("before-pointer-write")?;
    let mut temporary = directory.create_file(OsStr::new(&temporary_name))?;
    temporary.write_all(&bytes)?;
    temporary.flush()?;
    boundary("after-pointer-write")?;
    boundary("before-pointer-sync")?;
    temporary.sync_all()?;
    boundary("after-pointer-sync")?;
    drop(temporary);
    check_floor(free_space(&checkpoints)?, min_free_bytes)?;
    boundary("before-pointer-replace")?;
    // Replace CURRENT as an indivisible entry within this same pinned parent.
    directory.rename(OsStr::new(&temporary_name), OsStr::new("CURRENT"))?;
    boundary("after-pointer-replace")?;
    boundary("before-pointer-directory-sync")?;
    directory.sync()?;
    boundary("after-pointer-directory-sync")?;

    boundary("before-verification")?;
    let verify_started = Instant::now();
    let pointer = read_pointer_in(&directory)?;
    let (completed, reopened, digest) = read_generation_in(&directory, generation)?;
    if digest != identity.manifest_digest
        || pointer.generation != generation
        || pointer.manifest_digest != digest
    {
        return Err(CodecError::Invalid("published manifest digest mismatch"));
    }
    // Verify exact freshly published generation against the frozen instance
    // through the reader with bounded streaming buffers.
    let written_digest = (!baseline_persistence()).then_some(manifest.physical_digest.as_str());
    verify_segments_with_digest_in(&completed, &reopened, store, written_digest)?;
    verify_average_blobs_in(&lock.directory, &reopened.average_blobs)?;
    let verify_nanos = elapsed(verify_started);

    let bytes_written = generation_bytes
        .checked_add(bytes.len() as u64)
        .ok_or(CodecError::Invalid("written byte count overflow"))?;
    // Seal the verified generation identity and measured inventory before any
    // older generations may be removed. The root receipt survives rotation.
    let receipt_result = (|| -> Result<(), CodecError> {
        let receipt_floor = min_free_bytes
            .checked_add(receipt_allowance)
            .ok_or(CodecError::Invalid("receipt disk floor overflow"))?;
        check_floor(free_space(&checkpoints)?, receipt_floor)?;
        let street_measurements = store.street_measurements()?;
        let generation_receipt = serde_json::json!({
            "schema": "resident-generation-receipt-v1",
            "identity": identity,
            "manifest": reopened,
            "bytes_written": bytes_written,
            "free_before": free_before,
            "verify_nanos": verify_nanos,
            "store": store.report_light(),
            "street_measurements": street_measurements,
        });
        let receipt_name = format!("generation-receipt-{generation:06}.json");
        let receipt_stage = unique_name(".generation-receipt");
        boundary("before-receipt-write")?;
        let mut receipt_file = lock.directory.create_file(OsStr::new(&receipt_stage))?;
        serde_json::to_writer(&mut receipt_file, &generation_receipt).map_err(io::Error::other)?;
        receipt_file.write_all(b"\n")?;
        boundary("after-receipt-write")?;
        boundary("before-receipt-file-sync")?;
        receipt_file.sync_all()?;
        boundary("after-receipt-file-sync")?;
        drop(receipt_file);
        boundary("before-receipt-rename")?;
        lock.directory
            .rename_generation_noreplace(OsStr::new(&receipt_stage), OsStr::new(&receipt_name))?;
        boundary("after-receipt-rename")?;
        boundary("before-receipt-directory-sync")?;
        lock.directory.sync()?;
        boundary("after-receipt-directory-sync")?;
        Ok(())
    })();
    receipt_result.map_err(|error| CodecError::GenerationReceipt {
        identity: identity.clone(),
        next_pass: manifest.next_pass,
        reason: error.to_string(),
    })?;
    let retention_started = Instant::now();
    let retention_sync_before = sync_nanos.get();
    let cleanup = (|| {
        boundary("after-verification")?;
        boundary("before-retention")?;
        boundary("during-retention")?;
        retain(
            &directory,
            &lock.directory,
            parent,
            keep_generations,
            store,
            &mut boundary,
        )?;
        boundary("after-retention")?;
        let sync_started = Instant::now();
        let result = directory.sync();
        sync_nanos.set(sync_nanos.get().saturating_add(elapsed(sync_started)));
        result
    })();
    let retention_nanos = elapsed(retention_started);
    let retention_sync_nanos = sync_nanos.get().saturating_sub(retention_sync_before);
    let mut cleanup_warning = cleanup.err().map(|error| error.to_string());
    let average_inventory = if blobs.is_empty() {
        None
    } else {
        match average_inventory_in(&lock.directory, blobs) {
            Ok(inventory) => Some(inventory),
            Err(error) => {
                let message =
                    format!("measure averaging file inventory after verification: {error}");
                if let Some(warning) = &mut cleanup_warning {
                    warning.push_str("; ");
                    warning.push_str(&message);
                } else {
                    cleanup_warning = Some(message);
                }
                None
            }
        }
    };
    let free_after = match free_space(&checkpoints) {
        Ok(bytes) => Some(bytes),
        Err(error) => {
            let message = format!("measure free space after verification: {error}");
            if let Some(warning) = &mut cleanup_warning {
                warning.push_str("; ");
                warning.push_str(&message);
            } else {
                cleanup_warning = Some(message);
            }
            None
        }
    };
    Ok(PublishReceipt {
        identity,
        next_pass: manifest.next_pass,
        bytes_written,
        forecast_bytes: forecast,
        free_before,
        free_after,
        elapsed_nanos: elapsed(started),
        sync_nanos: sync_nanos.get(),
        verify_nanos,
        parent_verify_nanos,
        segment_write_nanos,
        segment_sync_nanos,
        segment_io_nanos: segment_timings.io_nanos,
        segment_encoding_nanos,
        segment_offset_order_nanos: segment_timings.offset_order_nanos,
        segment_offset_windows: segment_timings.offset_windows,
        retention_nanos,
        retention_sync_nanos,
        physical_digest: manifest.physical_digest,
        directory_sync_supported: cfg!(unix),
        cleanup_warning,
        average_inventory,
    })
}

fn check_floor(available: u64, required: u64) -> Result<(), CodecError> {
    if available < required {
        return Err(CodecError::DiskFloor {
            required,
            available,
        });
    }
    Ok(())
}

fn generation_bytes(directory: &PinnedDirectory) -> Result<u64, CodecError> {
    let mut total = 0u64;
    for name in [
        "manifest.json",
        "history-0000.bin",
        "rows-0000.bin",
        "regrets-0000.bin",
    ] {
        total = total
            .checked_add(directory.open_file(OsStr::new(name))?.metadata()?.len())
            .ok_or(CodecError::Invalid("generation byte total overflow"))?;
    }
    Ok(total)
}

/// Traverse ownership links from the known-good prior recovery point. Unknown
/// or unreferenced generations are evidence, so never prune them automatically.
fn retain(
    pinned: &PinnedDirectory,
    run: &PinnedDirectory,
    mut parent: Option<ParentIdentity>,
    keep_generations: usize,
    store: &ResidentStore,
    boundary: &mut impl FnMut(&str) -> Result<(), CodecError>,
) -> Result<(), CodecError> {
    let mut kept = 1usize;
    while let Some(identity) = parent {
        let name = generation_name(identity.generation);
        let (directory, manifest) = match read_generation_in(pinned, identity.generation) {
            Ok((directory, manifest, digest))
                if digest == identity.manifest_digest
                    && manifest.generation == identity.generation =>
            {
                (directory, manifest)
            }
            // Missing ancestors can be legitimately pruned. Other damage
            // also stops traversal so the evidence survives.
            _ => break,
        };
        admitted_scratch(store, manifest.checkpoint_codec())?;
        if verify_integrity_in(&directory, &manifest).is_err()
            || verify_average_blobs_in(run, &manifest.average_blobs).is_err()
        {
            break;
        }
        parent = manifest.parent.clone();
        if parent
            .as_ref()
            .is_some_and(|link| link.generation >= identity.generation)
        {
            break;
        }
        if kept < keep_generations {
            kept += 1;
            continue;
        }
        prune_generation(pinned, directory, OsStr::new(&name), boundary)?;
    }
    Ok(())
}

fn prune_generation(
    parent: &PinnedDirectory,
    directory: PinnedDirectory,
    generation: &OsStr,
    boundary: &mut impl FnMut(&str) -> Result<(), CodecError>,
) -> Result<(), CodecError> {
    let owned = [
        "history-0000.bin",
        "rows-0000.bin",
        "regrets-0000.bin",
        "manifest.json",
    ];
    let mut count = 0;
    let mut suspect = false;
    directory.for_each_entry(|entry| {
        if !owned.iter().any(|name| entry == *name) || directory.open_file(entry).is_err() {
            suspect = true;
        }
        count += 1;
        Ok(())
    })?;
    if suspect || count != owned.len() {
        // Preserve a generation containing unrelated or suspect evidence.
        return Ok(());
    }
    for name in owned {
        boundary("during-retention")?;
        directory.unlink_file(OsStr::new(name))?;
        boundary("after-retention-file-remove")?;
    }
    // Windows denies deleting a pinned child. Its parent remains pinned
    // across this final nonrecursive removal.
    drop(directory);
    parent.remove_child_dir(generation)?;
    Ok(())
}
