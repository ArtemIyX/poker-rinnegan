//! Integrity validation for an immutable release bundle.

use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use crate::evidence::{
    CLAIMS, EvidenceError, FileIdentity, MANIFEST, Measurement, PredecessorInventory, Receipt,
    ReleaseManifest, Result, check_file, digest_file, is_digest, read_json, require, secure_path,
};

pub struct VerifiedBundle {
    pub root: PathBuf,
    pub manifest: ReleaseManifest,
    pub manifest_digest: String,
    pub receipts: Vec<Receipt>,
    pub predecessor: Option<PredecessorInventory>,
    files: BTreeMap<String, FileIdentity>,
}

impl VerifiedBundle {
    pub fn file(&self, path: &str) -> Result<PathBuf> {
        require(
            self.files.contains_key(path),
            format!("unlisted evidence file: {path}"),
        )?;
        secure_path(&self.root, path)
    }

    pub fn identity(&self, path: &str) -> Result<&FileIdentity> {
        self.files
            .get(path)
            .ok_or_else(|| EvidenceError::Invalid(format!("unlisted evidence file: {path}")))
    }

    pub fn group_files(&self, directory: &str) -> Result<Vec<String>> {
        let path = secure_path(&self.root, directory)?;
        require(
            path.is_dir(),
            format!("group evidence is not a directory: {directory}"),
        )?;
        let prefix = format!("{directory}/group-");
        Ok(self
            .files
            .keys()
            .filter(|name| name.starts_with(&prefix) && name.ends_with(".json"))
            .cloned()
            .collect())
    }

    pub fn json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        read_json(&self.file(path)?)
    }
}

fn verify_predecessor(
    bundle: &VerifiedBundle,
    identity: &FileIdentity,
) -> Result<PredecessorInventory> {
    require(
        bundle.identity(&identity.path)? == identity,
        "predecessor inventory identity mismatch",
    )?;
    let inventory: PredecessorInventory = bundle.json(&identity.path)?;
    require(
        inventory.schema == 1,
        "unsupported predecessor inventory schema",
    )?;
    let mut paths = BTreeSet::new();
    for file in &inventory.files {
        require(
            file.path.starts_with("predecessor/"),
            "predecessor file outside protected directory",
        )?;
        require(
            paths.insert(file.path.as_str()),
            "duplicate predecessor file",
        )?;
        require(
            bundle.identity(&file.path)? == file,
            "predecessor artifact identity mismatch",
        )?;
    }
    let roles = &inventory.roles;
    let role_paths = [
        &roles.executable,
        &roles.checkpoint_current,
        &roles.checkpoint_previous,
        &roles.model,
        &roles.source,
        &roles.blueprint,
    ];
    let mut seen = BTreeSet::new();
    for path in role_paths {
        require(
            paths.contains(path.as_str()) && seen.insert(path),
            format!("missing or duplicated predecessor role: {path}"),
        )?;
        require(
            bundle.identity(path)?.bytes > 0,
            format!("empty predecessor artifact: {path}"),
        )?;
    }
    use rinnegan_store::codec::{read_manifest, verify_integrity};
    let read_generation = |relative: &str| -> Result<_> {
        let path = bundle.file(relative)?;
        require(
            path.file_name().and_then(|name| name.to_str()) == Some("manifest.json"),
            "predecessor generation must name its native manifest.json",
        )?;
        let directory = path.parent().expect("manifest directory");
        let (manifest, digest) = read_manifest(directory)
            .map_err(|error| EvidenceError::Invalid(format!("predecessor generation: {error}")))?;
        verify_integrity(directory, &manifest).map_err(|error| {
            EvidenceError::Invalid(format!("predecessor generation checksum: {error}"))
        })?;
        for segment in &manifest.segments {
            let path = directory.join(&segment.name);
            let name = path
                .strip_prefix(&bundle.root)
                .expect("contained generation")
                .to_string_lossy()
                .replace('\\', "/");
            require(
                paths.contains(name.as_str()),
                "predecessor segment absent from protected inventory",
            )?;
        }
        Ok((manifest, digest))
    };
    let (current, _) = read_generation(&roles.checkpoint_current)?;
    let (previous, previous_digest) = read_generation(&roles.checkpoint_previous)?;
    require(
        current.next_pass == 100_032
            && previous.next_pass == 96_000
            && current.parent.as_ref().is_some_and(|parent| {
                parent.generation == previous.generation
                    && parent.manifest_digest == previous_digest
            }),
        "predecessor generation boundary or lineage mismatch",
    )?;
    let blueprint = rinnegan_arena::Blueprint::open(
        &bundle.file(&roles.blueprint)?,
        rinnegan_arena::ReaderLimits::default(),
    )
    .map_err(|error| EvidenceError::Invalid(format!("predecessor blueprint: {error}")))?;
    let metadata = blueprint.metadata();
    require(
        metadata.variant == "R1"
            && metadata.encoding == rinnegan_arena::Encoding::F32
            && metadata.source.source_boundary == 100_032
            && blake3::Hash::from_bytes(metadata.source.identity.experiment)
                .to_hex()
                .as_str()
                == "ad27c3452e2b0922151124ff1810a5f95ab133240cbf910d6d69bf6bb18c1eaf",
        "predecessor blueprint identity differs from frozen archive",
    )?;
    rinnegan_arena::export::audit(&bundle.file(&roles.source)?, &blueprint)
        .map_err(|error| EvidenceError::Invalid(format!("predecessor source audit: {error}")))?;
    Ok(inventory)
}

