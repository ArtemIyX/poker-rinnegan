"""Topology and frozen matrix tests independent of host topology."""
import unittest
from pathlib import Path
from ryzen_workers import cpu_list, placements, screen_claims, paired_stats, noisy, component_profile, COMPONENT_FIELDS, variant


class Topology(unittest.TestCase):
    def test_ranges(self):
        self.assertEqual(cpu_list("0-2,6,9-10"), {0, 1, 2, 6, 9, 10})

    def test_shuffled_nonadjacent_siblings(self):
        cores = [{2 * i, 101 + i * 7} for i in range(16)]
        first = set().union(*cores[:8])
        second = set().union(*cores[8:])
        matrix = placements(list(reversed(cores)), [(32 << 20, second), (96 << 20, first)], first | second)
        self.assertEqual(set(matrix[8]["l3-96"]), {2 * i for i in range(8)})
        self.assertEqual(set(matrix[8]["l3-32"]), {2 * i for i in range(8, 16)})
        self.assertEqual(set(matrix[16]["l3-96-smt"]), first)
        self.assertEqual(set(matrix[32]["smt"]), first | second)
        self.assertEqual(len(matrix[8]["split"]), 8)

    def test_restricted_core(self):
        cores = [{2 * i, 2 * i + 1} for i in range(16)]
        first = set().union(*cores[:8])
        second = set().union(*cores[8:])
        with self.assertRaises(RuntimeError):
            placements(cores, [(96 << 20, first), (32 << 20, second)], (first | second) - {3})


class Gates(unittest.TestCase):
    def row(self, active=100, command=50, memory=100, peak=100, name="control", repeat=1):
        return {"active_rate": active, "command_rate": command, "rate": active,
                "worker_plus_table_bytes": memory, "worker_plus_table_mib": memory / (1 << 20),
                "os_process_peak_bytes": peak, "variant": name, "repeat": repeat}

    def test_distinct_screen_claims_and_resource_gate(self):
        base = self.row()
        self.assertEqual(screen_claims(self.row(active=106), base), ("speed",))
        self.assertEqual(screen_claims(self.row(active=98, memory=80), base), ("memory",))
        self.assertEqual(screen_claims(self.row(active=106, memory=80), base), ("speed", "memory"))
        self.assertEqual(screen_claims(self.row(active=106, peak=104), base), ())
        self.assertEqual(screen_claims(self.row(active=96, memory=70), base), ())

    def test_deal_only_variant_requires_zero_table(self):
        binary = Path("rinnegan")
        self.assertFalse(variant(binary, 16, "legacy-zero", [], 0).deal_local_only)
        corrected = variant(binary, 16, "deal-zero", [], 0, deal_local_only=True)
        self.assertTrue(corrected.deal_local_only)
        self.assertEqual(corrected.cache_bytes, 0)
        with self.assertRaises(ValueError):
            variant(binary, 16, "invalid", [], 64, deal_local_only=True)

    def test_paired_active_and_inclusive_rates_are_independent(self):
        rows = [self.row(repeat=repeat) for repeat in (1, 2, 3)]
        rows += [self.row(active=110, command=45 if repeat == 1 else 51,
                          memory=80, name="candidate", repeat=repeat) for repeat in (1, 2, 3)]
        checked = paired_stats(rows, "control", "candidate")
        self.assertAlmostEqual(checked["active_median_ratio"], 1.1)
        self.assertAlmostEqual(checked["command_median_ratio"], 1.02)
        self.assertAlmostEqual(checked["worker_plus_table_reduction_percent"], 20)
        self.assertFalse(noisy(checked, "same"))
        self.assertTrue(noisy(checked, "restart"))


class Components(unittest.TestCase):
    def test_components_match_chunks_and_exclude_nested_lookup(self):
        rows = [[384, 0, 3, 0, 0, 0, 100, 30, 5], [384, 1, 4, 0, 0, 0, 100, 30, 5]]
        fields = dict.fromkeys(COMPONENT_FIELDS, 0)
        fields.update(settlement_nanos=5_000, terminal_nanos=10_000, delta_emission_nanos=15_000,
                      delta_lookup_nanos=2_000, chunk_conversion_nanos=5_000, chunk_visits_requests=3)
        suffix = " ".join(f"{key}={value}" for key, value in fields.items())
        log = f"WORKER_COMPONENTS 384 0 3 {suffix}\nWORKER_COMPONENTS 384 1 4 {suffix}"
        report = component_profile(log, rows, required=True)
        self.assertEqual(report["chunks"], 2)
        self.assertEqual(report["totals"]["chunk_visits_requests"], 6)
        self.assertAlmostEqual(report["direct_evaluation_fraction"], .15)
        self.assertAlmostEqual(report["lookup_fraction_including_delta_read"], .07)
        self.assertAlmostEqual(report["delta_emission_and_conversion_fraction"], .20)
        self.assertAlmostEqual(report["residual_traversal_fraction"], .28)
        self.assertIsNone(component_profile("", rows))
        with self.assertRaises(RuntimeError):
            component_profile("", rows, required=True)
        with self.assertRaises(RuntimeError):
            component_profile(log + "\n" + log, rows, required=True)
