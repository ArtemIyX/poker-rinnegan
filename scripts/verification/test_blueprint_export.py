"""Coverage qualification must count distinct matched keys across all seats."""
import unittest

from blueprint_export import matched_coverage

SEATS = ("BTN", "SB", "BB", "UTG", "HJ", "CO")


def receipt(keys):
    return {"exact_probe_keys": [[i, key] for i, key in enumerate(keys)]}


class MatchedCoverageTests(unittest.TestCase):
    def test_duplicates_cannot_meet_distinct_key_gate(self):
        keys = [{"street": "preflop", "actor": seat, "bucket": 0, "path": []}
                for seat in SEATS]
        report = matched_coverage(receipt(keys * 10), receipt(keys * 10))
        self.assertEqual(report["preflop"]["matched_distinct_keys"], 6)
        self.assertEqual(len(report["preflop"]["matched_seats"]), 6)
        self.assertFalse(report["preflop"]["conclusive"])

    def test_gate_requires_every_seat(self):
        keys = [{"street": "flop", "actor": SEATS[i % 5], "bucket": i, "path": []}
                for i in range(32)]
        report = matched_coverage(receipt(keys), receipt(keys))
        self.assertEqual(report["flop"]["matched_distinct_keys"], 32)
        self.assertFalse(report["flop"]["conclusive"])
        keys[-1]["actor"] = SEATS[-1]
        report = matched_coverage(receipt(keys), receipt(keys))
        self.assertTrue(report["flop"]["conclusive"])
        self.assertFalse(report["river"]["conclusive"])

    def test_matched_query_key_mismatch_fails(self):
        left = [{"street": "preflop", "actor": "BTN", "bucket": 1, "path": []}]
        right = [{"street": "preflop", "actor": "BTN", "bucket": 2, "path": []}]
        with self.assertRaises(RuntimeError):
            matched_coverage(receipt(left), receipt(right))


if __name__ == "__main__":
    unittest.main()
