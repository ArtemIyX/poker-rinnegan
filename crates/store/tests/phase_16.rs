use std::{fs, io, path::Path};

use rinnegan_store::{
    ActionToken, Edge, LogicalKey, Namespace, ResidentLimits, ResidentStore, Update,
    codec::{CodecError, Manifest, ParentIdentity},
    publish::{PublishReceipt, WriterLock, publish, publish_with_boundary},
    restore::{Recovery, recover},
};
use serde_json::json;

const FLOOR: u64 = 1 << 30;

fn namespace() -> Namespace {
    Namespace {
        rules: [1; 32],
        menu: [2; 32],
        artifact: [3; 32],
        buckets: [169, 4, 4, 4],
    }
}

fn new_store() -> ResidentStore {
    ResidentStore::new(namespace(), ResidentLimits::default()).unwrap()
}

fn step(store: &mut ResidentStore) {
    let pass = store.next_pass();
    let update = Update {
        key: LogicalKey {
            path: vec![Edge::Action(1)],
            actor: 3,
            street: 0,
            bucket: (pass % 3) as u16,
        },
        actions: vec![
            ActionToken { tag: 0, total: 0 },
            ActionToken { tag: 2, total: 0 },
        ],
        deltas: vec![pass as f64 + 0.5, -(pass as f64 + 1.0)],
    };
    let batch = store.prepare(&[update], store.generation(), pass).unwrap();
    store.commit(batch).unwrap();
}

fn logical(store: &ResidentStore) -> String {
    // Fixture-only oracle. Native production uses the bounded trainer visitor.
    let bytes = serde_json::to_vec(&store.expand().unwrap()).unwrap();
    blake3::hash(&bytes).to_hex().to_string()
}

fn save(
    lock: &WriterLock,
    store: &ResidentStore,
    parent: Option<ParentIdentity>,
) -> PublishReceipt {
    publish(
        lock,
        store,
        json!({"fixture":"phase16"}),
        logical(store),
        parent,
        2,
        FLOOR,
        |_| Ok(u64::MAX),
    )
    .unwrap()
}

fn load(run: &Path) -> Result<Recovery<ResidentStore>, CodecError> {
    recover(
        &run.join("checkpoints"),
        namespace(),
        ResidentLimits::default(),
        |manifest| {
            if manifest.trainer != json!({"fixture":"phase16"}) {
                return Err(CodecError::Incompatible("fixture metadata"));
            }
            Ok(())
        },
        |store, manifest| {
            if logical(&store) != manifest.logical_digest {
                return Err(CodecError::Invalid("fixture logical digest"));
            }
            Ok(store)
        },
    )
}

fn path(run: &Path, generation: u64) -> std::path::PathBuf {
    run.join("checkpoints").join(format!("gen-{generation:06}"))
}

fn current(run: &Path) -> Vec<u8> {
    fs::read(run.join("checkpoints/CURRENT")).unwrap()
}

fn fault() -> CodecError {
    CodecError::Io(io::Error::other("deterministic interruption"))
}

