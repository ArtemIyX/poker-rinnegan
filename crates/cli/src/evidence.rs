//! Sealed release evidence identities and immutable receipt publication.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};

pub const GIB: u64 = 1 << 30;
pub const MANIFEST: &str = "release-manifest.json";
pub const CLAIMS: &str = "claims.json";
pub const INITIAL_PASSES: u64 = 100_032;
pub const SCHEDULE_CEILING: u64 = 200_000_064;
pub const TARGETS: [u64; 5] = [
    INITIAL_PASSES,
    1_000_032,
    10_000_032,
    100_000_032,
    SCHEDULE_CEILING,
];

#[derive(Debug, thiserror::Error)]
pub enum EvidenceError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}: {1}")]
    Io(String, #[source] std::io::Error),
    #[error("{0}: {1}")]
    Json(String, #[source] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, EvidenceError>;

pub fn require(condition: bool, message: impl Into<String>) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(EvidenceError::Invalid(message.into()))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FileIdentity {
    pub path: String,
    pub bytes: u64,
    pub blake3: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseIdentity {
    pub build: String,
    pub model: String,
    pub profile: String,
    pub schedule: String,
    pub run_id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseManifest {
    pub schema: u32,
    pub candidate_id: String,
    pub identity: ReleaseIdentity,
    pub contract: FileIdentity,
    pub identity_report: Option<FileIdentity>,
    pub files: Vec<FileIdentity>,
    pub receipts: Vec<String>,
    pub predecessor: Option<FileIdentity>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PredecessorInventory {
    pub schema: u32,
    pub files: Vec<FileIdentity>,
    pub roles: PredecessorRoles,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PredecessorRoles {
    pub executable: String,
    pub checkpoint_current: String,
    pub checkpoint_previous: String,
    pub model: String,
    pub source: String,
    pub blueprint: String,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryDrill {
    ZeroWork,
    DeterministicContinuation,
    CorruptCurrent,
    CorruptNewest,
    ControlledShutdown,
    BothInvalid,
    Predecessor,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Measurement {
    Admission {
        doctor: String,
        command: String,
    },
    Training {
        state: String,
        command: String,
        events: String,
        telemetry: String,
    },
    Recovery {
        drill: RecoveryDrill,
        before: String,
        after: String,
        command: String,
        expected_lost_passes: u64,
        intermediate: Option<String>,
    },
    ArchivedEvaluation {
        analysis: String,
        groups: String,
        python: String,
        replay: String,
    },
    PolicyEquivalence {
        report: String,
        reference: String,
        candidate: String,
        restored: String,
    },
    Platform {
        report: String,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Receipt {
    pub schema: u32,
    pub candidate_id: String,
    pub identity: ReleaseIdentity,
    #[serde(flatten)]
    pub measurement: Measurement,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestDraft {
    pub candidate_id: String,
    pub identity: ReleaseIdentity,
    pub contract: String,
    pub identity_report: Option<String>,
    pub receipts: Vec<String>,
    pub predecessor_roles: Option<PredecessorRoles>,
}

fn inventory(root: &Path, directory: &Path, files: &mut Vec<FileIdentity>) -> Result<()> {
    for entry in fs::read_dir(directory)
        .map_err(|error| EvidenceError::Io(directory.display().to_string(), error))?
    {
        let path = entry
            .map_err(|error| EvidenceError::Io(directory.display().to_string(), error))?
            .path();
        let relative = path
            .strip_prefix(root)
            .map_err(|_| EvidenceError::Invalid("inventory escaped root".into()))?;
        let name = relative
            .to_str()
            .ok_or_else(|| EvidenceError::Invalid("non-UTF8 inventory path".into()))?
            .replace('\\', "/");
        let secure = secure_path(root, &name)?;
        if secure.is_dir() {
            inventory(root, &secure, files)?;
        } else if name != MANIFEST && name != CLAIMS {
            require(secure.is_file(), format!("not a regular file: {name}"))?;
            let (bytes, blake3) = digest_file(&secure)?;
            files.push(FileIdentity {
                path: name,
                bytes,
                blake3,
            });
        }
    }
    Ok(())
}

pub fn seal(root: &Path, draft: &Path) -> Result<crate::verify::Verification> {
    let root = root
        .canonicalize()
        .map_err(|error| EvidenceError::Io(root.display().to_string(), error))?;
    let draft: ManifestDraft = read_json(draft)?;
    let mut files = Vec::new();
    if let Some(roles) = draft.predecessor_roles {
        let directory = secure_path(&root, "predecessor")?;
        inventory(&root, &directory, &mut files)?;
        files.sort_by(|left, right| left.path.cmp(&right.path));
        publish_json(
            &root.join("predecessor-inventory.json"),
            &PredecessorInventory {
                schema: 1,
                files,
                roles,
            },
        )?;
    }
    let mut files = Vec::new();
    inventory(&root, &root, &mut files)?;
    files.sort_by(|left, right| left.path.cmp(&right.path));
    let contract = files
        .iter()
        .find(|file| file.path == draft.contract)
        .cloned()
        .ok_or_else(|| EvidenceError::Invalid("contract absent from inventory".into()))?;
    let identity_report = draft
        .identity_report
        .map(|path| {
            files
                .iter()
                .find(|file| file.path == path)
                .cloned()
                .ok_or_else(|| {
                    EvidenceError::Invalid("identity report absent from inventory".into())
                })
        })
        .transpose()?;
    let predecessor = files
        .iter()
        .find(|file| file.path == "predecessor-inventory.json")
        .cloned();
    let manifest = ReleaseManifest {
        schema: 1,
        candidate_id: draft.candidate_id,
        identity: draft.identity,
        contract,
        identity_report,
        files,
        receipts: draft.receipts,
        predecessor,
    };
    let mut bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|error| EvidenceError::Json(MANIFEST.into(), error))?;
    bytes.push(b'\n');
    let digest = blake3::hash(&bytes).to_hex().to_string();
    let bundle = crate::verify::load_manifest(root.clone(), manifest.clone(), digest)?;
    let report = crate::verify::verify_loaded(bundle)?;
    publish_json(&root.join(MANIFEST), &manifest)?;
    Ok(report)
}

pub fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Restrict evidence paths to portable relative paths. Reject Windows aliases,
/// alternate streams, escape components, and ambiguous separator spellings.
pub fn validate_relative(path: &str) -> Result<()> {
    require(
        !path.is_empty() && path.len() <= 4096,
        "empty or oversized evidence path",
    )?;
    for component in path.split('/') {
        let stem = component
            .split('.')
            .next()
            .unwrap_or("")
            .to_ascii_uppercase();
        let reserved = matches!(stem.as_str(), "CON" | "NUL" | "PRN" | "AUX")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.as_bytes()[3].is_ascii_digit());
        require(
            !component.is_empty()
                && component != "."
                && component != ".."
                && !component.ends_with(['.', ' '])
                && !reserved
                && component
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')),
            format!("unsafe evidence path: {path}"),
        )?;
    }
    Ok(())
}

pub fn secure_path(root: &Path, relative: &str) -> Result<PathBuf> {
    validate_relative(relative)?;
    let mut path = root.to_path_buf();
    for component in relative.split('/') {
        path.push(component);
        let info = fs::symlink_metadata(&path)
            .map_err(|error| EvidenceError::Io(relative.into(), error))?;
        require(
            !info.file_type().is_symlink(),
            format!("symlink in evidence path: {relative}"),
        )?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            require(
                info.file_attributes() & 0x400 == 0,
                format!("reparse point in evidence path: {relative}"),
            )?;
        }
    }
    let canonical = path
        .canonicalize()
        .map_err(|error| EvidenceError::Io(relative.into(), error))?;
    require(
        canonical.starts_with(root),
        format!("evidence path escapes bundle: {relative}"),
    )?;
    Ok(path)
}

pub fn digest_file(path: &Path) -> Result<(u64, String)> {
    let label = path.display().to_string();
    let mut reader =
        BufReader::new(File::open(path).map_err(|error| EvidenceError::Io(label.clone(), error))?);
    let mut hash = blake3::Hasher::new();
    let mut count = 0u64;
    let mut buffer = vec![0u8; 128 * 1024];
    loop {
        let length = reader
            .read(&mut buffer)
            .map_err(|error| EvidenceError::Io(label.clone(), error))?;
        if length == 0 {
            break;
        }
        count = count
            .checked_add(length as u64)
            .ok_or_else(|| EvidenceError::Invalid("file byte count overflow".into()))?;
        hash.update(&buffer[..length]);
    }
    Ok((count, hash.finalize().to_hex().to_string()))
}

pub fn digest_sha256(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let label = path.display().to_string();
    let mut file = File::open(path).map_err(|error| EvidenceError::Io(label.clone(), error))?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 128 * 1024];
    loop {
        let length = file
            .read(&mut buffer)
            .map_err(|error| EvidenceError::Io(label.clone(), error))?;
        if length == 0 {
            break;
        }
        hash.update(&buffer[..length]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub fn check_file(root: &Path, identity: &FileIdentity) -> Result<()> {
    require(
        is_digest(&identity.blake3),
        format!("missing or invalid checksum: {}", identity.path),
    )?;
    let path = secure_path(root, &identity.path)?;
    require(
        path.is_file(),
        format!("evidence is not a regular file: {}", identity.path),
    )?;
    let (bytes, hash) = digest_file(&path)?;
    require(
        bytes == identity.bytes && hash == identity.blake3,
        format!("evidence checksum or length mismatch: {}", identity.path),
    )
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    const MAX_JSON: u64 = 128 * 1024 * 1024;
    let label = path.display().to_string();
    let file = File::open(path).map_err(|error| EvidenceError::Io(label.clone(), error))?;
    let size = file
        .metadata()
        .map_err(|error| EvidenceError::Io(label.clone(), error))?
        .len();
    require(
        size <= MAX_JSON,
        format!("oversized JSON evidence: {label}"),
    )?;
    serde_json::from_reader(BufReader::new(file)).map_err(|error| EvidenceError::Json(label, error))
}

/// Publish with an atomic no-clobber rename. Existing matching receipts can
/// be reused after interruption; different content is never overwritten.
pub fn publish_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let label = path.display().to_string();
    let parent = path
        .parent()
        .ok_or_else(|| EvidenceError::Invalid("receipt has no parent".into()))?;
    let mut bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| EvidenceError::Json(label.clone(), error))?;
    bytes.push(b'\n');
    if path.exists() {
        let current = fs::read(path).map_err(|error| EvidenceError::Io(label.clone(), error))?;
        return require(
            current == bytes,
            format!("immutable receipt conflict: {label}"),
        );
    }
    let mut temporary = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| EvidenceError::Io(label.clone(), error))?;
    temporary
        .write_all(&bytes)
        .and_then(|()| temporary.as_file().sync_all())
        .map_err(|error| EvidenceError::Io(label.clone(), error))?;
    temporary
        .persist_noclobber(path)
        .map_err(|error| EvidenceError::Io(label.clone(), error.error))?;
    #[cfg(unix)]
    File::open(parent)
        .and_then(|file| file.sync_all())
        .map_err(|error| EvidenceError::Io(label, error))?;
    Ok(())
}
