"""Milestone 14 qualification driver gates and independent probe decoder."""
import hashlib
import json
from pathlib import Path
import struct
import tempfile
import unittest

from discount_prune import (CURRENT_CONTRACT, R2_PROVENANCE, decode, diagnostic_revisits,
                            drift, frozen_probes, qualification_gate, sufficient_coverage,
                            validate_pruning)


def policy(path, variant, rows):
    counts = [0] * 4
    payload = bytearray()
    for street, seat, bucket, probabilities in rows:
        counts[street] += 1
        payload.extend(struct.pack("<HBBH", 0, street, seat, bucket))
        payload.extend(b"\x02" + b"\0" * 18)
        payload.extend(struct.pack("<2f", *probabilities))
    magic = b"RNGPOL05" if variant == "R2" else b"RNGPOL01"
    content = magic + CURRENT_CONTRACT + (R2_PROVENANCE if variant == "R2" else b"")
    content += bytes(144) + struct.pack("<6Q", 9216, len(rows), *counts) + payload
    path.write_bytes(content + hashlib.sha256(content).digest())


class DiscountPruneQualificationTests(unittest.TestCase):
    def test_variant_policy_decoder_and_missing_keys(self):
        with tempfile.TemporaryDirectory() as directory:
            reference, variant = (Path(directory) / name for name in ("R1", "R2"))
            rows = [(0, 0, 0, (0.5, 0.5)), (0, 0, 1, (0.25, 0.75))]
            policy(reference, "R1", rows)
            probes = frozen_probes(reference)
            policy(variant, "R2", [(0, 0, 0, (0.0, 1.0))])
            left, right = decode(reference, probes), decode(variant, probes)
            report = drift(left, right, probes)["strata"][0]
            self.assertEqual(report["matched"], 1)
            self.assertEqual(report["missing_candidate"], 1)
            self.assertEqual(report["support_changes"], 1)
            self.assertEqual(report["mean_tv"], 0.5)
            self.assertEqual(report["reference_uniform"], 1)
            self.assertFalse(sufficient_coverage({"streets": [{"matched": 31, "seats": 6}]}))

    def test_seed_coverage_gates(self):
        report = {"streets": [{"matched": 32, "seats": 6}] * 4}
        self.assertTrue(sufficient_coverage(report))
        self.assertTrue(sufficient_coverage(report, baseline=True))
        self.assertFalse(sufficient_coverage({"streets": [{"matched": 32, "seats": 5}]}))
        self.assertFalse(sufficient_coverage({"streets": [{"matched": 15, "seats": 6}]}, baseline=True))

    def test_pruning_counter_partition(self):
        passes = {key: [0] * 6 for key in ("warmup", "forced", "random_only", "selective",
                                           "forced_random_overlap")}
        passes["warmup"] = [1536] * 6
        passes["forced"] = [1] * 6
        passes["selective"] = [255] * 6
        state = dict(next_pass=10752, seat_passes=[1792] * 6,
                     counters=dict(pruning_passes=passes, streets=[
                         dict(action_slots=4, pruning=dict(evaluated=3, skipped=1,
                                                            full_evaluated=2, eligible=1,
                                                            protected_mass=1)),
                         *[dict(action_slots=0)] * 3]))
        self.assertEqual(validate_pruning(state)["counts"]["skipped"], 1)
        state["counters"]["streets"][0]["pruning"]["eligible"] = 0
        with self.assertRaises(RuntimeError):
            validate_pruning(state)

    def test_diagnostic_actual_mask_revisit_and_censoring(self):
        with tempfile.TemporaryDirectory() as directory:
            run = Path(directory)
            examples = run / "pruning-examples"
            numeric = run / "numeric-trace"
            examples.mkdir()
            numeric.mkdir()
            key = dict(actor="BTN", street="preflop", bucket=3, path=[{"ActionOrdinal": 1}])
            skipped = dict(key=key, action="fold", probability=0, regret=-8,
                           threshold=-2, reason="eligible", skipped=True, **{"pass": 9216})
            censored = dict(skipped, action="call")
            full = skipped | {"pass": 9315, "reason": "full_pass", "skipped": False}
            (examples / "pass-9216.json").write_text(json.dumps(dict(next_pass=9312, records=[skipped, censored])))
            (examples / "pass-9312.json").write_text(json.dumps(dict(next_pass=9408, records=[full])))
            (numeric / "pass-9312.json").write_text(json.dumps(dict(first_pass=9312, next_pass=9408,
                generation=98, records=[dict(key=dict(actor=0, street=0, bucket=3, path=[{"Action": 1}]),
                                             actions=[dict(tag=0, total=0), dict(tag=2, total=0)],
                                             multiplicity=2, contribution_masks=[1, 1])])))
            report = diagnostic_revisits(run, 9408)
            self.assertEqual(report["actual_later_epoch_revisits"], 1)
            self.assertEqual(report["sampled_full_pass_revisits"], 1)
            self.assertEqual(report["censored_epoch_observations"], 1)

    def test_paired_performance_gates(self):
        base = dict(status="ok", wall_seconds=10, active_passes_per_second=100, nodes_per_pass=10)
        good = dict(base, wall_seconds=10.2, active_passes_per_second=110, nodes_per_pass=9)
        self.assertTrue(qualification_gate("R2", [good] * 3, [base] * 3)["admitted"])
        self.assertTrue(qualification_gate("R3", [good] * 3, [base] * 3)["admitted"])
        self.assertFalse(qualification_gate("R3", [good, good, dict(good, active_passes_per_second=99)],
                                            [base] * 3)["admitted"])
        self.assertFalse(qualification_gate("R2", [dict(good, wall_seconds=12)] * 3, [base] * 3)["admitted"])
        self.assertFalse(qualification_gate("R2", [good], [base])["admitted"])


if __name__ == "__main__":
    unittest.main()
