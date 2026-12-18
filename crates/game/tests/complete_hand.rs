use std::num::NonZeroU64;

use rinnegan_cards::{Stream, StreamDomain, deal};
use rinnegan_game::{
    Action, Chips, HandContext, HandTrace, LegalActions, ObservationError, Phase, PublicEvent,
    PublicState, RawRules, Seat, Street, ValidatedRules, apply, legal_actions, observe_actor,
    reveal_next, settle, state_digest,
};
use serde_json::json;

const PREFLOP: [Seat; 6] = [Seat::Utg, Seat::Hj, Seat::Co, Seat::Btn, Seat::Sb, Seat::Bb];
const POSTFLOP: [Seat; 6] = [Seat::Sb, Seat::Bb, Seat::Utg, Seat::Hj, Seat::Co, Seat::Btn];
const MAX_STEPS: usize = 4096;

fn rules() -> ValidatedRules {
    let raw: RawRules =
        toml::from_str(include_str!("../../../configs/rules/sixmax-v1.toml")).unwrap();
    raw.validate().unwrap()
}

fn context(seed: u64, pass: u64) -> HandContext {
    HandContext::new(format!("seed-{seed}-pass-{pass}"), deal(seed, pass)).unwrap()
}

fn total(chips: &[Chips]) -> u64 {
    chips.iter().map(|chip| chip.get()).sum()
}

fn assert_invariants(state: &PublicState, context: &HandContext) {
    let snapshot = state.snapshot();
    assert_eq!(total(&snapshot.stacks) + snapshot.pot.get(), 60000);
    assert_eq!(
        snapshot.board,
        context.deal().board()[..snapshot.street.visible_count()]
    );
    for (index, event) in snapshot.history.iter().enumerate() {
        assert_eq!(event.sequence(), index as u32);
    }
    for seat in Seat::ORDER {
        let i = seat.index();
        assert!(snapshot.street_paid[i] <= snapshot.commitments[i]);
        assert!(snapshot.street_paid[i] <= snapshot.price);
        if snapshot.pending[i] {
            assert!(snapshot.active[i]);
            assert!(snapshot.stacks[i].get() > 0);
        }
    }

    match &snapshot.phase {
        Phase::Terminal { settlement } => {
            assert_eq!(snapshot.pot, Chips::ZERO);
            assert_eq!(settlement.original_commitments, snapshot.commitments);
            assert_eq!(settlement.net_commitments, snapshot.net_commitments);
            assert_eq!(settlement.final_stacks, snapshot.stacks);
            assert_eq!(
                total(&settlement.net_commitments),
                total(&settlement.awards)
            );
            assert_eq!(
                settlement
                    .tiers
                    .iter()
                    .map(|tier| tier.amount.get())
                    .sum::<u64>(),
                total(&settlement.awards)
            );
            assert_eq!(settlement.utilities.iter().sum::<i64>(), 0);
            assert_eq!(state.utilities().unwrap(), Some(settlement.utilities));
            for seat in Seat::ORDER {
                let i = seat.index();
                assert_eq!(
                    settlement.original_commitments[i].get(),
                    settlement.net_commitments[i].get() + settlement.refunds[i].get()
                );
                assert_eq!(
                    snapshot.stacks[i].get(),
                    10000 - settlement.original_commitments[i].get()
                        + settlement.refunds[i].get()
                        + settlement.awards[i].get()
                );
                assert_eq!(
                    settlement.utilities[i],
                    snapshot.stacks[i].get() as i64 - 10000
                );
                if !snapshot.active[i] {
                    assert_eq!(settlement.awards[i], Chips::ZERO);
                }
            }
        }
        phase => {
            assert_eq!(state.utilities().unwrap(), None);
            assert_eq!(snapshot.commitments, snapshot.net_commitments);
            assert_eq!(snapshot.pot.get(), total(&snapshot.commitments));
            assert!(snapshot.last_full_increment.get() >= 100);
            for seat in Seat::ORDER {
                let index = seat.index();
                assert_eq!(
                    snapshot.stacks[index].get() + snapshot.commitments[index].get(),
                    10000
                );
            }
            if let Phase::Betting { actor } = phase {
                let index = actor.index();
                assert!(snapshot.pending[index]);
                assert!(snapshot.active[index]);
                assert!(snapshot.stacks[index].get() > 0);
                assert!(snapshot.active.iter().filter(|&&live| live).count() >= 2);
                let legal = legal_actions(state, *actor).unwrap();
                let facing = snapshot.price.get() - snapshot.street_paid[index].get();
                assert_eq!(legal.can_fold, facing > 0);
                assert_eq!(legal.can_check, facing == 0);
                assert_eq!(legal.can_call, facing > 0);
                assert_eq!(
                    legal.call_amount.get(),
                    facing.min(snapshot.stacks[index].get())
                );
                assert_eq!(
                    legal.max_raise_to.get(),
                    snapshot.street_paid[index].get() + snapshot.stacks[index].get()
                );
                assert_eq!(
                    legal.min_full_raise_to.get(),
                    snapshot.price.get() + snapshot.last_full_increment.get()
                );
                let observation = observe_actor(state, context.deal(), *actor).unwrap();
                assert_eq!(observation.public(), snapshot);
                assert_eq!(observation.cards().board(), snapshot.board.as_slice());
            } else {
                assert_eq!(
                    observe_actor(state, context.deal(), Seat::Btn),
                    Err(ObservationError::NotBetting)
                );
            }
        }
    }
}