#[test]
fn compressed_resume() {
    use rinnegan_store::{
        RegretFormat,
        codec::{CheckpointCodec, forecast_bytes_with_codec, read_manifest, verify_integrity},
        publish::publish_with_options,
        restore::recover_with_format,
    };
    let mut limits = ResidentLimits::default();
    limits.ledger.other = 32 * 1024 * 1024;
    let mut store = ResidentStore::new(namespace(), limits).unwrap();
    for _ in 0..10 {
        step(&mut store);
    }
    let mut manifests = Vec::new();
    for codec in [
        CheckpointCodec::Uncompressed,
        CheckpointCodec::Zstd1,
        CheckpointCodec::Zstd3,
    ] {
        let run = tempfile::tempdir().unwrap();
        let lock = WriterLock::acquire(run.path()).unwrap();
        let save = |state: &ResidentStore, parent, codec| {
            publish_with_options(
                &lock,
                state,
                json!({"fixture":"compression"}),
                logical(state),
                parent,
                2,
                FLOOR,
                |_| Ok(u64::MAX),
                &[],
                codec,
            )
            .unwrap()
        };
        let first = save(&store, None, codec);
        let (manifest, _) = read_manifest(&path(run.path(), 1)).unwrap();
        assert_eq!(manifest.checkpoint_codec(), codec);
        assert!(first.bytes_written <= forecast_bytes_with_codec(&store, codec).unwrap());
        verify_integrity(&path(run.path(), 1), &manifest).unwrap();
        manifests.push(manifest);
        let recover = || {
            recover_with_format(
                &run.path().join("checkpoints"),
                namespace(),
                limits,
                RegretFormat::F64,
                |_| Ok(()),
                |state, manifest| {
                    assert_eq!(logical(&state), manifest.logical_digest);
                    Ok(state)
                },
            )
            .unwrap()
        };
        let mut restored = recover().value;
        let mut expected = ResidentStore::new(namespace(), limits).unwrap();
        for _ in 0..11 {
            step(&mut expected);
        }
        step(&mut restored);
        assert_eq!(logical(&restored), logical(&expected));
        let next_codec = if codec == CheckpointCodec::Uncompressed {
            CheckpointCodec::Zstd1
        } else {
            CheckpointCodec::Uncompressed
        };
        save(&restored, Some(first.identity), next_codec);
        assert_eq!(logical(&recover().value), logical(&expected));
        // The ordinary recovery path can fall back across codec versions.
        fs::write(path(run.path(), 2).join("history-0000.bin"), b"bad").unwrap();
        assert_eq!(logical(&recover().value), logical(&store));
    }
    for compressed in &manifests[1..] {
        assert_eq!(compressed.major, 5);
        assert_eq!(compressed.logical_digest, manifests[0].logical_digest);
        assert_eq!(compressed.physical_digest, manifests[0].physical_digest);
        // Full decoded canonical segments, including the generation header.
        for (encoded, canonical) in compressed.segments.iter().zip(&manifests[0].segments) {
            assert_eq!(encoded.checksum, canonical.checksum);
            assert_eq!(
                encoded.compression.as_ref().unwrap().decoded_bytes,
                canonical.file_bytes
            );
        }
    }
}

#[test]
fn corrupt_staged_manifest_preserves_current() {
    use rinnegan_store::{codec::CheckpointCodec, publish::publish_with_boundary_and_options};
    let run = tempfile::tempdir().unwrap();
    let lock = WriterLock::acquire(run.path()).unwrap();
    let mut store = new_store();
    step(&mut store);
    let first = save(&lock, &store, None);
    let before = current(run.path());
    step(&mut store);
    let result = publish_with_boundary_and_options(
        &lock,
        &store,
        json!({"fixture":"phase16"}),
        logical(&store),
        Some(first.identity),
        1,
        FLOOR,
        |_| Ok(u64::MAX),
        &[],
        CheckpointCodec::Uncompressed,
        |boundary| {
            if boundary == "before-staged-verification" {
                let staged = fs::read_dir(run.path().join("checkpoints"))
                    .unwrap()
                    .map(|entry| entry.unwrap())
                    .find(|entry| entry.file_name().to_string_lossy().starts_with(".stage-"))
                    .unwrap();
                fs::write(staged.path().join("manifest.json"), b"bad").unwrap();
            }
            Ok(())
        },
    );
    assert!(result.is_err());
    assert_eq!(current(run.path()), before);
    drop(lock);
    assert_eq!(load(run.path()).unwrap().receipt.next_pass, 1);
}

