use std::{fs, mem::size_of};

use rinnegan_store::{
    ActionToken, LogicalKey, LogicalRow, Namespace, ProbeStats, RegretFormat, RegretView,
    ResidentLimits, ResidentStore, StoreError, Update,
    codec::{
        CodecError, HEADER_BYTES, restore_segments_with_format, verify_segments, write_segments,
    },
};

fn namespace() -> Namespace {
    Namespace {
        rules: [1; 32],
        menu: [2; 32],
        artifact: [3; 32],
        buckets: [169, 4, 4, 4],
    }
}

fn update(deltas: [f64; 2]) -> Update {
    Update {
        key: LogicalKey {
            path: vec![],
            actor: 0,
            street: 0,
            bucket: 0,
        },
        actions: vec![
            ActionToken { tag: 0, total: 0 },
            ActionToken { tag: 2, total: 0 },
        ],
        deltas: deltas.to_vec(),
    }
}

fn epoch(store: &mut ResidentStore, updates: &[Update]) {
    let batch = store
        .prepare_epoch(
            updates,
            store.generation(),
            store.next_pass(),
            96,
            ProbeStats::default(),
            0,
        )
        .unwrap();
    store.commit(batch).unwrap();
}

fn values(store: &ResidentStore) -> RegretView<'_> {
    let row = update([0.0, 0.0]);
    store.read_typed(&row.key, &row.actions).unwrap().unwrap()
}

