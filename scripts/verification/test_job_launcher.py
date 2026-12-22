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
