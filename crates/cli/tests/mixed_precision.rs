use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use rinnegan_store::codec::{HEADER_BYTES, Header};
use serde_json::{Value, json};

const BASE: &str = include_str!("../../../configs/micro-r1-96.toml");
const RULES: &str = include_str!("../../../configs/rules/sixmax-v1.toml");

fn invoke(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rinnegan"))
        .current_dir(root)
        .args(args)
        .output()
        .unwrap()
}

fn run(root: &Path, args: &[&str]) -> Value {
    let output = invoke(root, args);
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn config(name: &str, regret: &str, workers: usize) -> String {
    BASE.replace("micro-r1-96-seed17", name)
        .replace("regret = \"f64\"", &format!("regret = \"{regret}\""))
        .replace("workers = 16", &format!("workers = {workers}"))
}

fn fixture() -> tempfile::TempDir {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    fs::create_dir_all(root.join("configs/rules")).unwrap();
    fs::write(root.join("configs/rules/sixmax-v1.toml"), RULES).unwrap();
    fs::write(root.join("configs/f64.toml"), config("floating", "f64", 16)).unwrap();
    fs::write(root.join("configs/f32.toml"), config("compact", "f32", 16)).unwrap();
    run(root, &["cards", "build", "--config", "configs/f64.toml"]);
    fixture
}

fn generation(root: &Path, run_id: &str) -> PathBuf {
    let checkpoints = root.join("runs").join(run_id).join("checkpoints");
    let pointer = fs::read_to_string(checkpoints.join("CURRENT")).unwrap();
    checkpoints.join(pointer.lines().nth(1).unwrap())
}

fn segment(root: &Path, run_id: &str, name: &str) -> (Header, Vec<u8>) {
    let bytes = fs::read(generation(root, run_id).join(name)).unwrap();
    let header = Header::decode(bytes[..HEADER_BYTES].try_into().unwrap()).unwrap();
    assert_eq!(header.payload_bytes as usize, bytes.len() - HEADER_BYTES);
    (header, bytes[HEADER_BYTES..].to_vec())
}

fn manifest(root: &Path, run_id: &str) -> Value {
    serde_json::from_slice(&fs::read(generation(root, run_id).join("manifest.json")).unwrap())
        .unwrap()
}

fn compare_state(left: &Value, right: &Value) {
    for name in [
        "next_pass",
        "seat_passes",
        "logical_digest",
        "native_state_digest",
        "counters",
        "rows",
        "slots",
        "next_deal",
        "trainer_generation",
        "committed_epoch",
    ] {
        assert_eq!(left[name], right[name], "{name}");
    }
}

fn compare_segments(root: &Path, left: &str, right: &str) {
    for name in ["history-0000.bin", "rows-0000.bin", "regrets-0000.bin"] {
        let (left_header, left_bytes) = segment(root, left, name);
        let (right_header, right_bytes) = segment(root, right, name);
        assert_eq!(left_header.count, right_header.count, "{name}");
        assert_eq!(left_header.kind, right_header.kind, "{name}");
        assert_eq!(left_header.width, right_header.width, "{name}");
        assert_eq!(left_bytes, right_bytes, "{name}");
    }
}

#[test]
fn f32_native_lifecycle() {
    let fixture = fixture();
    let root = fixture.path();

    for (index, extra) in [
        "units_per_chip = 1",
        "rounding = \"ties-even\"",
        "quantizer = \"epoch-sum-v1\"",
    ]
    .iter()
    .enumerate()
    {
        let name = format!("invalid-{index}");
        let relative = format!("configs/{name}.toml");
        fs::write(
            root.join(&relative),
            config(&name, "f32", 16)
                .replace("regret = \"f32\"", &format!("regret = \"f32\"\n{extra}")),
        )
        .unwrap();
        let refused = invoke(root, &["resident", "--config", &relative, "--checkpoint"]);
        assert_eq!(
            refused.status.code(),
            Some(2),
            "{extra}: {}",
            String::from_utf8_lossy(&refused.stderr)
        );
        assert!(!root.join("runs").join(name).exists());
    }
    for (name, field, value) in [
        ("r0", "variant = \"R1\"", "variant = \"R0\""),
        ("schedule", "epoch_passes = 96", "epoch_passes = 192"),
    ] {
        let relative = format!("configs/{name}.toml");
        fs::write(
            root.join(&relative),
            config(name, "f32", 16).replace(field, value),
        )
        .unwrap();
        assert_eq!(
            invoke(root, &["resident", "--config", &relative, "--checkpoint"])
                .status
                .code(),
            Some(2)
        );
        assert!(!root.join("runs").join(name).exists());
    }

    let floating = run(
        root,
        &[
            "resident",
            "--config",
            "configs/f64.toml",
            "--checkpoint",
            "--until-pass",
            "96",
        ],
    );
    let first = run(
        root,
        &[
            "resident",
            "--config",
            "configs/f32.toml",
            "--checkpoint",
            "--until-pass",
            "96",
        ],
    );
    assert_eq!(first["last_durable_pass"], 96);
    assert_eq!(first["backend"], "resident-v3");
    assert_eq!(first["regret_format"]["storage"], "f32");
    assert_eq!(
        first["regret_format"]["update_contract"],
        "f32-epoch-add-v1"
    );
    assert_eq!(
        first["store"]["allocated"]["payload"].as_u64().unwrap() * 2,
        floating["store"]["allocated"]["payload"].as_u64().unwrap()
    );
    assert_eq!(
        fs::read(root.join("runs/compact/checkpoint-format")).unwrap(),
        b"resident-v3\n"
    );
    let first_manifest = manifest(root, "compact");
    assert_eq!(first_manifest["format"], "resident-checkpoint-v3");
    assert_eq!(first_manifest["major"], 3);
    assert_eq!(
        first_manifest["f32_regrets"]["contract"],
        "f32-epoch-add-v1"
    );
    assert!(first_manifest.get("integer_regrets").is_none());
    let (header, _) = segment(root, "compact", "regrets-0000.bin");
    assert_eq!(header.width, 4);
    assert_eq!(header.kind, 4);

    let restored = run(
        root,
        &[
            "resume",
            "--run",
            "runs/compact",
            "--additional-epochs",
            "0",
        ],
    );
    compare_state(&first, &restored);

    let interrupted = Command::new(env!("CARGO_BIN_EXE_rinnegan"))
        .current_dir(root)
        .env(
            "RINNEGAN_CHECKPOINT_ERRORPOINT",
            "before-generation-rename:denied-rename",
        )
        .args([
            "resume",
            "--run",
            "runs/compact",
            "--additional-epochs",
            "1",
        ])
        .output()
        .unwrap();
    assert_eq!(
        interrupted.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&interrupted.stderr)
    );
    compare_state(
        &first,
        &run(
            root,
            &[
                "resume",
                "--run",
                "runs/compact",
                "--additional-epochs",
                "0",
            ],
        ),
    );

    let second = run(
        root,
        &[
            "resume",
            "--run",
            "runs/compact",
            "--additional-epochs",
            "1",
            "--workers",
            "8",
            "--worker-variant",
            "w2",
        ],
    );
    assert_eq!(second["last_durable_pass"], 192);
    compare_state(
        &second,
        &run(
            root,
            &[
                "resume",
                "--run",
                "runs/compact",
                "--additional-epochs",
                "0",
            ],
        ),
    );
    let finished = run(
        root,
        &[
            "resume",
            "--run",
            "runs/compact",
            "--additional-epochs",
            "1",
            "--workers",
            "32",
            "--worker-variant",
            "w2",
        ],
    );
    assert_eq!(finished["last_durable_pass"], 288);
    compare_state(
        &finished,
        &run(
            root,
            &[
                "resume",
                "--run",
                "runs/compact",
                "--additional-epochs",
                "0",
            ],
        ),
    );

    let policy = run(
        root,
        &["export", "--run", "runs/compact", "--output", "compact.bin"],
    );
    assert_eq!(policy["regret_format"], json!({"kind":"f32"}));
    let policy_bytes = fs::read(root.join("compact.bin")).unwrap();
    let mut parity = Vec::new();
    for workers in [1, 8, 16, 32] {
        let id = format!("worker-{workers}");
        let config_path = format!("configs/{id}.toml");
        let run_path = format!("runs/{id}");
        let policy_path = format!("{id}.bin");
        fs::write(root.join(&config_path), config(&id, "f32", workers)).unwrap();
        let fresh = run(
            root,
            &["resident", "--config", &config_path, "--checkpoint"],
        );
        compare_state(&finished, &fresh);
        compare_segments(root, "compact", &id);
        let export = run(
            root,
            &["export", "--run", &run_path, "--output", &policy_path],
        );
        assert_eq!(export["policy_digest"], policy["policy_digest"]);
        assert_eq!(fs::read(root.join(policy_path)).unwrap(), policy_bytes);
        parity.push(fresh["logical_digest"].clone());
    }
    // A snapshot changed to the equal-width i32 storage is incompatible.
    let marker = root.join("runs/compact/checkpoint-format");
    fs::write(&marker, b"resident-v2\n").unwrap();
    assert_eq!(
        invoke(
            root,
            &[
                "resume",
                "--run",
                "runs/compact",
                "--additional-epochs",
                "0"
            ]
        )
        .status
        .code(),
        Some(2)
    );
    fs::write(marker, b"resident-v3\n").unwrap();

    println!(
        "MIXED_PRECISION_F32_NATIVE_LIFECYCLE={}",
        json!({
            "pass96":first["logical_digest"], "pass192":second["logical_digest"],
            "pass288":finished["logical_digest"], "physical":finished["native_state_digest"],
            "policy":policy["policy_digest"], "workers":parity, "counters":finished["counters"],
            "next_deal":finished["next_deal"], "allocated_payload":finished["store"]["allocated"]["payload"],
        })
    );
}

