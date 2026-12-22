from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import release_qualification as release


class ReleaseQualificationTests(unittest.TestCase):
    def test_scale_receipts_exclude_doctor_receipts(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            segment = root / "scale-124032.receipt.json"
            segment.touch()
            (root / "scale-124032-doctor.receipt.json").touch()
            self.assertEqual(release.scale_receipts(root), [segment])

    def test_retry_rejects_spent_contract_budget(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            previous = root / "previous"
            out = root / "fresh"
            commands = previous / "commands"
            release.publish(commands / "doctor.receipt.json",
                            {"budgeted": False, "state": {"code": "HOST_LIMIT"},
                             "physical_available_bytes": 41 << 30})
            release.publish(commands / "control.receipt.json",
                            {"budgeted": True, "state": {"status": "ok"}})
            with self.assertRaisesRegex(RuntimeError, "budgeted work"):
                release.retry_preflight(previous, out)
            self.assertFalse(out.exists())

    def test_target_forecast_refuses_growth_over_shared_budget(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            for index in range(1, 9):
                boundary = 100032 + index * 24000
                label = f"scale-{boundary}"
                release.publish(root / (label + ".receipt.json"), {
                    "command": {"exit": 0, "elapsed_seconds": 10 + index,
                                "application_write_bytes": 0},
                    "state": {"passes_this_invocation": 24000, "next_pass": boundary}})
                (root / (label + ".telemetry.jsonl")).write_text(
                    '{"sample":{"process_write_bytes":' + str(index * 10_000_000) + '}}\n')
            class Measured:
                commands = root
                @staticmethod
                def usage():
                    return 120, 400_000_000
            forecast = release.target_resource_forecast(Measured(), boundary, 10_000_032)
            self.assertFalse(forecast["admitted"])
            self.assertEqual(len(forecast["full_segment_observations"]), 8)
            self.assertGreater(forecast["projected_remaining_seconds"], 14_400)

    def test_receipt_is_immutable(self):
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / "receipt.json"
            release.publish(path, {"first": True})
            with self.assertRaises(FileExistsError):
                release.publish(path, {"first": False})
            self.assertEqual(release.read(path), {"first": True})

    def test_host_refusal_stops_new_launch_and_reuses_receipt(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            executable = root / "rinnegan.exe"
            config = root / "config.toml"
            executable.write_bytes(b"fixture executable")
            config.write_text("fixture")

            def blocked_job(arguments, cwd, env, log, **kwargs):
                log.write_text("HOST_LIMIT: measured headroom insufficient")
                return {"exit": 3, "elapsed_seconds": 0.1, "job_verified": True}

            with (patch.object(release, "run_job", side_effect=blocked_job) as launch,
                  patch.object(release.shutil, "disk_usage", return_value=type("Disk", (), {"free": 100 << 30})()),
                  patch.object(release.progression, "physical_available", return_value=41 << 30)):
                driver = release.Driver(root, executable, config)
                self.assertFalse(driver.doctor("doctor"))
                self.assertFalse(driver.doctor("doctor"))
                with self.assertRaisesRegex(RuntimeError, "suspended"):
                    driver.doctor("next")
                restarted = release.Driver(root, executable, config)
                with self.assertRaisesRegex(RuntimeError, "suspended"):
                    restarted.doctor("next")
                launch.assert_called_once()
                path = root / "commands/doctor.log"
                path.write_text("changed")
                with self.assertRaises(RuntimeError):
                    driver.doctor("doctor")

    def test_clone_refuses_changed_recovery_input(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            source = root / "source"
            source.mkdir()
            (source / "generation").write_text("sealed")
            destination = root / "copy"
            with patch.object(release.shutil, "disk_usage", return_value=type("Disk", (), {"free": 100 << 30})()):
                release.clone(source, destination)
                release.clone(source, destination)
                (destination / "generation").write_text("altered")
                with self.assertRaises(RuntimeError):
                    release.clone(source, destination)

    def test_interrupted_command_is_not_replayed(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            executable = root / "rinnegan.exe"
            config = root / "config.toml"
            executable.write_bytes(b"fixture executable")
            config.write_text("fixture")
            driver = release.Driver(root, executable, config)
            release.publish(driver.commands / "doctor.started.json", {"interrupted": True})
            with patch.object(release, "run_job") as launch:
                with self.assertRaisesRegex(RuntimeError, "interrupted"):
                    driver.doctor("doctor")
                launch.assert_not_called()


if __name__ == "__main__":
    unittest.main()
