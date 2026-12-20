use std::{hint::black_box, time::Instant};

use rinnegan_store::{
    ActionLayoutKind, ActionToken, Edge, LogicalKey, Namespace, ProbeStats, ResidentLimits,
    ResidentStore, StoreError, Update,
    codec::{restore_segments, verify_segments, write_segments},
};
use serde_json::json;

fn namespace() -> Namespace {
    Namespace {
        rules: [1; 32],
        menu: [2; 32],
        artifact: [3; 32],
        buckets: [169, 12, 12, 12],
    }
}

fn action(tag: u8, total: u64) -> ActionToken {
    ActionToken { tag, total }
}

fn geometry(kind: ActionLayoutKind) -> ResidentLimits {
    ResidentLimits {
        shard_count: 256,
        slots_per_shard: 256,
        payload_slots: 131_072,
        action_layout: kind,
        ..ResidentLimits::default()
    }
}

fn fixture() -> Vec<Update> {
    fixture_count(1024)
}

fn fixture_count(count: u16) -> Vec<Update> {
    (0..count)
        .map(|id| {
            let actions = vec![
                action(0, 0),
                action(2, 0),
                action(3, 250 + u64::from(id)),
                action(3, 10_000),
            ];
            Update {
                key: LogicalKey {
                    path: vec![
                        Edge::Action((id % 5) as u8),
                        Edge::Action(((id / 5) % 5) as u8),
                    ],
                    actor: ((id / 25) % 6) as u8,
                    street: 0,
                    bucket: id / 150,
                },
                actions,
                deltas: vec![id as f64, -0.0, -0.125, 1.0],
            }
        })
        .collect()
}

