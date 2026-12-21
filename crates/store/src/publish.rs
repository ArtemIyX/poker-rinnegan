//! Immutable generation publication and process-lifetime run ownership.
use std::{
    cell::Cell,
    ffi::OsStr,
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::Serialize;

use crate::{
    ResidentStore,
    codec::{
        CodecError, ParentIdentity, PinnedDirectory, baseline_persistence, forecast_bytes,
        verify_integrity_in, verify_segments_with_digest_in, write_manifest_in, write_segments_in,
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
    mut free_space: impl FnMut(&Path) -> io::Result<u64>,
    mut boundary: impl FnMut(&str) -> Result<(), CodecError>,
) -> Result<PublishReceipt, CodecError> {
    let started = Instant::now();
    let sync_nanos = Cell::new(0u64);
    if !lock.exclusive || lock.file.is_none() {
        return Err(CodecError::Invalid(
            "publication requires exclusive run ownership",
        ));
    }
    if keep_generations < 2 {
        return Err(CodecError::Invalid(
            "resident retention requires two generations",
        ));
    }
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
    let forecast = forecast_bytes(store)?
        .checked_add(POINTER_ALLOWANCE)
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
    if let Some(previous) = &parent {
        let (parent_dir, manifest, digest) = read_generation_in(&directory, previous.generation)?;
        if previous.manifest_digest != digest || manifest.next_pass > store.next_pass() {
            return Err(CodecError::Invalid(
                "checkpoint parent identity or progress mismatch",
            ));
        }
        verify_integrity_in(&parent_dir, &manifest)?;
        if manifest.regret_format() != store.regret_format() {
            return Err(CodecError::Incompatible("checkpoint parent regret format"));
        }
    } else if highest_generation_in(&directory, u64::MAX)?.is_some() {
        return Err(CodecError::Invalid(
            "existing run requires a verified checkpoint parent",
        ));
    }
    let parent_verify_nanos = elapsed(parent_verify_started);

    let generation = highest_generation_in(&directory, u64::MAX)?
        .unwrap_or(0)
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
    let (manifest, segment_timings) = write_segments_in(
        &stage,
        store,
        generation,
        parent.clone(),
        trainer,
        logical_digest,
        &mut boundary,
    )?;
    let segment_write_nanos = elapsed(segment_started);
    let segment_sync_nanos = sync_nanos.get().saturating_sub(segment_sync_before);
    let segment_encoding_nanos = segment_write_nanos
        .saturating_sub(segment_sync_nanos)
        .saturating_sub(segment_timings.io_nanos);
    let manifest_digest = write_manifest_in(&stage, &manifest, &mut boundary)?;
    let generation_bytes = generation_bytes(&stage)?;
    check_floor(free_space(&checkpoints)?, min_free_bytes)?;
    boundary("before-staging-sync")?;
    stage.sync()?;
    boundary("after-staging-sync")?;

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
    let mut temporary = directory.create_file(OsStr::new(&temporary_name))?;
    temporary.write_all(&bytes)?;
    temporary.flush()?;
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
    let verify_nanos = elapsed(verify_started);

    let bytes_written = generation_bytes
        .checked_add(bytes.len() as u64)
        .ok_or(CodecError::Invalid("written byte count overflow"))?;
    let retention_started = Instant::now();
    let retention_sync_before = sync_nanos.get();
    let cleanup = (|| {
        boundary("after-verification")?;
        boundary("before-retention")?;
        boundary("during-retention")?;
        retain(&directory, parent, keep_generations, &mut boundary)?;
        boundary("after-retention")?;
        let sync_started = Instant::now();
        let result = directory.sync();
        sync_nanos.set(sync_nanos.get().saturating_add(elapsed(sync_started)));
        result
    })();
    let retention_nanos = elapsed(retention_started);
    let retention_sync_nanos = sync_nanos.get().saturating_sub(retention_sync_before);
    let mut cleanup_warning = cleanup.err().map(|error| error.to_string());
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
    mut parent: Option<ParentIdentity>,
    keep_generations: usize,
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
        if verify_integrity_in(&directory, &manifest).is_err() {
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