#[test]
fn discounted_epoch_gap_checkpoint_and_corruption() {
    let limits = ResidentLimits::default();
    let mut store =
        ResidentStore::new_with_format(namespace(), limits, RegretFormat::DiscountedF64).unwrap();
    let mut control = ResidentStore::new(namespace(), limits).unwrap();
    assert_eq!(
        store.allocated().index - control.allocated().index,
        limits.shard_count * limits.slots_per_shard * size_of::<u32>()
    );
    assert_eq!(store.allocated().payload, control.allocated().payload);
    epoch(&mut store, &[]);
    epoch(&mut store, &[update([6.0, -6.0])]);
    epoch(&mut store, &[]);
    epoch(&mut store, &[]);
    let digest = store.physical_digest();
    assert_eq!(
        values(&store),
        RegretView::DiscountedF64 {
            values: &[6.0, -6.0],
            last_epoch: 2,
            epoch: 4
        }
    );
    assert_eq!(values(&store).to_vec(), [3.0, -3.0]);
    assert_eq!(store.physical_digest(), digest);
    epoch(&mut control, &[update([6.0, -6.0])]);
    assert_eq!(
        store.report_light().live.index - control.report_light().live.index,
        size_of::<u32>()
    );
    let root = tempfile::tempdir().unwrap();
    let manifest = write_segments(
        root.path(),
        &store,
        1,
        None,
        serde_json::Value::Null,
        "0".repeat(64),
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(manifest.major, 4);
    assert_eq!(manifest.regret_format(), RegretFormat::DiscountedF64);
    verify_segments(root.path(), &manifest, &store).unwrap();
    assert!(matches!(
        restore_segments_with_format(
            root.path(),
            &manifest,
            namespace(),
            limits,
            RegretFormat::F64
        ),
        Err(CodecError::Incompatible(_))
    ));
    let mut restored = restore_segments_with_format(
        root.path(),
        &manifest,
        namespace(),
        limits,
        RegretFormat::DiscountedF64,
    )
    .unwrap();
    assert_eq!(restored.physical_digest(), digest);
    assert_eq!(values(&restored), values(&store));
    for trial in [&mut store, &mut restored] {
        epoch(trial, &[]);
        epoch(trial, &[update([1.0, -1.0])]);
        assert_eq!(
            values(trial),
            RegretView::DiscountedF64 {
                values: &[3.0, -3.0],
                last_epoch: 6,
                epoch: 6
            }
        );
    }
    assert_eq!(restored.physical_digest(), store.physical_digest());

    // Damage only the timestamp, repair the segment checksum, and prove that
    // semantic pre-allocation validation catches the invalid epoch itself.
    let path = root.path().join(&manifest.segments[1].name);
    let original = fs::read(&path).unwrap();
    for stamp in [0u32, 5u32] {
        let mut bytes = original.clone();
        let offset = HEADER_BYTES + manifest.segments[1].width as usize - size_of::<u32>();
        bytes[offset..offset + 4].copy_from_slice(&stamp.to_le_bytes());
        fs::write(&path, &bytes).unwrap();
        let mut forged = manifest.clone();
        forged.segments[1].checksum = blake3::hash(&bytes).to_hex().to_string();
        assert!(matches!(
            restore_segments_with_format(
                root.path(),
                &forged,
                namespace(),
                limits,
                RegretFormat::DiscountedF64
            ),
            Err(CodecError::Invalid("discount row timestamp"))
        ));
    }
}

#[test]
fn direct_weighted_sum_and_abandoned_epoch() {
    let limits = ResidentLimits::default();
    let mut store =
        ResidentStore::new_with_format(namespace(), limits, RegretFormat::DiscountedF64).unwrap();
    let script = [
        Some([3.0, -5.0]),
        None,
        Some([-2.0, 4.0]),
        Some([0.0, -1.0]),
        None,
        Some([5.0, -2.0]),
    ];
    let mut weighted = [0i64; 2];
    for (index, delta) in script.into_iter().enumerate() {
        let t = index as u64 + 1;
        let updates: Vec<_> = delta.map(update).into_iter().collect();
        let digest = store.physical_digest();
        let batch = store
            .prepare_epoch(
                &updates,
                store.generation(),
                store.next_pass(),
                96,
                ProbeStats::default(),
                0,
            )
            .unwrap();
        drop(batch);
        assert_eq!(store.physical_digest(), digest);
        epoch(&mut store, &updates);
        if let Some(delta) = delta {
            for action in 0..2 {
                weighted[action] += t as i64 * delta[action] as i64;
            }
        }
        for (effective, weighted) in values(&store).to_vec().into_iter().zip(weighted) {
            let expected = weighted as f64 / t as f64;
            assert!((effective - expected).abs() <= 1e-10 * expected.abs().max(1.0));
        }
    }
}

#[test]
fn masked_tree_and_skipped_bits() {
    let row = update([0.0, -0.0]);
    let limits = ResidentLimits::default();
    let prior = LogicalRow {
        key: row.key.clone(),
        actions: row.actions.clone(),
        regrets: row.deltas.clone(),
    };
    let mut store = ResidentStore::import(namespace(), limits, &[prior], 0, 0).unwrap();
    // The omitted second visit would change the adjacent-pair tree.
    let updates = [
        update([1e16, 0.0]),
        update([123.0, 0.0]),
        update([-1e16, 0.0]),
        update([1.0, 0.0]),
    ];
    let masks = [1u8, 2, 1, 1];
    let batch = store
        .prepare_epoch_masked(
            &updates,
            0,
            0,
            96,
            ProbeStats::default(),
            0,
            1 << 20,
            &masks,
        )
        .unwrap();
    let trace = store.commit_traced(batch).unwrap();
    assert_eq!(trace[0].contribution_masks, masks);
    assert_eq!(values(&store).to_vec()[0], 1.0);
    // Restore a negative zero as literal prior and ensure no mask ever
    // evaluates that action. Even adding +0 would change its representation.
    let prior = LogicalRow {
        key: row.key.clone(),
        actions: row.actions.clone(),
        regrets: vec![-0.0, -0.0],
    };
    let mut skipped = ResidentStore::import(namespace(), limits, &[prior], 0, 0).unwrap();
    let batch = skipped
        .prepare_epoch_masked(
            &[update([4.0, 0.0])],
            0,
            0,
            96,
            ProbeStats::default(),
            0,
            0,
            &[1],
        )
        .unwrap();
    skipped.commit(batch).unwrap();
    assert_eq!(values(&skipped).to_vec()[1].to_bits(), (-0.0f64).to_bits());
    let digest = skipped.physical_digest();
    assert!(matches!(
        skipped.prepare_epoch_masked(
            &[update([0.0, 0.0])],
            1,
            96,
            96,
            ProbeStats::default(),
            0,
            0,
            &[0]
        ),
        Err(StoreError::Numeric(_))
    ));
    assert_eq!(skipped.physical_digest(), digest);
}

#[test]
fn complete_masks_reproduce_legacy_reduction_exactly() {
    let mut reference = ResidentStore::new(namespace(), ResidentLimits::default()).unwrap();
    let mut masked = ResidentStore::new(namespace(), ResidentLimits::default()).unwrap();
    for values in [
        vec![1e16, 1.0, -1e16, 1.0, -0.0],
        vec![-1e16, 1e16, -0.0],
        vec![-0.0, -0.0],
    ] {
        let updates: Vec<_> = values
            .into_iter()
            .map(|value| update([value, -value]))
            .collect();
        epoch(&mut reference, &updates);
        let batch = masked
            .prepare_epoch_masked(
                &updates,
                masked.generation(),
                masked.next_pass(),
                96,
                ProbeStats::default(),
                0,
                0,
                &vec![3; updates.len()],
            )
            .unwrap();
        masked.commit(batch).unwrap();
        assert_eq!(reference.physical_digest(), masked.physical_digest());
    }
}
