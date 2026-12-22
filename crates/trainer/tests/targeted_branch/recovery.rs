use rinnegan_abstraction::{
    MenuId,
    artifact::{ArtifactSpec, VerifiedArtifact, build_artifact},
};
use rinnegan_game::{Action, ValidatedRules};
use rinnegan_store::{ResidentLimits, ResidentStore};
use rinnegan_trainer::{
    PathEdge, RunIdentity, RunLimits,
    adapter::reference_rules,
    epoch::EpochOptions,
    resident::{ForkIdentity, ResidentRun, namespace},
    targeted::TargetTrie,
};
use serde_json::Value;

struct Fixture {
    _directory: tempfile::TempDir,
    rules: ValidatedRules,
    model: VerifiedArtifact,
    identity: RunIdentity,
    limits: RunLimits,
    resident: ResidentLimits,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let rules = reference_rules().unwrap();
        let model = build_artifact(
            &directory.path().join("cards/manifest.json"),
            ArtifactSpec {
                seed: 17,
                buckets: [4; 3],
                training_count: 128,
                held_out_count: 32,
                card_budget_bytes: 32 << 20,
            },
        )
        .unwrap();
        let identity = RunIdentity {
            experiment: [17; 32],
            rules: *rules.fingerprint().as_bytes(),
            menu: *MenuId::SmallV1.digest().as_bytes(),
            artifact: model.identity(),
            seed: 17,
            stop_after_passes: 288,
        };
        Self {
            _directory: directory,
            rules,
            model,
            identity,
            limits: RunLimits::default(),
            resident: ResidentLimits::micro_r1(),
        }
    }

    fn parent(&self) -> ResidentRun {
        let mut run = ResidentRun::new_r1(self.identity, self.limits, self.resident).unwrap();
        run.run_epoch(&self.rules, &self.model, 1).unwrap();
        run
    }

    fn restore(
        &self,
        source: &ResidentRun,
        metadata: &Value,
        fork: Option<&ForkIdentity>,
    ) -> Result<ResidentRun, rinnegan_trainer::TrainError> {
        let rows = source.store().expand().unwrap();
        let store = ResidentStore::import(
            namespace(self.identity),
            self.resident,
            &rows,
            source.generation(),
            source.next_pass(),
        )
        .unwrap();
        ResidentRun::from_checkpoint_targeted_timed(
            store,
            metadata,
            self.identity,
            self.limits,
            self.resident,
            &self.rules,
            &source.logical_digest().unwrap(),
            [4; 3],
            fork,
        )
        .map(|(run, _)| run)
    }

    fn fork(&self, parent: &ResidentRun) -> ForkIdentity {
        let mut observed = Vec::new();
        parent
            .visit_typed_rows::<rinnegan_trainer::TrainError>(|key, actions, _| {
                if observed.last().is_none_or(|(path, _)| *path != key.path) {
                    observed.push((key.path.clone(), actions.to_vec()));
                }
                Ok(())
            })
            .unwrap();
        let mut absent = Vec::new();
        for (path, actions) in &observed {
            for (ordinal, action) in actions.iter().enumerate() {
                if *action == Action::Fold {
                    continue;
                }
                let mut child = path.clone();
                child.push(PathEdge::ActionOrdinal(ordinal as u8));
                if !observed
                    .iter()
                    .any(|(represented, _)| represented.starts_with(&child))
                {
                    absent.push(child);
                }
            }
        }
        absent.sort_by_key(Vec::len);
        absent.truncate(8);
        assert!(!absent.is_empty());
        let trie = TargetTrie::new(absent.clone()).unwrap();
        trie.validate_rules(&self.rules).unwrap();
        ForkIdentity {
            domain: "m19-targeted-micro-fixture-v1".into(),
            parent_logical_digest: parent.logical_digest().unwrap(),
            parent_manifest_digest: blake3::hash(b"fixture parent").to_hex().to_string(),
            predecessor_manifest_digest: None,
            activation_pass: parent.next_pass(),
            selection_digest: trie.digest().unwrap(),
            paths: absent,
            treatment: true,
            trigger_receipt: None,
        }
    }
}