#[test]
fn latest_only_atomic() {
    use rinnegan_store::publish::publish_with_boundary_and_options;
    let boundaries = [
        "before-history-write",
        "after-history-header",
        "after-history-write",
        "before-history-sync",
        "after-history-sync",
        "before-history-close",
        "before-rows-write",
        "after-rows-header",
        "after-rows-write",
        "before-rows-sync",
        "after-rows-sync",
        "before-rows-close",
        "before-regrets-write",
        "after-regrets-header",
        "after-regrets-write",
        "before-regrets-sync",
        "after-regrets-sync",
        "before-regrets-close",
        "before-manifest-write",
        "after-manifest-write",
        "before-manifest-sync",
        "after-manifest-sync",
        "before-staging-sync",
        "after-staging-sync",
        "before-staged-verification",
        "after-staged-verification",
        "before-generation-rename",
        "after-generation-rename",
        "before-generation-directory-sync",
        "after-generation-directory-sync",
        "before-pointer-write",
        "after-pointer-write",
        "before-pointer-sync",
        "after-pointer-sync",
        "before-pointer-replace",
        "after-pointer-replace",
        "before-pointer-directory-sync",
        "after-pointer-directory-sync",
        "before-verification",
        "after-verification",
        "before-receipt-write",
        "after-receipt-write",
        "before-receipt-file-sync",
        "after-receipt-file-sync",
        "before-receipt-rename",
        "after-receipt-rename",
        "before-receipt-directory-sync",
        "after-receipt-directory-sync",
        "before-retention",
        "during-retention",
        "after-retention-file-remove",
        "after-retention",
    ];
    for injected in boundaries.into_iter().chain(["none"]) {
        let run = tempfile::tempdir().unwrap();
        let lock = WriterLock::acquire(run.path()).unwrap();
        let mut store = new_store();
        step(&mut store);
        let first = save(&lock, &store, None);
        step(&mut store);
        let mut visited = false;
        let result = publish_with_boundary_and_options(
            &lock,
            &store,
            json!({"fixture":"phase16"}),
            logical(&store),
            Some(first.identity),
            1,
            FLOOR,
            |_| Ok(u64::MAX),
            &[],
            rinnegan_store::codec::CheckpointCodec::Uncompressed,
            |boundary| {
                if injected == boundary {
                    visited = true;
                    return Err(fault());
                }
                Ok(())
            },
        );
        assert_eq!(visited, injected != "none", "{injected}");
        drop(lock);
        let restored = load(run.path()).unwrap();
        assert!([1, 2].contains(&restored.receipt.next_pass), "{injected}");
        if restored.receipt.next_pass == 1 {
            assert!(path(run.path(), 1).exists(), "{injected}");
        }
        let active = path(run.path(), restored.receipt.identity.generation);
        if injected == "none" {
            result.unwrap();
            assert!(!path(run.path(), 1).exists());
        }
        // Even when a complete superseded or unreferenced generation
        // survives an interruption, a corrupt CURRENT cannot select it.
        let pointer = current(run.path());
        fs::write(run.path().join("checkpoints/CURRENT"), b"bad").unwrap();
        assert!(load(run.path()).is_err(), "{injected}");
        fs::write(run.path().join("checkpoints/CURRENT"), pointer).unwrap();
        fs::write(active.join("regrets-0000.bin"), b"bad").unwrap();
        assert!(load(run.path()).is_err(), "{injected}");
    }
}

