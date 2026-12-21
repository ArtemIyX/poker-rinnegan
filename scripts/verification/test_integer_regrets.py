"""Focused independent checks for the integer qualification driver."""
import json
from pathlib import Path
import struct
import tempfile
import unittest
from unittest.mock import patch

import integer_regrets as ir
import verify as v


class CommonDeltaTest(unittest.TestCase):
    def trace(self, path, generation, delta):
        first_pass = (generation - 1) * 96
        bits = struct.unpack("<Q", struct.pack("<d", delta))[0]
        record = dict(key={"path": [], "actor": 0, "street": 0, "bucket": 3},
                      actions=[{"tag": 0, "total": 0}], aggregate_bits=[bits], multiplicity=2,
                      generation=generation, next_pass=first_pass, pass_count=96)
        path.write_text(json.dumps(dict(generation=generation, first_pass=first_pass,
                                        next_pass=first_pass + 96, records=[record])), encoding="utf-8")
        return path

    def test_exact_dyadic_replay_deduplicates_and_skips_orphans(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            first = self.trace(root / "1.json", 1, 0.5)
            duplicate = self.trace(root / "1-copy.json", 1, 0.5)
            second = self.trace(root / "2.json", 2, 1.5)
            orphan = self.trace(root / "3.json", 3, 5e20)
            result = ir.common_delta_replay([first, duplicate, second, orphan], 1,
                                             root / "state.sqlite", 192)
            self.assertEqual(result["status"], "ok")
            self.assertEqual(result["updates"], 2)
            self.assertEqual(result["rounded_nonzero_to_zero"], 1)
            self.assertEqual(result["max_intermediate_error_chips"], 0.5)
            self.assertEqual(result["final_bias_chips"], 0)
            self.assertEqual(result["min_units"], 2)

    def test_conflicting_duplicate_or_missing_epoch(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            first = self.trace(root / "1.json", 1, 0.5)
            conflict = self.trace(root / "1-copy.json", 1, 1.5)
            third = self.trace(root / "3.json", 3, 1.0)
            with self.assertRaises(RuntimeError):
                ir.common_delta_replay([first, conflict], 1, root / "state.sqlite", 96)
            with self.assertRaises(RuntimeError):
                ir.common_delta_replay([first, third], 1, root / "state2.sqlite", 288)

    def test_wide_bound_and_numeric_refusal(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            first = self.trace(root / "1.json", 1, -2147483648.0)
            second = self.trace(root / "2.json", 2, 4294967295.0)
            third = self.trace(root / "3.json", 3, 1.0)
            accepted = ir.common_delta_replay([first, second], 1, root / "accepted.sqlite", 192)
            self.assertEqual(accepted["max_units"], 2147483647)
            rejected = ir.common_delta_replay([first, second, third], 1, root / "refused.sqlite", 288)
            self.assertEqual(rejected["status"], "numeric_refusal")
            self.assertEqual(rejected["prior_units"], 2147483647)
            self.assertEqual(rejected["attempted_units"], 2147483648)


class AdmissionRetryTest(unittest.TestCase):
    def refusal(self):
        return dict(status="rejected", code="HOST_LIMIT", last_committed_pass=0,
                    last_durable_pass=None, attempted_epoch=None, checkpoint_published=False)

    def test_refused_command_retries_unchanged_run(self):
        with tempfile.TemporaryDirectory() as work:
            run = Path(work) / "run"
            run.mkdir()
            q = object.__new__(ir.IntegerQualification)
            dispatch = [(self.refusal(), {"exit": 3}), ({"status": "ok"}, {"exit": 0})]
            with patch.object(q, "dispatch", side_effect=dispatch) as mocked, patch.object(ir.time, "sleep") as pause:
                result, receipt = q.command("check", ("resume", "--run", run, "--additional-epochs", 0), run)
            self.assertEqual(result["status"], "ok")
            self.assertEqual(receipt["receipt_label"], "check-admission-1")
            self.assertEqual(mocked.call_count, 2)
            pause.assert_called_once_with(60)

    def test_refusal_with_mutated_run_is_not_retried(self):
        with tempfile.TemporaryDirectory() as work:
            run = Path(work) / "run"
            run.mkdir()
            q = object.__new__(ir.IntegerQualification)
            def dispatch(*args):
                checkpoints = run / "checkpoints"
                checkpoints.mkdir()
                (checkpoints / "CURRENT").write_text("unexpected new durable pointer", encoding="utf-8")
                return self.refusal(), {"exit": 3}
            with patch.object(q, "dispatch", side_effect=dispatch) as mocked, patch.object(ir.time, "sleep") as pause:
                with self.assertRaises(RuntimeError):
                    q.command("check", ("resume", "--run", run, "--additional-epochs", 0), run)
            mocked.assert_called_once()
            pause.assert_not_called()

    def test_reuses_legacy_completed_conversion_after_zero_refusal(self):
        with tempfile.TemporaryDirectory() as work:
            directory = Path(work)
            label = "prescreen-legacy-try1"
            run = directory / label / "run"
            config = run / "config"
            config.mkdir(parents=True)
            source_digest, manifest_digest = "a" * 64, "b" * 64
            (config / "micro-r0.toml").write_text(
                '[training]\nregret = "i32"\nunits_per_chip = 4\ndiagnostic_source = "' + source_digest + '"\n',
                encoding="utf-8")
            checkpoints = run / "checkpoints"
            checkpoints.mkdir()
            (checkpoints / "CURRENT").write_text("pointer-v1\ngen-000001\n" + manifest_digest + "\n",
                                                 encoding="utf-8")
            record = {"receipt_directory": str(directory), "label": label, "status": "refused"}
            state = {"status": "ok", "run": str(run), "diagnostic_conversion": {
                "source_manifest_digest": source_digest, "source_next_pass": 1000320},
                "checkpoint": {"identity": {"manifest_digest": manifest_digest}}}
            ir.write_json(directory / (label + ".state.json"), state)
            ir.write_json(directory / (label + ".command.json"), {"exit": 0, "argv": ["rinnegan", "regret-convert"]})
            identity = ir.key("prescreen", 4, 17, 384, 1000320, source_digest)
            recovered, actual, receipt = ir.completed_conversion([record], identity)
            self.assertEqual(recovered, run.resolve())
            self.assertEqual(actual, state)
            self.assertEqual(receipt["receipt_label"], label)
            with self.assertRaises(RuntimeError):
                ir.completed_conversion([record], dict(identity, scale=16))


class MaturePrescreenTest(unittest.TestCase):
    def test_exact_signed_increment_envelope_and_conservative_headroom(self):
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / "trace.json"
            bits = lambda value: struct.unpack("<Q", struct.pack("<d", value))[0]
            record = dict(key={"street": 0}, actions=[{"tag": 0}, {"tag": 1}],
                          aggregate_bits=[bits(-2.5), bits(1.5)], multiplicity=12,
                          generation=2, next_pass=384, pass_count=384)
            ir.write_json(path, dict(generation=2, first_pass=384, next_pass=768, records=[record]))
            bounds = ir.mature_delta_bounds([path], 1, 384)["streets"]
            self.assertEqual(bounds[0]["minimum_increment"], -2)
            self.assertEqual(bounds[0]["maximum_increment"], 2)
            self.assertEqual(bounds[0]["max_multiplicity"], 12)
            extrema = [dict(min_units=-(1 << 31), max_units=(1 << 31) - 2)] + [
                dict(min_units=None, max_units=None) for _ in range(3)]
            result = ir.signed_headroom(bounds, extrema)
            self.assertFalse(result[0]["admitted"])
            self.assertEqual(result[0]["negative_headroom"], -2)
            self.assertEqual(result[0]["positive_headroom"], -1)
            self.assertTrue(all(row["admitted"] for row in result[1:]))
            with self.assertRaises(RuntimeError):
                ir.mature_delta_bounds([path], 1, 768)


class QualificationLogicTest(unittest.TestCase):
    def test_scoped_keys(self):
        original = ir.key("train", 4, 17, 96, 100032, "empty")
        for field, value in (("scale", 16), ("seed", 29), ("schedule", 384),
                             ("horizon", 1000032), ("source", "fork")):
            self.assertNotEqual(ir.identifier(original), ir.identifier(dict(original, **{field: value})))

    def test_policy_gate_sparse_and_failure(self):
        def gate(groups):
            return ir.policy_gate(dict(reference_visit_weights_available=True, fixed_probe_corpus_available=True,
                                       probe={"groups": groups}))
        def street(index, rows=1000, mean=0.005):
            return dict(street=index, action_width=None, visit_frequency_group=None,
                        adequately_sampled=rows >= 1000,
                        matched_weighted_tv=dict(unique_rows=rows, visits=10000, mean=mean, p99=0.05))
        accepted = gate([street(index) for index in range(4)])
        self.assertEqual(accepted["status"], "pass")
        sparse = gate([street(0), street(1, rows=999)])
        self.assertEqual(sparse["status"], "open")
        self.assertTrue(sparse["admitted"])
        bad = gate([street(0, mean=0.0051)])
        self.assertFalse(bad["admitted"])
        self.assertEqual(bad["status"], "fail")
        self.assertEqual(ir.policy_gate({})["status"], "unmeasured")

    def test_hierarchical_bootstrap_preserves_blocks_and_seeds(self):
        result = ir.paired_interval({29: [2.0, 2.0], 43: [-2.0, -2.0], 71: [0.0, 0.0]},
                                    replicates=1000, seed=10)
        self.assertEqual(result["mean_mbb"], 0)
        self.assertGreater(result["upper_95_mbb"], 0)
        self.assertLess(result["lower_95_mbb"], 0)
        self.assertEqual(result, ir.paired_interval({29: [2.0, 2.0], 43: [-2.0, -2.0], 71: [0.0, 0.0]},
                                                  replicates=1000, seed=10))

    def test_duplicate_deal_pairing(self):
        with tempfile.TemporaryDirectory() as work, patch.object(ir, "BLOCKS", 2):
            def arm(label, utilities, decks):
                path = Path(work) / label
                records = [dict(block=index, deck_digest=deck, focal_utilities=values)
                           for index, (deck, values) in enumerate(zip(decks, utilities))]
                path.write_text("\n".join(map(json.dumps, records)), encoding="utf-8")
                return dict(blocks=str(path), blocks_sha256=v.sha256(path))

            reference = arm("reference", [[0] * 6, [0] * 6], ["a", "b"])
            candidate = arm("candidate", [[1] * 6, [-1] * 6], ["a", "b"])
            self.assertEqual(ir.paired_differences(reference, candidate), [10.0, -10.0])
            invalid = arm("invalid", [[1] * 6, [-1] * 6], ["b", "a"])
            with self.assertRaises(RuntimeError):
                ir.paired_differences(reference, invalid)

    def test_first_divergent_action_streams_until_action_changes(self):
        with tempfile.TemporaryDirectory() as work:
            def arm(label, visits, suffix=""):
                path = Path(work) / label
                path.write_text("\n".join(map(json.dumps, visits)) + "\n" + suffix, encoding="utf-8")
                return dict(visits=str(path), visits_sha256=v.sha256(path))

            def visit(ordinal, probabilities):
                return dict(block=0, focal_seat=2, actor=3, street="Turn", actor_draw=0.25,
                            ordinal=ordinal, action={"RaiseTo": 200} if ordinal else "Call",
                            lookup={"key": {"bucket": 3}, "probabilities": probabilities, "category": "Exact"})

            a = visit(0, [0.8, 0.2])
            b = visit(0, [0.6, 0.4])
            c = visit(1, [0.1, 0.9])
            left = arm("left", [a, a], suffix="not parsed after first difference")
            right = arm("right", [b, c], suffix="not parsed after first difference")
            self.assertEqual(ir.first_divergent_action(left, right),
                             dict(visit_index=1, reference=a, candidate=c))
            equal = arm("equal", [b, b])
            self.assertIsNone(ir.first_divergent_action(arm("same", [a, a]), equal))
            with self.assertRaises(RuntimeError):
                ir.first_divergent_action(arm("short", [a]), equal)

    def test_calibration_uses_probe_seed_and_separate_visit_receipt(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            experiment = object.__new__(ir.Experiment)
            experiment.sources = {ir.STARTS[1]: root / "frozen"}
            experiment.path = root
            arm = {"identity": ir.key("train", 4, 17, 96, 100032, "empty"), "run": str(root / "arm")}
            frozen = {"policy": "frozen.bin", "policy_sha256": "frozen"}
            policy = {"policy": "focal.bin", "policy_sha256": "focal"}
            captured = {}
            def command(label, args, cwd):
                captured["args"] = args
                for flag in ("--output", "--visit-output"):
                    Path(args[args.index(flag) + 1]).write_text("evidence", encoding="utf-8")
                return {"status": "ok"}, {"exit": 0}
            experiment.q = type("Q", (), {"path": root, "command": staticmethod(command)})()
            def execute(identity, operation):
                captured["identity"] = identity
                return operation("calibration")
            experiment.execute = execute
            result = experiment.evaluate(arm, frozen, policy, calibration=True)
            self.assertEqual(captured["identity"]["stage"], "calibration-arm")
            self.assertEqual(captured["args"][captured["args"].index("--seed") + 1], ir.PROBE_SEEDS[17])
            self.assertEqual(result["visits_sha256"], v.sha256(Path(result["visits"])))

    def test_equal_byte_memory_is_resource_only(self):
        with tempfile.TemporaryDirectory() as work:
            experiment = object.__new__(ir.Experiment)
            experiment.path = Path(work)
            experiment.geometry = {"payload_slots": 100, "slots_per_shard": 25}
            state = {"store": {"allocated": {"payload": 800, "index": 400}},
                     "peak_category_charge": {"payload": 800, "index": 400}, "forecast": {"admitted": True}}
            reference = {"state": state}
            with patch.object(experiment, "train", return_value={"status": "ok", "state": state}) as train:
                result = experiment.equal_byte_memory(reference, 1)
            train.assert_called_once_with(1, ir.CALIBRATION, ir.HORIZONS[0],
                                          geometry={"payload_slots": 200, "slots_per_shard": 25},
                                          stage="equal-byte-memory")
            self.assertTrue(result["resource_only"])
            self.assertTrue(result["equal_byte_payload_verified"])
            self.assertEqual(result["forecast"], {"admitted": True})
            self.assertEqual(result["expanded_i32_peak_category_charge"]["index"], 400)
            self.assertTrue((Path(work) / "memory-s1-equal-byte.json").is_file())

    def test_calibration_coverage_preserves_unseen_and_forced_counts(self):
        with tempfile.TemporaryDirectory() as work, patch.object(ir, "BLOCKS", 2):
            path = Path(work) / "blocks.jsonl"
            focal = [dict(exact=3, unseen_history=2, unseen_bucket=1, forced=4)] * 4
            opponent = [dict(exact=0, unseen_history=0, unseen_bucket=0, forced=1)] * 4
            records = [dict(block=index, focal_coverage=focal, opponent_coverage=opponent) for index in range(2)]
            path.write_text("\n".join(map(json.dumps, records)), encoding="utf-8")
            stats = ir.aggregate_coverage({"blocks": str(path), "blocks_sha256": v.sha256(path)})
            self.assertEqual(stats["focal_coverage"][0], dict(exact=6, unseen_history=4,
                                                              unseen_bucket=2, forced=8,
                                                              exact_rate=0.5))
            self.assertIsNone(stats["opponent_coverage"][3]["exact_rate"])

    def test_matched_prefix_draws_reset_on_next_focal_rotation(self):
        with tempfile.TemporaryDirectory() as work, patch.object(ir, "BLOCKS", 1):
            root = Path(work)
            def visit(seat, actor, street, draw, ordinal, *, forced=False):
                actions = ["Check"] if forced else ["Call", "Fold"]
                return dict(block=0, focal_seat=seat, actor=actor, street=street,
                            actor_draw=draw, ordinal=ordinal, action=actions[ordinal],
                            lookup=dict(category="Forced" if forced else "Exact",
                                        key=None if forced else {"path": [seat, actor, street]},
                                        actions=actions, probabilities=[1.0] if forced else [0.6, 0.4]))
            reference, candidate = [], []
            for seat in ("BTN", "SB", "BB", "UTG", "HJ", "CO"):
                forced = visit(seat, seat, "preflop", 0, 0, forced=True)
                reference.append(forced)
                candidate.append(forced)
                reference.append(visit(seat, seat, "preflop", 1, 0))
                candidate.append(visit(seat, seat, "preflop", 1, int(seat == "BTN")))
                if seat == "BTN":
                    # Unequal post-divergence tails must both be drained.
                    reference.extend([visit(seat, "SB", "flop", 1, 0), visit(seat, seat, "turn", 2, 0)])
                    candidate.append(visit(seat, "CO", "river", 1, 1))
                else:
                    shared = visit(seat, "BTN", "flop", 1, 0)
                    reference.append(shared)
                    candidate.append(shared)

            def arm(label, rows):
                path = root / label
                path.write_text("\n".join(map(json.dumps, rows)), encoding="utf-8")
                return dict(visits=str(path), visits_sha256=v.sha256(path))

            a, b = arm("reference.jsonl", reference), arm("candidate.jsonl", candidate)
            result = ir.matched_prefix_sensitivity(a, b)
            self.assertEqual(result["hands_compared"], 6)
            self.assertEqual(result["hands_diverged"], 1)
            self.assertEqual(result["hands_identical"], 5)
            self.assertEqual(result["overall"], dict(matched_draws=11, different_ordinals=1, fraction=1 / 11))
            self.assertEqual(result["focal"], dict(matched_draws=6, different_ordinals=1, fraction=1 / 6))
            self.assertEqual(result["frozen_opponents"], dict(matched_draws=5, different_ordinals=0, fraction=0))
            self.assertEqual(result["by_street"]["preflop"]["matched_draws"], 6)
            self.assertEqual(result["by_street"]["flop"]["matched_draws"], 5)
            self.assertEqual(result["by_street"]["river"]["matched_draws"], 0)
            self.assertEqual(result["first_divergent_action"], ir.first_divergent_action(a, b))

            altered = list(candidate)
            altered[1] = dict(altered[1], lookup=dict(altered[1]["lookup"], key={"path": ["wrong"]}))
            with self.assertRaises(RuntimeError):
                ir.matched_prefix_sensitivity(a, arm("misaligned.jsonl", altered))

    def test_sampling_analysis_reuses_retained_arms_without_dispatch(self):
        experiment = object.__new__(ir.Experiment)
        def record(scale):
            identity = ir.key("calibration-arm", scale, ir.CALIBRATION, 96, ir.HORIZONS[0], str(scale),
                              opponent="frozen", evaluation_seed=ir.PROBE_SEEDS[17], blocks=ir.BLOCKS)
            return {"status": "ok", "identity": identity, "visits_sha256": str(scale)}
        reference, candidate = record(0), record(4)
        experiment.observations = {"a": [reference], "b": [candidate]}
        with patch.object(experiment, "calibration_pair", return_value={"status": "ok"}) as pair:
            experiment.run("sampling-analysis")
        pair.assert_called_once_with(reference, candidate, 4, ir.HORIZONS[0])

    def test_refusals_are_retained_without_overwriting_success(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            experiment = object.__new__(ir.Experiment)
            experiment.observations = {}
            experiment.journal = root / "experiments.json"
            experiment.q = type("Q", (), {"path": root})()
            identity = ir.key("train", 4, 17, 96, 9600, "empty")
            first = experiment.execute(identity, lambda label: dict(status="refused", failure=label))
            second = experiment.execute(identity, lambda label: dict(status="ok", evidence=label))
            third = experiment.execute(identity, lambda _: self.fail("successful receipt should be reused"))
            self.assertEqual(second, third)
            self.assertNotEqual(first["label"], second["label"])
            self.assertEqual(len(json.loads(experiment.journal.read_text())[ir.identifier(identity)]), 2)
            other = dict(identity, scale=64)
            rejected = experiment.execute(other, lambda _: dict(status="numeric_refusal"))
            self.assertEqual(rejected, experiment.execute(other, lambda _: self.fail("terminal numeric refusal")))


if __name__ == "__main__":
    unittest.main()
