use rinnegan_arena::{Blueprint, ReaderLimits};
use rinnegan_store::codec::read_manifest;
use rinnegan_trainer::{PathEdge, resident::ForkIdentity, targeted::TargetTrie};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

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
fn config(root: &Path, name: &str) -> PathBuf {
    let path = root.join(format!("configs/{name}.toml"));
    let mut content = include_str!("../../../configs/micro-r1-96.toml")
        .replace("schema = 1", "schema = 2")
        .replace("micro-r1-96-seed17", name)
        .replace("internal_mib = 320", "internal_mib = 352")
        .replace("other_mib = 16", "other_mib = 48");
    content.push_str("\nsave_policy = \"periodic\"\nexport_blueprint = \"on-success\"\n");
    fs::write(&path, content).unwrap();
    path
}
fn current(run: &Path) -> PathBuf {
    let pointer = fs::read_to_string(run.join("checkpoints/CURRENT")).unwrap();
    run.join("checkpoints")
        .join(pointer.lines().nth(1).unwrap())
}
fn blueprint(run: &Path) -> Blueprint {
    let pointer: Value =
        serde_json::from_slice(&fs::read(run.join("BLUEPRINT_CURRENT")).unwrap()).unwrap();
    Blueprint::open(
        &run.join("blueprints")
            .join(pointer["file"].as_str().unwrap()),
        ReaderLimits::default(),
    )
    .unwrap()
}
fn binding(parent: &Path) -> ForkIdentity {
    let (manifest, digest) = read_manifest(&current(parent)).unwrap();
    let bp = blueprint(parent);
    let mut paths = Vec::new();
    for index in 0..bp.row_count() {
        let row = bp.row_at(index).unwrap();
        for ordinal in 1..row.actions.len() {
            let mut child = row.key.path.clone();
            child.push(PathEdge::ActionOrdinal(ordinal as u8));
            if !bp.contains_prefix(&child).unwrap() {
                paths.push(child);
            }
        }
        if !paths.is_empty() {
            break;
        }
    }
    assert!(!paths.is_empty());
    let trie = TargetTrie::new(paths.clone()).unwrap();
    ForkIdentity {
        domain: "m19-targeted-micro-fixture-v1".into(),
        parent_logical_digest: manifest.logical_digest,
        parent_manifest_digest: digest,
        predecessor_manifest_digest: manifest.parent.map(|p| p.manifest_digest),
        activation_pass: manifest.next_pass,
        selection_digest: trie.digest().unwrap(),
        paths,
        treatment: true,
        trigger_receipt: None,
    }
}
#[test]
fn durable_targeted_fork_and_corruption() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    fs::create_dir_all(root.join("configs/rules")).unwrap();
    fs::write(
        root.join("configs/rules/sixmax-v1.toml"),
        include_str!("../../../configs/rules/sixmax-v1.toml"),
    )
    .unwrap();
    for name in ["parent", "treatment", "stale", "ordinary"] {
        config(root, name);
    }
    ok(root, &["cards", "build", "--config", "configs/parent.toml"]);
    ok(
        root,
        &[
            "resident",
            "--checkpoint",
            "--config",
            "configs/parent.toml",
            "--until-pass",
            "96",
        ],
    );
    let parent = root.join("runs/parent");
    let fork = binding(&parent);
    let parent_identity = read_manifest(&current(&parent)).unwrap().1;
    let mut stale = fork.clone();
    stale.parent_manifest_digest = blake3::hash(b"stale").to_hex().to_string();
    fs::write(root.join("stale.json"), serde_json::to_vec(&stale).unwrap()).unwrap();
    assert!(
        !invoke(
            root,
            &[
                "resident",
                "--checkpoint",
                "--config",
                "configs/stale.toml",
                "--import-run",
                "runs/parent",
                "--targeted-fork",
                "stale.json",
                "--until-pass",
                "96"
            ]
        )
        .status
        .success()
    );
    fs::write(root.join("fork.json"), serde_json::to_vec(&fork).unwrap()).unwrap();
    let initial = ok(
        root,
        &[
            "resident",
            "--checkpoint",
            "--config",
            "configs/treatment.toml",
            "--import-run",
            "runs/parent",
            "--targeted-fork",
            "fork.json",
            "--until-pass",
            "96",
        ],
    );
    assert_eq!(initial["logical_digest"], fork.parent_logical_digest);
    assert_eq!(initial["targeted_work"]["evaluated_actions"], 0);
    let trained = ok(
        root,
        &[
            "resume",
            "--run",
            "runs/treatment",
            "--additional-epochs",
            "1",
        ],
    );
    assert_eq!(trained["next_pass"], 192);
    assert!(
        trained["targeted_work"]["evaluated_actions"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert_eq!(
        trained["blueprint"]["targeted_provenance"]["exact_exported_rows"],
        trained["targeted_work"]["new_rows"]
    );
    let verified = ok(
        root,
        &[
            "resume",
            "--run",
            "runs/treatment",
            "--additional-epochs",
            "0",
        ],
    );
    assert_eq!(trained["logical_digest"], verified["logical_digest"]);
    assert_eq!(trained["targeted_work"], verified["targeted_work"]);
    assert_eq!(read_manifest(&current(&parent)).unwrap().1, parent_identity);
    assert!(
        !invoke(
            root,
            &[
                "resident",
                "--checkpoint",
                "--config",
                "configs/ordinary.toml",
                "--import-run",
                "runs/treatment",
                "--until-pass",
                "288"
            ]
        )
        .status
        .success()
    );

    let conversion = invoke(
        root,
        &[
            "regret-convert",
            "--source",
            "runs/treatment",
            "--config",
            "configs/ordinary.toml",
        ],
    );
    assert!(!conversion.status.success());
    assert!(
        String::from_utf8_lossy(&conversion.stderr)
            .contains("diagnostic conversion excludes targeted forks")
    );
    // A corrupted latest payload must be refused; only the earlier valid
    // targeting generation can be recovered. Corrupting both refuses resume.
    let treatment = root.join("runs/treatment");
    let manifest = read_manifest(&current(&treatment)).unwrap().0;
    let latest = treatment.join(format!(
        "targeted-state-{}.json",
        manifest.trainer["targeted_blob"]["digest"]
            .as_str()
            .unwrap()
    ));
    let payload: Value = serde_json::from_slice(&fs::read(&latest).unwrap()).unwrap();
    assert_eq!(payload["deal_digests"].as_array().unwrap().len(), 96);
    let diagnostics: Value =
        serde_json::from_slice(&fs::read(treatment.join("diagnostics/pass-000096.json")).unwrap())
            .unwrap();
    assert_eq!(
        payload["deal_digests"],
        diagnostics["report"]["deal_digests"]
    );
    fs::write(&latest, b"wrong bytes").unwrap();
    let fallback = ok(
        root,
        &[
            "resume",
            "--run",
            "runs/treatment",
            "--additional-epochs",
            "0",
        ],
    );
    assert_eq!(fallback["next_pass"], 96);
    for entry in fs::read_dir(&treatment).unwrap() {
        let entry = entry.unwrap();
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("targeted-state-")
        {
            fs::write(entry.path(), b"wrong bytes").unwrap();
        }
    }
    assert!(
        !invoke(
            root,
            &[
                "resume",
                "--run",
                "runs/treatment",
                "--additional-epochs",
                "1"
            ]
        )
        .status
        .success()
    );
    assert_eq!(read_manifest(&current(&parent)).unwrap().1, parent_identity);
}
