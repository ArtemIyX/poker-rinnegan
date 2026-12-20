use std::collections::BTreeMap;

use rinnegan_cli::{
    forecast::{Resource, Sample, forecast},
    report::{
        CycleCause, CycleSample, PILOT_EPOCHS, PILOT_PASSES, PILOT_SAVES, PilotReceipt,
        VerifiedSave, cycle_growth as measure_cycle, verify_pilot,
    },
};
use serde_json::json;

#[test]
fn pilot_receipt() {
    let live_digest = "ab".repeat(32);
    let saves = PILOT_SAVES
        .into_iter()
        .map(|next_pass| VerifiedSave {
            next_pass,
            trainer_generation: next_pass / 96,
            logical_digest: live_digest.clone(),
            verified: true,
        })
        .collect();
    let receipt = PilotReceipt {
        next_pass: PILOT_PASSES,
        committed_epochs: PILOT_EPOCHS,
        seat_passes: [16_672; 6],
        completed_passes: PILOT_PASSES,
        missing_passes: 0,
        duplicate_passes: 0,
        dropped_updates: 0,
        live_digest: live_digest.clone(),
        restored_digest: live_digest,
        read_only_restore: true,
        saves,
    };
    verify_pilot(&receipt).unwrap();
    let mut invalid = receipt.clone();
    invalid.seat_passes[0] -= 1;
    assert!(verify_pilot(&invalid).is_err());
    let mut invalid = receipt.clone();
    invalid.saves.pop();
    assert!(verify_pilot(&invalid).is_err());
    let mut invalid = receipt.clone();
    invalid.saves[2].verified = false;
    assert!(verify_pilot(&invalid).is_err());
    let mut invalid = receipt.clone();
    invalid.dropped_updates = 1;
    assert!(verify_pilot(&invalid).is_err());
    let mut invalid = receipt.clone();
    invalid.restored_digest = "ef".repeat(32);
    assert!(verify_pilot(&invalid).is_err());
    println!(
        "PHASE18_PILOT_RECEIPT={}",
        json!({
            "synthetic": true, "passes": receipt.next_pass, "per_seat": receipt.seat_passes,
            "epochs": receipt.committed_epochs, "save_boundaries": PILOT_SAVES,
            "corruption_refusals": 5
        })
    );
}

fn sample(pass: u64, shard_rows: u64) -> Sample {
    Sample {
        next_pass: pass,
        resources: BTreeMap::from([
            (
                "shard-00".into(),
                Resource {
                    used: shard_rows,
                    limit: 1_000,
                },
            ),
            (
                "aggregate-memory".into(),
                Resource {
                    used: 100,
                    limit: 100_000,
                },
            ),
        ]),
    }
}

#[test]
fn slope_stop() {
    let measured = [sample(0, 810), sample(96, 900)];
    // 100 remaining rows; 90 projected before margin; need 108.
    let refusal = forecast(&measured, 96, 96).unwrap();
    assert!(!refusal.admitted);
    assert_eq!(refusal.safe_passes, 0);
    assert_eq!(refusal.limiting_resource.as_deref(), Some("shard-00"));
    assert_eq!(refusal.resources["shard-00"].projected, 1008);
    assert_eq!(refusal.resources["aggregate-memory"].projected, 100);
    let partial = [
        sample(0, 810),
        Sample {
            next_pass: 96,
            resources: BTreeMap::from([(
                "aggregate-memory".into(),
                Resource {
                    used: 100,
                    limit: 100_000,
                },
            )]),
        },
    ];
    assert!(forecast(&partial, 96, 96).is_err());
    assert!(forecast(&measured[..1], 96, 96).is_err());
    let measured = [
        Sample {
            next_pass: 100_032,
            resources: BTreeMap::from([(
                "prefixes".into(),
                Resource {
                    used: 160_000,
                    limit: 320_000,
                },
            )]),
        },
        Sample {
            next_pass: 200_064,
            resources: BTreeMap::from([(
                "prefixes".into(),
                Resource {
                    used: 210_016,
                    limit: 320_016,
                },
            )]),
        },
    ];
    // Replace both with identical physical capacity; a half-prefix/pass
    // slope and 110,000 remaining give exactly 183,264 complete passes.
    let mut measured = measured;
    measured[0].resources.get_mut("prefixes").unwrap().limit = 320_016;
    let prefix = forecast(&measured, 200_064, 96).unwrap();
    assert!(!prefix.admitted);
    assert_eq!(prefix.safe_passes, 183_264);
    println!(
        "PHASE18_SLOPE_STOP={}",
        json!({
            "one_shard_projected":refusal.resources["shard-00"].projected,
            "one_shard_limit":1000, "safe_prefix_passes":prefix.safe_passes,
            "missing_measurement_refused":true
        })
    );
}

#[test]
fn cycle_growth() {
    let before = CycleSample {
        traversal_nanos: 1000,
        reduction_nanos: 50,
        commit_nanos: 25,
        checkpoint_nanos: 100,
        verification_nanos: 20,
        other_nanos: 5,
    };
    let after = CycleSample {
        checkpoint_nanos: 500,
        ..before
    };
    let receipt = measure_cycle(before, after);
    assert_eq!(receipt.cause, CycleCause::Persistence);
    assert_eq!(receipt.before, before);
    assert_eq!(receipt.after, after);
    assert_eq!(receipt.after_total_nanos - receipt.before_total_nanos, 400);
    assert_eq!(measure_cycle(before, before).cause, CycleCause::NoGrowth);
    assert_eq!(
        measure_cycle(
            before,
            CycleSample {
                traversal_nanos: 2000,
                ..before
            }
        )
        .cause,
        CycleCause::Traversal
    );
    println!(
        "PHASE18_CYCLE_GROWTH={}",
        serde_json::to_string(&receipt).unwrap()
    );
}