fn action_step(
    state: &PublicState,
    actor: Seat,
    action: Action,
    context: &HandContext,
) -> PublicState {
    let before = state.clone();
    let snapshot = before.snapshot();
    let i = actor.index();
    assert_eq!(snapshot.phase.actor(), Some(actor));
    let legal = legal_actions(state, actor).unwrap();
    assert!(
        legal.contains(action),
        "selected illegal {action:?} from {legal:?}"
    );
    let transfer = match action {
        Action::Fold | Action::Check => 0,
        Action::Call => legal.call_amount.get(),
        Action::RaiseTo(total) => total.get() - snapshot.street_paid[i].get(),
    };
    let next = apply(state, actor, action).unwrap();
    assert_eq!(*state, before);
    let next_snapshot = next.snapshot();
    assert_eq!(
        &next_snapshot.history[..snapshot.history.len()],
        snapshot.history
    );
    let PublicEvent::Action(event) = &next_snapshot.history[snapshot.history.len()] else {
        panic!("action must append the normalized event");
    };
    assert_eq!(event.actor, actor);
    assert_eq!(event.street, snapshot.street);
    assert_eq!(event.action, action);
    assert_eq!(event.transfer.get(), transfer);
    assert_eq!(
        event.total_after_action.get(),
        snapshot.street_paid[i].get() + transfer
    );
    let mut expected = snapshot.commitments;
    expected[i] = Chips::new(expected[i].get() + transfer);
    assert_eq!(next_snapshot.commitments, expected);
    if action == Action::Fold {
        assert!(!next_snapshot.active[i]);
    }
    assert_invariants(&next, context);
    next
}

fn automatic_step(state: &PublicState, context: &HandContext) -> PublicState {
    let before = state.clone();
    let next = match state.snapshot().phase {
        Phase::Chance { next_street } => {
            assert_eq!(state.snapshot().street.next(), Some(next_street));
            let next = reveal_next(state, context).unwrap();
            assert_eq!(next.snapshot().street, next_street);
            assert_eq!(next.snapshot().street_paid, [Chips::ZERO; 6]);
            assert_eq!(next.snapshot().price, Chips::ZERO);
            assert_eq!(next.snapshot().last_full_increment, Chips::new(100));
            assert_eq!(next.snapshot().commitments, state.snapshot().commitments);
            next
        }
        Phase::Showdown => settle(state, context).unwrap(),
        _ => panic!("no automatic transition for this phase"),
    };
    assert_eq!(*state, before);
    assert_invariants(&next, context);
    next
}

type Actions = Vec<(Seat, Action)>;

fn assert_replay(
    rules: &ValidatedRules,
    context: &HandContext,
    actions: &[(Seat, Action)],
    observed: &[PublicState],
) -> HandTrace {
    let trace = HandTrace::record(rules, context, actions.iter().copied()).unwrap();
    let wire = serde_json::to_vec(&trace).unwrap();
    let decoded: HandTrace = serde_json::from_slice(&wire).unwrap();
    let replayed = decoded.replay(rules, context).unwrap();
    assert_eq!(replayed, observed);
    for state in replayed {
        assert_invariants(&state, context);
    }
    trace
}

