"""Independent checks for measurement admission and paired qualification gates."""
import json
from pathlib import Path
import tempfile
import unittest

import persistence_memory_study as study


class PersistenceMemoryStudyTests(unittest.TestCase):
    def setUp(self):
        self.protocol = study.read(study.PROTOCOL)

    def test_schema2_storage_matrix_preserves_schedule(self):
        for mode in study.MODES:
            with self.subTest(mode=mode.name):
                config = study.tomllib.loads(study.config_bytes(mode, "trial", 2, Path("model.json")).decode())
                self.assertEqual(config["training"]["stop_after_passes"], 200000064)
                self.assertEqual(config["training"]["epoch_passes"], 96)
                self.assertEqual(config["training"]["variant"], "R1")
                self.assertEqual(config["schema"], 1 if mode.legacy else 2)
                if not mode.legacy:
                    storage = config["storage"]
                    self.assertEqual(storage["save_policy"], mode.save)
                    self.assertEqual(storage["keep_generations"], mode.keep)
                    self.assertEqual(storage.get("zstd_level", 0), mode.zstd)
                    self.assertEqual(storage.get("save_interval_seconds"), 2 if mode.save == "interval" else None)

    def test_command_log_accepts_only_exact_planning_preface(self):
        final = {"status": "ok", "next_pass": 96}
        preface = {"save_policy": "on-exit", "export_blueprint": False, "retention": 1,
                   "loss_warning": ("Unexpected termination can lose all work after the last "
                                    "verified checkpoint. Blueprint files cannot resume training.")}
        self.assertEqual(study.parse_command_json(json.dumps(final)), final)
        self.assertEqual(study.parse_command_json(json.dumps(preface) + "\n" + json.dumps(final)), final)
        for malformed in (json.dumps(final) + "\n" + json.dumps(final),
                          json.dumps(preface) + "\n" + json.dumps(final) + "\n{}",
                          json.dumps(preface) + "\n[]"):
            with self.assertRaises((RuntimeError, ValueError)):
                study.parse_command_json(malformed)

    def test_schema2_launch_omits_cpu_override(self):
        for mode in study.MODES:
            imported = ("source", 1000032) if mode.name == "on-exit" else None
            args = study.resident_args("trainer", mode, "config", 1012032, imported)
            self.assertEqual("--worker-variant" in args, mode.legacy)
            self.assertEqual("--import-run" in args, imported is not None)
            self.assertIn("--checkpoint", args)

    def test_training_thresholds_and_parity(self):
        control = {"semantic": "state", "checkpoint_write_bytes": 1000, "checkpoint_bytes": 100,
                   "elapsed_seconds": 20, "restore_seconds": 10}
        candidate = {**control, "checkpoint_write_bytes": 299, "elapsed_seconds": 17.9}
        settings = self.protocol["training"]
        gate = lambda c: study.paired_training_gates([control] * 3, [c] * 3, settings)
        self.assertTrue(gate(candidate)["qualified"])
        self.assertFalse(gate({**candidate, "semantic": "different"})["qualified"])
        self.assertFalse(gate({**candidate, "checkpoint_write_bytes": 301})["qualified"])
        self.assertFalse(gate({**candidate, "elapsed_seconds": 18.1})["qualified"])
        with self.assertRaises(RuntimeError):
            study.paired_training_gates([control], [candidate], settings)

    def test_codec_requires_restore_and_elapsed_gates(self):
        control = {"semantic": "state", "checkpoint_write_bytes": 1000, "checkpoint_bytes": 100,
                   "elapsed_seconds": 20, "restore_seconds": 10}
        candidate = {**control, "checkpoint_bytes": 79, "elapsed_seconds": 20.9, "restore_seconds": 10.9}
        settings = self.protocol["training"]
        gate = lambda c: study.paired_training_gates([control] * 3, [c] * 3, settings, codec=True)
        self.assertTrue(gate(candidate)["qualified"])
        self.assertFalse(gate({**candidate, "restore_seconds": 11.1})["qualified"])
        self.assertFalse(gate({**candidate, "elapsed_seconds": 21.1})["qualified"])
        self.assertFalse(gate({**candidate, "checkpoint_bytes": 81})["qualified"])

    @staticmethod
    def reader(index, cache=0, throughput=100, p95=100):
        return {"blueprint_digest": "blueprint", "row_stream_digest": "rows", "rows": 100,
                "classification_sha256": "queries",
                "final_memory": {"index_bytes": index, "cache_bytes": cache, "scratch_bytes": 100},
                "workloads": {name: {"timing": {"queries_per_second": throughput, "p95_ns": p95}}
                              for name in ("random", "repeated", "sequential", "concurrent", "full-query")}}

    def test_diagnostic_cap_is_matched_within_aggregate_budget(self):
        for layout in ("legacy", *study.LAYOUTS):
            args = study.diagnostic_args(layout, 256, 16 * study.MIB if layout != "legacy" else 0)
            self.assertEqual(args[args.index("--index-bytes") + 1], 224 * study.MIB)
            self.assertGreater(study.DIAGNOSTIC_INDEX_CAP, 189136440)
            self.assertEqual(args[args.index("--index-layout") + 1], layout)

    def test_inference_gates_independent_workload_and_cache_cost(self):
        settings = self.protocol["inference"]
        control = self.reader(4000)
        candidate = self.reader(380, cache=500, throughput=91, p95=119)
        gate = lambda c: study.paired_inference_gates([control] * 3, [c] * 3, "relative16", settings)
        self.assertTrue(gate(candidate)["qualified"])
        self.assertFalse(gate(self.reader(410))["qualified"])
        self.assertFalse(gate(self.reader(380, cache=3000))["qualified"])
        self.assertFalse(gate(self.reader(380, throughput=89))["qualified"])
        self.assertFalse(gate(self.reader(380, p95=121))["qualified"])
        candidate["workloads"]["random"]["timing"]["p95_ns"] = 121
        result = gate(candidate)
        self.assertFalse(result["qualified"])
        self.assertFalse(result["workloads"]["random"]["qualified"])
        self.assertTrue(result["workloads"]["sequential"]["qualified"])

    def test_independent_comparison_requires_exact_row_and_query_receipt(self):
        control = self.reader(4000)
        candidate = self.reader(380)
        candidate["classification_sha256"] = "different"
        result = study.paired_inference_gates([control] * 3, [candidate] * 3, "relative16",
                                              self.protocol["inference"])
        self.assertFalse(result["parity"])
        self.assertFalse(result["qualified"])

    def test_prior_screen_reconstruction_refuses_changed_measurement(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            folder = root / "commands" / "primary-shared-checksum-256-0-row-benchmark"
            folder.mkdir(parents=True)
            original = self.reader(800)
            expected = {**original, "layout": "shared-checksum", "block_rows": 256,
                        "cache_bytes": 0, "process_peak_bytes": 1234}
            # Prior row phase contains no full-query coverage receipt.
            del original["classification_sha256"]
            del expected["classification_sha256"]
            for filename, value in (("command.log", original), ("benchmark-result.json", expected),
                                    ("measurement.json", {"peak_job_memory_bytes": 1234}),
                                    ("request.json", {"argv": ["arena", "compact-index-benchmark",
                                                               "--index-layout", "shared-checksum",
                                                               "--block-rows", "256", "--cache-mib", "0"]}),
                                    ("complete.json", {})):
                (folder / filename).write_text(json.dumps(value), encoding="utf-8")
            label = "primary-shared-checksum-256-0"
            self.assertEqual(study.verified_screen_record(root, label, expected), expected)
            changed = {**original, "row_stream_digest": "different"}
            (folder / "command.log").write_text(json.dumps(changed), encoding="utf-8")
            with self.assertRaises(RuntimeError):
                study.verified_screen_record(root, label, expected)

    def test_extent_and_invalid_ratios(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "nested").mkdir()
            (root / "nested" / "data").write_bytes(b"abc")
            (root / "data").write_bytes(b"defg")
            self.assertEqual(study.extent(root), 7)
        for control in (0, -1, float("inf"), float("nan")):
            with self.assertRaises(RuntimeError):
                study.reduction(control, 1)


if __name__ == "__main__":
    unittest.main()