#[test]
fn fork_resume() {
    let fixture = Fixture::new();
    let mut parent = fixture.parent();
    let fork = fixture.fork(&parent);
    let initial = parent.checkpoint_metadata().unwrap();
    let digest = parent.logical_digest().unwrap();
    let semantic = parent.semantic_digest().unwrap();
    let mut stale = fork.clone();
    stale.activation_pass += 96;
    assert!(
        parent
            .activate_targeted_fork(stale, &fixture.rules)
            .is_err()
    );
    let mut present = fork.clone();
    present.paths = vec![vec![PathEdge::ActionOrdinal(1)]];
    present.selection_digest = TargetTrie::new(present.paths.clone())
        .unwrap()
        .digest()
        .unwrap();
    assert!(
        parent
            .activate_targeted_fork(present, &fixture.rules)
            .is_err()
    );
    let mut divergence = fork.clone();
    let mut absent_parent = fork.paths[0].clone();
    absent_parent.push(PathEdge::ActionOrdinal(1));
    divergence.paths = vec![absent_parent];
    let trie = TargetTrie::new(divergence.paths.clone()).unwrap();
    trie.validate_rules(&fixture.rules).unwrap();
    divergence.selection_digest = trie.digest().unwrap();
    assert!(matches!(
        parent.activate_targeted_fork(divergence, &fixture.rules),
        Err(rinnegan_trainer::TrainError::Invalid(
            "targeted fork trigger mismatch"
        ))
    ));
    assert_eq!(parent.checkpoint_metadata().unwrap(), initial);
    let mut control = fixture.restore(&parent, &initial, None).unwrap();
    let mut control_fork = fork.clone();
    control_fork.treatment = false;
    control
        .activate_targeted_fork(control_fork, &fixture.rules)
        .unwrap();
    parent
        .activate_targeted_fork(fork.clone(), &fixture.rules)
        .unwrap();
    assert_eq!(parent.logical_digest().unwrap(), digest);
    assert_eq!(parent.semantic_digest().unwrap(), semantic);
    assert_eq!(parent.targeted_work().unwrap(), Some(0));
    assert!(
        parent
            .activate_targeted_fork(fork.clone(), &fixture.rules)
            .is_err()
    );
    let metadata = parent.checkpoint_metadata().unwrap();
    assert!(fixture.restore(&parent, &metadata, None).is_err());
    let mut wrong = fork.clone();
    wrong.treatment = false;
    assert!(fixture.restore(&parent, &metadata, Some(&wrong)).is_err());
    let mut resumed = fixture.restore(&parent, &metadata, Some(&fork)).unwrap();
    let treatment_report = parent.run_epoch(&fixture.rules, &fixture.model, 1).unwrap();
    let resumed_report = resumed
        .run_epoch(&fixture.rules, &fixture.model, 2)
        .unwrap();
    let control_report = control
        .run_epoch(&fixture.rules, &fixture.model, 1)
        .unwrap();
    assert_eq!(treatment_report.deal_digests.len(), 96);
    assert_eq!(treatment_report.deal_digests, resumed_report.deal_digests);
    assert_eq!(treatment_report.deal_digests, control_report.deal_digests);
    assert_eq!(
        treatment_report.deal_digests,
        (96..192)
            .map(|pass| blake3::hash(
                &rinnegan_cards::deal(fixture.identity.seed, pass).canonical_bytes()
            )
            .to_hex()
            .to_string())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        parent.logical_digest().unwrap(),
        resumed.logical_digest().unwrap()
    );
    assert_eq!(
        parent.checkpoint_metadata().unwrap(),
        resumed.checkpoint_metadata().unwrap()
    );
    assert!(resumed.targeted_work().unwrap().unwrap() > 0);
    assert!(!resumed.targeted_provenance().unwrap().is_empty());
    let metadata = resumed.checkpoint_metadata().unwrap();
    let mut damaged = metadata.clone();
    damaged["targeted"]["provenance"][0]["contributions"] = 0.into();
    assert!(fixture.restore(&resumed, &damaged, Some(&fork)).is_err());
    let mut damaged = metadata.clone();
    damaged["targeted"]["deal_digests"][0] = serde_json::json!(
        blake3::hash(b"incorrect observed deal")
            .to_hex()
            .to_string()
    );
    assert!(fixture.restore(&resumed, &damaged, Some(&fork)).is_err());
    let mut restored = fixture.restore(&resumed, &metadata, Some(&fork)).unwrap();
    restored
        .run_epoch(&fixture.rules, &fixture.model, 1)
        .unwrap();
    parent.run_epoch(&fixture.rules, &fixture.model, 1).unwrap();
    assert_eq!(
        parent.logical_digest().unwrap(),
        restored.logical_digest().unwrap()
    );
    assert_eq!(
        parent.checkpoint_metadata().unwrap(),
        restored.checkpoint_metadata().unwrap()
    );
    println!(
        "M19_FORK_RESUME {}",
        serde_json::json!({"paths": fork.paths, "evaluated_actions": restored.targeted_work().unwrap(), "new_rows": restored.targeted_provenance().unwrap().len(), "logical_digest": restored.logical_digest().unwrap()})
    );
}

#[test]
fn atomic_refusal() {
    let fixture = Fixture::new();
    let mut run = fixture.parent();
    let fork = fixture.fork(&run);
    run.activate_targeted_fork(fork, &fixture.rules).unwrap();
    let before = run.checkpoint_metadata().unwrap();
    let dig = run.logical_digest().unwrap();
    for options in [
        EpochOptions {
            fail_chunk: Some(3),
            ..Default::default()
        },
        EpochOptions {
            stale_chunk: Some(3),
            ..Default::default()
        },
        EpochOptions {
            cancel_chunk: Some(3),
            ..Default::default()
        },
    ] {
        assert!(
            run.run_epoch_with_options(&fixture.rules, &fixture.model, 2, options)
                .is_err()
        );
        assert_eq!(run.checkpoint_metadata().unwrap(), before);
        assert_eq!(run.logical_digest().unwrap(), dig);
        assert_eq!(run.targeted_work().unwrap(), Some(0));
    }
    let mut limited = fixture;
    limited.limits.max_rows = run.store().row_count();
    let mut run = limited.parent();
    let fork = limited.fork(&run);
    run.activate_targeted_fork(fork, &limited.rules).unwrap();
    let before = run.checkpoint_metadata().unwrap();
    let digest = run.logical_digest().unwrap();
    let result = run.run_epoch(&limited.rules, &limited.model, 1);
    assert!(
        matches!(
            result,
            Err(rinnegan_trainer::TrainError::ResourceCapacity { .. })
                | Err(rinnegan_trainer::TrainError::Limit(_))
                | Err(rinnegan_trainer::TrainError::Store(
                    rinnegan_store::StoreError::Capacity { .. }
                ))
        ),
        "{result:?}"
    );
    assert_eq!(run.checkpoint_metadata().unwrap(), before);
    assert_eq!(run.logical_digest().unwrap(), digest);
}
