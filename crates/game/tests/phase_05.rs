use rinnegan_cards::Deal;
use rinnegan_game::{
    Action, ActionError, Chips, HandContext, HandTrace, Phase, PublicEvent, PublicState, RawRules,
    ReplayError, SEAT_COUNT, Seat, Settlement, SettlementError, SettlementInput, ValidatedRules,
    apply, settle, settle_ledger,
};
use serde_json::json;

fn rules() -> ValidatedRules {
    let source = include_str!("../../../configs/rules/sixmax-v1.toml");
    toml::from_str::<RawRules>(source)
        .unwrap()
        .validate()
        .unwrap()
}

fn amounts(values: [u64; SEAT_COUNT]) -> [Chips; SEAT_COUNT] {
    values.map(Chips::new)
}

fn fixture(commitments: [u64; SEAT_COUNT], active: [bool; SEAT_COUNT]) -> SettlementInput {
    SettlementInput {
        initial_stacks: [Chips::new(10_000); SEAT_COUNT],
        stacks: amounts(commitments.map(|paid| 10_000 - paid)),
        commitments: amounts(commitments),
        active,
    }
}

fn royal_board() -> Deal {
    Deal::from_ids(
        [[0, 1], [4, 5], [8, 9], [12, 13], [16, 17], [20, 21]],
        [32, 36, 40, 44, 48], // Tc Jc Qc Kc Ac
    )
    .unwrap()
}

const WALK: [(Seat, Action); 5] = [
    (Seat::Utg, Action::Fold),
    (Seat::Hj, Action::Fold),
    (Seat::Co, Action::Fold),
    (Seat::Btn, Action::Fold),
    (Seat::Sb, Action::Fold),
];

fn assert_balanced(ledger: &Settlement) {
    for index in 0..SEAT_COUNT {
        assert_eq!(
            ledger.original_commitments[index].get(),
            ledger.net_commitments[index].get() + ledger.refunds[index].get()
        );
        assert_eq!(
            ledger.final_stacks[index].get(),
            10_000 - ledger.original_commitments[index].get()
                + ledger.refunds[index].get()
                + ledger.awards[index].get()
        );
        assert_eq!(
            ledger.utilities[index],
            i64::try_from(ledger.final_stacks[index].get()).unwrap() - 10_000
        );
    }

    assert_eq!(
        ledger
            .final_stacks
            .iter()
            .map(|chip| chip.get())
            .sum::<u64>(),
        60_000
    );
    assert_eq!(ledger.utilities.iter().sum::<i64>(), 0);
    let net_total = ledger
        .net_commitments
        .iter()
        .map(|chip| chip.get())
        .sum::<u64>();
    assert_eq!(
        ledger
            .tiers
            .iter()
            .map(|tier| tier.amount.get())
            .sum::<u64>(),
        net_total
    );
    assert_eq!(
        ledger.awards.iter().map(|chip| chip.get()).sum::<u64>(),
        net_total
    );

    let mut tier_awards = [0; SEAT_COUNT];
    let mut previous_upper = Chips::ZERO;
    for tier in &ledger.tiers {
        assert_eq!(tier.lower, previous_upper);
        assert!(tier.upper > tier.lower);
        assert_eq!(
            tier.contributors,
            ledger.net_commitments.map(|paid| paid >= tier.upper)
        );
        assert_eq!(
            tier.amount.get(),
            (tier.upper.get() - tier.lower.get())
                * tier
                    .contributors
                    .iter()
                    .filter(|&&included| included)
                    .count() as u64
        );
        assert_eq!(
            tier.awards.iter().map(|chip| chip.get()).sum::<u64>(),
            tier.amount.get()
        );
        for (index, total_award) in tier_awards.iter_mut().enumerate() {
            if tier.winners[index] {
                assert!(tier.eligible[index]);
            } else {
                assert_eq!(tier.awards[index], Chips::ZERO);
            }
            if tier.eligible[index] {
                assert!(tier.contributors[index]);
            }
            *total_award += tier.awards[index].get();
        }
        previous_upper = tier.upper;
    }
    assert_eq!(amounts(tier_awards), ledger.awards);
}

