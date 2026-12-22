use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use rinnegan_cli::evidence::{FileIdentity, ReleaseIdentity, ReleaseManifest, digest_file};
use serde_json::{Value, json};

const CONTRACT: &[u8] = include_bytes!("../../../docs/decisions/release-qualification-v1.json");
const ARCHIVE_SCHEDULE: &str = "ad27c3452e2b0922151124ff1810a5f95ab133240cbf910d6d69bf6bb18c1eaf";

struct Bundle {
    dir: tempfile::TempDir,
    manifest: ReleaseManifest,
}

impl Bundle {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("contract.json"), CONTRACT).unwrap();
        let contract = Self::identity(dir.path(), "contract.json");
        Self {
            dir,
            manifest: ReleaseManifest {
                schema: 1,
                candidate_id: "fixture".into(),
                identity: ReleaseIdentity {
                    build: "a".repeat(64),
                    model: "b".repeat(64),
                    profile: "local12".into(),
                    schedule: "c".repeat(64),
                    run_id: "fixture".into(),
                },
                contract: contract.clone(),
                identity_report: None,
                files: vec![contract],
                receipts: vec![],
                predecessor: None,
            },
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn identity(root: &Path, path: &str) -> FileIdentity {
        let (bytes, blake3) = digest_file(&root.join(path)).unwrap();
        FileIdentity {
            path: path.into(),
            bytes,
            blake3,
        }
    }

    fn file(&mut self, path: &str, value: &Value) -> FileIdentity {
        let target = self.path().join(path);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, serde_json::to_vec(value).unwrap()).unwrap();
        let identity = Self::identity(self.path(), path);
        self.manifest.files.retain(|file| file.path != path);
        self.manifest.files.push(identity.clone());
        identity
    }

    fn receipt(&mut self, name: &str, mut payload: Value) {
        payload["schema"] = json!(1);
        payload["candidate_id"] = json!(self.manifest.candidate_id);
        payload["identity"] = json!(self.manifest.identity);
        self.file(name, &payload);
        if !self.manifest.receipts.contains(&name.to_owned()) {
            self.manifest.receipts.push(name.into());
        }
    }

    fn seal(&self) {
        fs::write(
            self.path().join("release-manifest.json"),
            serde_json::to_vec(&self.manifest).unwrap(),
        )
        .unwrap();
    }

    fn run(&self, command: &str) -> std::process::Output {
        self.seal();
        Command::new(env!("CARGO_BIN_EXE_rinnegan"))
            .arg(command)
            .arg("--bundle")
            .arg(self.path())
            .output()
            .unwrap()
    }

    fn qualify(&self) -> Value {
        let output = self.run("qualify");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn reject(&self, fragment: &str) {
        let output = self.run("verify");
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(fragment),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn job(exit: i32) -> Value {
    json!({"exit":exit,"elapsed_seconds":0.1,"job_verified":true,"job_limit_bytes":48u64 << 30,"peak_job_memory_bytes":12345})
}

#[test]
fn missing_evidence() {
    let mut bundle = Bundle::new();
    let report = bundle.qualify();
    assert_eq!(report["claims"]["admission"]["verdict"], "pending");
    assert_eq!(report["claims"]["training_100032"]["verdict"], "pending");
    bundle.file("doctor.json", &json!({"code":"HOST_LIMIT"}));
    let mut command = job(3);
    command
        .as_object_mut()
        .unwrap()
        .remove("peak_job_memory_bytes");
    bundle.file("command.json", &command);
    bundle.receipt(
        "admission.json",
        json!({"kind":"admission","doctor":"doctor.json","command":"command.json"}),
    );
    bundle.reject("peak_job_memory_bytes");
    bundle.file("command.json", &job(3));
    let report = bundle.qualify();
    assert!(
        report["claims"]["admission"]["detail"]
            .as_str()
            .unwrap()
            .contains("HOST_LIMIT")
    );
    bundle
        .manifest
        .files
        .iter_mut()
        .find(|file| file.path == "doctor.json")
        .unwrap()
        .blake3
        .clear();
    bundle.reject("checksum");
}

fn state(schedule: &str, passes: u64) -> Value {
    json!({
        "status":"ok","next_pass":passes,"last_committed_pass":passes,"last_durable_pass":passes,
        "seat_passes":vec![passes / 6; 6], "potential_lost_passes":0, "logical_digest":"a".repeat(64),
        "native_state_digest":"b".repeat(64),"counters":{"actions":345}, "next_deal":[1,2,3],
        "learning_fingerprint":schedule,"selected_generation":"gen-000005",
        "passes_this_invocation":0,"checkpoint_published":false
    })
}

#[test]
fn recovery_drill() {
    let mut bundle = Bundle::new();
    let mut files = Vec::new();
    for role in [
        "executable",
        "checkpoint_current",
        "checkpoint_previous",
        "model",
        "source",
        "blueprint",
    ] {
        files.push(bundle.file(&format!("predecessor/{role}.json"), &json!({"role":role})));
    }
    let inventory = bundle.file("predecessor-inventory.json", &json!({
        "schema":1,"files":files,
        "roles":{"executable":"predecessor/executable.json","checkpoint_current":"predecessor/checkpoint_current.json",
                 "checkpoint_previous":"predecessor/checkpoint_previous.json","model":"predecessor/model.json",
                 "source":"predecessor/source.json","blueprint":"predecessor/blueprint.json"}
    }));
    bundle.manifest.predecessor = Some(inventory);
    let before = state(ARCHIVE_SCHEDULE, 100032);
    let mut after = before.clone();
    after["recovery"] = json!({"fallback":false});
    bundle.file("before.json", &before);
    bundle.file("after.json", &after);
    bundle.file("recover-command.json", &job(0));
    bundle.receipt("predecessor.json", json!({"kind":"recovery","drill":"predecessor",
        "before":"before.json","after":"after.json","command":"recover-command.json","expected_lost_passes":0}));
    bundle.reject("predecessor generation must name");
    let mut bundle = Bundle::new();
    let schedule = bundle.manifest.identity.schedule.clone();
    let control = state(&schedule, 100032);
    let mut restored = control.clone();
    restored["recovery"] = json!({"fallback":true,"lost_pass_range":[96000,100032]});
    restored["passes_this_invocation"] = json!(4032);
    bundle.file("control.json", &control);
    bundle.file("replayed.json", &restored);
    bundle.file("replay-command.json", &job(0));
    bundle.receipt(
        "newest.json",
        json!({"kind":"recovery","drill":"corrupt_newest","before":"control.json",
        "after":"replayed.json","command":"replay-command.json","expected_lost_passes":4032}),
    );
    assert_eq!(
        bundle.qualify()["claims"]["operator_recovery"]["verdict"],
        "pending"
    );
    bundle.receipt(
        "newest.json",
        json!({"kind":"recovery","drill":"corrupt_newest","before":"control.json",
        "after":"replayed.json","command":"replay-command.json","expected_lost_passes":0}),
    );
    bundle.reject("lost-work disclosure");
}

#[test]
fn claim_boundary() {
    let bundle = Bundle::new();
    let report = bundle.qualify();
    assert_eq!(
        report["claims"]["strategic_superiority"]["verdict"],
        "unsupported"
    );
    assert_eq!(
        report["claims"]["solver_convergence"]["verdict"],
        "unsupported"
    );
    assert_eq!(report["claims"]["training_200000064"]["verdict"], "pending");
    assert_eq!(
        report["claims"]["protected_predecessor"]["verdict"],
        "pending"
    );
    assert_eq!(report["publication_eligible"], false);
    let mut forged = report;
    forged["claims"]["training_200000064"]["verdict"] = json!("verified_feasibility");
    fs::write(
        bundle.path().join("claims.json"),
        serde_json::to_vec(&forged).unwrap(),
    )
    .unwrap();
    bundle.reject("/claims");
}

#[test]
fn seal_does_not_publish_invalid_manifest() {
    let bundle = Bundle::new();
    let draft = tempfile::NamedTempFile::new().unwrap();
    fs::write(
        draft.path(),
        serde_json::to_vec(&json!({
            "candidate_id":"fixture", "identity":bundle.manifest.identity,
            "contract":"contract.json","receipts":["absent.json"],"identity_report":null,
            "predecessor_roles":null
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(rinnegan_cli::evidence::seal(bundle.path(), draft.path()).is_err());
    assert!(!bundle.path().join("release-manifest.json").exists());
}

#[test]
fn negative_release_evidence() {
    let mut bundle = Bundle::new();
    fs::write(bundle.path().join("uncommitted.tmp"), b"partial").unwrap();
    bundle.reject("interrupted publication");
    fs::remove_file(bundle.path().join("uncommitted.tmp")).unwrap();

    bundle.manifest.files.push(FileIdentity {
        path: "../unsafe.json".into(),
        bytes: 0,
        blake3: "0".repeat(64),
    });
    bundle.reject("unsafe evidence path");
    bundle.manifest.files.pop();

    bundle.file("doctor.json", &json!({"code":"HOST_LIMIT"}));
    bundle.file("command.json", &job(3));
    bundle.receipt(
        "admission.json",
        json!({"kind":"admission","doctor":"doctor.json","command":"command.json"}),
    );
    bundle.manifest.receipts.push("admission.json".into());
    bundle.reject("duplicate receipt");
    bundle.manifest.receipts.pop();

    let mut receipt: Value =
        serde_json::from_slice(&fs::read(bundle.path().join("admission.json")).unwrap()).unwrap();
    receipt["identity"]["run_id"] = json!("foreign");
    bundle.file("admission.json", &receipt);
    bundle.reject("cross-run");
    receipt["identity"]["run_id"] = json!("fixture");
    receipt["doctor"] = json!("command.json");
    receipt["command"] = json!("doctor.json");
    bundle.file("admission.json", &receipt);
    bundle.reject("exit");

    let mut archive = Bundle::new();
    archive.file(
        "analysis.json",
        &json!({"study_hash":"0".repeat(64),"statistics":{"paired_net_chips":-89828}}),
    );
    archive.file(
        "groups/group-00000000000000000000.json",
        &json!({"checksum":"forged"}),
    );
    archive.file("python.json", &json!({"status":"pass"}));
    archive.file("replay.json", &json!({"status":"pass"}));
    archive.receipt("archive.json", json!({"kind":"archived_evaluation","analysis":"analysis.json","groups":"groups","python":"python.json","replay":"replay.json"}));
    archive.reject("study_hash");
}

#[test]
fn immutable_receipts_resume_without_overwrite() {
    let directory = tempfile::tempdir().unwrap();
    let path: PathBuf = directory.path().join("receipt.json");
    let original = json!({"status":"complete"});
    rinnegan_cli::evidence::publish_json(&path, &original).unwrap();
    rinnegan_cli::evidence::publish_json(&path, &original).unwrap();
    assert!(rinnegan_cli::evidence::publish_json(&path, &json!({"status":"forged"})).is_err());
    let saved: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(saved, original);
}
