use std::{fs, path::PathBuf, process::Command};

use rinnegan_cli::{config::resolve_config, limits::HostLimits};
use tempfile::TempDir;

const GIB: u64 = 1 << 30;
const LOCAL12: &str = include_str!("../../../configs/local12.toml");
const MICRO: &str = include_str!("../../../configs/micro.toml");
const RULES: &str = include_str!("../../../configs/rules/sixmax-v1.toml");

fn host() -> HostLimits {
    HostLimits::new(64 * GIB, 64 * GIB)
}

fn fixture(content: &str) -> (TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let configs = directory.path().join("configs");
    let rules_dir = configs.join("rules");
    fs::create_dir_all(&rules_dir).unwrap();
    fs::write(rules_dir.join("sixmax-v1.toml"), RULES).unwrap();
    let path = configs.join("profile.toml");
    fs::write(&path, content).unwrap();
    (directory, path)
}

#[test]
fn budget_sum() {
    let (_directory, path) = fixture(LOCAL12);
    let spec = resolve_config(&path, &host()).unwrap();
    let ledger = spec.ledger();
    assert_eq!(ledger.internal_bytes, 40 * GIB);
    assert_eq!(ledger.environment_bytes, 48 * GIB);
    assert_eq!(ledger.reserved_bytes, 40 * GIB);
    let r = &ledger.reservations;
    assert_eq!(
        [
            r.payload_bytes,
            r.index_bytes,
            r.history_bytes,
            r.average_bytes,
            r.cards_bytes,
            r.workers_bytes,
            r.merge_bytes,
            r.other_bytes
        ],
        [16, 10, 4, 2, 2, 2, 2, 2].map(|n| n * GIB)
    );
    assert_eq!(spec.schedule().epochs, 1042);
    assert_eq!(spec.schedule().passes_per_seat, 16672);
    assert_eq!(spec.schedule().passes_by_seat, [16672; 6]);
    assert_eq!(spec.schedule().scheduled_checkpoints, 4);
    println!("resolved_local12={}", serde_json::to_string(&spec).unwrap());

    let (_directory, path) = fixture(MICRO);
    let spec = resolve_config(&path, &host()).unwrap();
    assert_eq!(spec.ledger().internal_bytes, 64 * (1 << 20));
    assert_eq!(spec.ledger().environment_bytes, 128 * (1 << 20));
    assert_eq!(spec.ledger().reserved_bytes, 64 * (1 << 20));
    assert_eq!(spec.schedule().epochs, 2);
    println!("resolved_micro={}", serde_json::to_string(&spec).unwrap());
}

#[test]
fn bad_budget() {
    let local = LOCAL12.replace("run_root = \"../runs\"", "run_root = \"runs\"");
    let bad = local.replace("index_gib = 10", "index_gib = 11");
    let (directory, path) = fixture(&bad);
    let output_path = path.parent().unwrap().join("runs");
    let error = resolve_config(&path, &host()).unwrap_err();
    assert_eq!(error.exit_code(), 2);
    assert_eq!(error.code(), "CONFIG");
    assert!(!output_path.exists());
    println!("bad_budget={} {}", error.exit_code(), error);

    let result = Command::new(env!("CARGO_BIN_EXE_rinnegan"))
        .args(["doctor", "--config"])
        .arg(&path)
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&result.stderr).contains("reservation"));
    assert!(!output_path.exists());

    fs::write(&path, &local).unwrap();
    let error = resolve_config(&path, &HostLimits::new(64 * GIB, 47 * GIB)).unwrap_err();
    assert_eq!(error.exit_code(), 3);
    assert_eq!(error.code(), "HOST_LIMIT");
    assert!(!output_path.exists());
    println!("host_environment={} {}", error.exit_code(), error);
    let error = resolve_config(&path, &HostLimits::new(39 * GIB, 64 * GIB)).unwrap_err();
    assert_eq!(error.exit_code(), 3);
    assert!(!output_path.exists());
    println!("host_process={} {}", error.exit_code(), error);

    for (name, invalid) in [
        (
            "unknown_nested",
            local.replace("players = 6", "players = 6\nextra = 6"),
        ),
        (
            "duplicate",
            local.replace("players = 6", "players = 6\nplayers = 6"),
        ),
        (
            "overflow",
            local.replace("payload_gib = 16", "payload_gib = 9223372036854775807"),
        ),
        ("workers_zero", local.replace("workers = 16", "workers = 0")),
        (
            "shards_not_power_of_two",
            local.replace("shards = 256", "shards = 255"),
        ),
        (
            "incomplete_r1",
            local.replace("epoch_passes = 96", "epoch_passes = 95"),
        ),
        (
            "nondivisible",
            local.replace("stop_after_passes = 100032", "stop_after_passes = 100033"),
        ),
        (
            "bad_blind",
            local.replace("small_blind = 50", "small_blind = 51"),
        ),
        (
            "bad_buckets",
            local.replace("buckets = [12, 12, 12]", "buckets = [12, 12, 24]"),
        ),
        (
            "unknown_memory",
            LOCAL12.replace("index_gib = 10", "index_gib = 10\nunknown = 3"),
        ),
    ] {
        fs::write(&path, invalid).unwrap();
        let error = resolve_config(&path, &host()).unwrap_err();
        assert_eq!(error.exit_code(), 2, "{name}");
        assert!(!output_path.exists(), "{name}");
        println!("{name}={} {}", error.exit_code(), error);
    }
}

#[test]
fn semantic_hash() {
    let (_directory, path) = fixture(LOCAL12);
    let first = resolve_config(&path, &host()).unwrap();
    let reconfigured = LOCAL12
        .replace(
            "seed = 17\nprofile = \"local12\"",
            "profile = \"local12\"\nseed = 17",
        )
        .replace(
            "run_root = \"../runs\"",
            "run_root = \"different/log/directory\"",
        );
    fs::write(&path, reconfigured).unwrap();
    let reordered = resolve_config(&path, &host()).unwrap();
    assert_ne!(first.input_digest(), reordered.input_digest());
    assert_eq!(
        first.experiment_fingerprint(),
        reordered.experiment_fingerprint()
    );
    assert_eq!(first.canonical_bytes(), reordered.canonical_bytes());
    assert_eq!(
        first.experiment_fingerprint(),
        blake3::hash(&first.canonical_bytes()).to_hex().as_str()
    );
    assert_eq!(
        first.experiment_fingerprint(),
        "6a7f0b78bfe91dbd21939209445754a29370effc8e208175762c4d77b196cccd"
    );

    println!(
        "canonical_schema_1={}",
        first
            .canonical_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join("")
    );
    println!("local12_semantic_hash={}", first.experiment_fingerprint());
    println!("local12_source_hash={}", first.input_digest());
    println!("reordered_source_hash={}", reordered.input_digest());
    fs::write(&path, LOCAL12.replace("M-small-v1", "M-large-v1")).unwrap();
    assert_eq!(resolve_config(&path, &host()).unwrap_err().exit_code(), 2);

    fs::write(&path, LOCAL12.replace("seed = 17", "seed = 18")).unwrap();
    assert_ne!(
        first.experiment_fingerprint(),
        resolve_config(&path, &host())
            .unwrap()
            .experiment_fingerprint()
    );
}
