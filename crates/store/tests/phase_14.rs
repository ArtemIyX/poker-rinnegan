use rinnegan_abstraction::{CardInput, MenuId};
use rinnegan_cards::deal;
use rinnegan_game::{
    Action, Chips, HandContext, PublicState, RawRules, Seat, Street, apply, observe_actor,
    reveal_next,
};
use rinnegan_store::shard::{LoadWarning, ProbeOutcome};
use rinnegan_store::{Edge, MAX_HISTORY_ID, Mixer, PackedKey, PrefixDictionary, ROOT, ShardIndex};
use serde_json::json;

const COUNTS: [u16; 4] = [169, 4, 4, 4];

fn rules() -> rinnegan_game::ValidatedRules {
    RawRules {
        schema: 1,
        id: "sixmax-v1".into(),
        seats: Seat::ORDER,
        stack_chips: 10_000,
        small_blind: 50,
        big_blind: 100,
        ante: 0,
        rake: 0,
    }
    .validate()
    .unwrap()
}

fn step(state: &mut PublicState, path: &mut Vec<Edge>, action: Action) {
    let actor = state.snapshot().phase.actor().unwrap();
    let menu = MenuId::SmallV1.generate(state, actor).unwrap();
    let ordinal = menu.actions().iter().position(|a| *a == action).unwrap();
    path.push(Edge::Action(ordinal as u8));
    *state = apply(state, actor, action).unwrap();
}
fn replay(path: &[Edge], context: &HandContext) -> PublicState {
    let mut state = PublicState::with_context(&rules(), context).unwrap();
    for &edge in path {
        match edge {
            Edge::Action(ordinal) => {
                let actor = state.snapshot().phase.actor().unwrap();
                let menu = MenuId::SmallV1.generate(&state, actor).unwrap();
                state = apply(&state, actor, menu.actions()[ordinal as usize]).unwrap();
            }
            Edge::Street(id) => {
                state = reveal_next(&state, context).unwrap();
                assert_eq!(
                    state.snapshot().street,
                    [Street::Preflop, Street::Flop, Street::Turn, Street::River][id as usize]
                );
            }
        }
    }
    state
}

fn paths(context: &HandContext) -> [(Vec<Edge>, PublicState); 2] {
    std::array::from_fn(|branch| {
        let mut state = PublicState::with_context(&rules(), context).unwrap();
        let mut path = Vec::new();
        step(&mut state, &mut path, Action::RaiseTo(Chips::new(250)));
        for _ in 0..4 {
            step(&mut state, &mut path, Action::Fold);
        }
        step(&mut state, &mut path, Action::Call);
        assert_eq!(state.snapshot().pot, Chips::new(550));
        state = reveal_next(&state, context).unwrap();
        path.push(Edge::Street(1));
        if branch != 0 {
            step(&mut state, &mut path, Action::Check);
        }
        step(&mut state, &mut path, Action::RaiseTo(Chips::new(275)));
        step(&mut state, &mut path, Action::Call);
        state = reveal_next(&state, context).unwrap();
        path.push(Edge::Street(2));
        (path, state)
    })
}

