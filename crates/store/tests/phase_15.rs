use rinnegan_store::{
    ActionToken, Edge, LogicalKey, LogicalRow, Mixer, Namespace, ResidentLimits, ResidentStore,
    StoreError, Update,
};
use serde::Deserialize;
use serde_json::json;

fn namespace() -> Namespace {
    Namespace {
        rules: [1; 32],
        menu: [2; 32],
        artifact: [3; 32],
        buckets: [169, 4, 4, 4],
    }
}

fn action(tag: u8, total: u64) -> ActionToken {
    ActionToken { tag, total }
}

fn actions(width: usize) -> Vec<ActionToken> {
    [action(0, 0), action(2, 0), action(3, 250), action(3, 10000)][..width].to_vec()
}

fn key(bucket: u16) -> LogicalKey {
    LogicalKey {
        path: vec![],
        actor: 3,
        street: 0,
        bucket,
    }
}

fn update(key: LogicalKey, width: usize, delta: f64) -> Update {
    Update {
        key,
        actions: actions(width),
        deltas: vec![delta; width],
    }
}

fn commit(store: &mut ResidentStore, updates: &[Update]) {
    let batch = store
        .prepare(updates, store.generation(), store.next_pass())
        .unwrap();
    store.commit(batch).unwrap();
}

fn values_bits(values: &[f64]) -> Vec<u64> {
    values.iter().map(|value| value.to_bits()).collect()
}

fn parse_bits(values: &[String]) -> Vec<f64> {
    values
        .iter()
        .map(|value| f64::from_bits(u64::from_str_radix(value, 16).unwrap()))
        .collect()
}

#[derive(Deserialize)]
struct TraceEdge {
    #[serde(rename = "Action")]
    action: Option<u8>,
    #[serde(rename = "Street")]
    street: Option<u8>,
}

#[derive(Deserialize)]
struct TraceKey {
    path: Vec<TraceEdge>,
    actor: u8,
    street: u8,
    bucket: u16,
}

impl TraceKey {
    fn logical(&self) -> LogicalKey {
        LogicalKey {
            path: self
                .path
                .iter()
                .map(|edge| match (edge.action, edge.street) {
                    (Some(ordinal), None) => Edge::Action(ordinal),
                    (None, Some(street)) => Edge::Street(street),
                    _ => panic!("invalid fixture edge"),
                })
                .collect(),
            actor: self.actor,
            street: self.street,
            bucket: self.bucket,
        }
    }
}

#[derive(Deserialize)]
struct TraceTarget {
    key: TraceKey,
    actions: Vec<ActionToken>,
    before_bits: Vec<String>,
    delta_bits: Vec<String>,
    after_bits: Vec<String>,
}

#[derive(Deserialize)]
struct TracePass {
    pass: u64,
    rows: usize,
    slots: usize,
    targets: Vec<TraceTarget>,
}

#[derive(Deserialize)]
struct TraceFixture {
    schema: String,
    source: String,
    source_revision: String,
    passes: Vec<TracePass>,
}

#[test]
fn map_parity() {
    // Extracted target updates from the accepted Milestone7 Windows initial cycle;
    // all stored regrets and visit deltas are pinned as IEEE754 bit strings.
    let fixture: TraceFixture =
        serde_json::from_str(include_str!("fixtures/serial-micro-target-trace-v1.json")).unwrap();
    assert_eq!(fixture.schema, "serial-micro-target-trace-v1");
    assert_eq!(fixture.passes.len(), 6);
    let mut store = ResidentStore::new(namespace(), ResidentLimits::default()).unwrap();
    let mut expected = Vec::<LogicalRow>::new();
    let mut reports = Vec::new();
    for pass in &fixture.passes {
        assert_eq!(store.next_pass(), pass.pass);
        let mut updates = Vec::new();
        for target in &pass.targets {
            let key = target.key.logical();
            let before = store
                .read(&key, &target.actions)
                .unwrap()
                .map_or_else(|| vec![0.0; target.actions.len()], |values| values.to_vec());
            assert_eq!(
                values_bits(&before),
                values_bits(&parse_bits(&target.before_bits))
            );
            updates.push(Update {
                key: key.clone(),
                actions: target.actions.clone(),
                deltas: parse_bits(&target.delta_bits),
            });
            let expected_row = LogicalRow {
                key,
                actions: target.actions.clone(),
                regrets: parse_bits(&target.after_bits),
            };
            if let Some(row) = expected.iter_mut().find(|row| row.key == expected_row.key) {
                *row = expected_row;
            } else {
                expected.push(expected_row);
            }
        }
        commit(&mut store, &updates);
        let expanded = store.expand().unwrap();
        assert_eq!(expanded.len(), expected.len());
        for actual in &expanded {
            let reference = expected.iter().find(|row| row.key == actual.key).unwrap();
            assert_eq!(actual.actions, reference.actions);
            assert_eq!(
                values_bits(&actual.regrets),
                values_bits(&reference.regrets)
            );
        }
        let report = store.report();
        assert_eq!((report.rows, report.payload_slots), (pass.rows, pass.slots));
        reports.push(json!({"pass":store.next_pass(),"rows":report.rows,"slots":report.payload_slots,"physical_digest":report.physical_digest}));
    }
    println!(
        "PHASE15_MAP_PARITY={}",
        json!({"fixture":fixture.schema,"source":fixture.source,"revision":fixture.source_revision,"passes":reports})
    );
}