#[test]
fn f32_diagnostic_conversion() {
    let fixture = fixture();
    let root = fixture.path();
    let source = run(
        root,
        &[
            "resident",
            "--config",
            "configs/f64.toml",
            "--checkpoint",
            "--until-pass",
            "96",
        ],
    );
    let source_current_path = root.join("runs/floating/checkpoints/CURRENT");
    let source_pointer = fs::read_to_string(&source_current_path).unwrap();
    let source_digest = source_pointer.lines().nth(2).unwrap();
    let target = config("diagnostic", "f32", 16).replace(
        "regret = \"f32\"",
        &format!("regret = \"f32\"\ndiagnostic_source = \"{source_digest}\""),
    );
    fs::write(root.join("configs/diagnostic.toml"), target).unwrap();
    let (_, source_bits) = segment(root, "floating", "regrets-0000.bin");
    let expected: Vec<u8> = source_bits
        .as_chunks::<8>()
        .0
        .iter()
        .flat_map(|bytes| (f64::from_le_bytes(*bytes) as f32).to_le_bytes())
        .collect();
    let converted = run(
        root,
        &[
            "regret-convert",
            "--source",
            "runs/floating",
            "--config",
            "configs/diagnostic.toml",
        ],
    );
    assert_eq!(converted["last_durable_pass"], 96);
    assert_eq!(
        converted["diagnostic_conversion"]["source_manifest_digest"],
        source_digest
    );
    assert_eq!(converted["diagnostic_conversion"]["source_next_pass"], 96);
    assert_eq!(manifest(root, "diagnostic")["parent"], Value::Null);
    let (_, converted_bits) = segment(root, "diagnostic", "regrets-0000.bin");
    assert_eq!(converted_bits, expected);
    let restored = run(
        root,
        &[
            "resume",
            "--run",
            "runs/diagnostic",
            "--additional-epochs",
            "0",
        ],
    );
    assert_eq!(restored["logical_digest"], converted["logical_digest"]);
    assert_eq!(restored["next_deal"], source["next_deal"]);
    assert_eq!(restored["counters"], source["counters"]);
    let continued = run(
        root,
        &[
            "resume",
            "--run",
            "runs/diagnostic",
            "--additional-epochs",
            "1",
        ],
    );
    assert_eq!(continued["last_durable_pass"], 192);
    compare_state(
        &continued,
        &run(
            root,
            &[
                "resume",
                "--run",
                "runs/diagnostic",
                "--additional-epochs",
                "0",
            ],
        ),
    );
    assert_eq!(
        fs::read_to_string(source_current_path).unwrap(),
        source_pointer
    );
    assert_eq!(segment(root, "floating", "regrets-0000.bin").1, source_bits);
    assert_eq!(
        manifest(root, "floating")["format"],
        "resident-checkpoint-v1"
    );
    println!(
        "MIXED_PRECISION_F32_DIAGNOSTIC_CONVERSION={}",
        json!({
            "source":source["logical_digest"], "source_digest":source_digest,
            "converted":converted["logical_digest"], "continued":continued["logical_digest"],
            "converted_raw":blake3::hash(&converted_bits).to_hex().to_string(),
            "next_deal":restored["next_deal"], "conversion_drift":converted["diagnostic_conversion"]["conversion_drift"],
        })
    );
}