#[test]
fn collision() {
    let context = HandContext::new("compact-identity", deal(17, 0)).unwrap();
    let pairs = paths(&context);
    let mut prefix = PrefixDictionary::new(64, 128, 244, Mixer::Constant).unwrap();
    assert_eq!(prefix.lookup_path(&[]).unwrap(), Some(ROOT));
    let before = prefix.digest();
    let plan = prefix
        .prepare_paths(&[&pairs[0].0, &pairs[1].0], 1024 * 1024)
        .unwrap();
    let ids = [plan.ids()[0], plan.ids()[1]];
    assert_ne!(ids[0], ids[1]);
    assert_eq!(prefix.digest(), before);
    prefix.commit(plan).unwrap();
    let mut index = ShardIndex::new(4, 10, Mixer::Constant).unwrap();
    let mut keys = Vec::new();
    let mut probes = Vec::new();
    let mut prefix_stats = Vec::new();
    let mut menus = Vec::new();
    let mut canonical = Vec::new();
    let mut regrets = Vec::new();
    for (branch, (expected, state)) in pairs.iter().enumerate() {
        let expanded = prefix.expand(ids[branch]).unwrap();
        assert_eq!(&expanded, expected);
        let reconstructed = replay(&expanded, &context);
        assert_eq!(reconstructed.snapshot(), state.snapshot());
        let (found, stats) = prefix.lookup_path_with_stats(&expanded).unwrap();
        assert_eq!(found, Some(ids[branch]));
        assert!(stats.collisions > 0);
        prefix_stats.push(stats);
        let actor = reconstructed.snapshot().phase.actor().unwrap();
        let input =
            CardInput::try_from(&observe_actor(&reconstructed, context.deal(), actor).unwrap())
                .unwrap();
        canonical.push(input.canonical());
        let menu = MenuId::SmallV1.generate(&reconstructed, actor).unwrap();
        menus.push(menu.actions().to_vec());
        let key = PackedKey::pack(ids[branch], 1, actor.index() as u8, 2, COUNTS).unwrap();
        let probe = index.probe(key, &[]);
        probes.push(probe);
        let offset = regrets.len();
        // Distinct regret payload slices selected by the exact row descriptor.
        regrets.extend(std::iter::repeat_n(
            branch as f64 + 0.25,
            menu.actions().len(),
        ));
        index.insert(key, offset as u64).unwrap();
        keys.push(key);
    }
    assert_eq!(pairs[0].1.snapshot().pot, Chips::new(1100));
    assert_eq!(pairs[0].1.snapshot().pot, pairs[1].1.snapshot().pot);
    assert_eq!(pairs[0].1.snapshot().stacks, pairs[1].1.snapshot().stacks);
    assert_eq!(pairs[0].1.snapshot().phase, pairs[1].1.snapshot().phase);
    assert_eq!(canonical[0], canonical[1]);
    assert_eq!(menus[0], menus[1]);
    assert_ne!(keys[0], keys[1]);
    assert!(probes[1].collisions > 0);
    for branch in 0..2 {
        let ProbeOutcome::Hit { descriptor, .. } = index.probe(keys[branch], &[]).outcome else {
            panic!("missing exact row")
        };
        assert_eq!(
            regrets[descriptor as usize..descriptor as usize + menus[branch].len()],
            vec![branch as f64 + 0.25; menus[branch].len()]
        );
    }
    let held = index.occupancy().to_vec();
    index.insert(keys[0], 0).unwrap();
    assert_eq!(index.occupancy(), held);
    println!(
        "PHASE14_COLLISION={}",
        json!({
            "pot":pairs[0].1.snapshot().pot,
            "stacks":pairs[0].1.snapshot().stacks,
            "paths":[&pairs[0].0,&pairs[1].0],
            "history_ids":ids, "keys":keys,
            "menus":menus, "regrets":regrets,
            "prefix_stats":prefix_stats, "row_probes":probes,
            "occupancy":held,
        })
    );
}

