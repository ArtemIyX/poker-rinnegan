use rinnegan_store::{
    ActionLayoutKind, ActionToken, Edge, LogicalKey, Namespace, ProbeStats, RegretFormat,
    RegretView, ResidentLimits, ResidentStore, StoreError, Update, checked_f32_conversion,
    checked_f32_update, validate_f32_execution,
};

fn namespace() -> Namespace {
    Namespace {
        rules: [1; 32],
        menu: [2; 32],
        artifact: [3; 32],
        buckets: [169, 4, 4, 4],
    }
}

fn update(bucket: u16, deltas: [f64; 2]) -> Update {
    Update {
        key: LogicalKey {
            path: vec![Edge::Action(1)],
            actor: 0,
            street: 0,
            bucket,
        },
        actions: vec![
            ActionToken { tag: 0, total: 0 },
            ActionToken { tag: 2, total: 0 },
        ],
        deltas: deltas.to_vec(),
    }
}

fn limits() -> ResidentLimits {
    ResidentLimits {
        action_layout: ActionLayoutKind::Occupied,
        shard_count: 1,
        ..ResidentLimits::default()
    }
}

fn store() -> ResidentStore {
    ResidentStore::new_with_format(namespace(), limits(), RegretFormat::F32).unwrap()
}

fn step(store: &mut ResidentStore, changes: &[Update]) {
    let batch = store
        .prepare_epoch(
            changes,
            store.generation(),
            store.next_pass(),
            96,
            ProbeStats::default(),
            0,
        )
        .unwrap();
    store.commit(batch).unwrap();
}

fn values(store: &ResidentStore, row: &Update) -> Vec<u32> {
    let RegretView::F32(values) = store.read_typed(&row.key, &row.actions).unwrap().unwrap() else {
        panic!("typed f32 row")
    };
    values.iter().map(|value| value.to_bits()).collect()
}

#[test]
fn binary32_conversion_and_environment() {
    validate_f32_execution().unwrap();
    let row = update(0, [0.0, 0.0]);
    for (source, expected) in [
        (0xc182_6fd3_87b5_0df4, 0xcc13_7e9c),
        (0xc17f_1ffe_9dde_d87d, 0xcbf8_fff5),
        (0x8000_0000_0000_0000, 0x8000_0000),
    ] {
        let next =
            checked_f32_conversion(f64::from_bits(source), &row.key, row.actions[0], 1).unwrap();
        assert_eq!(next.to_bits(), expected);
    }
    let too_large = f64::from(f32::MAX).next_up();
    assert!(matches!(
        checked_f32_conversion(too_large, &row.key, row.actions[0], 1),
        Err(StoreError::F32(_))
    ));
    for (old, delta, expected) in [
        (16_777_216.0, 1.0, 16_777_216.0),
        (16_777_218.0, 1.0, 16_777_220.0),
        (-16_777_218.0, -1.0, -16_777_220.0),
        (16_777_216.0, -16_777_215.75, 0.25),
        (0.0, -0.0, 0.0),
        (-0.0, -0.0, -0.0),
    ] {
        let (next, _) = checked_f32_update(old, delta, &row.key, row.actions[0], 1).unwrap();
        assert_eq!(next.to_bits(), f32::to_bits(expected));
    }
}

