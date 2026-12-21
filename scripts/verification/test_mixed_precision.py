"""Independent IEEE arithmetic and mixed qualification harness tests."""
from fractions import Fraction
import json
from pathlib import Path
import struct
import tempfile
import unittest
from unittest.mock import patch

import integer_regrets as ir
import mixed_precision_oracle as oracle
import mixed_precision as mixed


def bits64(value):
    return struct.unpack("<Q", struct.pack("<d", value))[0]


class IeeeOracleTests(unittest.TestCase):
    def test_frozen_fixtures_and_signed_zero(self):
        results = oracle.arithmetic_fixtures()
        self.assertEqual(results["range_fixture_64"]["next_bits"], 0xcc137e9c)
        self.assertEqual(results["range_fixture_256"]["next_bits"], 0xcbf8fff5)
        self.assertEqual(results["half_subnormal_negative"]["next_bits"], 0x80000000)
        self.assertEqual(results["negative_zero"]["next_bits"], 0x80000000)
        self.assertEqual(results["overflow"]["status"], "numeric_refusal")

    def test_f64_add_then_f32_narrow_double_rounding(self):
        delta = oracle.power_of_two(-24) + oracle.power_of_two(-53)
        delta_bits = oracle.round_ieee(delta, oracle.F64)
        candidate, result = oracle.next32(0x3f800000, delta_bits)
        self.assertEqual(oracle.decode(candidate, oracle.F64), 1 + oracle.power_of_two(-24))
        self.assertEqual(result, 0x3f800000)
        self.assertEqual(oracle.round_ieee(1 + delta, oracle.F32), 0x3f800001)

    def test_asymmetric_spacing_and_subnormal_boundary(self):
        old = 0x4b800000
        self.assertEqual(oracle.decode(oracle.adjacent32(old, -1), oracle.F32), 16777215)
        self.assertEqual(oracle.decode(oracle.adjacent32(old, 1), oracle.F32), 16777218)
        self.assertEqual(oracle.next32(old, bits64(1))[1], old)
        self.assertEqual(oracle.next32(old, bits64(-1))[1], 0x4b7fffff)
        self.assertEqual(oracle.next32(0x007fffff, bits64(2 ** -149))[1], 0x00800000)
        self.assertEqual(oracle.next32(0x00800000, bits64(-(2 ** -149)))[1], 0x007fffff)
        with self.assertRaises(RuntimeError):
            oracle.adjacent_error(Fraction(16777217), old + 1)

    def test_absorption_synthetic_sequences(self):
        rows = oracle.archived_stress()
        self.assertEqual(len(rows), 6)
        for row in rows:
            if row["sequence"] == "tiny_positive":
                self.assertEqual(row["absorbed"], 1024)
                self.assertEqual(row["final_error_chips"], -512)

    def test_independent_adjacent_tree_reduction_loss(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            archived, fresh = root / "archived", root / "fresh"
            archived.mkdir()
            fresh.mkdir()
            row = dict(key={"path": [], "actor": 3, "street": 2, "bucket": 0},
                       actions=[{"tag": 0, "total": 0}, {"tag": 2, "total": 0}],
                       aggregate_bits=[0, 0], multiplicity=3, generation=1, next_pass=0, pass_count=96)
            contributions = list(map(bits64, (2**53, -(2**53), 1.0, -1.0, -(2**53), 2**53)))
            def write(directory, record):
                ir.write_json(directory / "pass-000000000000-00000000000000000000000000000001.json",
                              dict(generation=1, first_pass=0, next_pass=96, records=[record]))
            write(archived, row)
            write(fresh, dict(row, contribution_bits=contributions))
            measured = oracle.reduction_precision(archived, fresh, root / "nodes.jsonl",
                                                  durable=96, expected_counts=(2, 2))
            self.assertTrue(measured["independent_tree_bit_parity"])
            self.assertEqual(measured["overall"]["tree_nodes"], 4)
            self.assertEqual(measured["overall"]["lost_operands"], 2)
            self.assertEqual(measured["overall"]["lost_absolute_operand_mass"], 2)
            self.assertEqual(measured["overall"]["absolute_aggregate_error"], 2)
            self.assertEqual(measured["overall"]["signed_aggregate_error"], 0)
            self.assertEqual(measured["groups"]["2"]["rounded_nodes"], 2)
            write(fresh, dict(row, contribution_bits=contributions[:-1]))
            with self.assertRaises(RuntimeError):
                oracle.reduction_precision(archived, fresh, root / "bad.jsonl", durable=96)

    def test_archived_style_trace_native_bit_verification(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            key = {"path": [], "actor": 3, "street": 0, "bucket": 0}
            actions = [{"tag": 0, "total": 0}, {"tag": 2, "total": 0}]
            expected64, expected32 = [], []
            for generation, deltas in ((1, [16777216.0, -16777216.0]), (2, [1.0, -1.0])):
                first = (generation - 1) * 96
                bits = list(map(bits64, deltas))
                row = dict(key=key, actions=actions, aggregate_bits=bits, multiplicity=2,
                           generation=generation, next_pass=first, pass_count=96)
                ir.write_json(root / f"pass-{first:012d}.json", dict(generation=generation,
                    first_pass=first, next_pass=first+96, records=[row]))
                for index, (action, delta_bits) in enumerate(zip(actions, bits)):
                    common = dict(key=key, action=action, generation=generation, first_pass=first,
                                  multiplicity=2, delta_bits=delta_bits)
                    prior64 = 0 if generation == 1 else bits64(16777216.0 * (1 if index == 0 else -1))
                    next64 = bits64((16777216.0 + generation - 1) * (1 if index == 0 else -1))
                    prior32 = 0 if generation == 1 else 0x4b800000 | (0x80000000 if index else 0)
                    next32 = 0x4b800000 | (0x80000000 if index else 0)
                    expected64.append(dict(common, prior_bits=prior64, candidate_bits=next64, next_bits=next64))
                    expected32.append(dict(common, prior_bits=prior32, candidate_bits=next64, next_bits=next32))
            def write(path, records):
                path.write_text("\n".join(map(json.dumps, records)) + "\n", encoding="utf-8")
            left, right = root / "f64.jsonl", root / "f32.jsonl"
            write(left, expected64)
            write(right, expected32)
            measured = oracle.replay(root, left, right, root / "oracle.jsonl", durable=192, expected_counts=(4, 2))
            self.assertTrue(measured["bitwise_native_parity"])
            self.assertEqual(measured["overall"]["absorbed"], 2)
            self.assertEqual(measured["overall"]["absorbed_mass"], 2.0)
            expected32[-1]["next_bits"] += 1
            write(right, expected32)
            with self.assertRaises(RuntimeError):
                oracle.replay(root, left, right, root / "bad-oracle.jsonl", durable=192)


class MixedDriverTests(unittest.TestCase):
    def test_unforced_worker_controls(self):
        env = dict(RINNEGAN_WORKER_CPUS="0,2", RINNEGAN_WORKER_PROFILE="1",
                   RINNEGAN_WORKER_PLACEMENT_RECEIPT="1", RINNEGAN_EQUITY_KERNEL="portable",
                   RINNEGAN_WORKER_DEAL_LOCAL_ONLY="1", RINNEGAN_BUILD_REVISION="pinned")
        mixed.clear_worker_experiments(env)
        self.assertEqual(env, {"RINNEGAN_BUILD_REVISION": "pinned"})

    def test_platform_gate_binds_exact_candidate_source(self):
        with tempfile.TemporaryDirectory() as work:
            driver = object.__new__(mixed.MixedPrecision)
            driver.candidate_revision = "a" * 40
            driver.platform_parity = Path(work) / "parity.json"
            source = dict(source_revision=driver.candidate_revision, workspace_sha256="source",
                          lockfile_sha256="lock", verification_script_sha256="script",
                          recovery_script_sha256="script", frozen_script_sha256="script")
            receipt = dict(passed=True, mixed_precision_workers={}, mixed_precision_docker={},
                           mixed_precision_interchange={}, sources=[dict(source) for _ in range(3)])
            ir.write_json(driver.platform_parity, receipt)
            with patch.object(mixed, "source_provenance", return_value={
                    "source_sha256": "source", "cargo_lock_sha256": "lock"}), \
                    patch.object(mixed.v, "sha256", return_value="script"):
                self.assertEqual(driver.platform_gate()["status"], "ok")
                receipt["sources"][1]["workspace_sha256"] = "stale"
                ir.write_json(driver.platform_parity, receipt)
                self.assertEqual(driver.platform_gate()["status"], "unmeasured")

    def test_f32_key_and_config_isolate_integer_fields(self):
        identity = ir.key("test", ir.F32, 17, 96, 9600, "empty")
        self.assertEqual(identity["format"], "f32")
        self.assertIsNone(identity["scale"])
        self.assertEqual(ir.format_token(identity), ir.F32)
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            config = root / "config.toml"
            config.write_text('run_id = "old"\nseed = 17\n[training]\nregret = "f64"\n', encoding="utf-8")
            with patch.object(ir, "fixture", return_value=(config, root / "old")):
                _, run = ir.arm_config(root, root / "model", {"action_layout": "occupied"},
                                       ir.F32, 17, 96, source="a" * 64)
            content = config.read_text(encoding="utf-8")
            self.assertIn('regret = "f32"', content)
            self.assertIn('diagnostic_source = "', content)
            self.assertNotIn("units_per_chip", content)
            self.assertNotIn("rounding", content)
            self.assertNotIn("quantizer", content)
            self.assertIn("f32-seed17", run.name)

    def test_actual_choice_trace_canonical_prefix(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            left, right = root / "f64", root / "f32"
            left.mkdir()
            right.mkdir()
            def record(passed, event, selected, unit53=10):
                return dict(pass_=passed, event=event, key={"actor": 2, "bucket": 3},
                            actions=["Call", "Fold"], policy_bits=[1, 2, 0, 0, 0],
                            selected=selected, unit53=unit53)
            def write(directory, rows):
                for row in rows:
                    row["pass"] = row.pop("pass_")
                ir.write_json(directory / "pass-000000000000-00000000000000000000000000000001.json",
                              dict(first_pass=0, next_pass=96, generation=1, records=[rows[:1], rows[1:]]))
            write(left, [record(0, 0, 0), record(0, 1, 1)])
            write(right, [record(0, 0, 0), record(0, 1, 0)])
            result = mixed.compare_choice_epoch(left, right, 0)
            self.assertEqual(result["kind"], "sampled-choice-divergence")
            self.assertEqual(result["matched_draws"], 2)
            self.assertEqual(result["reference"]["event"], 1)
            self.assertEqual(result["candidate"]["selected"], 0)
            self.assertEqual(result["reference_active_policy_bits"], [1, 2])
            write(right, [record(0, 0, 0), record(0, 1, 0, unit53=20)])
            result = mixed.compare_choice_epoch(left, right, 0)
            self.assertEqual(result["kind"], "trace-alignment-divergence")
            self.assertEqual(result["matched_draws"], 1)

    def test_f32_numeric_refusal_is_distinct(self):
        self.assertEqual(ir.refusal_status({"code": "NUMERIC", "f32_regret": {"prior_bits": 0}}),
                         "numeric_refusal")


if __name__ == "__main__":
    unittest.main()
