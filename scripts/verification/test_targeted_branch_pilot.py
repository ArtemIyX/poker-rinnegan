"""Independent M19 work, bootstrap, decision and receipt regressions."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import tempfile
import unittest

import targeted_branch_pilot as m19
import verify as v


class TargetedPilotTests(unittest.TestCase):
    def test_equal_work_boundary(self):
        for candidate, expected in ((990, True), (1010, True), (989, False), (1011, False)):
            self.assertEqual(m19.matches_work(1000, candidate), expected)
        self.assertFalse(m19.matches_work(0, 0))

    def test_first_complete_epoch(self):
        self.assertTrue(m19.next_epoch(99, 100, 1))
        self.assertFalse(m19.next_epoch(100, 100, 2))
        self.assertFalse(m19.next_epoch(101, 100, 2))
        self.assertFalse(m19.next_epoch(99, 100, 125))

    def test_bootstrap_paired_ratios(self):
        strata = [[(10, 1, 2)] * 256 for _ in range(8)]
        self.assertEqual(m19.bootstrap(strata, 10), {
            "estimate_pp": 10.0, "lower_pp": 10.0, "upper_pp": 10.0})
        strata[0] = [(0, 0, 0)] * 256
        self.assertEqual(m19.bootstrap(strata, 10)["estimate_pp"], 10.0)
        self.assertIsNone(m19.bootstrap([[(0, 0, 0)] * 256] * 8, 10))

    def test_decision_strict_gates(self):
        evidence = {"trigger_pass": True, "checks_pass": True, "equal_work": True,
                    "interval": {"estimate_pp": 4.0, "lower_pp": 3.0, "upper_pp": 5.0},
                    "nonpassive_gain_pp": [1.0, 2.0], "street_gain_pp": [0.0, 3.0],
                    "safety_groups": 256, "safety_hands": 3072, "safety_upper": 0.0}
        self.assertEqual(m19.verdict(evidence), "recommend_confirmation")
        for field, value, expected in (
                ("interval", {"estimate_pp": 3.0, "lower_pp": 2.0, "upper_pp": 5.0}, "do_not_advance"),
                ("nonpassive_gain_pp", [0.0, 2.0], "do_not_advance"),
                ("street_gain_pp", [None, 2.0], "defer_incomplete"),
                ("street_gain_pp", [-0.01, 2.0], "do_not_advance"),
                ("safety_upper", -0.01, "reject_safety"),
                ("safety_hands", 3071, "defer_incomplete"),
                ("equal_work", False, "reject_checks"),
                ("trigger_pass", False, "defer_trigger")):
            self.assertEqual(m19.verdict(dict(evidence, **{field: value})), expected)

    def test_forged_receipt(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp)
            arm = path / "epoch"
            arm.mkdir()
            request = {"argv": ["trainer"], "cwd": "test", "prior_write_bytes": 0, "reserve_bytes": 10}
            (arm / "request.json").write_text(json.dumps(request), encoding="utf-8")
            (arm / "command.log").write_text("ok", encoding="utf-8")
            receipt = {"request_sha256": v.sha256(arm / "request.json"),
                       "log_sha256": v.sha256(arm / "command.log"),
                       "measurement": {"argv": ["trainer"], "cwd": "test", "application_write_bytes": 10},
                       "cumulative_write_bytes": 11}
            measured = arm / "measurement.json"
            measured.write_text(json.dumps(receipt), encoding="utf-8")
            with self.assertRaisesRegex(RuntimeError, "write counter mismatch"):
                m19.verify_receipts(path, {"commands": [{"directory": "epoch", "sha256": v.sha256(measured)}],
                                           "application_write_bytes": 11})

    def test_bounded_copy_refusal(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp)
            source = path / "source"
            source.mkdir()
            (source / "file").write_bytes(b"example")
            binding = path / "binding.json"
            original = v.inventory(source)
            binding.write_text(json.dumps({"parent_inventory": original}), encoding="utf-8")
            with self.assertRaisesRegex(RuntimeError, "HOST_LIMIT copy envelope"):
                m19.copy_parent_command(argparse.Namespace(source=source, destination=path / "partial",
                                                          binding=binding, max_bytes=3, seconds=10.0))
            self.assertEqual(v.inventory(source), original)
            self.assertLessEqual(m19.extent(path / "partial"), 3)

    def test_forged_approval_cannot_admit(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "pilot.json").write_text(json.dumps({"equal_work": True,
                                                        "binding_sha256": "0" * 64}), encoding="utf-8")
            (root / "binding.json").write_text("{}", encoding="utf-8")
            with self.assertRaisesRegex(RuntimeError, "pilot binding mismatch"):
                m19.verify_pilot(root, root / "manifest.json")


if __name__ == "__main__":
    unittest.main()
