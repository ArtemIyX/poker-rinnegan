"""Deadline and cooperative stop behavior for isolated workload launches."""
import os
from pathlib import Path
import sys
import tempfile
import time
import unittest

from job_launcher import run_job


class JobLaunchTests(unittest.TestCase):
    def test_deadline_and_stop_request(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            stop = root / "stop"
            result = run_job(
                [sys.executable, "-c", "import time; time.sleep(20)"],
                root, os.environ.copy(), root / "work.log",
                deadline=time.monotonic() + 3, stop_file=stop,
                stop_after_seconds=0.1,
            )
            self.assertIsNone(result["launch_error"], result)
            self.assertTrue(result["stop_requested"], result)
            self.assertTrue(result["timed_out"], result)
            self.assertEqual(stop.read_bytes(), b"stop\n")
            self.assertLess(result["elapsed_seconds"], 10)

    @unittest.skipUnless(os.name == "nt", "Windows Job Object accounting")
    def test_job_reports_descendant_writes_after_exit(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            payload_bytes = 1024 * 1024
            # The workload writes in a grandchild that exits before the job
            # receipt is collected. The gated supervisor itself writes no payload.
            writer = ("from pathlib import Path; "
                      f"Path('payload').write_bytes(b'x' * {payload_bytes})")
            workload = ("import subprocess, sys; "
                        f"subprocess.run([sys.executable, '-c', {writer!r}], check=True)")
            result = run_job(
                [sys.executable, "-c", workload],
                root, os.environ.copy(), root / "work.log",
            )
            self.assertIsNone(result["launch_error"], result)
            self.assertEqual(result["exit"], 0, result)
            self.assertTrue(result["job_verified"], result)
            self.assertEqual((root / "payload").stat().st_size, payload_bytes)
            self.assertEqual(result["application_write_accounting"],
                             "windows-job-basic-and-io-accounting-v1")
            self.assertGreaterEqual(result["application_write_bytes"], payload_bytes, result)
            self.assertGreaterEqual(result["job_user_cpu_seconds"], 0)
            self.assertGreaterEqual(result["job_kernel_cpu_seconds"], 0)
            self.assertGreaterEqual(result["job_page_faults"], 0)

    def test_expired_deadline_does_not_launch(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            result = run_job(
                [sys.executable, "-c", "raise RuntimeError('must not launch')"],
                root, os.environ.copy(), root / "work.log",
                deadline=time.monotonic() - 1,
            )
            self.assertTrue(result["timed_out"])
            self.assertIsNone(result["exit"])
            self.assertEqual((root / "work.log").read_bytes(), b"")


if __name__ == "__main__":
    unittest.main()