#[test]
fn walk() {
    let rules = rules();
    let mut state = PublicState::new(&rules).unwrap();
    for (actor, action) in WALK {
        let before = state.clone();
        let next = apply(&state, actor, action).unwrap();
        assert_eq!(state, before, "the input state is immutable");
        state = next;
    }

    let snapshot = state.snapshot();
    let Phase::Terminal { settlement } = &snapshot.phase else {
        panic!("sole live seat must settle immediately");
    };
    assert!(snapshot.board.is_empty());
    assert_eq!(snapshot.pot, Chips::ZERO);
    assert_eq!(snapshot.active, [false, false, true, false, false, false]);
    assert_eq!(settlement.refunds, amounts([0, 0, 50, 0, 0, 0]));
    assert_eq!(settlement.awards, amounts([0, 0, 100, 0, 0, 0]));
    assert_eq!(settlement.utilities, [0, -50, 50, 0, 0, 0]);
    assert_eq!(
        settlement.final_stacks,
        amounts([10_000, 9950, 10_050, 10_000, 10_000, 10_000])
    );
    assert_eq!(state.utilities().unwrap(), Some(settlement.utilities));
    assert_balanced(settlement);

    let terminal = state.clone();
    let context = HandContext::new("walk-repeat", royal_board()).unwrap();
    assert_eq!(settle(&state, &context), Err(ActionError::Terminal));
    assert_eq!(
        apply(&state, Seat::Bb, Action::Check),
        Err(ActionError::Terminal)
    );
    assert_eq!(state, terminal);

    println!(
        "PHASE05_WALK={}",
        serde_json::to_string(settlement).unwrap()
    );
}

#[test]
fn side_pot() {
    let input = fixture(
        [100, 300, 500, 300, 0, 0],
        [true, true, true, false, false, false],
    );
    // BTN AA, SB QQ, BB TT, folded UTG KK. Board 2c 5d 8h Js Kc.
    let deal = Deal::from_ids(
        [[50, 51], [40, 43], [32, 33], [45, 46], [4, 5], [8, 9]],
        [0, 13, 26, 39, 44],
    )
    .unwrap();
    let result = settle_ledger(input, Some(&deal)).unwrap();
    assert_eq!(result.refunds, amounts([0, 0, 200, 0, 0, 0]));
    assert_eq!(result.net_commitments, amounts([100, 300, 300, 300, 0, 0]));
    assert_eq!(result.awards, amounts([400, 600, 0, 0, 0, 0]));
    assert_eq!(result.utilities, [300, 300, -300, -300, 0, 0]);
    assert_eq!(result.tiers.len(), 2);

    let main = &result.tiers[0];
    assert_eq!(
        (main.lower, main.upper, main.amount),
        (Chips::ZERO, Chips::new(100), Chips::new(400))
    );
    assert_eq!(main.contributors, [true, true, true, true, false, false]);
    assert_eq!(main.eligible, [true, true, true, false, false, false]);
    assert_eq!(main.winners, [true, false, false, false, false, false]);
    assert_eq!(main.awards, amounts([400, 0, 0, 0, 0, 0]));

    let side = &result.tiers[1];
    assert_eq!(
        (side.lower, side.upper, side.amount),
        (Chips::new(100), Chips::new(300), Chips::new(600))
    );
    assert_eq!(side.contributors, [false, true, true, true, false, false]);
    assert_eq!(side.eligible, [false, true, true, false, false, false]);
    assert_eq!(side.winners, [false, true, false, false, false, false]);
    assert_eq!(side.awards, amounts([0, 600, 0, 0, 0, 0]));
    assert_balanced(&result);

    // Reject a dead upper tier, even after an earlier tier could be awarded.
    let dead_tier = fixture(
        [10, 100, 100, 0, 0, 0],
        [true, false, false, false, false, false],
    );
    assert_eq!(
        settle_ledger(dead_tier, None),
        Err(SettlementError::NoEligibleTier {
            upper: Chips::new(100)
        })
    );
    let mut invalid = input;
    invalid.stacks[Seat::Bb.index()] = Chips::new(9_501);
    assert_eq!(
        settle_ledger(invalid, Some(&deal)),
        Err(SettlementError::SeatAccounting { seat: Seat::Bb })
    );
    assert_eq!(
        settle_ledger(input, None),
        Err(SettlementError::MissingDeal)
    );

    // Even a folded unique high contributor receives the unmatched excess.
    let folded_high = settle_ledger(
        fixture(
            [100, 100, 150, 0, 0, 0],
            [true, false, false, false, false, false],
        ),
        None,
    )
    .unwrap();
    assert_eq!(folded_high.refunds, amounts([0, 0, 50, 0, 0, 0]));
    assert_eq!(folded_high.awards, amounts([300, 0, 0, 0, 0, 0]));
    assert_eq!(folded_high.utilities, [200, -100, -100, 0, 0, 0]);
    assert_balanced(&folded_high);

    let inactive = fixture([0; SEAT_COUNT], [false; SEAT_COUNT]);
    assert_eq!(
        settle_ledger(inactive, None),
        Err(SettlementError::NoLiveSeat)
    );

    println!(
        "PHASE05_SIDE_POT={}",
        serde_json::to_string(&result).unwrap()
    );
}

