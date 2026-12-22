"""Milestone 16.5 recovery identity and refusal/resumption checks."""
from copy import deepcopy
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import paired_progression as progression


def fixture_identity():
    source = {"variant": "R1", "seed": 17, "variant_fingerprint": "fingerprint", "generation": 6}
    selected = {
        "generation": 5, "pass_boundary": 96000, "validation": "sealed",
        "variant_fingerprint": source["variant_fingerprint"],
        "trainer_state": {"identity": {"seed": 17}, "next_pass": 96000,
                          "epoch_passes": 96, "committed_epoch": 1000, "trainer_generation": 1000},
        "ledger": {key: value * progression.MIB
                   for key, value in progression.PRODUCTION_RESERVATIONS.items()},
        "storage": {"min_free_bytes": 50 * progression.GIB},
    }
    return selected, source


class ProgressionTests(unittest.TestCase):
    def test_progression_identity(self):
        selected, source = fixture_identity()
        progression.validate_identity(selected, source, 96000, 5)
        for key, replacement in (("generation", 6), ("pass_boundary", 9216),
                                 ("variant_fingerprint", "incorrect")):
            with self.subTest(key=key):
                altered = deepcopy(selected)
                altered[key] = replacement
                with self.assertRaises(RuntimeError):
                    progression.validate_identity(altered, source, 96000, 5)
        selected["trainer_state"]["identity"]["seed"] = 29
        with self.assertRaises(RuntimeError):
            progression.validate_identity(selected, source, 96000, 5)
        selected, source = fixture_identity()
        with self.assertRaises(RuntimeError):
            progression.validate_identity(selected, source, 9216, 1)

    def test_guarded_resume(self):
        """Refused preflight never starts a restore; retry preserves receipts."""
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work)
            entries = [{"label": label, "run": label, "reference": label}
                       for label in ("one", "two")]
            references = [{"source": label, "encoding": "f32", "export": {"metadata": {}}}
                          for label in ("one", "two")]
            trainer = arena = folder / "binary"
            trainer.write_bytes(b"binary")
            refused = {"status": "open", "reason": "certified preflight refused",
                       "state": {"code": "HOST_LIMIT",
                                 "message": "remaining allocation headroom 41000000000 bytes"}}
            admitted = {"status": "ok"}
            phases = []
            class Qualification:
                def __init__(self, path, *_):
                    path.mkdir()
                    self.path = path
            def load(path):
                return references if path.name == "blueprint-inventory.json" else progression.json.loads(
                    path.read_text(encoding="utf-8"))
            def recover(q, entry):
                phases.append(entry["label"])
                return {"status": "ok", "source": entry["label"]}
            interrupted = set()
            def qualify(q, arena, entry, reference, source):
                if entry["label"] == "one" and not interrupted:
                    interrupted.add("one")
                    raise OSError("interrupted blueprint publication")
                return {"status": "ok", "policy": {"path": entry["label"]}}
            with patch.object(progression, "Qualification", Qualification), \
                 patch.object(progression, "read", side_effect=load), \
                 patch.object(progression, "relative", side_effect=str), \
                 patch.object(progression, "verify_source"), \
                 patch.object(progression, "verify_policy"), \
                 patch.object(progression, "physical_available", return_value=42 * progression.GIB) as memory, \
                 patch.object(progression, "preflight", return_value=refused) as preflight, \
                 patch.object(progression, "recover", side_effect=recover), \
                 patch.object(progression, "qualify", side_effect=qualify):
                self.assertFalse(progression.run_attempt(folder, entries, trainer, arena))
                self.assertEqual(preflight.call_count, 1)
                self.assertEqual(phases, [])
                stop = (folder / "host-stop-1.json").read_bytes()
                self.assertFalse(progression.run_attempt(folder, entries, trainer, arena))
                self.assertEqual(preflight.call_count, 1)
                memory.return_value = 44 * progression.GIB
                preflight.return_value = admitted
                self.assertFalse(progression.run_attempt(folder, entries, trainer, arena))
                self.assertEqual(phases, ["one", "two"])
                self.assertTrue((folder / "receipts/one.source.json").exists())
                self.assertFalse((folder / "receipts/one.qualification.json").exists())
                self.assertTrue(progression.run_attempt(folder, entries, trainer, arena))
                self.assertEqual(phases, ["one", "two"])
                self.assertEqual((folder / "host-stop-1.json").read_bytes(), stop)

    def test_refused_preflight_preserves_archive(self):
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work)
            original = folder / "run"
            original.mkdir()
            (original / "CURRENT").write_bytes(b"current")
            config = folder / "config.toml"
            config.write_text("config")
            entry = {"label": "example", "run": "run", "config": "config.toml",
                     "archive_sha256": progression.v.inventory(original),
                     "config_sha256": progression.v.sha256(config)}
            class Qualification:
                def command(self, *args):
                    return {"code": "HOST_LIMIT", "message": "refused"}, {"exit": 3}
            with patch.object(progression, "ROOT", folder):
                result = progression.preflight(Qualification(), entry)
                self.assertTrue(progression.refusal(result))
                self.assertEqual(progression.v.inventory(original), entry["archive_sha256"])
                (original / "CURRENT").write_bytes(b"changed")
                with self.assertRaises(RuntimeError):
                    progression.preflight(Qualification(), entry)

    def test_retry_limit(self):
        stop = {"physical_available_bytes": 42 * progression.GIB}
        self.assertFalse(progression.allow_host_retry(stop, 42 * progression.GIB, False))
        self.assertFalse(progression.allow_host_retry(stop, 44 * progression.GIB, True))
        self.assertTrue(progression.allow_host_retry(stop, 44 * progression.GIB, False))

    def test_immutable_publication(self):
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / "receipt.json"
            progression.publish(path, {"source": 1})
            progression.publish(path, {"source": 1})
            with self.assertRaises(RuntimeError):
                progression.publish(path, {"source": 2})
            self.assertEqual(progression.read(path), {"source": 1})


if __name__ == "__main__":
    unittest.main()
