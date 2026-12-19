use rinnegan_abstraction::{DecisionMenu, Fraction, FractionError, MenuError, MenuId};
use rinnegan_cards::{Card, deal};
use rinnegan_game::{
    Action, Chips, HandContext, PublicEvent, PublicState, RawRules, RoundFixture, Seat, Street,
    ValidatedRules, apply, legal_actions, reveal_next,
};
use serde_json::{Value, json};

const MENUS: [MenuId; 2] = [MenuId::SmallV1, MenuId::WideV1];

fn rules() -> ValidatedRules {
    toml::from_str::<RawRules>(include_str!("../../../configs/rules/sixmax-v1.toml"))
        .unwrap()
        .validate()
        .unwrap()
}

fn amounts(values: [u64; 6]) -> [Chips; 6] {
    values.map(Chips::new)
}

fn raise(total: u64) -> Action {
    Action::RaiseTo(Chips::new(total))
}

fn checked(menu: &DecisionMenu, state: &PublicState, actor: Seat) {
    let descriptor = legal_actions(state, actor).unwrap();
    let before = state.clone();
    for &action in menu.actions() {
        assert!(descriptor.contains(action));
        let next = apply(state, actor, action).unwrap();
        assert_eq!(*state, before, "checking candidates changed parent");
        assert!(matches!(
            next.snapshot().history.get(before.snapshot().history.len()),
            Some(PublicEvent::Action(event)) if event.actor == actor && event.action == action
        ));
    }
}

fn row(menu: MenuId, state: &PublicState, actor: Seat, expected: &[Action]) -> Value {
    let generated = menu.generate(state, actor).unwrap();
    assert_eq!(&generated, &menu.generate(state, actor).unwrap());
    assert_eq!(generated.actions(), expected);
    checked(&generated, state, actor);
    let diagnostics = generated.diagnostics();
    json!({
        "menu": menu.name(),
        "street": state.snapshot().street,
        "actor": actor,
        "pot": state.snapshot().pot,
        "actions": generated.actions(),
        "nominal_totals": diagnostics.nominal_totals,
        "below_minimum": diagnostics.below_minimum,
        "above_maximum": diagnostics.above_maximum,
        "duplicates": diagnostics.duplicates,
        "forced": generated.is_forced(),
        "width": generated.actions().len(),
    })
}

#[test]
fn half_pot() {
    let amounts = Fraction::HALF
        .raise_amounts(Chips::new(750), Chips::new(50), Chips::new(250))
        .unwrap();
    assert_eq!(amounts.call, Chips::new(200));
    assert_eq!(amounts.after_call, Chips::new(950));
    assert_eq!(amounts.increment, Chips::new(475));
    assert_eq!(amounts.raise_to, Chips::new(725));
    assert_eq!(amounts.transfer, Chips::new(675));

    let rounded = Fraction::THREE_QUARTERS
        .raise_amounts(Chips::new(400), Chips::ZERO, Chips::new(250))
        .unwrap();
    assert_eq!(rounded.increment, Chips::new(488));
    assert_eq!(rounded.raise_to, Chips::new(738));
    assert_eq!(Fraction::new(2, 4), Ok(Fraction::HALF));
    assert_eq!(Fraction::new(0, 1), Err(FractionError::InvalidFraction));
    assert_eq!(Fraction::new(1, 0), Err(FractionError::InvalidFraction));

    for (fraction, pot, paid, price) in [
        (Fraction::HALF, 0, 1, 0),                      // call underflow
        (Fraction::HALF, u64::MAX, 0, 1),               // after-call overflow
        (Fraction::HALF, u64::MAX, 0, 0),               // doubling overflow
        (Fraction::POT, 1, u64::MAX, u64::MAX),         // raise total overflow
        (Fraction::new(u64::MAX, 1).unwrap(), 1, 0, 0), // numerator overflow
        (Fraction::new(1, u64::MAX).unwrap(), 0, 0, 0), // denominator overflow
        (Fraction::HALF, u64::MAX / 2, 0, 0),           // rounding addition overflow
    ] {
        assert_eq!(
            fraction.raise_amounts(Chips::new(pot), Chips::new(paid), Chips::new(price)),
            Err(FractionError::Arithmetic),
        );
    }
    // Chips uses u64, so an exactly representable maximum total is retained.
    assert_eq!(
        Fraction::POT
            .raise_amounts(Chips::ZERO, Chips::new(u64::MAX), Chips::new(u64::MAX))
            .unwrap()
            .raise_to,
        Chips::new(u64::MAX),
    );
}

