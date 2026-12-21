use std::{fs, path::Path};

use rinnegan_store::{
    Namespace, ResidentLimits, ResidentStore,
    codec::{AverageBlob, CodecError, read_manifest, verify_average_blobs, verify_integrity},
    publish::{
        WriterLock, average_inventory, average_stage_path, publish, publish_with_average_blobs,
        publish_with_boundary_and_average_blobs, seal_average_blob,
    },
    restore::recover,
};

fn namespace() -> Namespace {
    Namespace {
        rules: [1; 32],
        menu: [2; 32],
        artifact: [3; 32],
        buckets: [169, 4, 4, 4],
    }
}

fn blob(lock: &WriterLock, payload: &[u8]) -> AverageBlob {
    let path = average_stage_path(lock).unwrap();
    assert!(!path.exists());
    fs::write(&path, payload).unwrap();
    let blob = seal_average_blob(lock, &path, 0, |_| Ok(u64::MAX)).unwrap();
    assert!(!path.exists());
    blob
}

#[test]
fn new_window_is_versioned_before_its_first_blob() {
    let root = tempfile::tempdir().unwrap();
    let run = root.path();
    let store = ResidentStore::new(namespace(), ResidentLimits::default()).unwrap();
    let lock = WriterLock::acquire(run).unwrap();
    let receipt = publish_with_average_blobs(
        &lock,
        &store,
        serde_json::json!({"averaging_window": {"completed": 0}}),
        "0".repeat(64),
        None,
        2,
        0,
        |_| Ok(u64::MAX),
        &[],
    )
    .unwrap();
    let directory = run.join("checkpoints");
    let (manifest, _) = read_manifest(&directory.join("gen-000001")).unwrap();
    assert_eq!(manifest.minor, 1);
    assert!(manifest.average_blobs.is_empty());
    let restored = recover(
        &directory,
        namespace(),
        ResidentLimits::default(),
        |_| Ok(()),
        |store, _| Ok(store),
    )
    .unwrap();
    assert_eq!(restored.receipt.identity, receipt.identity);
    assert_eq!(
        restored.manifest.trainer["averaging_window"]["completed"],
        0
    );
}

