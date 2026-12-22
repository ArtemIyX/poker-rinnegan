//! Bounded candidate selection. Recover one complete immutable generation.
use std::{ffi::OsStr, io::Read, path::Path, time::Instant};

use serde::Serialize;

use crate::{
    Namespace, RegretFormat, ResidentLimits, ResidentStore, StoreError,
    codec::{
        CODEC_OTHER_SCRATCH_BYTES, CodecError, Manifest, ParentIdentity, PinnedDirectory,
        read_manifest_in, restore_segments_in, verify_average_blobs, verify_integrity_in,
    },
    publish::{POINTER_MAX_BYTES, pointer_version},
};

const MAX_REJECTIONS: usize = 64;

pub(crate) fn generation_name(generation: u64) -> String {
    format!("gen-{generation:06}")
}

fn parse_generation(name: &str) -> Option<u64> {
    let digits = name.strip_prefix("gen-")?;
    let generation = digits.parse::<u64>().ok()?;
    (generation != 0 && generation_name(generation) == name).then_some(generation)
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Scan in place for one candidate. A hostile directory cannot induce a
/// generation-sized allocation merely by containing many entries.
pub(crate) fn highest_generation_in(
    directory: &PinnedDirectory,
    upper: u64,
) -> Result<Option<u64>, CodecError> {
    let mut highest = None;
    directory.for_each_entry(|entry| {
        if let Some(generation) = entry.to_str().and_then(parse_generation)
            && generation <= upper
            && highest.is_none_or(|current| generation > current)
        {
            highest = Some(generation);
        }
        Ok(())
    })?;
    Ok(highest)
}

pub(crate) fn read_generation_in(
    directory: &PinnedDirectory,
    generation: u64,
) -> Result<(PinnedDirectory, Manifest, String), CodecError> {
    let name = generation_name(generation);
    let generation_dir = directory.open_child_dir(OsStr::new(&name))?;
    let (manifest, digest) = read_manifest_in(&generation_dir)?;
    if manifest.generation != generation {
        return Err(CodecError::Invalid(
            "generation directory and manifest differ",
        ));
    }
    if manifest.parent.as_ref().is_some_and(|parent| {
        parent.generation == 0
            || parent.generation >= generation
            || !valid_digest(&parent.manifest_digest)
    }) {
        return Err(CodecError::Invalid("invalid checkpoint parent identity"));
    }
    Ok((generation_dir, manifest, digest))
}

pub(crate) fn read_pointer_in(directory: &PinnedDirectory) -> Result<ParentIdentity, CodecError> {
    let mut file = directory.open_file(OsStr::new("CURRENT"))?;
    let metadata = file.metadata()?;
    if metadata.len() > POINTER_MAX_BYTES {
        return Err(CodecError::Invalid("invalid or oversized CURRENT"));
    }
    let mut bytes = [0u8; POINTER_MAX_BYTES as usize + 1];
    let mut used = 0;
    while used < bytes.len() {
        let read = file.read(&mut bytes[used..])?;
        if read == 0 {
            break;
        }
        used += read;
    }
    if used as u64 != metadata.len() || used as u64 > POINTER_MAX_BYTES {
        return Err(CodecError::Invalid(
            "CURRENT length changed or exceeds limit",
        ));
    }
    let value = std::str::from_utf8(&bytes[..used])
        .map_err(|_| CodecError::Invalid("CURRENT is not UTF-8"))?;
    let mut fields = value.split('\n');
    if fields.next() != Some(pointer_version()) {
        return Err(CodecError::Invalid("unsupported CURRENT format"));
    }
    let generation = fields
        .next()
        .and_then(parse_generation)
        .ok_or(CodecError::Invalid("invalid CURRENT generation name"))?;
    let digest = fields
        .next()
        .filter(|value| valid_digest(value))
        .ok_or(CodecError::Invalid("invalid CURRENT manifest digest"))?;
    if fields.next() != Some("") || fields.next().is_some() {
        return Err(CodecError::Invalid("CURRENT has trailing or missing bytes"));
    }
    Ok(ParentIdentity {
        generation,
        manifest_digest: digest.into(),
    })
}

#[derive(Debug, Serialize)]
pub struct RejectedCandidate {
    pub generation: u64,
    pub reason: String,
}

#[derive(Debug, Default, Serialize)]
pub struct RestoreTimings {
    pub selection_and_metadata_nanos: u128,
    pub decode_and_verify_segments_nanos: u128,
    pub validate_state_nanos: u128,
}

impl RestoreTimings {
    fn complete(mut self, started: Instant) -> Self {
        self.selection_and_metadata_nanos = started.elapsed().as_nanos()
            - self.decode_and_verify_segments_nanos
            - self.validate_state_nanos;
        self
    }
}

#[derive(Debug, Serialize)]
pub struct RecoveryReceipt {
    pub identity: ParentIdentity,
    pub next_pass: u64,
    pub fallback: bool,
    pub pointer_error: Option<String>,
    pub rejected: Vec<RejectedCandidate>,
    pub rejected_total: usize,
    pub lost_pass_range: Option<[u64; 2]>,
    pub timings: RestoreTimings,
}

pub struct Recovery<T> {
    pub value: T,
    pub manifest: Manifest,
    pub receipt: RecoveryReceipt,
}

fn rejection(
    candidates: &mut Vec<RejectedCandidate>,
    total: &mut usize,
    generation: u64,
    error: &CodecError,
) {
    *total = total.saturating_add(1);
    // Receipt memory is deliberately bounded even if a hostile directory
    // contains thousands of unrelated generation-shaped entries.
    if candidates.len() < MAX_REJECTIONS {
        candidates.push(RejectedCandidate {
            generation,
            reason: error.to_string(),
        });
    }
}

/// Requested compatibility and admitted resource failures cannot justify
/// rolling training back. Incomplete, malformed or unreadable generations
/// may be rejected in favor of a complete older generation.
fn terminal(error: &CodecError) -> bool {
    matches!(
        error,
        CodecError::Incompatible(_)
            | CodecError::DiskFloor { .. }
            | CodecError::Interrupted { .. }
            | CodecError::Store(StoreError::Capacity { .. } | StoreError::Allocation)
    )
}

/// Parent generations are self-contained and may have been pruned. If an
/// intact parent remains, check that it has exactly the declared identity.
/// A damaged parent does not make an otherwise complete child unusable.
fn validate_parent(
    checkpoints: &PinnedDirectory,
    run: &Path,
    manifest: &Manifest,
) -> Result<(), CodecError> {
    if let Some(parent) = &manifest.parent
        && let Ok((directory, actual, digest)) = read_generation_in(checkpoints, parent.generation)
        && actual.generation == parent.generation
        && (digest != parent.manifest_digest || actual.regret_format() != manifest.regret_format())
        && verify_integrity_in(&directory, &actual).is_ok()
        && verify_average_blobs(run, &actual.average_blobs).is_ok()
    {
        if actual.regret_format() != manifest.regret_format() {
            return Err(CodecError::Invalid(
                "checkpoint parent regret format mismatch",
            ));
        }
        if digest != parent.manifest_digest {
            return Err(CodecError::Invalid("checkpoint parent digest mismatch"));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn candidate<T>(
    checkpoints: &PinnedDirectory,
    run: &Path,
    generation: u64,
    pointer_digest: Option<&str>,
    expected_namespace: Namespace,
    limits: ResidentLimits,
    format: RegretFormat,
    validate_metadata: &mut impl FnMut(&Manifest) -> Result<(), CodecError>,
    validate_state: &mut impl FnMut(ResidentStore, &Manifest) -> Result<T, CodecError>,
    known_pass: &mut Option<u64>,
    timings: &mut RestoreTimings,
) -> Result<(T, Manifest, ParentIdentity), CodecError> {
    let (directory, manifest, digest) = read_generation_in(checkpoints, generation)?;
    if pointer_digest.is_some_and(|expected| expected != digest) {
        return Err(CodecError::Invalid("CURRENT manifest digest mismatch"));
    }
    *known_pass = Some(manifest.next_pass);
    if manifest.major == 5 {
        crate::capacity::check(
            "other",
            CODEC_OTHER_SCRATCH_BYTES + manifest.checkpoint_codec().scratch_bytes(),
            limits.ledger.other,
        )?;
    }
    validate_parent(checkpoints, run, &manifest)?;
    // A generation with missing or corrupted averaging data is incomplete.
    // Verify every reference before allocating or activating its training arena.
    verify_average_blobs(run, &manifest.average_blobs)?;
    // Distinguish a complete but incompatible checkpoint from a damaged
    // candidate. A valid requested identity mismatch cannot trigger rollback.
    let compatibility = if manifest.namespace != expected_namespace {
        Err(CodecError::Incompatible("resident namespace"))
    } else if manifest.limits != limits {
        Err(CodecError::Incompatible("resident capacities"))
    } else if manifest.regret_format() != format {
        Err(CodecError::Incompatible("resident regret format"))
    } else {
        validate_metadata(&manifest)
    };
    if let Err(error) = compatibility {
        if matches!(error, CodecError::Incompatible(_)) {
            verify_integrity_in(&directory, &manifest)?;
        }
        return Err(error);
    }
    let started = Instant::now();
    let store = restore_segments_in(&directory, &manifest, expected_namespace, limits, format);
    timings.decode_and_verify_segments_nanos += started.elapsed().as_nanos();
    let store = store?;
    let started = Instant::now();
    let value = validate_state(store, &manifest);
    timings.validate_state_nanos += started.elapsed().as_nanos();
    let value = value?;
    let identity = ParentIdentity {
        generation,
        manifest_digest: digest,
    };
    Ok((value, manifest, identity))
}

/// A valid CURRENT is authoritative, even if an interrupted publication left
/// a newer completed but unreferenced generation. Otherwise enumerate
/// completed names in descending order and validate one candidate at a time.
/// The caller may hold a shared reader lock or an exclusive writer lock.
pub fn recover<T>(
    checkpoints: &Path,
    expected_namespace: Namespace,
    limits: ResidentLimits,
    validate_metadata: impl FnMut(&Manifest) -> Result<(), CodecError>,
    validate_state: impl FnMut(ResidentStore, &Manifest) -> Result<T, CodecError>,
) -> Result<Recovery<T>, CodecError> {
    recover_with_format(
        checkpoints,
        expected_namespace,
        limits,
        RegretFormat::F64,
        validate_metadata,
        validate_state,
    )
}

pub fn recover_with_format<T>(
    checkpoints: &Path,
    expected_namespace: Namespace,
    limits: ResidentLimits,
    format: RegretFormat,
    validate_metadata: impl FnMut(&Manifest) -> Result<(), CodecError>,
    validate_state: impl FnMut(ResidentStore, &Manifest) -> Result<T, CodecError>,
) -> Result<Recovery<T>, CodecError> {
    recover_with_format_and_retention(
        checkpoints,
        expected_namespace,
        limits,
        format,
        2,
        validate_metadata,
        validate_state,
    )
}

/// For latest-only runs, a valid CURRENT is the sole recovery authority.
/// Unpublished or leftover generations cannot silently roll back training.
#[allow(clippy::too_many_arguments)]
pub fn recover_with_format_and_retention<T>(
    checkpoints: &Path,
    expected_namespace: Namespace,
    limits: ResidentLimits,
    format: RegretFormat,
    keep_generations: usize,
    mut validate_metadata: impl FnMut(&Manifest) -> Result<(), CodecError>,
    mut validate_state: impl FnMut(ResidentStore, &Manifest) -> Result<T, CodecError>,
) -> Result<Recovery<T>, CodecError> {
    if keep_generations == 0 {
        return Err(CodecError::Invalid(
            "resident retention requires at least one generation",
        ));
    }
    if format == RegretFormat::F32 {
        // An incompatible floating-point environment is a terminal numeric
        // refusal, independent of which complete generation is available.
        format.validate()?;
    }
    let started = Instant::now();
    let mut timings = RestoreTimings::default();
    let run = checkpoints
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let checkpoints = PinnedDirectory::open(checkpoints)?;
    let strict = match checkpoints.open_file(OsStr::new("LATEST_ONLY")) {
        Ok(_) => true,
        Err(CodecError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            keep_generations == 1
        }
        Err(error) => return Err(error),
    };
    let mut rejected = Vec::new();
    let mut rejected_total = 0;
    let mut pointer_error;
    let mut pointer_generation = None;
    let mut pointer_pass = None;

    match read_pointer_in(&checkpoints) {
        Ok(pointer) => {
            pointer_generation = Some(pointer.generation);
            match candidate(
                &checkpoints,
                run,
                pointer.generation,
                Some(&pointer.manifest_digest),
                expected_namespace,
                limits,
                format,
                &mut validate_metadata,
                &mut validate_state,
                &mut pointer_pass,
                &mut timings,
            ) {
                Ok((value, manifest, identity)) => {
                    let receipt = RecoveryReceipt {
                        identity,
                        next_pass: manifest.next_pass,
                        fallback: false,
                        pointer_error: None,
                        rejected,
                        rejected_total,
                        lost_pass_range: None,
                        timings: timings.complete(started),
                    };
                    return Ok(Recovery {
                        value,
                        manifest,
                        receipt,
                    });
                }
                Err(error) if terminal(&error) || strict => return Err(error),
                Err(error) => {
                    pointer_error = Some(error.to_string());
                    rejection(
                        &mut rejected,
                        &mut rejected_total,
                        pointer.generation,
                        &error,
                    );
                    // A pointer checksum failure does not invalidate the
                    // independent completed generation. Reconsider the name
                    // during fallback without trusting the pointer digest.
                    if matches!(
                        error,
                        CodecError::Invalid("CURRENT manifest digest mismatch")
                    ) {
                        pointer_generation = None;
                    }
                }
            }
        }
        Err(error) if strict => return Err(error),
        Err(error) => pointer_error = Some(error.to_string()),
    }

    let mut upper = u64::MAX;
    while let Some(generation) = highest_generation_in(&checkpoints, upper)? {
        if Some(generation) != pointer_generation {
            let mut candidate_pass = None;
            match candidate(
                &checkpoints,
                run,
                generation,
                None,
                expected_namespace,
                limits,
                format,
                &mut validate_metadata,
                &mut validate_state,
                &mut candidate_pass,
                &mut timings,
            ) {
                Ok((value, manifest, identity)) => {
                    let next_pass = manifest.next_pass;
                    let receipt = RecoveryReceipt {
                        identity,
                        next_pass,
                        fallback: true,
                        pointer_error: pointer_error.take(),
                        rejected,
                        rejected_total,
                        lost_pass_range: pointer_pass
                            .filter(|&pass| pass > next_pass)
                            .map(|pass| [next_pass, pass]),
                        timings: timings.complete(started),
                    };
                    return Ok(Recovery {
                        value,
                        manifest,
                        receipt,
                    });
                }
                Err(error) if terminal(&error) => return Err(error),
                Err(error) => rejection(&mut rejected, &mut rejected_total, generation, &error),
            }
        }
        upper = generation - 1;
    }
    let mut reason = format!(
        "no verified generation; CURRENT: {}",
        pointer_error.unwrap_or_else(|| "unknown".into())
    );
    for entry in rejected {
        use std::fmt::Write as _;
        let _ = write!(
            reason,
            "; {}: {}",
            generation_name(entry.generation),
            entry.reason
        );
    }
    Err(CodecError::Recovery(reason))
}
