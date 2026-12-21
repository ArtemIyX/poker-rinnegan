"""Small independent checks for the Phase 20 verification driver."""
from pathlib import Path
import struct
import tempfile
import unittest

from policy_averages import (
    AVERAGED_CONTRACT, CURRENT_CONTRACT, EPOCH, STARTS, arguments, distances, row_digests,
)


def policy_bytes(averaged, probability, undefined=0):
    data = b"RNGPOL04" + AVERAGED_CONTRACT if averaged else b"RNGPOL01" + CURRENT_CONTRACT
    data += bytes(144) + struct.pack("<Q", 288)
    if averaged:
        data += bytes([1, 1, 0, 0, 0]) + struct.pack("<6Q", 0, 0, 96, 96, 3, 3)
        data += bytes([0, 1]) + bytes(32) + bytes([0])
    data += struct.pack("<5Q", 1, 1, 0, 0, 0)
    data += struct.pack("<HBBH", 0, 0, 0, 0)
    data += bytes([2]) + struct.pack("<BQBQ", 0, 0, 2, 0)
    data += struct.pack("<2f", probability, 1 - probability)
    if averaged:
        data += bytes([undefined])
    return data + bytes(32)


class QualificationTests(unittest.TestCase):
    def test_schedule(self):
        for start in STARTS:
            args = arguments("run", start, "combined")
            self.assertEqual(args[args.index("--average-first-pass") + 1], start + 30 * EPOCH)
            self.assertEqual(args[args.index("--average-count") + 1], 5)
            self.assertNotIn("--average-mode", arguments("run", start, "disabled"))

    def test_street_bits_and_undefined(self):
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / "policy"
            path.write_bytes(policy_bytes(False, 0.5))
            current = row_digests(path)
            path.write_bytes(policy_bytes(True, 0.5))
            averaged = row_digests(path)
            self.assertEqual(current["row_sha256"], averaged["row_sha256"])
            path.write_bytes(policy_bytes(True, 0.5, 1))
            undefined = row_digests(path)
            self.assertEqual(undefined["undefined"], [1, 0, 0, 0])
            self.assertNotEqual(current["row_sha256"][0], undefined["row_sha256"][0])
            self.assertEqual(current["row_sha256"][1:], undefined["row_sha256"][1:])
            path.write_bytes(policy_bytes(True, 0.75))
            changed = row_digests(path)
            self.assertNotEqual(changed["row_sha256"][0], current["row_sha256"][0])
            self.assertEqual(changed["row_sha256"][1:], current["row_sha256"][1:])

    def test_probe_coverage(self):
        left = {"a": [0, "actions", [0.25, 0.75], 0], "b": [1, "actions", [0.5, 0.5], 0]}
        right = {"a": [0, "actions", [0.5, 0.5], 1], "c": [2, "actions", [0.5, 0.5], 0]}
        rows = distances(left, right)
        self.assertEqual(rows[0]["mean_tv"], 0.25)
        self.assertEqual(rows[0]["undefined"], 1)
        self.assertEqual(rows[0]["undefined_mean_tv"], 0.25)
        self.assertIsNone(rows[0]["defined_mean_tv"])
        self.assertEqual(rows[1]["missing_candidate"], 1)
        self.assertEqual(rows[2]["missing_current"], 1)
        self.assertIsNone(rows[3]["mean_tv"])


if __name__ == "__main__":
    unittest.main()