#[test]
fn worker_remap() {
    let context = HandContext::new("worker-remap", deal(17, 0)).unwrap();
    let pairs = paths(&context);
    let aliases = [
        (0, 9, pairs[0].0.as_slice()),
        (1, 9, pairs[1].0.as_slice()),
        (1, 42, pairs[0].0.as_slice()),
    ];
    let mut expected = Vec::new();
    let mut digests = Vec::new();
    for reverse in [false, true] {
        let mut arrival = aliases.to_vec();
        if reverse {
            arrival.reverse();
        }
        let paths: Vec<_> = arrival.iter().map(|(_, _, path)| *path).collect();
        let mut prefix = PrefixDictionary::new(64, 128, 244, Mixer::Constant).unwrap();
        let plan = prefix.prepare_paths(&paths, 1024 * 1024).unwrap();
        let mut mapping: Vec<_> = arrival
            .iter()
            .zip(plan.ids())
            .map(|((worker, local, _), id)| (*worker, *local, *id))
            .collect();
        mapping.sort_unstable();
        prefix.commit(plan).unwrap();
        for (worker, local, id) in &mapping {
            let path = aliases
                .iter()
                .find(|(w, l, _)| (w, l) == (worker, local))
                .unwrap()
                .2;
            assert_eq!(prefix.expand(*id).unwrap(), path);
        }
        assert_eq!(mapping[0].2, mapping[2].2);
        assert_ne!(mapping[0].2, mapping[1].2);
        let snapshot = prefix.digest();
        let repeat = prefix.prepare_paths(&paths, 1024 * 1024).unwrap();
        assert_eq!(repeat.additions(), 0);
        prefix.commit(repeat).unwrap();
        assert_eq!(prefix.digest(), snapshot);
        if reverse {
            assert_eq!(expected, mapping);
        } else {
            expected = mapping;
        }
        digests.push(snapshot);
    }
    assert_eq!(digests[0], digests[1]);
    let mut small = PrefixDictionary::new(2, 4, 244, Mixer::Constant).unwrap();
    let before = small.digest();
    assert!(small.prepare_paths(&[aliases[0].2], 1024 * 1024).is_err());
    assert_eq!(small.digest(), before);
    assert!(
        small
            .prepare_paths(&[&[Edge::Street(2)]], 1024 * 1024)
            .is_err()
    );
    assert!(
        small
            .prepare_paths(&[&[Edge::Action(5)]], 1024 * 1024)
            .is_err()
    );
    assert!(small.prepare_paths(&[&[Edge::Action(1)]], 1).is_err());
    let taken = small
        .prepare_paths(&[&[Edge::Action(1)]], 1024 * 1024)
        .unwrap();
    let stale = small
        .prepare_paths(&[&[Edge::Action(2)]], 1024 * 1024)
        .unwrap();
    small.commit(taken).unwrap();
    let after = small.digest();
    assert!(small.commit(stale).is_err());
    assert_eq!(small.digest(), after);
    assert!(small.lookup_node(99, Edge::Action(0)).is_err());

    let typed = PrefixDictionary::new(4, 8, 244, Mixer::Constant).unwrap();
    let plan = typed
        .prepare_paths(&[&[Edge::Action(1)], &[Edge::Street(1)]], 1024 * 1024)
        .unwrap();
    assert_ne!(plan.ids()[0], plan.ids()[1]);

    let mut index = ShardIndex::new(4, 10, Mixer::Constant).unwrap();
    let mut warnings = Vec::new();
    for history in 1..=8 {
        warnings.push(
            index
                .insert(PackedKey::pack(history, 0, 0, 0, COUNTS).unwrap(), history)
                .unwrap(),
        );
    }
    assert_eq!(warnings[5], LoadWarning::Normal);
    assert_eq!(warnings[6], LoadWarning::Warn);
    assert_eq!(warnings[7], LoadWarning::Warn);
    assert!(
        index
            .insert(PackedKey::pack(9, 0, 0, 0, COUNTS).unwrap(), 9)
            .is_err()
    );
    assert_eq!(index.occupancy(), &[8, 0, 0, 0]);
    println!(
        "PHASE14_WORKER_REMAP={}",
        json!({
            "mapping":expected,"prefix_digest":blake3::Hash::from(digests[0]).to_hex().to_string(),
            "capacity_failure_atomic":true,"stale_plan_rejected":true,
            "history_type_tag_distinct":true,"shard_load_warnings":warnings,
        })
    );
}

#[test]
fn field_limit() {
    let literal = PackedKey::pack(1, 168, 3, 0, COUNTS).unwrap();
    assert_eq!(literal.raw(), 0x03a8_0000_0000_0001);
    let max = PackedKey::pack(MAX_HISTORY_ID, 3, 5, 3, COUNTS).unwrap();
    assert_eq!(max.history(), MAX_HISTORY_ID);
    assert_eq!(max.bucket(), 3);
    assert_eq!(max.actor(), 5);
    assert_eq!(max.street(), 3);
    for key in [literal, max] {
        assert_eq!(
            PackedKey::decode(u64::from_le_bytes(key.to_le_bytes()), COUNTS).unwrap(),
            key
        );
    }
    for (history, bucket, actor, street) in [
        (0, 0, 0, 0),
        (1 << 48, 0, 0, 0),
        (1, 0, 6, 0),
        (1, 0, 0, 4),
        (1, 169, 0, 0),
        (1, 4, 0, 1),
        (1, 256, 0, 1),
    ] {
        assert!(PackedKey::pack(history, bucket, actor, street, COUNTS).is_err());
    }
    assert!(PackedKey::pack(1, 0, 0, 1, [169, 257, 4, 4]).is_err());
    assert!(PackedKey::pack(1, 0, 0, 1, [169, 0, 4, 4]).is_err());
    assert!(PackedKey::pack(1, 255, 0, 1, [169, 256, 4, 4]).is_ok());
    assert!(PackedKey::decode(0, COUNTS).is_err());
    for reserved in 61..64 {
        assert!(PackedKey::decode(literal.raw() | 1 << reserved, COUNTS).is_err());
    }
    let prefix = PrefixDictionary::new(64, 128, 244, Mixer::Stable).unwrap();
    assert!(prefix.expand(max.history()).is_err());
    println!(
        "PHASE14_FIELD_LIMIT={}",
        json!({
            "literal":format!("{:#018x}",literal.raw()),
            "literal_le_bytes":literal.to_le_bytes(),
            "max":format!("{:#018x}",max.raw()),
            "max_history":max.history(),
            "invalid_widths_rejected":true,
            "reserved_bits_rejected":true,
            "dictionary_membership_separate":true
        })
    );
}
