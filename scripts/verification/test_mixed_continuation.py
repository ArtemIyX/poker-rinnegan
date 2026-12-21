"""Small synthetic fixtures for the diagnostic continuation stress analysis."""
from pathlib import Path
import tempfile
import unittest

from mixed_continuation import final_replay_bits, stress_hot_rows, top_reference_rows
from mixed_precision_oracle import F64, round_ieee
from integer_regrets import write_json, v


class HotRowDiagnosticsTests(unittest.TestCase):
    def test_reference_visit_ranking_and_stable_tie_order(self):
        actions = [{"tag": 0, "total": 0}, {"tag": 1, "total": 0}]
        with tempfile.TemporaryDirectory() as work:
            directory = Path(work)
            rows = []
            for bucket, multiplicity in ((3, 5), (1, 7), (2, 7)):
                rows.append(dict(key={"actor": 3, "street": 0, "bucket": bucket, "path": []},
                                 actions=actions, aggregate_bits=[0, 0], multiplicity=multiplicity,
                                 generation=1, next_pass=0, pass_count=96))
            write_json(directory / "pass-000000000000-fixture.json",
                       dict(generation=1, first_pass=0, next_pass=96, records=rows))
            ranked = top_reference_rows(directory, count=2, durable=96)
            self.assertEqual([row["key"]["bucket"] for row in ranked], [1, 2])
            self.assertEqual([row["reference_contribution_visits"] for row in ranked], [7, 7])

    def test_stress_uses_actual_prior_bits_and_tracks_absorption(self):
        key = {"actor": 3, "street": 0, "bucket": 1, "path": []}
        actions = [{"tag": 0, "total": 0}, {"tag": 1, "total": 0}]
        row = dict(key=key, actions=actions, reference_contribution_visits=7)
        semantic = v.canonical_json(key)
        bits64 = {semantic: dict(zip(map(v.canonical_json, actions),
                                     (round_ieee(16777216, F64), round_ieee(-16777216, F64))))}
        bits32 = {semantic: dict(zip(map(v.canonical_json, actions), (0x4b800000, 0xcb800000)))}
        result = stress_hot_rows([row], bits64, bits32, steps=4)
        self.assertTrue(result["synthetic_only"])
        self.assertEqual(len(result["sequences"]), 4)
        repeated = result["sequences"][0]
        self.assertEqual(repeated["reference_contribution_visits"], 7)
        self.assertEqual([action["absorbed_updates"] for action in repeated["actions"]], [4, 4])
        self.assertEqual([action["final_f32_bits"] for action in repeated["actions"]], [0x4b800000, 0xcb800000])
        self.assertEqual([action["final_error_vs_reference_chips"] for action in repeated["actions"]], [1, -1])


if __name__ == "__main__":
    unittest.main()
