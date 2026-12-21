use std::mem::size_of;

use rinnegan_store::{
    ActionLayoutKind, ActionToken, AggregateTrace, Descriptor, Edge, LogicalKey, Namespace,
    ProbeStats, RegretFormat, RegretView, ResidentLimits, ResidentStore, StoreError, Update,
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

const INTEGER: RegretFormat = RegretFormat::I32 { units_per_chip: 4 };

#[test]
fn typed_storage_and_bounded_committed_trace() {
    let limits = ResidentLimits {
        action_layout: ActionLayoutKind::Occupied,
        ..ResidentLimits::default()
    };
    let mut integer = ResidentStore::new_with_format(namespace(), limits, INTEGER).unwrap();
    let mut floating = ResidentStore::new(namespace(), limits).unwrap();
    assert_eq!(
        integer.allocated().payload * 2,
        floating.allocated().payload
    );
    assert_eq!(integer.allocated().index, floating.allocated().index);
    let updates = [
        update(0, [0.125, -0.125]),
        update(0, [0.125, -0.125]),
        update(1, [0.125, -0.125]),
    ];
    let before = integer.physical_digest();
    assert!(matches!(
        integer.prepare_epoch_traced(&updates, 0, 0, 96, ProbeStats::default(), 0, 1),
        Err(StoreError::Capacity {
            component: "numeric trace",
            ..
        })
    ));
    assert_eq!(integer.physical_digest(), before);
    let plan = integer
        .prepare_epoch_traced(&updates, 0, 0, 96, ProbeStats::default(), 0, 8192)
        .unwrap();
    let trace = integer.commit_traced(plan).unwrap();
    assert_eq!(trace.len(), 2);
    let repeated = trace.iter().find(|row| row.key.bucket == 0).unwrap();
    assert_eq!(
        repeated.aggregate_bits,
        [0.25f64.to_bits(), (-0.25f64).to_bits()]
    );
    assert_eq!(repeated.multiplicity, 2);
    assert_eq!(repeated.generation, 1);
    assert_eq!(repeated.next_pass, 0);
    assert_eq!(repeated.pass_count, 96);
    assert_eq!(
        integer
            .read_typed(&updates[0].key, &updates[0].actions)
            .unwrap(),
        Some(RegretView::I32 {
            units: &[1, -1],
            units_per_chip: 4
        })
    );
    assert_eq!(
        integer
            .read_typed(&updates[2].key, &updates[2].actions)
            .unwrap(),
        Some(RegretView::I32 {
            units: &[0, 0],
            units_per_chip: 4
        })
    );
    let plan = floating
        .prepare_epoch(&updates, 0, 0, 96, ProbeStats::default(), 0)
        .unwrap();
    floating.commit(plan).unwrap();
    assert_eq!(integer.row_count(), floating.row_count());
    assert_eq!(
        integer.report_light().live.payload * 2,
        floating.report_light().live.payload
    );
    assert_eq!(integer.allocated().index, floating.allocated().index);
    let stats = integer.report_light().integer_epoch.unwrap();
    assert_eq!(stats[0].max_multiplicity, 2);
    assert_eq!(stats[0].max_increment_magnitude, 1);
    let ranges = integer.integer_range_diagnostics().unwrap().unwrap();
    assert_eq!(ranges[0].minimum_units, Some(-1));
    assert_eq!(ranges[0].maximum_units, Some(1));
    assert_eq!(ranges[0].values_at_or_above_50_75_90_95, [0; 4]);
    assert_eq!(ranges[1].minimum_units, None);
}

#[test]
fn raw_trace_preserves_visit_order_and_recomputes_adjacent_pair_bits() {
    let limits = ResidentLimits {
        action_layout: ActionLayoutKind::Occupied,
        ..ResidentLimits::default()
    };
    let mut store = ResidentStore::new(namespace(), limits).unwrap();
    let updates = [
        update(0, [1e16, -0.0]),
        update(0, [1.0, -0.0]),
        update(1, [5.0, 0.0]),
        update(0, [-1e16, -0.0]),
        update(1, [7.0, 2.0]),
        update(0, [1.0, -0.0]),
        update(0, [3.0, -0.0]),
    ];
    // The metadata and reduced vectors alone would fit this cap. The
    // raw vectors must count toward the same trace allocation budget.
    let aggregate_only_bytes = 2
        * (size_of::<AggregateTrace>()
            + size_of::<Edge>()
            + 2 * size_of::<ActionToken>()
            + 2 * size_of::<u64>());
    let before = store.physical_digest();
    assert!(matches!(
        store.prepare_epoch_traced(
            &updates,
            0,
            0,
            96,
            ProbeStats::default(),
            0,
            aggregate_only_bytes
        ),
        Err(StoreError::Capacity {
            component: "numeric trace",
            ..
        })
    ));
    assert_eq!(store.physical_digest(), before);
    let batch = store
        .prepare_epoch_traced(&updates, 0, 0, 96, ProbeStats::default(), 0, 8192)
        .unwrap();
    let trace = store.commit_traced(batch).unwrap();
    assert_eq!(trace.len(), 2);
    for row in trace {
        let expected: Vec<_> = updates
            .iter()
            .filter(|update| update.key == row.key)
            .flat_map(|update| update.deltas.iter().map(|value| value.to_bits()))
            .collect();
        let width = row.actions.len();
        assert_eq!(row.contribution_bits, expected);
        assert_eq!(row.contribution_bits.len(), row.multiplicity * width);
        for action in 0..width {
            // Independent bottom-up tree, carrying odd elements forward.
            let mut level: Vec<_> = row
                .contribution_bits
                .iter()
                .skip(action)
                .step_by(width)
                .map(|&bits| f64::from_bits(bits))
                .collect();
            while level.len() > 1 {
                level = level
                    .chunks(2)
                    .map(|pair| {
                        if pair.len() == 1 {
                            pair[0]
                        } else {
                            pair[0] + pair[1]
                        }
                    })
                    .collect();
            }
            assert_eq!(row.aggregate_bits[action], level[0].to_bits());
        }
        let mut legacy = serde_json::to_value(&row).unwrap();
        legacy.as_object_mut().unwrap().remove("contribution_bits");
        let decoded: AggregateTrace = serde_json::from_value(legacy.clone()).unwrap();
        assert!(decoded.contribution_bits.is_empty());
        assert_eq!(serde_json::to_value(decoded).unwrap(), legacy);
    }
}

#[test]
fn wider_than_u32_geometry_is_priced_without_allocation() {
    let small = ResidentLimits {
        action_layout: ActionLayoutKind::Occupied,
        payload_slots: 65_536,
        ..ResidentLimits::default()
    };
    let wide = ResidentLimits {
        payload_slots: u32::MAX as usize + 4,
        ..small
    };
    let floating = wide.required_allocations().unwrap();
    let integer = wide.required_allocations_for(INTEGER).unwrap();
    assert_eq!(integer.payload * 2, floating.payload);
    let directory_extra = (wide.payload_slots.div_ceil(65_536) - 1) * size_of::<Vec<u16>>();
    assert_eq!(
        integer.index - small.required_allocations_for(INTEGER).unwrap().index,
        directory_extra
    );
    let desc = Descriptor::pack(u32::MAX as usize + 1, 3).unwrap();
    assert_eq!(
        desc.span(wide.payload_slots).unwrap(),
        (u32::MAX as usize + 1)..wide.payload_slots
    );
}
