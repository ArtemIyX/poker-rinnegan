"""Milestone 16.5 qualification boundaries and resume receipts."""
import itertools
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import coverage_qualification as q
import coverage_replay as replay
from coverage_platform import python_named_passed


class QualificationTests(unittest.TestCase):
    def test_claim_boundary(self):
        for statistical, actual, shared in itertools.product((False, True), repeat=3):
            primary = {"statistics": {"superiority": "supported_improvement" if statistical else "inconclusive"},
                       "coverage": {"actual_gate": actual}}
            probes = {"combined_matched_gate": shared}
            for supplemental_exact in (0.0, 1.0):
                result = q.claim_boundary(primary, probes, {
                    "supplemental_exact_fraction": supplemental_exact,
                    "hypothetical_statistical_gate": True,
                    "actual_coverage_gate": True,
                    "promoted": True,
                })
                self.assertEqual(result["promoted"], statistical and actual and shared)
                self.assertFalse(result["diagnostics_can_change_primary_promotion"])

    def test_frozen_progression_bound(self):
        frozen = q.contract()
        protocol = q.paired.read(q.BASE_PROTOCOL)
        studies = q.frozen_studies(protocol)
        self.assertEqual([s["id"] for s in studies], frozen["progression"]["study_ids"])
        self.assertEqual(sum(s["groups"] for s in studies), 1280)
        studies[0]["groups"] = 129
        with self.assertRaises(RuntimeError):
            q.frozen_studies(protocol)

    def test_matched_replay_deduplicates_semantic_keys(self):
        self.assertEqual(replay.phase22_reference("replicate-R1-29-1"), "primary-R1-17-1-f32")
        self.assertEqual(replay.phase22_reference("replicate-R3-43-1"), "replicate-R1-43-1-f32")
        binding = dict(version="v1", artifact="model", rules="rules", menu="menu")
        rows = [dict(index=i, query_digest=f"query{i}", semantic_key="same-key", street=0,
                     seat=1, category="exact") for i in range(2)]
        with tempfile.TemporaryDirectory() as work:
            a = Path(work) / "a.jsonl"
            b = Path(work) / "b.jsonl"
            def write(path, records):
                path.write_text("".join(json.dumps(record) + "\n" for record in [binding, *records]))
            write(a, rows)
            write(b, rows)
            report = replay.matched_summary(replay.matched_keys(a, b))
            self.assertEqual(report[0], dict(distinct_keys=1, seats=[1], attempts=2, meets_gate=False))
            write(b, rows[:1])
            with self.assertRaises(RuntimeError):
                replay.matched_keys(a, b)

    def test_named_platform_test_requires_pass(self):
        named = "test_guarded_resume (test_paired_progression.ProgressionTests.test_guarded_resume)"
        following = "test_other (test_module.Other.test_other) ... ok"
        self.assertTrue(python_named_passed(named + " ... ok\n" + following, "guarded_resume"))
        self.assertTrue(python_named_passed(named + "\nDocstring. ... ok\n" + following,
                                           "guarded_resume"))
        for status in ("skipped 'fixture unavailable'", "expected failure", "FAIL", "ERROR"):
            self.assertFalse(python_named_passed(named + "\nDocstring. ... " + status + "\n" + following,
                                                "guarded_resume"))
        self.assertFalse(python_named_passed(following, "guarded_resume"))
        self.assertFalse(python_named_passed(named + " ... ok\n" + named + " ... skipped 'one'\n",
                                            "guarded_resume"))

    def test_stage_retries_failure_and_preserves_success(self):
        with tempfile.TemporaryDirectory() as work:
            out = Path(work)
            command = ["tool", "arg"]
            # Bind to immutable mock source identity; no qualification process runs.
            with patch.object(q.v, "source_digest", return_value="source"), \
                 patch.object(q, "verification_scripts", return_value={"module.py": "digest"}), \
                 patch.object(q.subprocess, "run", side_effect=[
                     subprocess.CompletedProcess(command, 1),
                     subprocess.CompletedProcess(command, 0),
                 ]) as run:
                self.assertEqual(q.run_stage(out, "stage", command)["exit"], 1)
                self.assertFalse((out / "stage/complete.json").exists())
                success = q.run_stage(out, "stage", command)
                self.assertEqual(success["exit"], 0)
                self.assertEqual(q.run_stage(out, "stage", command), success)
                self.assertEqual(run.call_count, 2)
                with self.assertRaises(RuntimeError):
                    q.run_stage(out, "stage", ["tool", "changed"])
                (out / "stage" / success["log"]).write_text("changed")
                with self.assertRaises(RuntimeError):
                    q.run_stage(out, "stage", command)

    def test_stage_lock_blocks_parallel_execution(self):
        with tempfile.TemporaryDirectory() as work:
            out = Path(work)
            with q._lock_file(out / "qualification.lock"):
                with self.assertRaises(RuntimeError):
                    q._lock_file(out / "qualification.lock")
            with q._lock_file(out / "qualification.lock"):
                pass


if __name__ == "__main__":
    unittest.main()