fn trace_record(generation: u64, pass: u64, deltas: [f64; 2]) -> Value {
    json!({
        "first_pass":pass, "next_pass":pass+96, "generation":generation,
        "records":[{
            "key":{"path":[], "actor":0, "street":0, "bucket":0},
            "actions":[{"tag":0,"total":0},{"tag":2,"total":0}],
            "aggregate_bits":deltas.map(f64::to_bits),
            "multiplicity":2,"generation":generation,"next_pass":pass,"pass_count":96
        }]
    })
}

fn replay_rows(root: &Path, name: &str) -> Vec<Value> {
    fs::read_to_string(root.join(name))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn f32_replay_fixture() {
    let fixture = fixture();
    let root = fixture.path();
    fs::create_dir(root.join("trace")).unwrap();
    let tiny = f64::from_bits((1023 - 150) << 52);
    let first = trace_record(1, 0, [16_777_216.0, -tiny]);
    let second = trace_record(2, 96, [1.0, -0.0]);
    let first_bytes = serde_json::to_vec(&first).unwrap();
    let second_bytes = serde_json::to_vec(&second).unwrap();
    fs::write(
        root.join("trace/pass-000000000000-00000000000000000000000000000000.json"),
        &first_bytes,
    )
    .unwrap();
    fs::write(
        root.join("trace/pass-000000000096-00000000000000000000000000000000.json"),
        &second_bytes,
    )
    .unwrap();
    fs::write(
        root.join("trace/pass-000000000096-00000000000000000000000000000001.json"),
        &second_bytes,
    )
    .unwrap();

    let compact = run(
        root,
        &[
            "regret-replay",
            "--config",
            "configs/f32.toml",
            "--trace-directory",
            "trace",
            "--durable-pass",
            "192",
            "--output",
            "compact.jsonl",
        ],
    );
    let floating = run(
        root,
        &[
            "regret-replay",
            "--config",
            "configs/f64.toml",
            "--trace-directory",
            "trace",
            "--durable-pass",
            "192",
            "--output",
            "float.jsonl",
        ],
    );
    for report in [&compact, &floating] {
        assert_eq!(report["next_pass"], 192);
        assert_eq!(report["action_count"], 4);
        assert_eq!(report["duplicate_epochs"], 1);
    }
    let narrow = replay_rows(root, "compact.jsonl");
    let wide = replay_rows(root, "float.jsonl");
    assert_eq!(narrow.len(), 4);
    assert_eq!(wide.len(), 4);
    assert_eq!(narrow[0]["next_bits"], 16_777_216.0f32.to_bits());
    assert_eq!(narrow[1]["candidate_bits"], (-tiny).to_bits());
    assert_eq!(narrow[1]["next_bits"], 0x8000_0000u32);
    assert_eq!(narrow[2]["prior_bits"], 16_777_216.0f32.to_bits());
    assert_eq!(narrow[2]["delta_bits"], 1.0f64.to_bits());
    assert_eq!(narrow[2]["candidate_bits"], 16_777_217.0f64.to_bits());
    assert_eq!(narrow[2]["next_bits"], 16_777_216.0f32.to_bits());
    assert_eq!(narrow[3]["prior_bits"], 0x8000_0000u32);
    assert_eq!(narrow[3]["next_bits"], 0x8000_0000u32);
    assert_eq!(wide[2]["next_bits"], 16_777_217.0f64.to_bits());
    assert_eq!(wide[3]["next_bits"], (-tiny).to_bits());
    assert_eq!(narrow[2]["multiplicity"], 2);
    assert_eq!(narrow[2]["generation"], 2);

    let conflict = trace_record(2, 96, [2.0, -0.0]);
    fs::write(
        root.join("trace/pass-000000000096-00000000000000000000000000000001.json"),
        serde_json::to_vec(&conflict).unwrap(),
    )
    .unwrap();
    let refused = invoke(
        root,
        &[
            "regret-replay",
            "--config",
            "configs/f32.toml",
            "--trace-directory",
            "trace",
            "--durable-pass",
            "192",
            "--output",
            "invalid.jsonl",
        ],
    );
    assert_eq!(refused.status.code(), Some(2));
    assert!(!root.join("invalid.jsonl").exists());

    let max = f64::from(f32::MAX);
    let overflowing_first = serde_json::to_vec(&trace_record(1, 0, [1.0, max])).unwrap();
    let overflowing_second = serde_json::to_vec(&trace_record(2, 96, [1.0, max])).unwrap();
    fs::write(
        root.join("trace/pass-000000000000-00000000000000000000000000000000.json"),
        overflowing_first,
    )
    .unwrap();
    for suffix in [
        "00000000000000000000000000000000",
        "00000000000000000000000000000001",
    ] {
        fs::write(
            root.join(format!("trace/pass-000000000096-{suffix}.json")),
            &overflowing_second,
        )
        .unwrap();
    }
    let numeric = invoke(
        root,
        &[
            "regret-replay",
            "--config",
            "configs/f32.toml",
            "--trace-directory",
            "trace",
            "--durable-pass",
            "192",
            "--output",
            "overflow.jsonl",
        ],
    );
    assert_eq!(
        numeric.status.code(),
        Some(5),
        "{}",
        String::from_utf8_lossy(&numeric.stderr)
    );
    let stderr = String::from_utf8(numeric.stderr).unwrap();
    let refusal: Value =
        serde_json::from_str(stderr.trim().strip_prefix("NUMERIC: ").unwrap()).unwrap();
    assert_eq!(refusal["last_committed_pass"], 96);
    assert_eq!(refusal["attempted_pass"], 96);
    assert_eq!(refusal["f32_regret"]["prior_bits"], f32::MAX.to_bits());
    assert_eq!(refusal["f32_regret"]["delta_bits"], max.to_bits());
    assert_eq!(
        refusal["f32_regret"]["candidate_bits"],
        (max + max).to_bits()
    );
    assert_eq!(refusal["f32_regret"]["attempted_generation"], 2);
    assert!(!root.join("overflow.jsonl").exists());

    println!(
        "MIXED_PRECISION_F32_REPLAY_FIXTURE={}",
        json!({
            "narrow":narrow, "wide":wide, "duplicate_epochs":compact["duplicate_epochs"],
            "conflicting_duplicate_refused":true, "numeric_refusal":refusal["f32_regret"],
        })
    );
}