#[test]
fn seeded_complete_hand() {
    let rules = rules();
    let context = context(17, 0);
    let mut state = PublicState::with_context(&rules, &context).unwrap();
    let mut observed = vec![state.clone()];
    let mut actions = Vec::new();
    let mut observations = Vec::new();
    assert_invariants(&state, &context);
    assert_eq!(state.snapshot().pot, Chips::new(150));

    for actor in PREFLOP {
        let legal = legal_actions(&state, actor).unwrap();
        let action = if actor == Seat::Bb {
            assert!(legal.can_check && legal.can_raise);
            Action::Check
        } else {
            assert_eq!(
                legal.call_amount.get(),
                if actor == Seat::Sb { 50 } else { 100 }
            );
            Action::Call
        };
        observations.push(observe_actor(&state, context.deal(), actor).unwrap());
        actions.push((actor, action));
        state = action_step(&state, actor, action, &context);
        observed.push(state.clone());
    }
    assert_eq!(state.snapshot().pot, Chips::new(600));
    assert_eq!(state.snapshot().commitments, [Chips::new(100); 6]);

    for street in [Street::Flop, Street::Turn, Street::River] {
        assert_eq!(
            state.snapshot().phase,
            Phase::Chance {
                next_street: street
            }
        );
        state = automatic_step(&state, &context);
        observed.push(state.clone());
        assert_eq!(state.snapshot().phase.actor(), Some(Seat::Sb));
        for actor in POSTFLOP {
            observations.push(observe_actor(&state, context.deal(), actor).unwrap());
            actions.push((actor, Action::Check));
            state = action_step(&state, actor, Action::Check, &context);
            observed.push(state.clone());
        }
        assert_eq!(state.snapshot().pot, Chips::new(600));
    }
    assert_eq!(state.snapshot().phase, Phase::Showdown);
    state = automatic_step(&state, &context);
    observed.push(state.clone());

    let Phase::Terminal { settlement } = &state.snapshot().phase else {
        panic!("expected settled showdown");
    };
    assert_eq!(settlement.awards.map(Chips::get), [600, 0, 0, 0, 0, 0]);
    assert_eq!(settlement.refunds, [Chips::ZERO; 6]);
    assert_eq!(
        settlement.final_stacks.map(Chips::get),
        [10500, 9900, 9900, 9900, 9900, 9900]
    );
    assert_eq!(settlement.utilities, [500, -100, -100, -100, -100, -100]);
    let trace = assert_replay(&rules, &context, &actions, &observed);
    println!(
        "COMPLETE_HAND_TRACE={}",
        serde_json::to_string(&trace).unwrap()
    );
    println!(
        "COMPLETE_HAND_OBSERVATIONS={}",
        serde_json::to_string(&observations).unwrap()
    );
}

#[test]
fn all_in_runout() {
    let rules = rules();
    let context = context(17, 0);
    let mut state = PublicState::with_context(&rules, &context).unwrap();
    let mut observed = vec![state.clone()];
    let mut actions = Vec::new();
    for actor in PREFLOP {
        let action = if actor == Seat::Utg {
            Action::RaiseTo(Chips::new(10000))
        } else {
            Action::Call
        };
        actions.push((actor, action));
        state = action_step(&state, actor, action, &context);
        observed.push(state.clone());
    }
    assert_eq!(state.snapshot().stacks, [Chips::ZERO; 6]);
    assert_eq!(state.snapshot().pot, Chips::new(60000));
    for street in [Street::Flop, Street::Turn, Street::River] {
        assert_eq!(
            state.snapshot().phase,
            Phase::Chance {
                next_street: street
            }
        );
        assert_eq!(state.snapshot().phase.actor(), None);
        state = automatic_step(&state, &context);
        observed.push(state.clone());
    }
    assert_eq!(state.snapshot().phase, Phase::Showdown);
    state = automatic_step(&state, &context);
    observed.push(state.clone());
    assert_eq!(
        state.snapshot().stacks.map(Chips::get),
        [60000, 0, 0, 0, 0, 0]
    );
    let trace = assert_replay(&rules, &context, &actions, &observed);
    println!("ALL_IN_RUNOUT={}", serde_json::to_string(&trace).unwrap());
}

fn choose(legal: LegalActions, stream: &mut Stream) -> Action {
    let mut actions = Vec::new();
    for action in [Action::Fold, Action::Check, Action::Call] {
        if legal.contains(action) {
            actions.push(action);
        }
    }
    if legal.can_raise {
        let min = legal.min_full_raise_to.get();
        let max = legal.max_raise_to.get();
        if min <= max {
            for amount in [min, min + (max - min) / 2, max] {
                let action = Action::RaiseTo(Chips::new(amount));
                if !actions.contains(&action) {
                    actions.push(action);
                }
            }
        } else {
            actions.push(Action::RaiseTo(Chips::new(max)));
        }
    }
    assert!(!actions.is_empty());
    assert!(actions.iter().all(|&action| legal.contains(action)));
    let index = stream.bounded(NonZeroU64::new(actions.len() as u64).unwrap()) as usize;
    actions[index]
}