#[test]
fn averaging_publication_is_atomic_and_retains_fallback_dependencies() {
    let root = tempfile::tempdir().unwrap();
    let run = root.path();
    let checkpoints = run.join("checkpoints");
    let store = ResidentStore::new(namespace(), ResidentLimits::default()).unwrap();
    let lock = WriterLock::acquire(run).unwrap();

    // Legacy publication is byte-compatible: no new field or minor version.
    let first = publish(
        &lock,
        &store,
        serde_json::Value::Null,
        "0".repeat(64),
        None,
        2,
        0,
        |_| Ok(u64::MAX),
    )
    .unwrap();
    let legacy_generation = checkpoints.join("gen-000001");
    let raw = fs::read_to_string(legacy_generation.join("manifest.json")).unwrap();
    assert!(!raw.contains("average_blobs"));
    assert_eq!(read_manifest(&legacy_generation).unwrap().0.minor, 0);

    let sweep = blob(&lock, b"immutable sweep one");
    assert_eq!(blob(&lock, b"immutable sweep one"), sweep);
    assert_eq!(
        fs::read(sweep.path(run).unwrap()).unwrap(),
        b"immutable sweep one"
    );
    let orphan_stage = average_stage_path(&lock).unwrap();
    fs::write(&orphan_stage, b"partial orphan").unwrap();
    let second = publish_with_average_blobs(
        &lock,
        &store,
        serde_json::Value::Null,
        "0".repeat(64),
        Some(first.identity),
        2,
        0,
        |_| Ok(u64::MAX),
        std::slice::from_ref(&sweep),
    )
    .unwrap();
    assert_eq!(
        second.average_inventory.unwrap().referenced_bytes,
        sweep.bytes
    );
    assert_eq!(second.average_inventory.unwrap().sealed_files, 1);
    assert_eq!(second.average_inventory.unwrap().staged_files, 1);
    let second_generation = checkpoints.join("gen-000002");
    let (manifest, _) = read_manifest(&second_generation).unwrap();
    assert_eq!(manifest.minor, 1);
    assert_eq!(manifest.average_blobs, std::slice::from_ref(&sweep));
    verify_integrity(&second_generation, &manifest).unwrap();

    let replacement = blob(&lock, b"complete replacement aggregate");
    let pointer = fs::read(checkpoints.join("CURRENT")).unwrap();
    let interrupted = publish_with_boundary_and_average_blobs(
        &lock,
        &store,
        serde_json::Value::Null,
        "0".repeat(64),
        Some(second.identity.clone()),
        2,
        0,
        |_| Ok(u64::MAX),
        std::slice::from_ref(&replacement),
        |name| {
            if name == "before-pointer-replace" {
                Err(CodecError::Interrupted {
                    boundary: name.into(),
                })
            } else {
                Ok(())
            }
        },
    );
    assert!(matches!(interrupted, Err(CodecError::Interrupted { .. })));
    assert_eq!(fs::read(checkpoints.join("CURRENT")).unwrap(), pointer);

    let restore = || {
        recover(
            &checkpoints,
            namespace(),
            ResidentLimits::default(),
            |_| Ok(()),
            |store, _| Ok(store),
        )
        .unwrap()
    };
    let before_retry = restore();
    assert_eq!(before_retry.receipt.identity, second.identity);
    assert_eq!(
        before_retry.manifest.average_blobs,
        std::slice::from_ref(&sweep)
    );
    assert!(!before_retry.receipt.fallback);
    drop(before_retry);
    let fourth = publish_with_average_blobs(
        &lock,
        &store,
        serde_json::Value::Null,
        "0".repeat(64),
        Some(second.identity.clone()),
        2,
        0,
        |_| Ok(u64::MAX),
        std::slice::from_ref(&replacement),
    )
    .unwrap();
    assert_eq!(fourth.identity.generation, 4);
    let restored = restore();
    assert_eq!(restored.receipt.identity, fourth.identity);
    assert_eq!(
        restored.manifest.average_blobs,
        std::slice::from_ref(&replacement)
    );
    assert!(sweep.path(run).unwrap().is_file());
    assert!(orphan_stage.is_file());
    let inventory = average_inventory(run, std::slice::from_ref(&replacement)).unwrap();
    assert_eq!(inventory.sealed_bytes, sweep.bytes + replacement.bytes);
    assert_eq!(inventory.sealed_bytes_not_in_current, sweep.bytes);
    assert_eq!(inventory.staged_bytes, b"partial orphan".len() as u64);

    // Recomputed checkpoint references cannot hide corruption of the actual
    // immutable blob; both generations using it are rejected. The retained
    // second generation and its own dependency survive fallback.
    let path = replacement.path(run).unwrap();
    let mut damaged = fs::read(&path).unwrap();
    damaged[0] ^= 1;
    fs::write(path, damaged).unwrap();
    let fallback = restore();
    assert!(fallback.receipt.fallback);
    assert_eq!(fallback.receipt.identity, second.identity);
    assert_eq!(fallback.manifest.average_blobs, [sweep]);
    assert!(fallback.receipt.rejected_total >= 2);
}

#[test]
fn refused_or_malformed_average_inputs_never_publish() {
    let root = tempfile::tempdir().unwrap();
    let lock = WriterLock::acquire(root.path()).unwrap();
    let stage = average_stage_path(&lock).unwrap();
    fs::write(&stage, b"complete staged contribution").unwrap();
    assert!(matches!(
        seal_average_blob(&lock, &stage, 50, |_| Ok(49)),
        Err(CodecError::DiskFloor { .. })
    ));
    assert!(stage.is_file());
    let blob = seal_average_blob(&lock, &stage, 50, |_| Ok(100)).unwrap();
    let malformed = AverageBlob {
        digest: "../escape".into(),
        bytes: 1,
    };
    assert!(malformed.path(Path::new(".")).is_err());
    let missing = AverageBlob {
        digest: "0".repeat(64),
        bytes: 1,
    };
    assert!(verify_average_blobs(root.path(), std::slice::from_ref(&missing)).is_err());
    let store = ResidentStore::new(namespace(), ResidentLimits::default()).unwrap();
    for refs in [vec![blob.clone(), blob], vec![malformed], vec![missing]] {
        assert!(
            publish_with_average_blobs(
                &lock,
                &store,
                serde_json::Value::Null,
                "0".repeat(64),
                None,
                2,
                0,
                |_| Ok(u64::MAX),
                &refs,
            )
            .is_err()
        );
        assert!(!root.path().join("checkpoints/CURRENT").exists());
    }
}
