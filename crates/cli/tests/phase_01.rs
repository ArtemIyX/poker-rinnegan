use std::{fs, path::PathBuf, process::Command};

use rinnegan_abstraction::MenuId;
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
    assert_eq!(spec.menu_digest(), MenuId::SmallV1.digest().to_string());
    println!("resolved_local12={}", serde_json::to_string(&spec).unwrap());

    let (_directory, path) = fixture(MICRO);
    let spec = resolve_config(&path, &host()).unwrap();
    assert_eq!(spec.ledger().internal_bytes, 64 * (1 << 20));
    assert_eq!(spec.ledger().environment_bytes, 128 * (1 << 20));
    assert_eq!(spec.ledger().reserved_bytes, 64 * (1 << 20));
    assert_eq!(spec.schedule().epochs, 2);
    assert_eq!(spec.menu_digest(), MenuId::SmallV1.digest().to_string());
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
    assert_eq!(first.chance_identity(), rinnegan_cards::CHANCE_IDENTITY);
    assert_eq!(
        first.input_digest(),
        blake3::hash(LOCAL12.as_bytes()).to_hex().as_str()
    );

    // Milestone 1 fixture bytes are retained verbatim. Schema 2 changes the
    // version and appends six chance IDs; schema 3 appends the menu digest.
    const HISTORICAL_SCHEMA_1: &str = concat!(
        "72696e6e6567616e2d6578706572696d656e740001000000400000000000000062306438303139373130376139613663",
        "666334303136663233613934636661623530336639616432636365626466393733653032396462623264626462663131",
        "07000000000000006c6f63616c313211000000000000000a000000000000004d2d736d616c6c2d76310c0000000c0000",
        "000c0000000e0000000000000063757272656e742d73747265657400110000000000000065787465726e616c2d73616d",
        "706c696e670200000000000000523103000000000000006636340a0000000000000063757272656e742d763100100000",
        "000000000006000000000000006000000000000000c086010000000000000000000a000000000000000c000000000000",
        "000400000000000080020000000000000001000000000000800000000000000080000000000000008000000000000000",
        "800000000000000080000000009a9999999999e93f0001000008000000000000007265736964656e7402000000fa0000",
        "0000000000000000800c000000",
    );
    let historical = (0..HISTORICAL_SCHEMA_1.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&HISTORICAL_SCHEMA_1[index..index + 2], 16).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        blake3::hash(&historical).to_hex().as_str(),
        "6a7f0b78bfe91dbd21939209445754a29370effc8e208175762c4d77b196cccd"
    );
    let mut expected = historical;
    let schema_offset = b"rinnegan-experiment\0".len();
    expected[schema_offset..schema_offset + 4].copy_from_slice(&2_u32.to_le_bytes());
    for id in [
        "rand_chacha-0.9.0/chacha12-rand_core-0.9.3-u64-le",
        "rinnegan-stream-v1/blake3-u64le-u64le-u32le-label",
        "card-v1/rank-deuce-to-ace-suit-cdhs",
        "fisher-yates-descending-v1",
        "u64-rejection-low-threshold-v1",
        "sixmax-sb-first-two-rounds-board-no-burn-v1",
    ] {
        expected.extend_from_slice(&(id.len() as u64).to_le_bytes());
        expected.extend_from_slice(id.as_bytes());
    }
    assert_eq!(
        blake3::hash(&expected).to_hex().as_str(),
        "08aa010c371e4789c6d95114df9a3e30b12bafe9cc076abbc0f2ef7ac9ef51e4"
    );
    let schema_2 = expected.clone();
    expected[schema_offset..schema_offset + 4].copy_from_slice(&3_u32.to_le_bytes());
    let digest = "b39c8db4ccf6f4bbd42a30a4d178a4709f206137d7814aed825918200ac811d1";
    assert_eq!(MenuId::SmallV1.digest().to_string(), digest);
    assert_eq!(first.menu_digest(), digest);
    expected.extend_from_slice(&(digest.len() as u64).to_le_bytes());
    expected.extend_from_slice(digest.as_bytes());
    assert_eq!(first.canonical_bytes(), expected);
    assert_eq!(
        first.experiment_fingerprint(),
        "cca3bd4531ece0cd1c584781920222c3db1bd831adbcbf034a7346384b9b1ce0"
    );

    println!(
        "canonical_schema_2={}",
        schema_2
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join("")
    );
    println!(
        "canonical_schema_3={}",
        first
            .canonical_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join("")
    );
    println!("local12_semantic_hash={}", first.experiment_fingerprint());
    println!(
        "historical_local12_semantic_hash=6a7f0b78bfe91dbd21939209445754a29370effc8e208175762c4d77b196cccd"
    );
    println!(
        "chance_identity={}",
        serde_json::to_string(&first.chance_identity()).unwrap()
    );
    println!("local12_source_hash={}", first.input_digest());
    println!("reordered_source_hash={}", reordered.input_digest());
    for invalid_menu in ["M-large-v1", MenuId::WideV1.name()] {
        fs::write(&path, LOCAL12.replace(MenuId::SmallV1.name(), invalid_menu)).unwrap();
        assert_eq!(resolve_config(&path, &host()).unwrap_err().exit_code(), 2);
    }

    fs::write(&path, LOCAL12.replace("seed = 17", "seed = 18")).unwrap();
    assert_ne!(
        first.experiment_fingerprint(),
        resolve_config(&path, &host())
            .unwrap()
            .experiment_fingerprint()
    );
}
