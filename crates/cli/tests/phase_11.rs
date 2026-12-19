use rinnegan_abstraction::MenuId;
use rinnegan_cards::deal;
use rinnegan_cli::{
    counts::{Count, CountError, SizeLimits, StopReason, TreeCounts, count_tree},
    restricted::restricted_reports,
};
use rinnegan_game::{
    Action, Chips, HandContext, Phase, PublicState, RawRules, RoundFixture, Seat, Street, apply,
};
use serde_json::json;

fn tiny_root(context: &HandContext, live: &[Seat]) -> PublicState {
    let rules = toml::from_str::<RawRules>(include_str!("../../../configs/rules/sixmax-v1.toml"))
        .unwrap()
        .validate()
        .unwrap();
    // Live players have 100 chips each, already committed 9900
    // chips from prior streets. Folded players contributed nothing.
    let mut stacks = [Chips::new(10_000); 6];
    let mut commitments = [Chips::ZERO; 6];
    let mut active = [false; 6];
    for &seat in live {
        stacks[seat.index()] = Chips::new(100);
        commitments[seat.index()] = Chips::new(9900);
        active[seat.index()] = true;
    }
    PublicState::from_bound_round_fixture(
        &rules,
        RoundFixture {
            street: Street::Flop,
            actor: Seat::Sb,
            board: context.deal().board()[..3].to_vec(),
            stacks,
            commitments,
            street_paid: [Chips::ZERO; 6],
            active,
            price: Chips::ZERO,
            last_full_increment: Chips::new(100),
            pending: active,
            last_acted_price: [None; 6],
        },
        context,
    )
    .unwrap()
}

fn generous_limits() -> SizeLimits {
    SizeLimits {
        max_nodes: 100_000,
        max_seconds: 120,
        max_memo_bytes: 16 * 1024 * 1024,
    }
}

#[test]
fn tiny_tree() {
    let context = HandContext::new("tiny-tree", deal(17, 0)).unwrap();
    let root = tiny_root(&context, &[Seat::Sb, Seat::Bb]);
    let menu = MenuId::SmallV1;
    let jam = Action::RaiseTo(Chips::new(100));
    // Distinct paths to the same all-in suffix: an opening jam and a
    // check followed by a jam. Both calls reach the turn chance.
    let first = apply(
        &apply(&root, Seat::Sb, jam).unwrap(),
        Seat::Bb,
        Action::Call,
    )
    .unwrap();
    let second = apply(&root, Seat::Sb, Action::Check).unwrap();
    let second = apply(
        &apply(&second, Seat::Bb, jam).unwrap(),
        Seat::Sb,
        Action::Call,
    )
    .unwrap();
    assert!(matches!(
        first.snapshot().phase,
        Phase::Chance {
            next_street: Street::Turn
        }
    ));
    assert_ne!(first.snapshot().history, second.snapshot().history);
    let mut first_public = first.snapshot().clone();
    let mut second_public = second.snapshot().clone();
    first_public.history.clear();
    second_public.history.clear();
    assert_eq!(first_public, second_public);
    let suffix = count_tree(first, &context, menu, generous_limits(), false).unwrap();
    let second_suffix = count_tree(second, &context, menu, generous_limits(), false).unwrap();
    assert_eq!(suffix.counts, second_suffix.counts);

    let brute = count_tree(root.clone(), &context, menu, generous_limits(), false).unwrap();
    let memo = count_tree(root, &context, menu, generous_limits(), true).unwrap();
    assert_eq!(memo.status, "complete");
    assert_eq!(brute.status, "complete");
    assert!(
        memo.memo_hits.0 > 0,
        "tiny tree must exercise shared suffixes"
    );
    assert!(memo.expanded.0 < brute.expanded.0);
    assert_eq!(
        memo.counts, brute.counts,
        "memoized suffix counts match brute force"
    );
    // All-in calls in each of the two branches contribute an independent
    // showdown, in addition to the later-street betting paths.
    assert!(memo.counts.streets[3].showdowns.0 >= 2 * suffix.counts.streets[3].showdowns.0);
    for street in &memo.counts.streets {
        assert_eq!(
            street.forced_transitions.0,
            street.betting.forced_actions.0 + street.reveals.0 + street.showdowns.0
        );
        let width_slots: u128 = street
            .width
            .iter()
            .enumerate()
            .skip(2)
            .map(|(width, count)| width as u128 * count.0)
            .sum();
        assert_eq!(width_slots, street.betting.action_slots.0);
    }
    let multi_root = tiny_root(&context, &[Seat::Sb, Seat::Bb, Seat::Utg]);
    let multi_brute = count_tree(
        multi_root.clone(),
        &context,
        MenuId::WideV1,
        generous_limits(),
        false,
    )
    .unwrap();
    let multi_memo = count_tree(
        multi_root,
        &context,
        MenuId::WideV1,
        generous_limits(),
        true,
    )
    .unwrap();
    assert_eq!(multi_brute.status, "complete");
    assert_eq!(multi_memo.status, "complete");
    assert!(multi_memo.memo_hits.0 > 0);
    assert_eq!(
        multi_memo.counts, multi_brute.counts,
        "memoized suffix counts match brute force"
    );
    println!(
        "PHASE11_TINY_TREE={}",
        json!({
            "counts": memo.counts,
            "brute_expanded": brute.expanded,
            "memo_expanded": memo.expanded,
            "memo_hits": memo.memo_hits,
            "shared_suffix": suffix.counts,
            "distinct_paths": 2,
            "three_seat_wide": {
                "counts": multi_memo.counts,
                "brute_expanded": multi_brute.expanded,
                "memo_expanded": multi_memo.expanded,
                "memo_hits": multi_memo.memo_hits,
            },
        })
    );
}

