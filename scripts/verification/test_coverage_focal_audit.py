"""Small independent coverage oracle regressions."""
from collections import Counter
import json
from pathlib import Path
import tempfile
import unittest

from coverage_focal_audit import actual_gate, rate, reduce_observations


class FocalAuditTests(unittest.TestCase):
    def test_denominators(self):
        self.assertIsNone(rate(Counter(forced=3))["coverage"])
        self.assertIsNone(rate(Counter(forced=3))["fallback_exposure"])
        counts = Counter(exact=2, unseen_history=1, unseen_bucket=1, undefined_average=1, forced=4)
        self.assertEqual(rate(counts)["coverage"], 0.5)
        self.assertEqual(rate(counts)["fallback_exposure"], 0.6)
        self.assertFalse(actual_gate(counts))
        self.assertTrue(actual_gate(Counter(exact=2, unseen_history=1)))
        self.assertFalse(actual_gate(Counter(exact=2, invalid=1)))

    def test_coverage_replay_fixture(self):
        pairs = []
        for seat in range(6):
            def observation(arm):
                return {"arm": arm, "seat": seat, "street": 0, "pot_category": "limped",
                        "stack_pot_ratio": "below_one", "categories": ["exact", "unseen_bucket"],
                        "matched_exact_key": None}
            pairs.append({"rotation": seat,
                          "candidate": {"coverage": [observation(0)]},
                          "incumbent": {"coverage": [observation(1)]}})
        envelope = {"schema": 2, "complete": True, "record": {
            "group_id": 0, "study_hash": "study", "focal_count": 1, "pairs": pairs}}
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            path = directory / "group-00000000000000000000.json"
            path.write_text(json.dumps(envelope), encoding="utf-8")
            report, digest = reduce_observations(directory, "study", 1)
            self.assertEqual(report["actual_by_arm_street"][0][0]["coverage"], 1.0)
            self.assertEqual(report["actual_by_arm_street"][1][0]["coverage"], 0.0)
            self.assertEqual(report["shadow_by_arm_street"][1][0][0]["coverage"], 1.0)
            self.assertFalse(report["actual_gate"])
            self.assertEqual(len(digest), 64)
            pairs[0]["candidate"]["coverage"][0]["arm"] = 1
            path.write_text(json.dumps(envelope), encoding="utf-8")
            with self.assertRaises(RuntimeError):
                reduce_observations(directory, "study", 1)


if __name__ == "__main__":
    unittest.main()