fn short_open(stack: u64) -> PublicState {
    PublicState::from_round_fixture(
        &rules(),
        RoundFixture {
            street: Street::Preflop,
            actor: Seat::Utg,
            board: vec![],
            stacks: amounts([10_000, 9950, 9900, stack, 10_000, 10_000]),
            commitments: amounts([0, 50, 100, 10_000 - stack, 0, 0]),
            street_paid: amounts([0, 50, 100, 0, 0, 0]),
            active: [true; 6],
            price: Chips::new(100),
            last_full_increment: Chips::new(100),
            pending: [true; 6],
            last_acted_price: [None; 6],
        },
    )
    .unwrap()
}

#[test]
fn jam_alias() {
    for menu in MENUS {
        let state = short_open(250);
        let generated = menu.generate_with_stage(&state, Seat::Utg, 0).unwrap();
        assert_eq!(
            generated.actions(),
            [Action::Fold, Action::Call, raise(250)]
        );
        assert_eq!(generated.diagnostics().duplicates, 1);
        assert_eq!(
            generated.diagnostics().above_maximum,
            u8::from(menu == MenuId::WideV1)
        );
        checked(&generated, &state, Seat::Utg);

        let state = short_open(150);
        let generated = menu.generate_with_stage(&state, Seat::Utg, 0).unwrap();
        assert_eq!(
            generated.actions(),
            [Action::Fold, Action::Call, raise(150)]
        );
        checked(&generated, &state, Seat::Utg);
        assert!(legal_actions(&state, Seat::Utg).unwrap().can_short_all_in);
        let next = apply(&state, Seat::Utg, raise(150)).unwrap();
        let other = menu.generate(&next, Seat::Hj).unwrap();
        assert_eq!(
            other.diagnostics().nominal_totals[0].unwrap(),
            if menu == MenuId::SmallV1 {
                Fraction::POT
            } else {
                Fraction::THREE_QUARTERS
            }
            .raise_amounts(next.snapshot().pot, Chips::ZERO, Chips::new(150))
            .unwrap()
            .raise_to
        );
        // A maximum below the current price is an all-in call, never a raise.
        let state = short_open(80);
        let generated = menu.generate(&state, Seat::Utg).unwrap();
        assert_eq!(generated.actions(), [Action::Fold, Action::Call]);
        checked(&generated, &state, Seat::Utg);
        let next = apply(&state, Seat::Utg, Action::Call).unwrap();
        assert_eq!(next.snapshot().stacks[Seat::Utg.index()], Chips::ZERO);
    }
}