#[test]
fn odd_chip() {
    let active = [false, true, false, false, false, true];
    let deal = royal_board();
    // Five contributors, two live winners. The board ties both exactly.
    let result = settle_ledger(fixture([1, 1, 1, 1, 0, 1], active), Some(&deal)).unwrap();
    assert_eq!(result.refunds, [Chips::ZERO; SEAT_COUNT]);
    assert_eq!(result.tiers.len(), 1);
    let tier = &result.tiers[0];
    assert_eq!(tier.amount, Chips::new(5));
    assert_eq!(tier.contributors, [true, true, true, true, false, true]);
    assert_eq!(tier.eligible, active);
    assert_eq!(tier.winners, active);
    assert_eq!(tier.awards, amounts([0, 3, 0, 0, 0, 2]));
    assert_eq!(result.utilities, [-1, 2, -1, -1, 0, 1]);
    assert_balanced(&result);

    // The odd remainder is distributed independently in each tier.
    let multi = settle_ledger(fixture([1, 3, 3, 2, 2, 3], active), Some(&deal)).unwrap();
    assert_eq!(multi.refunds, [Chips::ZERO; SEAT_COUNT]);
    assert_eq!(multi.tiers.len(), 3);
    assert_eq!(multi.tiers[0].amount, Chips::new(6));
    assert_eq!(multi.tiers[0].awards, amounts([0, 3, 0, 0, 0, 3]));
    assert_eq!(multi.tiers[1].amount, Chips::new(5));
    assert_eq!(multi.tiers[1].awards, amounts([0, 3, 0, 0, 0, 2]));
    assert_eq!(multi.tiers[2].amount, Chips::new(3));
    assert_eq!(multi.tiers[2].awards, amounts([0, 2, 0, 0, 0, 1]));
    assert_eq!(multi.awards, amounts([0, 8, 0, 0, 0, 6]));
    assert_balanced(&multi);

    // The acceptance contract also requires replay to reject a corrupted first actor.
    let rules = rules();
    let context = HandContext::new("odd-chip-replay", deal).unwrap();
    let mut trace = HandTrace::record(&rules, &context, WALK).unwrap();
    trace.replay(&rules, &context).unwrap();
    let PublicEvent::Action(action) = &mut trace.steps[0].events[0] else {
        panic!("expected first action event");
    };
    action.actor = Seat::Hj;
    assert!(matches!(
        trace.replay(&rules, &context),
        Err(ReplayError::Action { index: 0, .. })
    ));

    println!(
        "PHASE05_ODD_CHIP={}",
        json!({
            "five_chip_tier": result,
            "multiple_tiers": multi,
            "corrupted_actor_rejected_at": 0,
        })
    );
}
