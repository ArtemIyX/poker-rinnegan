"""Admission, immutable stage binding and descendant telemetry regressions."""
from __future__ import annotations

import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import branch_occupancy_study as study
import branch_occupancy_platform as platform
from job_launcher import run_job


class StudyTests(unittest.TestCase):
    def test_disk_floor_includes_forecast(self):
        resources = {"free_disk_floor_bytes": 50 << 30, "arena_aggregate_bytes": 512 << 20}
        with tempfile.TemporaryDirectory() as work, patch.object(study.v, "peak_working_set", return_value=1024):
            path = Path(work)
            with patch.object(study.shutil, "disk_usage",
                              return_value=type("Disk", (), {"free": (50 << 30) + 99})()):
                with self.assertRaisesRegex(RuntimeError, "plus forecast"):
                    study.admission(path, resources, reserve=100)
            with patch.object(study.shutil, "disk_usage",
                              return_value=type("Disk", (), {"free": (50 << 30) + 100})()):
                gate = study.admission(path, resources, reserve=100)
                self.assertEqual(gate["job_commit_cap_bytes"] + gate["driver_reserve_bytes"], 512 << 20)

    def test_command_receipt_refuses_changed_resume_inputs_or_outputs(self):
        with tempfile.TemporaryDirectory() as work:
            out = Path(work)
            driver = object.__new__(study.Driver)
            driver.out = out
            driver.commands = out / "commands"
            driver.commands.mkdir()
            driver.resources = {"free_disk_floor_bytes": 50 << 30, "arena_aggregate_bytes": 512 << 20}
            driver.arena = driver.protocol = out / "build"
            driver.arena.write_bytes(b"build")
            build_sha = study.v.sha256(driver.arena)
            driver.binding = {"workspace_sha256": "code", "protocol_sha256": build_sha,
                              "arena_sha256": build_sha}
            source = out / "source"
            destination = out / "result"
            source.write_bytes(b"input")
            gate = {"job_commit_cap_bytes": 1000, "aggregate_cap_bytes": 2000, "driver_peak_working_set_bytes": 100}

            def execute(argv, cwd, env, log, cap, **kwargs):
                destination.write_bytes(b"output")
                log.write_text("completed")
                return {"exit": 0, "launch_error": None, "job_verified": True,
                        "job_limit_bytes": cap, "peak_job_memory_bytes": 900,
                        "sampled_peak_job_working_set_bytes": 800,
                        "application_read_bytes": 100, "application_write_bytes": 200}

            with patch.object(study, "admission", return_value=gate), patch.object(study, "run_job", side_effect=execute):
                driver.command("fixture", ["command"], [destination], inputs=[source])
                driver.command("fixture", ["command"], [destination], inputs=[source])
                source.write_bytes(b"changed")
                with self.assertRaisesRegex(RuntimeError, "changed resume inputs"):
                    driver.command("fixture", ["command"], [destination], inputs=[source])
                source.write_bytes(b"input")
                destination.write_bytes(b"corrupted")
                with self.assertRaisesRegex(RuntimeError, "changed stage outputs"):
                    driver.command("fixture", ["command"], [destination], inputs=[source])

    def test_platform_requires_explicit_scenarios_and_baseline(self):
        counts = {"passed": 256, "failed": 0, "ignored": 1}
        output = "\n".join(f"test {scenario} ... ok" for scenario in platform.SCENARIOS)
        platform.test_gate(counts, output)
        with self.assertRaisesRegex(RuntimeError, "did not pass"):
            platform.test_gate(counts, output.replace("io_floor ... ok", "io_floor ... ignored"))
        with self.assertRaisesRegex(RuntimeError, "baseline"):
            platform.test_gate({**counts, "passed": 252}, output)

    @unittest.skipUnless(os.name == "nt", "Windows Job Object accounting")
    def test_job_reports_read_write_and_sampled_working_set(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            path = root / "payload"
            payload_bytes = 1 << 20
            path.write_bytes(b"x" * payload_bytes)
            command = [os.sys.executable, "-c", (
                "from pathlib import Path; import sys,time; "
                "p=Path(sys.argv[1]); data=p.read_bytes(); "
                "p.with_suffix('.copy').write_bytes(data); time.sleep(.5)"), str(path)]
            receipt = run_job(command, root, None, root / "job.log", 128 << 20, sample_working_set=True)
            self.assertEqual(receipt["exit"], 0, receipt)
            self.assertTrue(receipt["job_verified"])
            self.assertGreaterEqual(receipt["application_read_bytes"], payload_bytes, receipt)
            self.assertGreaterEqual(receipt["application_write_bytes"], payload_bytes, receipt)
            self.assertGreater(receipt["sampled_peak_job_working_set_bytes"], 0, receipt)
            self.assertLessEqual(receipt["peak_job_memory_bytes"], 128 << 20, receipt)


if __name__ == "__main__":
    unittest.main()