fn finish(
    mut state: PublicState,
    context: &HandContext,
    actions: &mut Actions,
    observed: &mut Vec<PublicState>,
    mut choose_action: impl FnMut(LegalActions) -> Action,
) -> PublicState {
    for _ in 0..MAX_STEPS {
        state = match state.snapshot().phase {
            Phase::Betting { actor } => {
                let legal = legal_actions(&state, actor).unwrap();
                let action = choose_action(legal);
                actions.push((actor, action));
                action_step(&state, actor, action, context)
            }
            Phase::Chance { .. } | Phase::Showdown => automatic_step(&state, context),
            Phase::Terminal { .. } => return state,
        };
        observed.push(state.clone());
    }
    assert!(
        state.snapshot().phase.is_terminal(),
        "exhausted complete-hand step bound"
    );
    state
}

#[test]
fn seeded_legal_traces() {
    let rules = rules();
    let mut results = Vec::new();
    let mut coverage = [0_usize; 4];
    for seed in [17, 0, 42, u64::MAX] {
        for pass in 0..32 {
            // Uncaptured logs retain the seed and pass immediately before the
            // case so an invariant failure can be reproduced.
            println!("checking seeded hand {seed}/{pass}");
            let context = context(seed, pass);
            let state = PublicState::with_context(&rules, &context).unwrap();
            assert_invariants(&state, &context);
            let mut observed = vec![state.clone()];
            let mut actions = Vec::new();
            let mut stream = Stream::new(seed, pass, StreamDomain::Opponent);
            let terminal = finish(state, &context, &mut actions, &mut observed, |legal| {
                choose(legal, &mut stream)
            });
            let trace = assert_replay(&rules, &context, &actions, &observed);
            for &(_, action) in &actions {
                let kind = match action {
                    Action::Fold => 0,
                    Action::Check => 1,
                    Action::Call => 2,
                    Action::RaiseTo(_) => 3,
                };
                coverage[kind] += 1;
            }
            results.push(json!({
                "seed": seed,
                "pass": pass,
                "actions": actions.len(),
                "events": terminal.snapshot().history.len(),
                "final_digest": trace.steps.last().unwrap().state_digest,
                "utilities": terminal.utilities().unwrap().unwrap(),
            }));
        }
    }
    assert_eq!(results.len(), 128);
    assert!(
        coverage.iter().all(|&count| count > 0),
        "coverage {coverage:?}"
    );
    println!(
        "SEEDED_LEGAL_TRACES={}",
        json!({"hands": results, "action_counts": coverage, "step_bound": MAX_STEPS})
    );
}

fn passive(legal: LegalActions) -> Action {
    if legal.can_check {
        Action::Check
    } else {
        assert!(legal.can_call);
        Action::Call
    }
}

#[test]
fn immutable_branch_replay() {
    let rules = rules();
    let context = context(17, 0);
    let root = PublicState::with_context(&rules, &context).unwrap();
    let root_observation = observe_actor(&root, context.deal(), Seat::Utg).unwrap();
    let root_digest = state_digest(root.snapshot());
    let mut branch_digests = Vec::new();
    for action in [Action::Call, Action::RaiseTo(Chips::new(200)), Action::Fold] {
        let mut actions = vec![(Seat::Utg, action)];
        let branch = action_step(&root, Seat::Utg, action, &context);
        let mut observed = vec![root.clone(), branch.clone()];
        let terminal = finish(branch, &context, &mut actions, &mut observed, passive);
        assert!(terminal.snapshot().phase.is_terminal());
        let trace = assert_replay(&rules, &context, &actions, &observed);
        branch_digests.push(trace.steps.last().unwrap().state_digest.clone());
        assert_eq!(root_digest, state_digest(root.snapshot()));
        assert_eq!(
            root_observation,
            observe_actor(&root, context.deal(), Seat::Utg).unwrap()
        );
    }
    assert_ne!(branch_digests[0], branch_digests[1]);
    assert_ne!(branch_digests[1], branch_digests[2]);
    assert_ne!(branch_digests[0], branch_digests[2]);
    println!(
        "IMMUTABLE_BRANCH_REPLAY={}",
        json!({"root_digest": root_digest, "branch_digests": branch_digests})
    );
}
