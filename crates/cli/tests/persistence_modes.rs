use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use rinnegan_arena::{Blueprint, ReaderLimits};
use serde_json::Value;

struct Fixture {
    temp: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let configs = temp.path().join("configs");
        fs::create_dir_all(configs.join("rules")).unwrap();
        fs::write(
            configs.join("rules/sixmax-v1.toml"),
            include_str!("../../../configs/rules/sixmax-v1.toml"),
        )
        .unwrap();
        let fixture = Self { temp };
        fixture.config("base", "periodic", false, 2, None);
        fixture.ok(&["cards", "build", "--config", "configs/base.toml"]);
        fixture
    }

    fn config(
        &self,
        name: &str,
        policy: &str,
        export: bool,
        keep: u8,
        level: Option<u8>,
    ) -> PathBuf {
        let mut text = include_str!("../../../configs/micro-r1-96.toml")
            .replace("schema = 1", "schema = 2")
            .replace("micro-r1-96-seed17", name)
            .replace("internal_mib = 320", "internal_mib = 352")
            .replace("other_mib = 16", "other_mib = 48")
            .replace(
                "keep_generations = 2",
                &format!("keep_generations = {keep}"),
            );
        text.push_str(&format!(
            "\nsave_policy = \"{policy}\"\nexport_blueprint = \"{}\"\n",
            if export { "on-success" } else { "none" }
        ));
        if policy == "interval" {
            text.push_str("save_interval_seconds = 2\n");
        }
        if let Some(level) = level {
            text.push_str(&format!(
                "checkpoint_codec = \"zstd\"\nzstd_level = {level}\n"
            ));
        }
        let path = self
            .temp
            .path()
            .join("configs")
            .join(format!("{name}.toml"));
        fs::write(&path, text).unwrap();
        path
    }

    fn run_path(&self, name: &str) -> PathBuf {
        self.temp.path().join("runs").join(name)
    }

    fn invoke(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_rinnegan"))
            .args(args)
            .current_dir(self.temp.path())
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> Value {
        let output = self.invoke(args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn train(&self, name: &str, until: &str) -> Value {
        self.ok(&[
            "resident",
            "--checkpoint",
            "--config",
            &format!("configs/{name}.toml"),
            "--until-pass",
            until,
        ])
    }

    fn resume(&self, name: &str, epochs: &str) -> Value {
        self.ok(&[
            "resume",
            "--run",
            &format!("runs/{name}"),
            "--additional-epochs",
            epochs,
        ])
    }
}

fn current(root: &Path) -> bool {
    root.join("checkpoints/CURRENT").is_file()
}

fn blueprint(root: &Path) -> Blueprint {
    let current: Value =
        serde_json::from_slice(&fs::read(root.join("BLUEPRINT_CURRENT")).unwrap()).unwrap();
    let file = current["file"].as_str().unwrap();
    let artifact =
        Blueprint::open(&root.join("blueprints").join(file), ReaderLimits::default()).unwrap();
    assert_eq!(current["digest"], artifact.digest());
    artifact
}

#[test]
fn save_matrix() {
    let fixture = Fixture::new();
    for (name, policy, output, checkpoint) in [
        ("periodic", "periodic", false, true),
        ("interval", "interval", false, true),
        ("exit", "on-exit", true, true),
        ("only-blueprint", "memory-only", true, false),
        ("neither", "memory-only", false, false),
    ] {
        fixture.config(name, policy, output, 1, None);
        let receipt = fixture.train(name, "96");
        assert_eq!(receipt["last_committed_pass"], 96);
        assert_eq!(
            receipt["last_durable_pass"],
            if checkpoint {
                Value::from(96)
            } else {
                Value::Null
            }
        );
        assert_eq!(
            receipt["last_exported_pass"],
            if output { Value::from(96) } else { Value::Null }
        );
        assert_eq!(current(&fixture.run_path(name)), checkpoint);
        assert_eq!(
            fixture.run_path(name).join("BLUEPRINT_CURRENT").exists(),
            output
        );
    }
    let invalid = fixture.config("invalid", "memory-only", false, 2, Some(1));
    assert!(
        !fixture
            .invoke(&[
                "resident",
                "--checkpoint",
                "--config",
                invalid.to_str().unwrap()
            ])
            .status
            .success()
    );
    assert!(!fixture.run_path("invalid").exists());
}

#[test]
fn continuous_parity() {
    let fixture = Fixture::new();
    fixture.config("continuous", "on-exit", true, 2, None);
    fixture.config("segmented", "periodic", true, 2, None);
    let whole = fixture.train("continuous", "288");
    fixture.train("segmented", "96");
    let segmented = fixture.resume("segmented", "2");
    assert_eq!(whole["logical_digest"], segmented["logical_digest"]);
    assert_eq!(
        whole["native_state_digest"],
        segmented["native_state_digest"]
    );
    blueprint(&fixture.run_path("continuous"))
        .compare_f32_policy(&blueprint(&fixture.run_path("segmented")))
        .unwrap();
}

#[test]
fn graceful_stop() {
    let fixture = Fixture::new();
    fixture.config("stopped", "interval", true, 2, None);
    fs::write(fixture.temp.path().join("stop"), b"stop").unwrap();
    let receipt = fixture.ok(&[
        "resident",
        "--checkpoint",
        "--config",
        "configs/stopped.toml",
        "--stop-file",
        "stop",
    ]);
    assert_eq!(receipt["last_committed_pass"], 96);
    assert_eq!(receipt["last_durable_pass"], 96);
    assert_eq!(receipt["last_exported_pass"], 96);
    assert_eq!(receipt["cooperative_stop"], true);
    assert_eq!(
        fs::read_dir(fixture.run_path("stopped").join("checkpoints"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("gen-"))
            .count(),
        1
    );
}

#[test]
fn forced_stop_reopens_last_durable_boundary() {
    use std::{
        io::{BufRead, BufReader},
        process::Stdio,
        sync::mpsc,
        time::Duration,
    };
    let fixture = Fixture::new();
    fixture.config("forced", "periodic", false, 1, None);
    fixture.train("forced", "96");
    let mut child = Command::new(env!("CARGO_BIN_EXE_rinnegan"))
        .args(["resume", "--run", "runs/forced", "--additional-epochs", "1"])
        .env("RINNEGAN_CHECKPOINT_FAILPOINT", "before-pointer-replace")
        .current_dir(fixture.temp.path())
        .stderr(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if line.contains("CHECKPOINT_FAILPOINT before-pointer-replace") {
                let _ = sender.send(());
                break;
            }
        }
    });
    let reached = receiver.recv_timeout(Duration::from_secs(30));
    child.kill().unwrap();
    child.wait().unwrap();
    reader.join().unwrap();
    reached.unwrap();
    let verified = fixture.resume("forced", "0");
    assert_eq!(verified["last_committed_pass"], 96);
    assert_eq!(verified["last_durable_pass"], 96);
}

#[test]
fn compressed_resume() {
    let fixture = Fixture::new();
    fixture.config("compressed", "periodic", false, 1, Some(1));
    fixture.config("control", "periodic", false, 2, None);
    fixture.train("compressed", "96");
    let compressed = fixture.resume("compressed", "2");
    let control = fixture.train("control", "288");
    assert_eq!(compressed["logical_digest"], control["logical_digest"]);
    assert_eq!(
        compressed["native_state_digest"],
        control["native_state_digest"]
    );
}

#[test]
fn blueprint_only() {
    let fixture = Fixture::new();
    fixture.config("blueprint", "memory-only", true, 2, None);
    fixture.config("source", "periodic", true, 2, None);
    fixture.train("blueprint", "96");
    fixture.train("source", "96");
    let artifact = blueprint(&fixture.run_path("blueprint"));
    artifact
        .compare_f32_policy(&blueprint(&fixture.run_path("source")))
        .unwrap();
    assert!(
        !fixture
            .invoke(&[
                "resume",
                "--run",
                "runs/blueprint",
                "--additional-epochs",
                "1"
            ])
            .status
            .success()
    );
    fixture.config("imported", "on-exit", false, 2, None);
    let imported = fixture.ok(&[
        "resident",
        "--checkpoint",
        "--config",
        "configs/imported.toml",
        "--import-run",
        "runs/source",
        "--until-pass",
        "288",
    ]);
    let control = fixture.resume("source", "2");
    assert_eq!(imported["logical_digest"], control["logical_digest"]);
    assert!(current(&fixture.run_path("source")));
}