#[test]
fn torn_publish() {
    // Inject deterministic errors at identical durability boundaries; the CLI
    // supervisor independently kills real subprocesses at these boundaries.
    let boundaries = [
        "before-history-write",
        "after-history-header",
        "after-history-write",
        "before-history-sync",
        "after-history-sync",
        "before-history-close",
        "before-rows-write",
        "after-rows-header",
        "after-rows-write",
        "before-rows-sync",
        "after-rows-sync",
        "before-rows-close",
        "before-regrets-write",
        "after-regrets-header",
        "after-regrets-write",
        "before-regrets-sync",
        "after-regrets-sync",
        "before-regrets-close",
        "before-manifest-write",
        "after-manifest-write",
        "before-manifest-sync",
        "after-manifest-sync",
        "before-manifest-close",
        "before-staging-sync",
        "after-staging-sync",
        "before-generation-rename",
        "after-generation-rename",
        "before-generation-directory-sync",
        "after-generation-directory-sync",
        "before-pointer-sync",
        "after-pointer-sync",
        "before-pointer-replace",
        "after-pointer-replace",
        "before-pointer-directory-sync",
        "after-pointer-directory-sync",
        "before-verification",
        "after-verification",
        "before-retention",
        "during-retention",
        "after-retention",
    ];
    for (index, point) in boundaries.iter().enumerate() {
        let run = tempfile::tempdir().unwrap();
        let lock = WriterLock::acquire(run.path()).unwrap();
        let mut store = new_store();
        step(&mut store);
        let a_digest = logical(&store);
        let a = save(&lock, &store, None);
        let pointer_a = current(run.path());
        step(&mut store);
        let b_digest = logical(&store);
        let mut reached = false;
        let result = publish_with_boundary(
            &lock,
            &store,
            json!({"fixture":"phase16"}),
            b_digest.clone(),
            Some(a.identity.clone()),
            2,
            FLOOR,
            |_| Ok(u64::MAX),
            |name| {
                if name == *point {
                    reached = true;
                    Err(fault())
                } else {
                    Ok(())
                }
            },
        );
        assert!(reached, "{point}");
        if index >= boundaries.len() - 4 {
            assert!(result.unwrap().cleanup_warning.is_some(), "{point}");
        } else {
            assert!(result.is_err(), "{point}");
        }
        let recovered = load(run.path()).unwrap();
        if current(run.path()) == pointer_a {
            assert_eq!(logical(&recovered.value), a_digest, "{point}");
            assert_eq!(recovered.receipt.identity, a.identity, "{point}");
        } else {
            assert_eq!(logical(&recovered.value), b_digest, "{point}");
        }
        assert!(path(run.path(), 1).is_dir(), "{point}");
    }

    // First publication failure is an explicit refusal when no recovery
    // point exists, and a live competing writer cannot race publication.
    let run = tempfile::tempdir().unwrap();
    let lock = WriterLock::acquire(run.path()).unwrap();
    assert!(matches!(
        WriterLock::acquire(run.path()),
        Err(CodecError::Incompatible(_))
    ));
    assert!(WriterLock::acquire_reader(run.path()).is_err());
    let mut store = new_store();
    step(&mut store);
    assert!(matches!(
        publish(
            &lock,
            &store,
            json!({"fixture":"phase16"}),
            logical(&store),
            None,
            2,
            FLOOR,
            |_| Ok(FLOOR),
        ),
        Err(CodecError::DiskFloor { .. })
    ));
    let result = publish_with_boundary(
        &lock,
        &store,
        json!({"fixture":"phase16"}),
        logical(&store),
        None,
        2,
        FLOOR,
        |_| Ok(u64::MAX),
        |name| {
            if name == "before-manifest-sync" {
                Err(fault())
            } else {
                Ok(())
            }
        },
    );
    assert!(result.is_err());
    assert!(load(run.path()).is_err());
    drop(lock);
    let lock = WriterLock::acquire(run.path()).unwrap();
    let a = save(&lock, &store, None);
    step(&mut store);
    let interrupted = publish_with_boundary(
        &lock,
        &store,
        json!({"fixture":"phase16"}),
        logical(&store),
        Some(a.identity.clone()),
        2,
        FLOOR,
        |_| Ok(u64::MAX),
        |name| {
            if name == "before-manifest-write" {
                Err(CodecError::Interrupted {
                    boundary: name.into(),
                })
            } else {
                Ok(())
            }
        },
    );
    assert!(matches!(interrupted, Err(CodecError::Interrupted { .. })));
    assert_eq!(load(run.path()).unwrap().receipt.identity, a.identity);
    let b = save(&lock, &store, Some(a.identity.clone()));
    step(&mut store);
    let c = save(&lock, &store, Some(b.identity.clone()));
    assert_eq!(c.identity.generation, 3);
    assert!(!path(run.path(), 1).exists());
    // Corrupt current generation, leave a staging directory and unrelated
    // file untouched. Recovery selects B without repairing CURRENT.
    fs::copy(
        path(run.path(), 2).join("rows-0000.bin"),
        path(run.path(), 3).join("rows-0000.bin"),
    )
    .unwrap();
    let checkpoints = run.path().join("checkpoints");
    fs::create_dir(checkpoints.join(".stage-crashed")).unwrap();
    fs::write(checkpoints.join("notes.txt"), b"unrelated").unwrap();
    let pointer = current(run.path());
    let recovered = load(run.path()).unwrap();
    assert_eq!(recovered.receipt.identity, b.identity);
    assert!(recovered.receipt.fallback);
    assert_eq!(recovered.receipt.lost_pass_range, Some([2, 3]));
    assert_eq!(pointer, current(run.path()));
    assert!(checkpoints.join("notes.txt").is_file());
    fs::remove_file(path(run.path(), 2).join("history-0000.bin")).unwrap();
    assert!(load(run.path()).is_err());

    // Interrupted generation rename leaves complete, immutable B. The
    // authoritative A is restored, and a retry allocates a fresh generation.
    let run = tempfile::tempdir().unwrap();
    let lock = WriterLock::acquire(run.path()).unwrap();
    let mut store = new_store();
    step(&mut store);
    let a = save(&lock, &store, None);
    step(&mut store);
    assert!(
        publish_with_boundary(
            &lock,
            &store,
            json!({"fixture":"phase16"}),
            logical(&store),
            Some(a.identity.clone()),
            2,
            FLOOR,
            |_| Ok(u64::MAX),
            |name| if name == "after-generation-rename" {
                Err(fault())
            } else {
                Ok(())
            },
        )
        .is_err()
    );
    let orphan = fs::read(path(run.path(), 2).join("manifest.json")).unwrap();
    let restored = load(run.path()).unwrap();
    assert_eq!(restored.receipt.identity, a.identity);
    let c = save(&lock, &store, Some(a.identity));
    assert_eq!(c.identity.generation, 3);
    assert_eq!(
        orphan,
        fs::read(path(run.path(), 2).join("manifest.json")).unwrap()
    );
    step(&mut store);
    let d = publish_with_boundary(
        &lock,
        &store,
        json!({"fixture":"phase16"}),
        logical(&store),
        Some(c.identity.clone()),
        2,
        FLOOR,
        |_| Ok(u64::MAX),
        |name| {
            if name == "after-retention-file-remove" {
                Err(fault())
            } else {
                Ok(())
            }
        },
    )
    .unwrap();
    assert!(d.cleanup_warning.is_some());
    assert_eq!(load(run.path()).unwrap().receipt.identity, d.identity);
    assert!(path(run.path(), 3).is_dir());
    assert!(path(run.path(), 2).is_dir());
    println!(
        "PHASE16_TORN_PUBLISH={}",
        json!({"boundaries":boundaries.len(),"fallback":true})
    );
}

