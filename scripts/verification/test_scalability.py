"""Focused timing and selection acceptance for Milestone 11.5."""
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

from scalability import (MIB, TIMED, WARMUP, Scalability, Variant, choose_cache,
                         choose_worker, close_worker_profiles, initial_host_refusal, timing_boundaries)


class ScalabilityAcceptance(unittest.TestCase):
    def test_timing_boundaries(self):
        def phase(epochs, active, digest, checkpoint, other):
            return dict(epochs=epochs, active_epoch_nanos=active,
                        logical_digest_nanos=digest, checkpoint_nanos=checkpoint,
                        other_nanos=other, elapsed_nanos=active + digest + checkpoint + other,
                        worker_traversal_micros=100_000_000)
        warmup = phase(WARMUP, 10, 4, 0, 1)
        timed = phase(TIMED, 100, 8, 20, 2)
        profile = dict(startup_nanos=1, admission_nanos=2, restore_nanos=30,
                       pre_training_nanos=4, warmup_nanos=15, timed_nanos=130,
                       executor_teardown_nanos=1, finish_nanos=7, finish_physical_report_nanos=3,
                       elapsed_nanos=190)
        report = dict(profile=profile, warmup=warmup, timed=timed)
        result = timing_boundaries(report, "same", 200 / 1e9)
        self.assertAlmostEqual(result["active_seconds"], 100 / 1e9)
        self.assertAlmostEqual(result["persistence_seconds"], 64 / 1e9)
        self.assertAlmostEqual(result["unexplained_command_seconds"], 10 / 1e9)
        timed["other_nanos"] += 1
        with self.assertRaises(RuntimeError):
            timing_boundaries(report, "same", 200 / 1e9)

    def test_zero_work_uses_read_only_cli(self):
        experiment = object.__new__(Scalability)
        variant = Variant("candidate", Path("rinnegan"), "w3", 32)
        state = {"certified_profile": True, "checkpoint_published": False}
        with tempfile.TemporaryDirectory() as directory:
            run = Path(directory)
            with patch.object(experiment, "command", return_value=(state, {"exit": 0})) as command:
                with patch("scalability.Qualification.boundary", return_value={"status": "ok"}):
                    experiment.resume(variant, "zero", run, 1_000_320, 0, 16)
                self.assertEqual(command.call_args.args[2],
                                 ["resume", "--run", run, "--additional-epochs", 0])

    def test_retry_only_before_host_admission(self):
        record = dict(status="failed", start=1_000_320,
                      refusal=dict(code="HOST_LIMIT", last_committed_pass=0,
                                   last_durable_pass=None, attempted_epoch=None,
                                   checkpoint_published=False))
        self.assertTrue(initial_host_refusal(record))
        record["refusal"]["last_committed_pass"] = 1_000_704
        self.assertFalse(initial_host_refusal(record))
        record["refusal"]["last_committed_pass"] = 0
        record["refusal"]["code"] = "CAPACITY"
        self.assertFalse(initial_host_refusal(record))

    def test_admission_retry_retains_the_same_durable_copy(self):
        experiment = object.__new__(Scalability)
        experiment.q = Mock()
        experiment.admission_refusals = []
        variant = Variant("candidate", Path("rinnegan"), "w3", 32)
        refusal = dict(code="HOST_LIMIT", last_committed_pass=0, last_durable_pass=None,
                       attempted_epoch=None, checkpoint_published=False)
        success = {"certified_profile": True}
        with tempfile.TemporaryDirectory() as directory:
            run = Path(directory)
            with patch.object(experiment, "command", side_effect=[(refusal, {"exit": 3}),
                                                                  (success, {"exit": 0})]) as command:
                with patch("scalability.Qualification.boundary", side_effect=[{"status": "rejected"},
                                                                             {"status": "ok"}]):
                    with patch("scalability.time.sleep") as pause:
                        result = experiment.resume(variant, "timed", run, 1_000_320, 100, 16)
                pause.assert_called_once_with(60)
                self.assertEqual(result["receipt_label"], "timed-admission-1")
                self.assertEqual([call.args[-1] for call in command.call_args_list], [run, run])
        self.assertEqual(len(experiment.admission_refusals), 1)

    def test_worker_selection_considers_both_worker_counts(self):
        variants = tuple(Variant(name, Path("rinnegan"), name) for name in ("w0", "w1", "w2", "w3"))
        observations = [
            dict(status="ok", variant=variant, workers=workers, rate=rate)
            for variant, rates in (("w0", (100, 100)), ("w1", (100, 110)),
                                   ("w2", (110, 96)), ("w3", (101, 109)))
            for workers, rate in zip((16, 32), rates)
            for _ in range(3)
        ]
        self.assertEqual(choose_worker(observations, variants).name, "w1")

    def test_close_worker_profiles_use_observed_ranges(self):
        variants = tuple(Variant(name, Path("rinnegan"), name) for name in ("w0", "w1", "w2"))
        observations = [
            dict(status="ok", variant=name, workers=16, rate=rate)
            for name, rates in (("w0", (90, 100, 105)), ("w1", (99, 102, 106)), ("w2", (91, 94, 96)))
            for rate in rates
        ]
        self.assertEqual(close_worker_profiles(observations, variants, 16), variants[:2])

    def test_smallest_cache_within_two_percent(self):
        observations = [
            dict(status="ok", rate=rate, cache_mib=budget, cache_granted_bytes=charged * MIB)
            for budget, charged, rate in ((0, 0, 89), (32, 32, 97),
                                          (128, 128, 98.5), (512, 512, 100),
                                          (1024, 1024, 99.5), (None, 64, 98.2))
            for _ in range(3)
        ]
        self.assertEqual(choose_cache(observations), (None, 98.2))
        observations[-1]["status"] = "failed"
        self.assertEqual(choose_cache(observations), (128, 98.5))


if __name__ == "__main__":
    unittest.main()
