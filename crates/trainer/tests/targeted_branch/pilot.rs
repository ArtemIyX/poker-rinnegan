use rinnegan_arena::targeted_evaluation::{
    DecisionEvidence, HandCoverage, Interval, equal_work as matched, paired_coverage_interval,
    verdict,
};

#[test]
fn equal_work() {
    assert!(matched(10_000, 10_100));
    assert!(matched(10_000, 9_900));
    assert!(!matched(10_000, 10_101));
    assert!(!matched(0, 0));
    assert!(matched(u64::MAX, u64::MAX));
}

#[test]
fn coverage_verdict() {
    let mut evidence = DecisionEvidence {
        trigger_pass: true,
        checks_pass: true,
        equal_work: true,
        interval: Some(Interval {
            estimate_pp: 4.0,
            lower_pp: 3.0,
            upper_pp: 5.0,
        }),
        nonpassive_gain_pp: [Some(1.0); 2],
        street_gain_pp: [Some(0.0), Some(4.0)],
        safety_groups: 256,
        safety_hands: 3072,
        safety_upper: Some(0.0),
    };
    assert_eq!(verdict(&evidence), "recommend_confirmation");
    evidence.interval.as_mut().unwrap().lower_pp = 2.0;
    assert_eq!(verdict(&evidence), "do_not_advance");
    evidence.interval.as_mut().unwrap().lower_pp = 3.0;
    evidence.nonpassive_gain_pp[0] = Some(0.0);
    assert_eq!(verdict(&evidence), "do_not_advance");
    evidence.nonpassive_gain_pp[0] = Some(1.0);
    evidence.street_gain_pp[0] = None;
    assert_eq!(verdict(&evidence), "defer_incomplete");
    evidence.street_gain_pp[0] = Some(-0.1);
    assert_eq!(verdict(&evidence), "do_not_advance");
    evidence.safety_upper = Some(-0.001);
    assert_eq!(verdict(&evidence), "reject_safety");
    evidence.trigger_pass = false;
    assert_eq!(verdict(&evidence), "defer_trigger");
}

#[test]
fn paired_hand_bootstrap() {
    let hand = HandCoverage {
        eligible: 10,
        control_exact: 1,
        treatment_exact: 2,
    };
    let strata = vec![vec![hand; 256]; 8];
    let interval = paired_coverage_interval(&strata).unwrap();
    assert_eq!(interval.estimate_pp, 10.0);
    assert_eq!(interval.lower_pp, 10.0);
    assert_eq!(interval.upper_pp, 10.0);
    assert!(paired_coverage_interval(&vec![vec![HandCoverage::default(); 256]; 8]).is_none());
}