#[test]
fn cap() {
    let context = HandContext::new("phase08-demo", deal(17, 0)).unwrap();
    let initial = PublicState::with_context(&rules(), &context).unwrap();
    let opened = apply(&initial, Seat::Utg, raise(250)).unwrap();
    let reraised = apply(&opened, Seat::Hj, raise(900)).unwrap();
    let mut called = opened.clone();
    for actor in [Seat::Hj, Seat::Co, Seat::Btn, Seat::Sb] {
        called = apply(&called, actor, Action::Fold).unwrap();
    }
    called = apply(&called, Seat::Bb, Action::Call).unwrap();
    assert!(matches!(
        MenuId::SmallV1.generate(&called, Seat::Bb),
        Err(MenuError::Exact(_)),
    ));
    let flop = reveal_next(&called, &context).unwrap();
    let turn = reveal_next(
        &apply(
            &apply(&flop, Seat::Bb, Action::Check).unwrap(),
            Seat::Utg,
            Action::Check,
        )
        .unwrap(),
        &context,
    )
    .unwrap();
    let river = reveal_next(
        &apply(
            &apply(&turn, Seat::Bb, Action::Check).unwrap(),
            Seat::Utg,
            Action::Check,
        )
        .unwrap(),
        &context,
    )
    .unwrap();
    let small_pot = PublicState::from_round_fixture(
        &rules(),
        RoundFixture {
            street: Street::Flop,
            actor: Seat::Sb,
            board: [26, 42, 34].map(|id| Card::try_from(id).unwrap()).to_vec(),
            stacks: amounts([10_000, 9950, 9900, 10_000, 10_000, 10_000]),
            commitments: amounts([0, 50, 100, 0, 0, 0]),
            street_paid: amounts([0; 6]),
            active: [true; 6],
            price: Chips::ZERO,
            last_full_increment: Chips::new(100),
            pending: [true; 6],
            last_acted_price: [None; 6],
        },
    )
    .unwrap();
    let mut receipt = Vec::new();
    for (menu, initial_expected, open_expected, cap_expected, flop_expected) in [
        (
            MenuId::SmallV1,
            vec![Action::Fold, Action::Call, raise(250), raise(10_000)],
            vec![Action::Fold, Action::Call, raise(900), raise(10_000)],
            vec![Action::Fold, Action::Call, raise(10_000)],
            vec![Action::Check, raise(275), raise(9750)],
        ),
        (
            MenuId::WideV1,
            vec![
                Action::Fold,
                Action::Call,
                raise(250),
                raise(300),
                raise(10_000),
            ],
            vec![
                Action::Fold,
                Action::Call,
                raise(738),
                raise(900),
                raise(10_000),
            ],
            vec![Action::Fold, Action::Call, raise(3100), raise(10_000)],
            vec![Action::Check, raise(275), raise(550), raise(9750)],
        ),
    ] {
        receipt.push(row(menu, &initial, Seat::Utg, &initial_expected));
        receipt.push(row(menu, &opened, Seat::Hj, &open_expected));
        receipt.push(row(menu, &reraised, Seat::Co, &cap_expected));
        receipt.push(row(menu, &flop, Seat::Bb, &flop_expected));
        receipt.push(row(menu, &turn, Seat::Bb, &flop_expected));
        receipt.push(row(menu, &river, Seat::Bb, &flop_expected));
        receipt.push(row(
            menu,
            &short_open(250),
            Seat::Utg,
            &[Action::Fold, Action::Call, raise(250)],
        ));
        receipt.push(row(
            menu,
            &short_open(150),
            Seat::Utg,
            &[Action::Fold, Action::Call, raise(150)],
        ));
        let undersized = menu.generate(&small_pot, Seat::Sb).unwrap();
        assert_eq!(undersized.diagnostics().below_minimum, 1);
        let small_expected: &[Action] = if menu == MenuId::SmallV1 {
            &[Action::Check, raise(9950)]
        } else {
            &[Action::Check, raise(150), raise(9950)]
        };
        receipt.push(row(menu, &small_pot, Seat::Sb, small_expected));
        let final_preflop = apply(&reraised, Seat::Co, raise(3100)).unwrap();
        receipt.push(row(
            menu,
            &final_preflop,
            Seat::Btn,
            &[Action::Fold, Action::Call, raise(10_000)],
        ));
        let first = apply(&flop, Seat::Bb, raise(275)).unwrap();
        let second = menu.generate(&first, Seat::Utg).unwrap();
        // Pot 825 + call 275 + price 275 = 1375 total.
        assert_eq!(
            second.actions(),
            [Action::Fold, Action::Call, raise(1375), raise(9750)]
        );
        receipt.push(row(menu, &first, Seat::Utg, second.actions()));
        let third = apply(&first, Seat::Utg, raise(1375)).unwrap();
        receipt.push(row(
            menu,
            &third,
            Seat::Bb,
            &[Action::Fold, Action::Call, raise(9750)],
        ));

        // Fold/call sequences do not consume the preflop opening.
        let mut limped = initial.clone();
        for actor in [Seat::Utg, Seat::Hj, Seat::Co, Seat::Btn] {
            limped = apply(&limped, actor, Action::Call).unwrap();
        }
        let sb = menu.generate(&limped, Seat::Sb).unwrap();
        assert!(sb.actions().contains(&raise(250)));
        checked(&sb, &limped, Seat::Sb);
        let raised = apply(&limped, Seat::Sb, raise(250)).unwrap();
        assert!(matches!(raised.snapshot().history.last(),
            Some(PublicEvent::Action(event)) if event.transfer == Chips::new(200)));
        limped = apply(&limped, Seat::Sb, Action::Call).unwrap();
        let bb = menu.generate(&limped, Seat::Bb).unwrap();
        assert!(bb.actions().contains(&raise(250)));
        checked(&bb, &limped, Seat::Bb);
        let raised = apply(&limped, Seat::Bb, raise(250)).unwrap();
        assert!(matches!(raised.snapshot().history.last(),
            Some(PublicEvent::Action(event)) if event.transfer == Chips::new(150)));
    }
    assert!(
        legal_actions(&reraised, Seat::Co)
            .unwrap()
            .contains(raise(3100))
    );
    assert!(apply(&reraised, Seat::Co, raise(3100)).is_ok());
    assert!(
        !MenuId::SmallV1
            .generate(&reraised, Seat::Co)
            .unwrap()
            .actions()
            .contains(&raise(3100))
    );

    let small = MenuId::SmallV1.digest();
    let wide = MenuId::WideV1.digest();
    assert_eq!(
        small.to_string(),
        "b39c8db4ccf6f4bbd42a30a4d178a4709f206137d7814aed825918200ac811d1"
    );
    assert_eq!(
        wide.to_string(),
        "b7a1be8f1fa066d93559e8145bffc62b55961540e502471e7110c114e6e25320"
    );
    assert_ne!(small, wide);
    let menu = MenuId::SmallV1.generate(&initial, Seat::Utg).unwrap();
    assert!(matches!(
        menu.resolve(wide, usize::MAX),
        Err(MenuError::DigestMismatch { .. })
    ));
    assert!(matches!(
        menu.resolve(small, usize::MAX),
        Err(MenuError::InvalidOrdinal { .. })
    ));
    assert_eq!(menu.resolve(small, 2).unwrap(), raise(250));
    assert!(MenuId::SmallV1.generate(&initial, Seat::Bb).is_err());
    let counts = MENUS.map(|menu| {
        let rows: Vec<_> = receipt.iter().filter(|row| row["menu"] == menu.name()).collect();
        let streets = ["preflop", "flop", "turn", "river"].map(|street| {
            let matching: Vec<_> = rows.iter().filter(|row| row["street"] == street).collect();
            json!({
                "street":street,
                "decision_nodes":matching.iter().filter(|row| row["forced"] == false).count(),
                "forced_nodes":matching.iter().filter(|row| row["forced"] == true).count(),
                "maximum_width":matching.iter().map(|row| row["width"].as_u64().unwrap()).max().unwrap_or(0),
                "below_minimum":matching.iter().map(|row| row["below_minimum"].as_u64().unwrap()).sum::<u64>(),
                "above_maximum":matching.iter().map(|row| row["above_maximum"].as_u64().unwrap()).sum::<u64>(),
                "duplicates":matching.iter().map(|row| row["duplicates"].as_u64().unwrap()).sum::<u64>(),
                "candidates":matching.iter().map(|row| row["nominal_totals"].as_array().unwrap().iter().filter(|total| !total.is_null()).count()).sum::<usize>(),
            })
        });
        json!({"menu":menu.name(),"digest":menu.digest().to_string(),"streets":streets})
    });
    println!("PHASE08_MENU={}", json!({"summary":counts,"rows":receipt}));
}