#[test]
fn restricted() {
    let reports = restricted_reports().unwrap();
    for (report, (pairs, gib12, gib50)) in reports.iter().zip([
        (119_287_532, "5.33", "22.22"),
        (151_554_500, "6.78", "28.23"),
    ]) {
        assert_eq!(report.action_pairs, Count(pairs));
        assert_eq!(report.bytes_12_buckets_i32, Count(pairs * 48));
        assert_eq!(report.bytes_50_buckets_i32, Count(pairs * 200));
        assert_eq!(format!("{:.2}", report.gib_12_buckets_i32), gib12);
        assert_eq!(format!("{:.2}", report.gib_50_buckets_i32), gib50);
    }
    println!("PHASE11_RESTRICTED={}", json!({"cases": reports}));
}

#[test]
fn overflow() {
    let mut first = TreeCounts::default();
    let mut second = TreeCounts::default();
    first.streets[0].histories = Count(u128::MAX);
    second.streets[0].histories = Count(1);
    assert!(matches!(
        first.append_child(&second),
        Err(CountError::Overflow)
    ));
    assert!(matches!(
        Count(u128::MAX).checked_mul(Count(2)),
        Err(CountError::Overflow)
    ));
    let context = HandContext::new("bounded-tree", deal(17, 0)).unwrap();
    let root = tiny_root(&context, &[Seat::Sb, Seat::Bb]);
    let limits = SizeLimits {
        max_nodes: 1,
        ..generous_limits()
    };
    let stopped = count_tree(root.clone(), &context, MenuId::SmallV1, limits, true).unwrap();
    let complete = count_tree(root, &context, MenuId::SmallV1, generous_limits(), false).unwrap();
    assert_eq!(stopped.status, "incomplete");
    assert_eq!(stopped.reason, Some(StopReason::NodeBudget));
    assert!(stopped.frontier.0 > 0);
    assert_eq!(stopped.memo_entries.0, 0);
    assert_eq!(stopped.counts.streets[1].histories, Count(1));
    assert!(stopped.counts.streets[1].histories.0 < complete.counts.streets[1].histories.0);
    println!(
        "PHASE11_OVERFLOW={}",
        json!({
            "overflow": "u128 sizing count overflow",
            "status": stopped.status,
            "reason": stopped.reason,
            "counts": stopped.counts,
            "frontier": stopped.frontier,
            "visited": stopped.visited,
            "memo_entries": stopped.memo_entries,
        })
    );
}
