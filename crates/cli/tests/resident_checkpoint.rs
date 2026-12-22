use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use rinnegan_store::publish::WriterLock;
use serde_json::Value;

fn invoke(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rinnegan"))
        .args(args)
        .current_dir(root)
        .output()
        .unwrap()
}

fn ok(root: &Path, args: &[&str]) -> Value {
    let output = invoke(root, args);
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn inventory(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn visit(root: &Path, directory: &Path, result: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(root, &path, result);
            } else {
                result.insert(
                    path.strip_prefix(root).unwrap().to_path_buf(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut files = BTreeMap::new();
    visit(root, root, &mut files);
    files
}

fn reject_snapshot_change(root: &Path, run_path: &str, path: &Path, altered: &[u8]) {
    let run = root.join(run_path);
    let original = fs::read(path).unwrap();
    assert_ne!(original, altered);
    fs::write(path, altered).unwrap();

    let mut before = inventory(&run);
    for epochs in ["0", "1"] {
        let result = invoke(
            root,
            &["resume", "--run", run_path, "--additional-epochs", epochs],
        );
        assert_eq!(
            result.status.code(),
            Some(2),
            "{epochs}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let mut after = inventory(&run);
        if epochs == "1" {
            // Mutable resume acquires ownership before validating the inputs.
            // Only its diagnostic PID metadata may change.
            before.remove(Path::new("writer.lock"));
            after.remove(Path::new("writer.lock"));
        }
        assert_eq!(after, before, "incompatible input modified the run");
    }

    fs::write(path, original).unwrap();
}

#[test]
fn native_run_dispatch_and_read_only_recovery() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let config = root.join("configs");
    fs::create_dir_all(config.join("rules")).unwrap();
    fs::write(
        config.join("micro-r0.toml"),
        include_str!("../../../configs/micro-r0.toml"),
    )
    .unwrap();
    fs::write(
        config.join("rules/sixmax-v1.toml"),
        include_str!("../../../configs/rules/sixmax-v1.toml"),
    )
    .unwrap();
    ok(
        root,
        &["cards", "build", "--config", "configs/micro-r0.toml"],
    );
    #[cfg(windows)]
    let deep_root = {
        // Match qualification: copy the prebuilt verified artifact into a
        // nested fixture where its hashed snapshot filenames exceed MAX_PATH.
        let files = inventory(root);
        let padding = 180usize.saturating_sub(root.as_os_str().len() + 1).max(1);
        let path = root.join("x".repeat(padding));
        for (relative, bytes) in files {
            let output = path.join(relative);
            fs::create_dir_all(output.parent().unwrap()).unwrap();
            fs::write(output, bytes).unwrap();
        }
        path
    };
    #[cfg(windows)]
    let root = deep_root.as_path();
    let config = root.join("configs");
    let run_path = "runs/micro-r0-seed17";
    let run = root.join(run_path);

    for arguments in [
        vec![
            "resident",
            "--config",
            "configs/micro-r0.toml",
            "--checkpoint",
            "--measure-only",
        ],
        vec![
            "resident",
            "--config",
            "configs/micro-r0.toml",
            "--checkpoint",
            "--until-pass",
            "0",
        ],
    ] {
        assert_eq!(invoke(root, &arguments).status.code(), Some(2));
        assert!(!run.exists());
    }
    let config_path = config.join("micro-r0.toml");
    let first = ok(
        root,
        &[
            "resident",
            "--config",
            config_path.to_str().unwrap(),
            "--checkpoint",
            "--until-pass",
            "48",
        ],
    );
    assert_eq!(
        first["logical_digest"],
        "d026a960dc47c553cdcc791bacfbb381195a24f2d29248cbac1ea03d45f510a4"
    );
    assert_eq!(first["rows"], 111);
    assert_eq!(first["slots"], 282);
    assert_eq!(first["last_durable_pass"], 48);
    assert_eq!(first["potential_lost_passes"], 0);
    assert_eq!(first["checkpoint_published"], true);

    let writer = WriterLock::acquire(&run).unwrap();
    assert_eq!(
        invoke(
            root,
            &["resume", "--run", run_path, "--additional-epochs", "1"]
        )
        .status
        .code(),
        Some(2)
    );
    assert_eq!(
        invoke(
            root,
            &["resume", "--run", run_path, "--additional-epochs", "0"]
        )
        .status
        .code(),
        Some(2)
    );
    drop(writer);
    let prior = inventory(&run);
    let verify = ok(
        root,
        &["resume", "--run", run_path, "--additional-epochs", "0"],
    );
    assert_eq!(verify["logical_digest"], first["logical_digest"]);
    assert_eq!(verify["checkpoint_published"], false);
    assert_eq!(verify["potential_lost_passes"], 0);
    assert_eq!(inventory(&run), prior);

    let manifest: Value =
        serde_json::from_slice(&fs::read(run.join("cards/manifest.json")).unwrap()).unwrap();
    let component = run
        .join("cards")
        .join(manifest["streets"][0]["component"].as_str().unwrap());
    let mut corrupted = fs::read(&component).unwrap();
    corrupted[0] ^= 0x80;
    reject_snapshot_change(root, run_path, &component, &corrupted);

    let saved_config = run.join("config/micro-r0.toml");
    let original = fs::read_to_string(&saved_config).unwrap();
    let wrong_menu = original.replace("M-small-v1", "M-wide-v1");
    reject_snapshot_change(root, run_path, &saved_config, wrong_menu.as_bytes());
    let incompatible_schedule =
        original.replace("stop_after_passes = 120", "stop_after_passes = 126");
    reject_snapshot_change(
        root,
        run_path,
        &saved_config,
        incompatible_schedule.as_bytes(),
    );

    let pointer = run.join("checkpoints/CURRENT");
    let previous_pointer = fs::read(&pointer).unwrap();
    for (fault, exit_code, code) in [
        ("short-write", 4, "CHECKPOINT_IO"),
        ("controlled-interruption", 6, "CONTROLLED_INTERRUPTION"),
    ] {
        let failed = Command::new(env!("CARGO_BIN_EXE_rinnegan"))
            .args(["resume", "--run", run_path, "--additional-epochs", "48"])
            .env(
                "RINNEGAN_CHECKPOINT_ERRORPOINT",
                format!("before-staging-sync:{fault}"),
            )
            .current_dir(root)
            .output()
            .unwrap();
        assert_eq!(failed.status.code(), Some(exit_code));
        let stderr = String::from_utf8_lossy(&failed.stderr);
        let receipt: Value =
            serde_json::from_str(stderr.trim().strip_prefix(&format!("{code}: ")).unwrap())
                .unwrap();
        assert_eq!(receipt["operation"], "publish_checkpoint");
        assert_eq!(receipt["last_committed_pass"], 96);
        assert_eq!(receipt["last_durable_pass"], 48);
        assert_eq!(receipt["potential_lost_passes"], 48);
        assert_eq!(receipt["checkpoint_published"], false);
        assert_eq!(fs::read(&pointer).unwrap(), previous_pointer);
        if exit_code == 6 {
            assert_eq!(receipt["status"], "interrupted");
            assert_eq!(receipt["interruption_boundary"], "before-staging-sync");
        }
    }

    let second = ok(
        root,
        &["resume", "--run", run_path, "--additional-epochs", "48"],
    );
    assert_eq!(second["next_pass"], 96);
    let pointer = run.join("checkpoints/CURRENT");
    fs::write(&pointer, b"damaged pointer\n").unwrap();
    let prior = inventory(&run);
    let verify = ok(
        root,
        &["resume", "--run", run_path, "--additional-epochs", "0"],
    );
    assert_eq!(verify["logical_digest"], second["logical_digest"]);
    assert_eq!(
        inventory(&run),
        prior,
        "zero-work fallback repaired or mutated the run"
    );

    let last = ok(
        root,
        &["resume", "--run", run_path, "--additional-epochs", "24"],
    );
    assert_eq!(
        last["logical_digest"],
        "9393318721663fac9772592d187b8c41c23ec028e191a56f53614ac19e987645"
    );
    assert_eq!(last["rows"], 277);
    assert_eq!(last["slots"], 705);

    let generation = last["selected_generation"].as_str().unwrap();
    let generation_path = format!("{run_path}/checkpoints/{generation}");
    let segment = format!("{generation_path}/regrets-0000.bin");
    assert!(root.join(&segment).is_file());
    let before = inventory(&run);
    for path in [segment, format!("{generation_path}/unexpected-policy.bin")] {
        let refused = invoke(root, &["export", "--run", run_path, "--output", &path]);
        assert_eq!(refused.status.code(), Some(2));
        assert!(
            String::from_utf8_lossy(&refused.stderr)
                .contains("policy output cannot modify the checkpoint directory")
        );
        assert_eq!(inventory(&run), before);
    }

    let exported = ok(root, &["export", "--run", run_path]);
    assert_eq!(
        exported["policy_digest"],
        "0cf29fe757572c6f4c4677308260200e129ef3b52d46a1df9162d1037a5a772d"
    );
    assert_eq!(
        invoke(
            root,
            &[
                "resume",
                "--run",
                "runs/micro-r0-seed17/policy.f32.bin",
                "--additional-epochs",
                "0"
            ]
        )
        .status
        .code(),
        Some(2)
    );
    assert_eq!(
        invoke(
            root,
            &[
                "resume",
                "--run",
                run_path,
                "--additional-epochs",
                "1",
                "--workers",
                "8"
            ]
        )
        .status
        .code(),
        Some(2)
    );
}

#[test]
fn cooperative_stop_and_generation_receipts() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    fs::create_dir_all(root.join("configs/rules")).unwrap();
    fs::write(
        root.join("configs/rules/sixmax-v1.toml"),
        include_str!("../../../configs/rules/sixmax-v1.toml"),
    )
    .unwrap();
    let source = include_str!("../../../configs/micro-r1-96.toml");
    let config = "configs/micro-r1-96.toml";
    fs::write(root.join(config), source).unwrap();
    let control_config = "configs/control.toml";
    fs::write(
        root.join(control_config),
        source.replace("micro-r1-96-seed17", "control"),
    )
    .unwrap();
    ok(root, &["cards", "build", "--config", config]);
    fs::write(root.join("stop"), b"stop").unwrap();
    let first = ok(
        root,
        &[
            "resident",
            "--config",
            config,
            "--checkpoint",
            "--stop-file",
            "stop",
        ],
    );
    assert_eq!(first["cooperative_stop"], true);
    assert_eq!(first["last_durable_pass"], 96);
    assert_eq!(first["passes_this_invocation"], 96);
    let run = "runs/micro-r1-96-seed17";
    let second = ok(
        root,
        &[
            "resume",
            "--run",
            run,
            "--additional-epochs",
            "2",
            "--stop-file",
            "stop",
        ],
    );
    assert_eq!(second["cooperative_stop"], true);
    assert_eq!(second["last_durable_pass"], 192);
    assert_eq!(second["passes_this_invocation"], 96);
    fs::remove_file(root.join("stop")).unwrap();
    let last = ok(root, &["resume", "--run", run, "--additional-epochs", "1"]);
    assert_eq!(last["cooperative_stop"], false);
    assert_eq!(last["last_durable_pass"], 288);
    let control = ok(
        root,
        &["resident", "--config", control_config, "--checkpoint"],
    );
    assert_eq!(last["logical_digest"], control["logical_digest"]);
    assert_eq!(last["seat_passes"], control["seat_passes"]);
    for report in [&first, &second, &last] {
        let generation = report["selected_generation"].as_str().unwrap();
        let receipt_path = root.join(run).join(format!(
            "generation-receipt-{}.json",
            generation.strip_prefix("gen-").unwrap()
        ));
        let receipt: Value = serde_json::from_slice(&fs::read(receipt_path).unwrap()).unwrap();
        assert_eq!(
            receipt["manifest"]["next_pass"],
            report["last_durable_pass"]
        );
        assert_eq!(
            receipt["manifest"]["logical_digest"],
            report["logical_digest"]
        );
        assert_eq!(receipt["identity"], report["checkpoint"]["identity"]);
        let streets = receipt["street_measurements"].as_array().unwrap();
        assert_eq!(streets.len(), 4);
        let rows: u64 = streets
            .iter()
            .map(|street| street["rows"].as_u64().unwrap())
            .sum();
        let prefixes: u64 = streets
            .iter()
            .map(|street| street["prefixes"].as_u64().unwrap())
            .sum();
        let widths: u64 = streets
            .iter()
            .map(|street| {
                let histogram = street["action_widths"].as_array().unwrap();
                assert_eq!(histogram[0], 0);
                assert_eq!(
                    histogram
                        .iter()
                        .map(|count| count.as_u64().unwrap())
                        .sum::<u64>(),
                    street["rows"].as_u64().unwrap()
                );
                histogram
                    .iter()
                    .enumerate()
                    .map(|(width, count)| width as u64 * count.as_u64().unwrap())
                    .sum::<u64>()
            })
            .sum();
        assert_eq!(rows, receipt["store"]["rows"].as_u64().unwrap());
        assert_eq!(prefixes, receipt["store"]["prefix_count"].as_u64().unwrap());
        assert_eq!(widths, receipt["store"]["payload_slots"].as_u64().unwrap());
    }
    let retired = root
        .join(run)
        .join("checkpoints")
        .join(first["selected_generation"].as_str().unwrap());
    assert!(
        !retired.exists(),
        "first generation should be rotated after its receipt is sealed"
    );
}

#[test]
fn r1_native_epoch_resume_and_policy_identity() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let config = root.join("configs");
    fs::create_dir_all(config.join("rules")).unwrap();
    let source = include_str!("../../../configs/micro-r1-96.toml");
    let parallel = "configs/micro-r1-96.toml";
    let serial = "configs/micro-r1-one.toml";
    fs::write(root.join(parallel), source).unwrap();
    fs::write(
        root.join(serial),
        source
            .replace("micro-r1-96-seed17", "micro-r1-one")
            .replace("workers = 16", "workers = 1"),
    )
    .unwrap();
    fs::write(
        config.join("rules/sixmax-v1.toml"),
        include_str!("../../../configs/rules/sixmax-v1.toml"),
    )
    .unwrap();
    ok(root, &["cards", "build", "--config", parallel]);

    let run_path = "runs/micro-r1-96-seed17";
    let run = root.join(run_path);
    for args in [
        vec!["train", "--config", parallel],
        vec!["resident", "--config", parallel],
        vec![
            "resident",
            "--config",
            parallel,
            "--checkpoint",
            "--until-pass",
            "97",
        ],
    ] {
        assert_eq!(invoke(root, &args).status.code(), Some(2));
        assert!(!run.exists());
    }
    let first = ok(
        root,
        &[
            "resident",
            "--config",
            parallel,
            "--checkpoint",
            "--until-pass",
            "96",
        ],
    );
    assert_eq!(first["committed_epoch"], 1);
    assert_eq!(first["trainer_generation"], 1);
    assert_eq!(first["next_pass"], 96);
    assert_eq!(
        first["seat_passes"],
        serde_json::json!([16, 16, 16, 16, 16, 16])
    );
    let before = inventory(&run);
    let restored = ok(
        root,
        &["resume", "--run", run_path, "--additional-epochs", "0"],
    );
    assert_eq!(restored["logical_digest"], first["logical_digest"]);
    assert_eq!(restored["checkpoint_published"], false);
    assert_eq!(inventory(&run), before);
    assert_eq!(
        invoke(
            root,
            &[
                "resume",
                "--run",
                run_path,
                "--additional-epochs",
                "0",
                "--workers",
                "1"
            ]
        )
        .status
        .code(),
        Some(2)
    );
    assert_eq!(inventory(&run), before);

    let second = ok(
        root,
        &[
            "resume",
            "--run",
            run_path,
            "--additional-epochs",
            "1",
            "--workers",
            "32",
        ],
    );
    assert_eq!(second["next_pass"], 192);
    assert_eq!(second["configured_workers"], 32);
    assert!(second["active_workers"].as_u64().unwrap() <= 16);
    let before = inventory(&run);
    let restored = ok(
        root,
        &["resume", "--run", run_path, "--additional-epochs", "0"],
    );
    assert_eq!(restored["logical_digest"], second["logical_digest"]);
    assert_eq!(inventory(&run), before);

    let final_split = ok(
        root,
        &["resume", "--run", run_path, "--additional-epochs", "1"],
    );
    assert_eq!(final_split["next_pass"], 288);
    assert_eq!(final_split["configured_workers"], 16);
    let control_first = ok(
        root,
        &[
            "resident",
            "--config",
            serial,
            "--checkpoint",
            "--until-pass",
            "96",
        ],
    );
    assert_eq!(control_first["logical_digest"], first["logical_digest"]);
    let control = ok(
        root,
        &[
            "resume",
            "--run",
            "runs/micro-r1-one",
            "--additional-epochs",
            "2",
            "--warmup-epochs",
            "1",
            "--warmup-digest",
            "--worker-variant",
            "w3",
            "--aggregate-cache-bytes",
            "0",
        ],
    );
    assert_eq!(control["warmup_logical_digest"], second["logical_digest"]);
    assert_eq!(control["timings"]["warmup"]["passes"], 96);
    assert_eq!(control["timings"]["timed"]["passes"], 96);
    assert_eq!(control["aggregate_cache_bytes"], 0);
    let profile = &control["timings"]["profile"];
    let disjoint: u64 = [
        "startup_nanos",
        "admission_nanos",
        "restore_nanos",
        "pre_training_nanos",
        "warmup_nanos",
        "timed_nanos",
        "executor_teardown_nanos",
        "finish_nanos",
    ]
    .iter()
    .map(|name| profile[name].as_u64().unwrap())
    .sum();
    assert_eq!(profile["elapsed_nanos"], disjoint);
    assert_ne!(
        control["experiment_fingerprint"],
        final_split["experiment_fingerprint"]
    );
    for field in [
        "learning_fingerprint",
        "logical_digest",
        "next_deal",
        "counters",
        "seat_passes",
    ] {
        assert_eq!(control[field], final_split[field], "{field}");
    }
    let first_policy = ok(root, &["export", "--run", run_path]);
    let control_policy = ok(root, &["export", "--run", "runs/micro-r1-one"]);
    assert_eq!(
        first_policy["policy_digest"],
        control_policy["policy_digest"]
    );
    assert_eq!(
        fs::read(run.join("policy.f32.bin")).unwrap(),
        fs::read(root.join("runs/micro-r1-one/policy.f32.bin")).unwrap()
    );
    let play = ok(
        root,
        &[
            "play",
            "--config",
            serial,
            "--policy",
            "runs/micro-r1-96-seed17/policy.f32.bin",
        ],
    );
    assert_eq!(play["source_boundary"], 288);
}