#[test]
fn epoch_addition_telemetry_and_memory() {
    let mut combined = store();
    let mut separate = store();
    let initial = update(0, [16_777_216.0, -16_777_216.0]);
    step(&mut combined, std::slice::from_ref(&initial));
    step(&mut separate, std::slice::from_ref(&initial));
    let delta = update(0, [1.0, -1.0]);
    step(&mut combined, &[delta.clone(), delta.clone()]);
    step(&mut separate, std::slice::from_ref(&delta));
    let telemetry = separate.f32_epoch_stats().unwrap()[0];
    assert_eq!(telemetry.absorbed_updates, 2);
    assert_eq!(telemetry.absorbed_delta_mass, 2.0);
    step(&mut separate, std::slice::from_ref(&delta));
    assert_eq!(
        values(&combined, &initial),
        [16_777_218.0f32.to_bits(), (-16_777_218.0f32).to_bits()]
    );
    assert_eq!(
        values(&separate, &initial),
        [16_777_216.0f32.to_bits(), (-16_777_216.0f32).to_bits()]
    );

    let half = f64::from_bits((1023 - 150) << 52);
    let tiny = update(1, [half, -half]);
    step(&mut combined, std::slice::from_ref(&tiny));
    assert_eq!(values(&combined, &tiny), [0, 0x8000_0000]);
    assert_eq!(combined.f32_epoch_stats().unwrap()[0].underflow_updates, 2);
    assert_eq!(combined.f32_epoch_stats().unwrap()[0].absorbed_updates, 0);
    assert_eq!(
        combined.f32_epoch_stats().unwrap()[0].underflow_mass,
        2.0 * half
    );

    let tiny = update(2, [half * 2.0, -half * 2.0]);
    step(&mut combined, std::slice::from_ref(&tiny));
    assert_eq!(values(&combined, &tiny), [1, 0x8000_0001]);
    assert_eq!(combined.f32_epoch_stats().unwrap()[0].subnormal_values, 2);
    let lost = update(0, [f64::EPSILON, -f64::EPSILON]);
    step(&mut combined, std::slice::from_ref(&lost));
    let telemetry = combined.f32_epoch_stats().unwrap()[0];
    assert_eq!(telemetry.addition_lost_updates, 2);
    assert_eq!(telemetry.addition_lost_delta_mass, 2.0 * f64::EPSILON);

    let control = ResidentStore::new(namespace(), limits()).unwrap();
    assert_eq!(
        combined.allocated().payload * 2,
        control.allocated().payload
    );
    assert_eq!(
        combined.report_light().live.payload,
        combined.payload_slots() * 4
    );
    assert_eq!(combined.integer_epoch_stats(), None);
    assert_eq!(combined.integer_range_diagnostics().unwrap(), None);
}

#[test]
fn refused_updates_are_atomic_and_retry_matches_clean_control() {
    let mut tested = store();
    let mut clean = store();
    let initial = update(1, [1.0, f64::from(f32::MAX)]);
    step(&mut tested, std::slice::from_ref(&initial));
    step(&mut clean, std::slice::from_ref(&initial));
    let digest = tested.physical_digest();
    let telemetry = tested.f32_epoch_stats();
    for invalid in [
        f64::from(f32::MAX),
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        let first = update(0, [1.0, 2.0]);
        let bad = update(1, [3.0, invalid]);
        let err = tested
            .prepare_epoch(&[first, bad.clone()], 1, 96, 96, ProbeStats::default(), 0)
            .err()
            .expect("expected refuse");
        let StoreError::F32(error) = err else {
            panic!("structured f32 refusal")
        };
        assert_eq!(error.key, bad.key);
        assert_eq!(error.action, bad.actions[1]);
        assert_eq!(error.prior_bits, f32::MAX.to_bits());
        assert_eq!(error.delta_bits, invalid.to_bits());
        assert_eq!(error.attempted_generation, 2);
        assert_eq!(tested.generation(), 1);
        assert_eq!(tested.next_pass(), 96);
        assert_eq!(tested.row_count(), 1);
        assert_eq!(tested.f32_epoch_stats(), telemetry);
        assert_eq!(tested.physical_digest(), digest);
    }
    let fitting = [
        update(1, [1.0, -f64::from(f32::MAX)]),
        update(0, [1.0, 2.0]),
    ];
    step(&mut tested, &fitting);
    step(&mut clean, &fitting);
    assert_eq!(tested.physical_digest(), clean.physical_digest());
    assert_eq!(tested.expand().unwrap(), clean.expand().unwrap());
}
