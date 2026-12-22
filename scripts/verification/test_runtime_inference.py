"""Independent tests of the frozen runtime qualification gates."""
import copy
import unittest

from runtime_inference import Arm, LEGACY, PRIMARY, PROTOCOL, paired_verdict, read


def receipt(rate=100.0, p95=100.0, index=1000):
    workloads = {key: {"timing": {"queries_per_second": rate, "p95_ns": p95},
                       "query_stream_digest": key}
                 for key in (*PRIMARY, "sequential", "repeated")}
    return {"rows": 10, "blueprint_digest": "bp", "row_stream_digest": "rows",
            "query_stream_digest": "queries", "final_memory": {"index_bytes": index},
            "workloads": workloads, "heldout": {"workloads": copy.deepcopy(workloads)},
            "mixed": {"workloads": copy.deepcopy(workloads)}}


class RuntimeQualification(unittest.TestCase):
    def setUp(self):
        self.gates = read(PROTOCOL)["gates"]
        self.control = [receipt() for _ in range(3)]

    def test_exact_general_qualification(self):
        result = paired_verdict(self.control, [receipt(105, 105, 150) for _ in range(3)], self.gates)
        self.assertTrue(result["qualified"])
        self.assertAlmostEqual(result["score"], 1.05)
        self.assertAlmostEqual(result["index_reduction"], 0.85)

    def test_per_pair_throughput_not_ratio_of_unpaired_medians(self):
        controls = [receipt(100), receipt(300), receipt(100)]
        candidates = [receipt(100, index=100), receipt(300, index=100), receipt(104, index=100)]
        verdict = paired_verdict(controls, candidates, self.gates)
        self.assertEqual(verdict["workloads"]["random"]["throughput_ratio"], 1.0)

    def test_threshold_straddle_extends(self):
        candidates = [receipt(100, index=100), receipt(99, index=100), receipt(101, index=100)]
        verdict = paired_verdict(self.control, candidates, self.gates)
        self.assertTrue(verdict["noisy"])
        self.assertFalse(verdict["qualified"])

    def test_exact_mismatch_terminates(self):
        candidates = [receipt(105, index=100) for _ in range(3)]
        candidates[2]["query_stream_digest"] = "changed"
        with self.assertRaises(RuntimeError):
            paired_verdict(self.control, candidates, self.gates)

    def test_latency_and_index_reject(self):
        self.assertFalse(paired_verdict(self.control, [receipt(120, 115, 100)] * 3, self.gates)["qualified"])
        self.assertFalse(paired_verdict(self.control, [receipt(120, 100, 160)] * 3, self.gates)["qualified"])

    def test_invalid_timing_refusal(self):
        candidate = receipt(105, index=100)
        bad = copy.deepcopy(candidate)
        bad["workloads"]["random"]["timing"]["p95_ns"] = float("nan")
        with self.assertRaises(RuntimeError):
            paired_verdict(self.control, [candidate, candidate, bad], self.gates)

    def test_matched_incumbent_arguments(self):
        self.assertNotIn("--runtime-backend", LEGACY.args())
        arm = Arm(cache=16, strategy="worker-local")
        args = arm.args(workers=32)
        self.assertEqual(args[args.index("--cache-mib") + 1], 16)
        self.assertEqual(args[args.index("--workers") + 1], 32)


if __name__ == "__main__":
    unittest.main()