#[test]
fn last_slot() {
    let limits = ResidentLimits {
        payload_slots: 5,
        ..ResidentLimits::default()
    };
    let mut store = ResidentStore::new(namespace(), limits).unwrap();
    let mut control = ResidentStore::new(namespace(), limits).unwrap();
    let first = update(key(0), 2, 1.0);
    commit(&mut store, std::slice::from_ref(&first));
    commit(&mut control, &[first]);
    let second_key = LogicalKey {
        path: vec![Edge::Action(0)],
        actor: 4,
        street: 0,
        bucket: 3,
    };
    let before = store.report();
    let failure = store.prepare(
        &[update(key(0), 2, 3.0), update(second_key.clone(), 4, 2.0)],
        1,
        1,
    );
    assert!(matches!(
        failure,
        Err(StoreError::Capacity {
            component: "payload",
            required: 6,
            available: 5,
            ..
        })
    ));
    let refused = store.report();
    assert_eq!(before.physical_digest, refused.physical_digest);
    assert_eq!(
        (
            before.next_pass,
            before.prefix_count,
            before.payload_slots,
            before.occupancy
        ),
        (
            refused.next_pass,
            refused.prefix_count,
            refused.payload_slots,
            refused.occupancy
        )
    );
    let fitting = [update(key(0), 2, 3.0), update(second_key, 3, 2.0)];
    commit(&mut store, &fitting);
    commit(&mut control, &fitting);
    let after = store.report();
    assert_eq!(after.payload_slots, 5);
    assert_eq!(after.physical_digest, control.physical_digest());
    println!(
        "PHASE15_LAST_SLOT={}",
        json!({"rejected_required":6,"rejected_available":5,"before":before.physical_digest,"refused":refused.physical_digest,"retry":after.physical_digest,"control":control.physical_digest(),"slots":after.payload_slots})
    );
}

#[test]
fn shard_skew() {
    let limits = ResidentLimits {
        shard_count: 4,
        slots_per_shard: 10,
        mixer: Mixer::Constant,
        ..ResidentLimits::default()
    };
    let mut store = ResidentStore::new(namespace(), limits).unwrap();
    let seven = (0..7)
        .map(|bucket| update(key(bucket), 2, 1.0))
        .collect::<Vec<_>>();
    commit(&mut store, &seven);
    let warning = store.report();
    assert_eq!(warning.warn_shards.len(), 1);
    let shard = warning.warn_shards[0];
    assert_eq!(warning.occupancy[shard], 7);
    commit(&mut store, &[update(key(7), 2, 1.0)]);
    let before = store.report();
    assert_eq!(before.occupancy[shard], 8);
    assert!(
        matches!(store.prepare(&[update(key(8),2,1.0)],2,2),Err(StoreError::Capacity{component:"index",shard:Some(id),required:9,available:8}) if id==shard)
    );
    let after = store.report();
    assert_eq!(before.physical_digest, after.physical_digest);
    assert!(after.rows * 2 < 40);
    println!(
        "PHASE15_SHARD_SKEW={}",
        json!({"warning":warning.occupancy,"fit":before.occupancy,"refused_shard":shard,"before":before.physical_digest,"after":after.physical_digest,"global_slots":40,"rows":after.rows,"required":9,"available":8})
    );
}