fn step(store: &mut ResidentStore, updates: &[Update]) {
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

#[test]
fn action_layouts_preserve_bits_and_checkpoint_rows() {
    let updates = fixture();
    let mut baseline = None;
    let mut segment_bytes = None;
    let mut wide_bytes = 0;
    for kind in [
        ActionLayoutKind::Wide,
        ActionLayoutKind::Compact,
        ActionLayoutKind::Occupied,
    ] {
        let limits = geometry(kind);
        let mut store = ResidentStore::new(namespace(), limits).unwrap();
        let charged = store.allocated().index;
        match kind {
            ActionLayoutKind::Wide => wide_bytes = charged,
            ActionLayoutKind::Compact => assert!(charged * 2 < wide_bytes),
            ActionLayoutKind::Occupied => assert!(charged * 2 < wide_bytes),
        }
        let empty = store.physical_digest();
        for epoch in 0..3 {
            step(&mut store, &updates);
            let digest = store.physical_digest();
            if kind == ActionLayoutKind::Wide {
                baseline.get_or_insert_with(Vec::new).push(digest);
            } else {
                assert_eq!(baseline.as_ref().unwrap()[epoch], digest);
            }
            assert_eq!(store.report_light().physical_digest, "");
        }
        assert_ne!(empty, store.physical_digest());
        let dir = tempfile::tempdir().unwrap();
        let manifest = write_segments(
            dir.path(),
            &store,
            1,
            None,
            json!({}),
            "0".repeat(64),
            |_| Ok(()),
        )
        .unwrap();
        verify_segments(dir.path(), &manifest, &store).unwrap();
        let bytes = manifest
            .segments
            .each_ref()
            .map(|segment| std::fs::read(dir.path().join(&segment.name)).unwrap());
        if kind == ActionLayoutKind::Wide {
            segment_bytes = Some(bytes);
        } else {
            assert_eq!(segment_bytes.as_ref().unwrap(), &bytes);
        }
        let manifest = serde_json::to_value(manifest).unwrap();
        assert_eq!(
            manifest["limits"].get("action_layout").is_none(),
            kind == ActionLayoutKind::Wide
        );
        let manifest = serde_json::from_value(manifest).unwrap();
        let mut restored = restore_segments(dir.path(), &manifest, namespace(), limits).unwrap();
        assert_eq!(restored.physical_digest(), store.physical_digest());
        step(&mut store, &updates);
        step(&mut restored, &updates);
        assert_eq!(restored.physical_digest(), store.physical_digest());
    }
}

#[test]
fn refusal_preserves_occupied_layout_and_prefix_guard() {
    let change = fixture().remove(0);
    let mut limits = geometry(ActionLayoutKind::Occupied);
    limits.ledger.index = limits.required_allocations().unwrap().index + 1;
    let store = ResidentStore::new(namespace(), limits).unwrap();
    let digest = store.physical_digest();
    let reservation = store.allocated();
    assert!(matches!(
        store.prepare(std::slice::from_ref(&change), 0, 0),
        Err(StoreError::Capacity {
            component: "index",
            ..
        })
    ));
    assert_eq!(store.physical_digest(), digest);
    assert_eq!(store.allocated(), reservation);
    assert_eq!(store.row_count(), 0);

    let mut compact = ResidentStore::new(namespace(), geometry(ActionLayoutKind::Compact)).unwrap();
    let mut oversized = change;
    oversized.actions[3] = action(3, 65_534);
    let before = compact.physical_digest();
    assert!(compact.prepare(&[oversized], 0, 0).is_err());
    assert_eq!(compact.physical_digest(), before);
    let digest = compact.physical_digest();
    let mut foreign = ResidentStore::new(namespace(), geometry(ActionLayoutKind::Compact)).unwrap();
    let batch = compact.prepare(&fixture()[..2], 0, 0).unwrap();
    assert_eq!(foreign.commit(batch), Err(StoreError::Stale));
    assert_eq!(foreign.physical_digest(), digest);
    step(&mut compact, &fixture()[..2]);
    assert_eq!(compact.row_count(), 2);

    let mut first =
        rinnegan_store::PrefixDictionary::new(8, 16, 8, rinnegan_store::Mixer::Stable).unwrap();
    let second =
        rinnegan_store::PrefixDictionary::new(8, 16, 8, rinnegan_store::Mixer::Stable).unwrap();
    let plan = second
        .prepare_paths(&[&[Edge::Action(1)]], 1 << 20)
        .unwrap();
    assert_eq!(first.commit(plan), Err(StoreError::Stale));
    let stale = first.prepare_paths(&[&[Edge::Action(2)]], 1 << 20).unwrap();
    let current = first.prepare_paths(&[&[Edge::Action(1)]], 1 << 20).unwrap();
    first.commit(current).unwrap();
    assert_eq!(first.commit(stale), Err(StoreError::Stale));
}

#[test]
fn layout_benchmark_receipts() {
    benchmark(
        "PHASE18_LAYOUT_BENCHMARK",
        &fixture(),
        geometry(ActionLayoutKind::Wide),
        100,
    );
    let medium = ResidentLimits {
        shard_count: 16,
        slots_per_shard: 512,
        payload_slots: 16_384,
        ..ResidentLimits::default()
    };
    benchmark("PHASE18_LAYOUT_MEDIUM", &fixture_count(4096), medium, 25);
}

fn benchmark(marker: &str, updates: &[Update], base: ResidentLimits, lookup_repeats: usize) {
    let mut baseline = None;
    for kind in [
        ActionLayoutKind::Wide,
        ActionLayoutKind::Compact,
        ActionLayoutKind::Occupied,
    ] {
        let mut samples = Vec::new();
        for _ in 0..3 {
            let limits = ResidentLimits {
                action_layout: kind,
                ..base
            };
            let mut store = ResidentStore::new(namespace(), limits).unwrap();
            let init_index = store.allocated().index;
            for batch in updates.chunks(256) {
                step(&mut store, batch);
            }
            let index_bytes = store.allocated().index;
            let start = Instant::now();
            let frozen = store.frozen_view();
            let mut stats = ProbeStats::default();
            for _ in 0..lookup_repeats {
                for update in updates {
                    black_box(
                        frozen
                            .read(&update.key, &update.actions, &mut stats)
                            .unwrap()
                            .unwrap(),
                    );
                    let mut absent = update.key.clone();
                    absent.bucket += 100;
                    assert!(
                        frozen
                            .read(&absent, &update.actions, &mut stats)
                            .unwrap()
                            .is_none()
                    );
                }
            }
            let lookup_ns = start.elapsed().as_nanos();
            let start = Instant::now();
            for _ in 0..3 {
                for batch in updates.chunks(256) {
                    step(&mut store, batch);
                }
            }
            let epoch_ns = start.elapsed().as_nanos();
            let physical_digest = store.physical_digest();
            assert_eq!(
                baseline.get_or_insert_with(|| physical_digest.clone()),
                &physical_digest
            );
            samples.push(
                json!({"initial_index_bytes":init_index,"allocated_index_bytes":index_bytes,
                "same_physical_slots":limits.shard_count * limits.slots_per_shard,
                "rows":store.row_count(),"lookup_ns":lookup_ns,"epoch_ns":epoch_ns,
                "hits":stats.hits,"misses":stats.misses,"probe_histogram":stats.probe_histogram,
                "physical_digest":physical_digest}),
            );
        }
        println!("{marker}={}", json!({"layout":kind,"samples":samples}));
    }
}
