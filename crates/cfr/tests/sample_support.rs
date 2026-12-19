use rinnegan_cards::{Stream, StreamDomain};
use rinnegan_cfr::{
    CfrError, Profile,
    delta::{Delta, Regrets},
    kuhn,
    sample::{
        Choice, DrawKind, DrawSource, ScriptedDraws, SeededDraws, choose_weighted, sample_pass,
    },
    three_seat,
    trace::{R0, replay},
};

#[test]
fn half_open_draws_skip_zero_mass_and_validate_rows() {
    assert_eq!(choose_weighted(&[0.0, 0.25, 0.75], 0.0).unwrap(), 1);
    assert_eq!(choose_weighted(&[0.0, 0.25, 0.75], 0.25).unwrap(), 2);
    assert_eq!(choose_weighted(&[1.0, 0.0], 0.999_999).unwrap(), 0);
    assert_eq!(
        choose_weighted(&[1.0 - 5e-13, 0.0], 1.0 - 1e-14).unwrap(),
        0
    );
    assert!(choose_weighted(&[0.5, 0.5], 1.0).is_err());
    assert!(choose_weighted(&[0.5, 0.5], -0.01).is_err());
    assert!(choose_weighted(&[0.5, 0.5], f64::NAN).is_err());
    assert!(choose_weighted(&[f64::NAN, 1.0], 0.0).is_err());
    assert!(choose_weighted(&[0.0, 0.0], 0.0).is_err());
    assert!(choose_weighted(&[-0.1, 1.1], 0.0).is_err());
    assert!(choose_weighted(&[0.1, 0.1], 0.0).is_err());
}

#[test]
fn deterministic_rows_consume_one_opponent_word() {
    let seed = 113;
    let pass = 7;
    let mut source = SeededDraws::new(seed, pass);
    let mut reference = Stream::new(seed, pass, StreamDomain::Opponent);
    // The independently seeded opponent cursor is unchanged by the chance draw.
    assert!(source.draw(DrawKind::Deal, &[0.5, 0.5]).is_ok());
    let first = source.draw(DrawKind::Opponent, &[0.0, 1.0]).unwrap();
    let second = source.draw(DrawKind::Opponent, &[0.25, 0.75]).unwrap();
    assert_eq!(first.index, 1);
    assert_eq!(first.unit53, Some(reference.next_u64() >> 11));
    assert_eq!(second.unit53, Some(reference.next_u64() >> 11));
}

#[test]
fn invalid_rows_leave_seeded_and_scripted_cursors_untouched() {
    let invalid_rows: &[&[f64]] = &[&[], &[0.0], &[f64::NAN], &[0.1, 0.1]];
    let mut source = SeededDraws::new(73, 9);
    let mut reference = SeededDraws::new(73, 9);
    let mut script = ScriptedDraws::new(&[1]);
    for invalid in invalid_rows {
        for kind in [DrawKind::Deal, DrawKind::Opponent] {
            assert!(source.draw(kind, invalid).is_err());
            assert!(script.draw(kind, invalid).is_err());
        }
    }

    // A nonuniform valid row exposes the exact first RNG word in both domains.
    for kind in [DrawKind::Deal, DrawKind::Opponent] {
        assert_eq!(
            source.draw(kind, &[0.25, 0.75]).unwrap(),
            reference.draw(kind, &[0.25, 0.75]).unwrap()
        );
    }

    // An invalid zero-mass scripted choice also leaves the cursor unchanged.
    assert!(script.draw(DrawKind::Opponent, &[1.0, 0.0]).is_err());
    assert_eq!(
        script
            .draw(DrawKind::Opponent, &[0.25, 0.75])
            .unwrap()
            .index,
        1
    );
    script.finish().unwrap();
}

struct InvalidSource;

impl DrawSource for InvalidSource {
    fn draw(&mut self, _kind: DrawKind, _probabilities: &[f64]) -> Result<Choice, CfrError> {
        Ok(Choice {
            index: usize::MAX,
            unit53: None,
        })
    }
}

#[test]
fn invalid_sources_and_cross_domain_updates_fail_atomically() {
    let game = kuhn::game().unwrap();
    let profile = Profile::uniform(&game);
    assert!(sample_pass(&game, &profile, 1, &mut InvalidSource).is_err());
    assert!(sample_pass(&game, &profile, 2, &mut SeededDraws::new(1, 0)).is_err());

    let mut short = ScriptedDraws::new(&[0]);
    assert!(sample_pass(&game, &profile, 1, &mut short).is_err());
    let mut extra = ScriptedDraws::new(&[0, 0, 0, 0, 0, 0, 0, 0]);
    assert!(sample_pass(&game, &profile, 1, &mut extra).is_err());

    let mut regrets = Regrets::new(&game);
    let mut prior = Delta::zero(&game).rows().to_vec();
    let last = prior.len() - 1;
    prior[last][0] = f64::MAX;
    regrets
        .commit(&game, &Delta::from_rows(&game, prior.clone()).unwrap())
        .unwrap();

    let mut update = Delta::zero(&game).rows().to_vec();
    update[0][0] = 3.0;
    update[last][0] = f64::MAX;
    assert!(
        regrets
            .commit(&game, &Delta::from_rows(&game, update).unwrap())
            .is_err()
    );
    assert_eq!(regrets.rows(), prior);

    let mut nonfinite = Delta::zero(&game).rows().to_vec();
    nonfinite[0][0] = f64::NAN;
    assert!(Delta::from_rows(&game, nonfinite).is_err());
    assert!(Delta::from_rows(&game, Vec::new()).is_err());

    let three = three_seat::game().unwrap();
    assert!(regrets.commit(&game, &Delta::zero(&three)).is_err());
    assert_eq!(regrets.rows(), prior);
    assert!(sample_pass(&three, &profile, 0, &mut SeededDraws::new(1, 0)).is_err());
}

#[test]
fn replay_reports_the_first_divergent_pass_information_set_and_action() {
    let game = kuhn::game().unwrap();
    let seed = 31;
    let mut r0 = R0::new(&game, seed);
    let mut records: Vec<_> = (0..4).map(|_| r0.advance(&game).unwrap()).collect();
    let mut tampered = records[2].sample.delta.rows().to_vec();
    tampered[0][1] += 1.0;
    records[2].sample.delta = Delta::from_rows(&game, tampered).unwrap();
    let message = replay(&game, seed, &records).err().unwrap().to_string();
    assert!(message.contains("pass 2"), "{message}");
    assert!(message.contains("information set"), "{message}");
    assert!(
        message.contains("action") && message.contains("index 1"),
        "{message}"
    );

    let three = three_seat::game().unwrap();
    let mut failed = R0::new(&game, seed);
    assert!(failed.advance(&three).is_err());
    assert_eq!(failed.next_pass(), 0);
    assert_eq!(failed.regrets(), Delta::zero(&game).rows());
}