#[test]
fn locked_reopening() {
    let stacks = [10_000, 10_000, 40, 10_000, 10_000, 10_000];
    let fixture = PublicState::from_round_fixture(
        &rules(),
        RoundFixture {
            street: Street::Flop,
            actor: Seat::Sb,
            board: [26, 42, 34].map(|id| Card::try_from(id).unwrap()).to_vec(),
            stacks: amounts(stacks),
            commitments: amounts(stacks.map(|stack| 10_000 - stack)),
            street_paid: amounts([0; 6]),
            active: [true; 6],
            price: Chips::ZERO,
            last_full_increment: Chips::new(100),
            pending: [true; 6],
            last_acted_price: [None; 6],
        },
    )
    .unwrap();
    let mut state = apply(&fixture, Seat::Sb, Action::Check).unwrap();
    state = apply(&state, Seat::Bb, raise(40)).unwrap();
    for actor in [Seat::Utg, Seat::Hj] {
        state = apply(&state, actor, Action::Call).unwrap();
    }
    for actor in [Seat::Co, Seat::Btn] {
        state = apply(&state, actor, Action::Fold).unwrap();
    }
    assert!(!legal_actions(&state, Seat::Sb).unwrap().reopen);
    for menu in MENUS {
        let generated = menu.generate(&state, Seat::Sb).unwrap();
        assert_eq!(generated.actions(), [Action::Fold, Action::Call]);
        checked(&generated, &state, Seat::Sb);
    }
}