fn verify_tree(
    root: &Path,
    directory: &Path,
    files: &BTreeMap<String, FileIdentity>,
) -> Result<()> {
    for entry in fs::read_dir(directory)
        .map_err(|error| EvidenceError::Io(directory.display().to_string(), error))?
    {
        let entry =
            entry.map_err(|error| EvidenceError::Io(directory.display().to_string(), error))?;
        let path = entry.path();
        let relative = path
            .strip_prefix(root)
            .map_err(|_| EvidenceError::Invalid("bundle entry escaped root".into()))?;
        let name = relative
            .to_str()
            .ok_or_else(|| EvidenceError::Invalid("non-UTF8 bundle path".into()))?
            .replace('\\', "/");
        let secure = secure_path(root, &name)?;
        if secure.is_dir() {
            verify_tree(root, &secure, files)?;
        } else {
            require(
                secure.is_file(),
                format!("unsupported evidence entry: {name}"),
            )?;
            require(
                name == MANIFEST || name == CLAIMS || files.contains_key(&name),
                format!("unlisted or interrupted publication: {name}"),
            )?;
        }
    }
    Ok(())
}

pub fn load(root: &Path) -> Result<VerifiedBundle> {
    let root = root
        .canonicalize()
        .map_err(|error| EvidenceError::Io(root.display().to_string(), error))?;
    let path = secure_path(&root, MANIFEST)?;
    let manifest: ReleaseManifest = read_json(&path)?;
    let (_, manifest_digest) = digest_file(&path)?;
    require(manifest.schema == 1, "unsupported release manifest schema")?;
    require(
        !manifest.candidate_id.is_empty() && manifest.candidate_id.len() <= 128,
        "invalid candidate identity",
    )?;
    let identity = &manifest.identity;
    require(
        identity.profile == "local12"
            && !identity.run_id.is_empty()
            && [&identity.build, &identity.model, &identity.schedule]
                .iter()
                .all(|value| is_digest(value)),
        "incompatible release identity",
    )?;
    let mut files = BTreeMap::new();
    let mut portable_paths = BTreeSet::new();
    for file in &manifest.files {
        require(
            file.path != MANIFEST && file.path != CLAIMS,
            "reserved manifest or derivative path",
        )?;
        require(
            portable_paths.insert(file.path.to_ascii_lowercase()),
            format!("duplicate evidence path: {}", file.path),
        )?;
        check_file(&root, file)?;
        files.insert(file.path.clone(), file.clone());
    }
    require(
        files.get(&manifest.contract.path) == Some(&manifest.contract),
        "contract identity is unlisted or inconsistent",
    )?;
    let expected = blake3::hash(include_bytes!(
        "../../../docs/decisions/release-qualification-v1.json"
    ))
    .to_hex()
    .to_string();
    require(
        manifest.contract.blake3 == expected,
        "release contract differs from frozen approved contract",
    )?;
    verify_tree(&root, &root, &files)?;
    let mut bundle = VerifiedBundle {
        root,
        manifest,
        manifest_digest,
        receipts: Vec::new(),
        predecessor: None,
        files,
    };
    if let Some(file) = &bundle.manifest.identity_report {
        require(
            bundle.identity(&file.path)? == file,
            "identity report differs from manifest inventory",
        )?;
        let report: serde_json::Value = bundle.json(&file.path)?;
        let identity = &bundle.manifest.identity;
        require(
            report["status"] == "identity-only"
                && report["admission"] == false
                && report["run_spec"]["profile"] == identity.profile
                && report["run_spec"]["run_id"] == identity.run_id
                && report["run_spec"]["artifact"]["status"] == "verified"
                && report["run_spec"]["artifact"]["digest"] == identity.model
                && report["run_spec"]["learning_fingerprint"] == identity.schedule
                && report["run_spec"]["training"]["stop_after_passes"]
                    == crate::evidence::SCHEDULE_CEILING,
            "verified config identity report does not match release manifest",
        )?;
    }
    if let Some(identity) = &bundle.manifest.predecessor {
        bundle.predecessor = Some(verify_predecessor(&bundle, identity)?);
    }
    let mut names = BTreeSet::new();
    let mut digests = BTreeSet::new();
    for name in &bundle.manifest.receipts {
        require(
            names.insert(name),
            format!("duplicate receipt reference: {name}"),
        )?;
        require(
            digests.insert(bundle.identity(name)?.blake3.clone()),
            format!("duplicated receipt content: {name}"),
        )?;
        let receipt: Receipt = bundle.json(name)?;
        require(
            receipt.schema == 1
                && receipt.candidate_id == bundle.manifest.candidate_id
                && receipt.identity == bundle.manifest.identity,
            format!("cross-run or stale evidence receipt: {name}"),
        )?;
        let paths: Vec<&str> = match &receipt.measurement {
            Measurement::Admission { doctor, command } => vec![doctor, command],
            Measurement::Training {
                state,
                command,
                events,
                telemetry,
            } => vec![state, command, events, telemetry],
            Measurement::Recovery {
                before,
                after,
                command,
                intermediate,
                ..
            } => {
                let mut paths: Vec<&str> = vec![before, after, command];
                paths.extend(intermediate.as_deref());
                paths
            }
            Measurement::ArchivedEvaluation {
                analysis,
                groups,
                python,
                replay,
            } => {
                let paths = bundle.group_files(groups)?;
                require(!paths.is_empty(), "missing archived group evidence")?;
                vec![analysis, python, replay]
            }
            Measurement::PolicyEquivalence {
                report,
                reference,
                candidate,
                restored,
            } => vec![report, reference, candidate, restored],
            Measurement::Platform { report } => vec![report],
        };
        let mut sources = BTreeSet::new();
        for path in paths {
            bundle.file(path)?;
            require(
                path != name && sources.insert(path),
                format!("duplicate or self-referential receipt source: {name}"),
            )?;
        }
        bundle.receipts.push(receipt);
    }
    Ok(bundle)
}

#[derive(Debug, Serialize)]
pub struct Verification {
    pub schema: u32,
    pub status: &'static str,
    pub candidate_id: String,
    pub manifest_blake3: String,
    pub verified_files: usize,
    pub verified_receipts: usize,
    pub predecessor_present: bool,
}

pub fn verify(root: &Path) -> Result<Verification> {
    let bundle = load(root)?;
    // Content validation is shared with independent claim derivation. A
    // missing gate is pending; contradictory or malformed evidence is invalid.
    crate::qualify::assess(&bundle)?;
    Ok(Verification {
        schema: 1,
        status: "ok",
        candidate_id: bundle.manifest.candidate_id,
        manifest_blake3: bundle.manifest_digest,
        verified_files: bundle.files.len(),
        verified_receipts: bundle.receipts.len(),
        predecessor_present: bundle.predecessor.is_some(),
    })
}