fn rewrite_manifest(run: &Path, manifest: &Manifest) {
    let mut bytes = serde_json::to_vec(manifest).unwrap();
    bytes.push(b'\n');
    fs::write(path(run, manifest.generation).join("manifest.json"), &bytes).unwrap();
    let digest = blake3::hash(&bytes).to_hex();
    fs::write(
        run.join("checkpoints/CURRENT"),
        format!(
            "resident-current-v1\ngen-{:06}\n{digest}\n",
            manifest.generation
        ),
    )
    .unwrap();
}

#[cfg(unix)]
fn directory_link(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[cfg(windows)]
fn directory_link(target: &Path, link: &Path) {
    // Junctions exercise the reparse-point gate without requiring the
    // SeCreateSymbolicLinkPrivilege needed by ordinary Windows symlinks.
    let output = std::process::Command::new("cmd.exe")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
}

#[test]
fn hostile_length() {
    for case in 0..8 {
        let run = tempfile::tempdir().unwrap();
        let lock = WriterLock::acquire(run.path()).unwrap();
        let mut store = new_store();
        step(&mut store);
        step(&mut store);
        save(&lock, &store, None);
        let directory = path(run.path(), 1);
        let mut manifest: Manifest =
            serde_json::from_slice(&fs::read(directory.join("manifest.json")).unwrap()).unwrap();
        let segment = match case {
            0 | 1 | 2 | 6 => 0,
            3 | 4 | 7 => 1,
            5 => 2,
            _ => unreachable!(),
        };
        let segment_path = directory.join(&manifest.segments[segment].name);
        let mut bytes = fs::read(&segment_path).unwrap();
        match case {
            0 => {
                // Both declarations agree on the malicious count. An
                // overflowing count * width must be caught before allocation.
                bytes[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
                manifest.segments[0].count = u64::MAX;
            }
            1 => {
                // Second prefix's parent points to itself. Repair the outer
                // digests so semantic topology validation must reject it.
                bytes[64 + 18 + 8..64 + 18 + 16].copy_from_slice(&2u64.to_le_bytes());
            }
            2 => {
                let outside = run.path().join("checkpoints/outside.bin");
                fs::write(&outside, &bytes).unwrap();
                manifest.segments[0].name = "../outside.bin".into();
            }
            3 => {
                let key: [u8; 8] = bytes[64..72].try_into().unwrap();
                // Duplicate the first packed key while retaining the second
                // row's distinct, monotone payload span.
                bytes[64 + 61..64 + 61 + 8].copy_from_slice(&key);
            }
            4 => bytes[64 + 8] = 1, // Nonzero first payload offset.
            5 => bytes[64..72].copy_from_slice(&f64::NAN.to_bits().to_le_bytes()),
            6 => bytes[8..10].copy_from_slice(&2u16.to_le_bytes()),
            7 => bytes[64 + 7] |= 0x80, // Reserved packed-key bits.
            _ => unreachable!(),
        }
        fs::write(&segment_path, &bytes).unwrap();
        manifest.segments[segment].checksum = blake3::hash(&bytes).to_hex().to_string();
        rewrite_manifest(run.path(), &manifest);
        assert!(
            matches!(load(run.path()), Err(CodecError::Recovery(_))),
            "case {case}"
        );
    }

    let run = tempfile::tempdir().unwrap();
    let lock = WriterLock::acquire(run.path()).unwrap();
    let mut store = new_store();
    step(&mut store);
    let first = save(&lock, &store, None);
    step(&mut store);
    save(&lock, &store, Some(first.identity.clone()));
    let mut manifest: Manifest =
        serde_json::from_slice(&fs::read(path(run.path(), 2).join("manifest.json")).unwrap())
            .unwrap();
    manifest.parent.as_mut().unwrap().manifest_digest = "0".repeat(64);
    rewrite_manifest(run.path(), &manifest);
    let selected = load(run.path()).unwrap();
    assert_eq!(selected.receipt.identity, first.identity);
    assert!(selected.receipt.fallback);

    #[cfg(any(unix, windows))]
    {
        // A complete generation reached through a directory alias must be
        // rejected even with an otherwise valid CURRENT and segment hashes.
        let run = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let lock = WriterLock::acquire(run.path()).unwrap();
        let mut store = new_store();
        step(&mut store);
        save(&lock, &store, None);
        let target = outside.path().join("foreign");
        let alias = path(run.path(), 1);
        fs::rename(&alias, &target).unwrap();
        directory_link(&target, &alias);
        assert!(matches!(load(run.path()), Err(CodecError::Recovery(_))));
        assert!(target.join("manifest.json").is_file());
        #[cfg(unix)]
        fs::remove_file(&alias).unwrap();
        #[cfg(windows)]
        fs::remove_dir(&alias).unwrap();
        drop(lock);
    }

    println!(
        "PHASE16_HOSTILE_LENGTH={}",
        json!({"overflow":true,"cycle":true,"path_escape":true,"duplicate_key":true,
            "span":true,"nan":true,"major":true,"packed_fields":true,"parent_link":true,"directory_link":true})
    );
}

#[test]
fn resume_peak() {
    let run = tempfile::tempdir().unwrap();
    let lock = WriterLock::acquire(run.path()).unwrap();
    let mut uninterrupted = new_store();
    let mut resumed = new_store();
    let mut parent = None;
    for pass in 1..=12 {
        step(&mut uninterrupted);
        step(&mut resumed);
        if pass == 4 || pass == 8 {
            let receipt = save(&lock, &resumed, parent);
            parent = Some(receipt.identity);
            drop(resumed);
            let before = current(run.path());
            let recovered = load(run.path()).unwrap();
            assert!(!recovered.receipt.fallback);
            assert_eq!(current(run.path()), before);
            resumed = recovered.value;
            let report = resumed.report();
            let mut peak = report.allocated;
            peak.other += rinnegan_store::codec::CODEC_OTHER_SCRATCH_BYTES;
            let limits = ResidentLimits::default();
            limits.ledger.check(peak).unwrap();
            assert_eq!(report.next_pass, pass);
        }
        assert_eq!(logical(&uninterrupted), logical(&resumed));
        assert_eq!(resumed.next_pass(), pass);
    }
    println!(
        "PHASE16_RESUME_PEAK={}",
        json!({"passes":12,"restarts":2,"parity":true})
    );
}
