"""Milestone 16.5 independent precision and endpoint claim checks."""
import math
from pathlib import Path
import struct
import tempfile
import unittest

from coverage_efficiency import (
    compare_eligibility, fisher_yates, learning_delta, permutation_statistics, precision_projection,
    source_header,
)
from paired_statistics import splitmix64
from policy_averages import CURRENT_CONTRACT


class CoverageEfficiencyTests(unittest.TestCase):
    def test_permutation_is_whole_group_deterministic(self):
        stream = splitmix64(23165)
        first = fisher_yates(8, stream)
        self.assertEqual(sorted(first), list(range(8)))
        self.assertEqual(first, fisher_yates(8, splitmix64(23165)))
        self.assertNotEqual(first, fisher_yates(8, stream))

    def test_rejection_bounded_shuffle(self):
        # For a bound of three, zero is below the rejection threshold.
        result = fisher_yates(3, iter([0, 4, 1]))
        self.assertEqual(result, [0, 2, 1])

    def test_paired_moments_and_influence(self):
        groups = [dict(group_id=i, candidate=[600 * a] + [0] * 5,
                       incumbent=[600 * b] + [0] * 5)
                  for i, (a, b) in enumerate([(0, 0), (1, 1), (2, 2), (3, 10)])]
        result = permutation_statistics(groups, seed=23165, repetitions=100)
        self.assertAlmostEqual(result["paired"]["variance"], 12.25)
        self.assertTrue(result["all_observations_retained"])
        self.assertAlmostEqual(result["paired_mean"], -1.75)
        self.assertIn(3, result["influence"][0]["group_ids"])
        self.assertEqual(len(result["permutation_observations"]), 100)
        self.assertEqual(result, permutation_statistics(groups, seed=23165, repetitions=100))

    def test_precision_projection(self):
        row, = precision_projection(1.0, 4.0, [0.5], 1.96, 0.1)
        self.assertEqual(row["paired_groups"], math.ceil((1.96 / 0.5) ** 2))
        self.assertEqual(row["paired_hands"], row["paired_groups"] * 12)
        self.assertAlmostEqual(row["shuffled_seconds"], row["shuffled_groups"] * .1)

    def test_archive_header_identity(self):
        with tempfile.TemporaryDirectory() as work:
            source = Path(work) / "policy.bin"
            prefix = b"RNGPOL01" + CURRENT_CONTRACT + b"\0" * 128
            suffix = struct.pack("<6Q", 100032, 10, 1, 2, 3, 4) + b"\0" * 32
            source.write_bytes(prefix + struct.pack("<2Q", 17, 1000032) + suffix)
            self.assertEqual(source_header(source)["streets"], [1, 2, 3, 4])
            source.write_bytes(prefix + struct.pack("<2Q", 29, 1000032) + suffix)
            with self.assertRaises(ValueError):
                source_header(source)

    def test_learning_delta(self):
        def report(rate):
            row = {"rates": {"exact": rate}}
            return dict(total=row, by_street_seat=[[row] * 6 for _ in range(4)])
        transition = dict(distinct_new_exact=[2, 1, 0, 0], distinct_lost_exact=[0, 1, 0, 0])
        eligible = learning_delta(report(.2), report(.6), transition, passes=2_000_000, eligible=True)
        self.assertAlmostEqual(eligible["coverage_gain_per_million_additional_passes"], .2)
        self.assertEqual(eligible["net_distinct_keys_per_million_additional_passes"], 1)
        descriptive = learning_delta(report(.2), report(.6), transition, passes=2_000_000, eligible=False)
        self.assertIsNone(descriptive["coverage_gain_per_million_additional_passes"])
        self.assertIsNone(descriptive["net_distinct_keys_per_million_additional_passes"])
        undefined = learning_delta(report(None), report(.6), transition, passes=2_000_000, eligible=True)
        self.assertIsNone(undefined["exact_rate_change"])

    def test_claim_boundary(self):
        first = dict(epoch=96, variant_fingerprint="same", endpoint_manifest="endpoint")
        descendant = dict(epoch=96, variant_fingerprint="same", parent_manifest="endpoint")
        self.assertTrue(compare_eligibility(first, descendant))
        self.assertFalse(compare_eligibility(first, descendant | {"epoch": 384}))
        self.assertFalse(compare_eligibility(first, descendant | {"parent_manifest": "different"}))
        self.assertFalse(compare_eligibility(first, descendant | {"variant_fingerprint": "different"}))


if __name__ == "__main__":
    unittest.main()
