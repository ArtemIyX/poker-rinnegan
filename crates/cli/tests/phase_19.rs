use std::{fs, path::Path, process::Command};

use serde_json::{Value, json};

const BASE: &str = include_str!("../../../configs/micro-r1-96.toml");
const RULES: &str = include_str!("../../../configs/rules/sixmax-v1.toml");

fn invoke(root: &Path, args: &[&str]) -> std::process::Output {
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

fn config(name: &str, integer: bool) -> String {
    let original = BASE.replace("micro-r1-96-seed17", name);
    if integer {
        original.replace("regret = \"f64\"", "regret = \"i32\"\nunits_per_chip = 16\nrounding = \"ties-even\"\nquantizer = \"epoch-sum-v1\"")
    } else {
        original
    }
}

#[test]
fn integer_native_lifecycle() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    fs::create_dir_all(root.join("configs/rules")).unwrap();
    fs::write(root.join("configs/rules/sixmax-v1.toml"), RULES).unwrap();
    fs::write(root.join("configs/f64.toml"), config("floating", false)).unwrap();
    fs::write(root.join("configs/i32.toml"), config("integer", true)).unwrap();
    fs::write(root.join("configs/fresh.toml"), config("fresh", true)).unwrap();
    run(root, &["cards", "build", "--config", "configs/f64.toml"]);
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
    let integer = run(
        root,
        &[
            "resident",
            "--config",
            "configs/i32.toml",
            "--checkpoint",
            "--until-pass",
            "96",
            "--numeric-trace-bytes",
            "16777216",
        ],
    );
    assert_eq!(
        floating["store"]["allocated"]["payload"].as_u64().unwrap(),
        integer["store"]["allocated"]["payload"].as_u64().unwrap() * 2
    );
    let zero = run(
        root,
        &[
            "resume",
            "--run",
            "runs/integer",
            "--additional-epochs",
            "0",
        ],
    );
    assert_eq!(integer["logical_digest"], zero["logical_digest"]);
    let source_pointer =
        fs::read_to_string(root.join("runs/floating/checkpoints/CURRENT")).unwrap();
    let source_digest = source_pointer.lines().nth(2).unwrap();
    let diagnostic = config("diagnostic", true).replace(
        "quantizer = \"epoch-sum-v1\"",
        &format!("quantizer = \"epoch-sum-v1\"\ndiagnostic_source = \"{source_digest}\""),
    );
    fs::write(root.join("configs/diagnostic.toml"), diagnostic).unwrap();
    let conversion = run(
        root,
        &[
            "regret-convert",
            "--source",
            "runs/floating",
            "--config",
            "configs/diagnostic.toml",
        ],
    );
    assert_eq!(conversion["last_durable_pass"], 96);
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
    assert_eq!(restored["logical_digest"], conversion["logical_digest"]);
    assert_eq!(
        fs::read_to_string(root.join("runs/floating/checkpoints/CURRENT")).unwrap(),
        source_pointer
    );

    let float_policy = run(
        root,
        &["export", "--run", "runs/floating", "--output", "float.bin"],
    );
    let int_policy = run(
        root,
        &["export", "--run", "runs/integer", "--output", "integer.bin"],
    );
    assert_eq!(int_policy["next_pass"], 96);
    let eval = run(
        root,
        &[
            "policy-evaluate",
            "--config",
            "configs/f64.toml",
            "--opponent-config",
            "configs/f64.toml",
            "--focal",
            "float.bin",
            "--opponent",
            "float.bin",
            "--seed",
            "19100017",
            "--blocks",
            "4",
            "--output",
            "blocks.jsonl",
            "--probe-output",
            "probes.bin",
            "--visit-output",
            "visits.jsonl",
        ],
    );
    assert_eq!(eval["blocks"], 4);
    let visits = fs::read_to_string(root.join("visits.jsonl")).unwrap();
    let first_visit: Value = serde_json::from_str(visits.lines().next().unwrap()).unwrap();
    assert_eq!(first_visit["block"], 0);
    assert!(first_visit["ordinal"].is_u64());
    assert_eq!(eval["visits"]["bytes"], visits.len());
    let drift = run(
        root,
        &[
            "regret-drift",
            "--reference",
            "runs/floating",
            "--candidate",
            "runs/integer",
            "--output",
            "drift.json",
            "--probes",
            "probes.bin",
        ],
    );
    assert_eq!(drift["reference_visit_weights_available"], true);
    assert!(drift["coverage"]["intersection"].as_u64().unwrap() > 0);

    let interrupted = Command::new(env!("CARGO_BIN_EXE_rinnegan"))
        .current_dir(root)
        .env(
            "RINNEGAN_CHECKPOINT_ERRORPOINT",
            "before-generation-rename:denied-rename",
        )
        .args([
            "resume",
            "--run",
            "runs/integer",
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
    let zero = run(
        root,
        &[
            "resume",
            "--run",
            "runs/integer",
            "--additional-epochs",
            "0",
        ],
    );
    assert_eq!(zero["logical_digest"], integer["logical_digest"]);
    let failed_diagnostic = root.join("runs/integer/diagnostics/pass-000096.json");
    let original_receipt = fs::read(&failed_diagnostic).unwrap();

    let continued = run(
        root,
        &[
            "resume",
            "--run",
            "runs/integer",
            "--additional-epochs",
            "2",
            "--workers",
            "8",
            "--worker-variant",
            "w2",
        ],
    );
    let fresh = run(
        root,
        &["resident", "--config", "configs/fresh.toml", "--checkpoint"],
    );
    assert_eq!(continued["logical_digest"], fresh["logical_digest"]);
    assert_eq!(fs::read(&failed_diagnostic).unwrap(), original_receipt);
    assert!(
        fs::read_dir(root.join("runs/integer/diagnostic-retries"))
            .unwrap()
            .any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("pass-000096-retry-")
            })
    );
    let snapshot = root.join("runs/integer/config/micro-r0.toml");
    let original = fs::read_to_string(&snapshot).unwrap();
    fs::write(
        &snapshot,
        original.replace("units_per_chip = 16", "units_per_chip = 4"),
    )
    .unwrap();
    assert_eq!(
        invoke(
            root,
            &[
                "resume",
                "--run",
                "runs/integer",
                "--additional-epochs",
                "0"
            ]
        )
        .status
        .code(),
        Some(2)
    );
    fs::write(&snapshot, original).unwrap();

    println!(
        "PHASE19_INTEGER_NATIVE_LIFECYCLE={}",
        json!({
            "floating_digest":floating["logical_digest"],"integer_digest":integer["logical_digest"],
            "converted_digest":conversion["logical_digest"],"resumed_digest":continued["logical_digest"],
            "policy_digest":int_policy["policy_digest"], "f64_policy_digest":float_policy["policy_digest"],
        })
    );
}
