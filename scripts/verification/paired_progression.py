"""Inventory retained Phase 21 checkpoints and qualify zero-work earlier policies."""
from __future__ import annotations

import argparse
from contextlib import contextmanager
import ctypes
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import tempfile
import tomllib

import blueprint_export as blueprint
from local12_qualification import GIB, MIB, PRODUCTION_RESERVATIONS, Qualification, copy_run
from paired_arena import publish
import verify as v

ROOT = v.ROOT
FINAL = ROOT / "target/verification/m14-qualification-final"
QUALIFIED = ROOT / "target/verification/m15/qualification"
DEFAULT_OUT = ROOT / "target/verification/m16-5/progression"
INTERNAL_BYTES = 40 * GIB
AVAILABILITY_GUARD = 3 * GIB
PROTOCOL = ROOT / "docs/decisions/paired-arena-v1.json"
SUPPLEMENTAL_PROTOCOL = ROOT / "docs/decisions/coverage-progression-v1.json"


def read(path):
    return json.loads(path.read_text(encoding="utf-8"))


def relative(path):
    return path.relative_to(ROOT).as_posix()


def archived_path(value):
    parts = value.replace("\\", "/").split("/")
    return ROOT.joinpath(*parts[parts.index("target"):])


def candidates(run):
    records = []
    for path in sorted((run / "checkpoints").glob("gen-*/manifest.json")):
        manifest = read(path)
        records.append(dict(path=relative(path), sha256=v.sha256(path),
                            generation=manifest["generation"],
                            pass_boundary=manifest["next_pass"],
                            validation=manifest["validation"],
                            namespace=manifest["namespace"],
                            variant_fingerprint=manifest["trainer"]["learning_fingerprint"],
                            logical_digest=manifest["logical_digest"],
                            physical_digest=manifest["physical_digest"],
                            segments=manifest["segments"], parent=manifest["parent"],
                            trainer_state=manifest["trainer"]["state"],
                            ledger=manifest["limits"]["ledger"], storage=manifest["trainer"]["storage"]))
    return records


def validate_identity(selected, source, boundary, generation):
    pairs = (
        (selected["generation"], generation, "checkpoint generation"),
        (selected["pass_boundary"], boundary, "checkpoint boundary"),
        (selected["validation"], "sealed", "checkpoint sealing"),
        (selected["variant_fingerprint"], source["variant_fingerprint"], "learning fingerprint"),
        (selected["trainer_state"]["identity"]["seed"], source["seed"], "training seed"),
        (selected["trainer_state"]["next_pass"], boundary, "trainer boundary"),
        (selected["trainer_state"]["epoch_passes"], 96, "epoch schedule"),
        (selected["trainer_state"]["committed_epoch"], boundary // 96, "trainer epoch"),
        (selected["trainer_state"]["trainer_generation"], boundary // 96, "trainer generation"),
        (selected["ledger"], {name: value * MIB for name, value in PRODUCTION_RESERVATIONS.items()},
         "checkpoint category reservations"),
        (selected["storage"]["min_free_bytes"], 50 * GIB, "checkpoint disk floor"),
    )
    for actual, expected, description in pairs:
        v.require_matching(actual, expected, description)


def archive_entry(label, source, run, records, selected, digest, *, calibration=False):
    boundary = 9216 if calibration else 96000
    generation = 1 if calibration else source["generation"] - 1
    validate_identity(selected, source, boundary, generation)
    config = run.parents[1] / "configs/local12-pilot.toml"
    raw = tomllib.loads(config.read_text(encoding="utf-8"))
    for actual, expected, description in (
        (raw["seed"], source["seed"], "config seed"),
        (raw["training"]["variant"], source["variant"], "config variant"),
        (raw["training"]["regret"], "f64", "config training precision"),
        (raw["training"]["policy"], "current-v1", "config policy"),
        (raw["training"]["epoch_passes"], 96, "config epoch schedule"),
        (raw["resident_geometry"]["certified"], True, "certified config"),
        (raw["memory"]["environment_gib"], 48, "environment cap"),
        (raw["memory"]["internal_gib"], 40, "internal cap"),
        (raw["storage"]["min_free_gib"], 50, "disk floor"),
    ):
        v.require_matching(actual, expected, description)
    for name, value in PRODUCTION_RESERVATIONS.items():
        v.require_matching(raw["memory"][name + "_gib"] * GIB, value * MIB, name + " reservation")
    v.require_matching(raw["training"]["stop_after_passes"],
                       selected["trainer_state"]["identity"]["stop_after_passes"], "training horizon")
    return dict(label=label, reference=source["label"], source=source, run=relative(run),
                config=relative(config), config_sha256=v.sha256(config), inventory=records,
                archive_sha256=v.inventory(run), selected=selected, selected_digest=digest,
                calibration=calibration)


def plan():
    sources = [item for item in read(QUALIFIED / "source-inventory.json")
               if item["committed_pass"] == 100032]
    v.require_matching(sorted((item["variant"], item["seed"]) for item in sources),
                       [(variant, seed) for variant in ("R1", "R2", "R3") for seed in (17, 29, 43)],
                       "nine distinct local12 sources")
    observed = read(FINAL / "observations.json")
    plans = []
    for item in sources:
        terminal = archived_path(item["manifest"])
        v.require_matching(v.sha256(terminal), item["manifest_sha256"], "qualified terminal manifest")
        run = terminal.parents[2]
        current = read(terminal)
        pointer = (run / "checkpoints/CURRENT").read_text(encoding="utf-8")
        expected = f"resident-current-v1\ngen-{item['generation']:06d}\n{item['m14_manifest_digest']}\n"
        v.require_matching(pointer, expected, "qualified terminal pointer")
        v.require_matching(current["next_pass"], 100032, "qualified terminal boundary")
        parent = current["parent"]
        records = candidates(run)
        earlier = [record for record in records
                   if record["pass_boundary"] < item["committed_pass"]]
        selection = max(earlier, key=lambda record: record["pass_boundary"]) if earlier else None
        if selection is None:
            raise RuntimeError("expected retained 96,000-pass generation")
        terminal_record = next(record for record in records if record["generation"] == item["generation"])
        validate_identity(terminal_record, item, 100032, item["generation"])
        v.require_matching(selection["generation"], parent["generation"], "latest earlier checkpoint parent")
        v.require_matching(selection["namespace"], current["namespace"], "earlier namespace")
        plans.append(archive_entry(f"earlier-{item['variant']}-{item['seed']}", item,
                                   run, records, selection, parent["manifest_digest"]))
    # The calibration is a separately trained R1 horizon and stays distinct from 96K.
    row = next(item for item in observed if item["label"] == "calibration")
    v.require_matching(row["status"], "ok", "calibration archive admission")
    run = archived_path(row["run"])
    records = candidates(run)
    v.require_matching(len(records), 1, "calibration checkpoint count")
    selected = records[0]
    v.require_matching(selected["pass_boundary"], 9216, "calibration boundary")
    reference = next(item for item in sources if item["variant"] == "R1" and item["seed"] == 17)
    v.require_matching(selected["variant_fingerprint"], reference["variant_fingerprint"], "calibration learning fingerprint")
    v.require_matching(selected["logical_digest"], row["result"]["state"]["logical_digest"], "calibration archived logical digest")
    recovery = row["result"]["state"]
    pointer = (run / "checkpoints/CURRENT").read_text(encoding="utf-8").splitlines()
    v.require_matching(pointer[:2], ["resident-current-v1", f"gen-{selected['generation']:06d}"], "calibration pointer")
    if recovery.get("checkpoint"):
        v.require_matching(pointer[2], recovery["checkpoint"]["identity"]["manifest_digest"], "calibration published identity")
    v.require_matching(selected["physical_digest"], recovery["native_state_digest"],
                       "calibration archived physical digest")
    reference_manifest = read(archived_path(reference["manifest"]))
    v.require_matching(selected["namespace"], reference_manifest["namespace"], "calibration namespace")
    v.require_matching(selected["parent"], None, "independent calibration checkpoint")
    plans.append(archive_entry("calibration-R1-17", reference, run, records,
                               selected, pointer[2], calibration=True))
    return plans


def compatible(metadata, reference):
    for field in ("buckets", "variant", "variant_fingerprint", "encoding", "street_policy_ids",
                  "namespace", "seat_order", "fallback", "byte_order"):
        v.require_matching(metadata[field], reference[field], f"earlier compatibility {field}")
    v.require_matching(metadata["source"]["identity"], reference["source"]["identity"], "earlier policy identity")


def verify_archive(entry):
    original = ROOT / entry["run"]
    v.require_matching(v.inventory(original), entry["archive_sha256"], "frozen archive inventory")
    v.require_matching(v.sha256(ROOT / entry["config"]), entry["config_sha256"], "frozen config")


def physical_available():
    """Independent host availability sample used only to permit a single retry."""
    if os.name == "nt":
        class MemoryStatus(ctypes.Structure):
            _fields_ = [("length", ctypes.c_uint32), ("load", ctypes.c_uint32)] + [
                (name, ctypes.c_uint64) for name in
                ("total", "available", "page_total", "page_available", "virtual_total",
                 "virtual_available", "extended_available")]
        status = MemoryStatus()
        status.length = ctypes.sizeof(status)
        if not ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status)):
            raise OSError("GlobalMemoryStatusEx failed")
        return status.available
    with Path("/proc/meminfo").open() as stream:
        return next(int(line.split()[1]) * 1024 for line in stream if line.startswith("MemAvailable:"))


def refusal(result):
    return result.get("state", {}).get("code") == "HOST_LIMIT"


def headroom_record(result, physical):
    message = result.get("state", {}).get("message", "")
    match = re.search(r"remaining allocation headroom (\d+) bytes", message)
    available = int(match[1]) if match else None
    return dict(result=result, physical_available_bytes=physical,
                headroom_bytes=available,
                deficit_bytes=max(0, INTERNAL_BYTES - available) if available is not None else None)


def allow_host_retry(stop, current_physical, retry_used):
    return (not retry_used
            and current_physical > stop["physical_available_bytes"]
            and current_physical - AVAILABILITY_GUARD >= INTERNAL_BYTES)


def preflight(q, entry):
    verify_archive(entry)
    config = ROOT / entry["config"]
    try:
        value, command = q.command(entry["label"] + "-doctor",
                                   ("doctor", "--config", config), config.parent.parent)
        if command["exit"] != 0:
            return dict(status="open", reason="certified preflight refused", state=value, command=command)
        if os.name == "nt":
            v.require_matching(command["job_verified"], True, "certified job enforcement")
            v.require_matching(command["job_limit_bytes"], 48 * GIB, "certified job cap")
        v.require_matching(value["resident_geometry"]["certified"], True, "preflight certification")
        v.require_matching(value["seed"], entry["source"]["seed"], "preflight seed")
        v.require_matching(value["learning_fingerprint"], entry["selected"]["variant_fingerprint"],
                           "preflight learning fingerprint")
        v.require_matching(value["ledger"]["internal_bytes"], INTERNAL_BYTES, "preflight budget")
        v.require_matching(value["ledger"]["environment_bytes"], 48 * GIB, "preflight environment")
        v.require_matching(value["ledger"]["reservations"],
                           {name + "_bytes": value * MIB
                            for name, value in PRODUCTION_RESERVATIONS.items()}, "preflight category budgets")
        v.require_matching(value["training"]["stop_after_passes"],
                           entry["selected"]["trainer_state"]["identity"]["stop_after_passes"],
                           "preflight training horizon")
        if value["host"]["process_bytes"] < INTERNAL_BYTES:
            raise RuntimeError("certified preflight returned insufficient allocation headroom")
        return dict(status="ok", state=value, command=command)
    finally:
        verify_archive(entry)


def verify_source(entry, receipt):
    v.require_matching(receipt["entry"], entry, "frozen source receipt identity")
    source = receipt["source"]
    path = Path(source["source"])
    v.require_matching(v.sha256(path), source["sha256"], "immutable recovered source")
    v.require_matching(path.stat().st_size, source["bytes"], "source size")
    for field, expected in (
        ("generation", entry["selected"]["generation"]),
        ("committed_pass", entry["selected"]["pass_boundary"]),
        ("variant_fingerprint", entry["selected"]["variant_fingerprint"]),
        ("seed", entry["source"]["seed"]),
        ("variant", entry["source"]["variant"]),
    ):
        v.require_matching(source[field], expected, "source " + field)
    with path.open("rb") as stream:
        stream.seek(-32, 2)
        v.require_matching(stream.read(32).hex(), source["source_digest"], "source trailer")
    verify_archive(entry)


def recover(q, entry):
    label = entry["label"]
    selected = entry["selected"]
    original = ROOT / entry["run"]
    verify_archive(entry)
    before = entry["archive_sha256"]
    identity = {"generation": selected["generation"], "manifest_digest": entry["selected_digest"]}
    pointer = f"resident-current-v1\ngen-{identity['generation']:06d}\n{identity['manifest_digest']}\n".encode()
    boundary = selected["pass_boundary"]
    try:
        # Only the disposable copy receives an earlier CURRENT. The trainer
        # validates the manifest digest from the archived child's parent link.
        with tempfile.TemporaryDirectory(prefix=label + "-", dir=q.path) as work:
            copied = Path(work) / "run"
            copy_run(original, copied)
            v.require_matching(v.inventory(copied), before, "isolated checkpoint copy")
            (copied / "checkpoints/CURRENT").write_bytes(pointer)
            snapshot = v.inventory(copied)
            result = q.resume(label + "-zero", copied, boundary, boundary, 96)
            v.require_matching(v.inventory(copied), snapshot, "zero-work recovery preserves snapshot")
            if result["status"] != "ok":
                return dict(result, status="open", reason="zero-work admission refused")
            v.require_matching(result["state"]["certified_profile"], True, "certified recovery")
            state = result["state"]
            v.require_matching(state["recovery"]["identity"], identity, "exact earlier generation")
            v.require_matching(state["recovery"]["fallback"], False, "earlier authoritative pointer")
            v.require_matching(state["logical_digest"], selected["logical_digest"], "earlier logical digest")
            v.require_matching(state["native_state_digest"], selected["physical_digest"], "earlier physical digest")
            exported = q.export(label + "-source", copied, boundary)
            v.require_matching(v.inventory(copied), snapshot, "zero-work export preserves snapshot")
            if exported["status"] != "ok":
                return dict(exported, status="open", reason="source export refused")
            export_command = read(q.path / f"{label}-source.command.json")
            if os.name == "nt":
                v.require_matching(export_command["job_verified"], True, "export job enforcement")
                v.require_matching(export_command["job_limit_bytes"], 48 * GIB, "export job cap")
            v.require_matching(exported["state"]["certified_profile"], True, "certified source export")
            monitor = exported["state"]["host_monitor"]
            v.require_matching(monitor["failure"], None, "export host monitor")
            v.require_matching(monitor["first"]["environment_cap_bytes"], 48 * GIB, "export environment cap")
            if not 0 < monitor["maximum_environment_charge_bytes"] <= 48 * GIB:
                raise RuntimeError("export environment peak outside certified cap")
            v.require_matching(exported["state"]["recovery"]["identity"], identity, "export generation")
            v.require_matching(exported["state"]["recovery"]["fallback"], False, "export authoritative pointer")
            v.require_matching(v.inventory(copied), snapshot, "zero-work recovery and export preserve snapshot")
            source = q.path / f"{label}-source.f32.bin"
            record = dict(label=label, source=str(source), sha256=exported["sha256"],
                          source_digest=exported["state"]["policy_digest"], bytes=source.stat().st_size,
                          variant=entry["source"]["variant"], seed=entry["source"]["seed"],
                          committed_pass=boundary, generation=identity["generation"],
                          variant_fingerprint=selected["variant_fingerprint"], buckets=selected["namespace"]["buckets"][1:])
            receipt = dict(status="ok", entry=entry, source=record, recovery=result, export=exported,
                           export_command=export_command, trainer_sha256=v.sha256(q.executable))
            verify_source(entry, receipt)
            return receipt
    finally:
        verify_archive(entry)


def qualify(q, arena, entry, reference, source_receipt):
    verify_source(entry, source_receipt)
    record = source_receipt["source"]
    model = ROOT / entry["run"] / "cards/manifest.json"
    disk = blueprint.disk_gate(q.path, record["bytes"])
    qualified = blueprint.qualify_source(record, arena, q.evidence, "f32")
    qualified["disk_admission"] = disk
    metadata = qualified["export"]["metadata"]
    compatible(metadata, reference)
    v.require_matching(metadata["source"]["source_boundary"], record["committed_pass"],
                       "earlier blueprint boundary")
    v.require_matching(metadata["generation"], str(record["generation"]), "blueprint generation")
    return dict(status="ok", entry=entry, qualification=qualified, arena_sha256=v.sha256(arena), policy=dict(
        path=relative(Path(qualified["path"])), digest=qualified["export"]["digest"],
        sha256=qualified["sha256"], model=relative(model), model_sha256=v.sha256(model),
        metadata=metadata, audit=qualified["audit"]))


def verify_policy(entry, reference, receipt, source_receipt):
    verify_source(entry, source_receipt)
    v.require_matching(receipt["entry"], entry, "frozen blueprint receipt identity")
    policy = receipt["policy"]
    v.require_matching(v.sha256(ROOT / policy["path"]), policy["sha256"], "immutable blueprint")
    v.require_matching(v.sha256(ROOT / policy["model"]), policy["model_sha256"], "immutable model")
    compatible(policy["metadata"], reference)
    v.require_matching(policy["metadata"]["source"]["source_boundary"],
                       entry["selected"]["pass_boundary"], "blueprint boundary")
    v.require_matching(policy["metadata"]["generation"],
                       str(entry["selected"]["generation"]), "blueprint generation")
    v.require_matching(policy["audit"]["digest"], policy["digest"], "audited blueprint digest")
    v.require_matching(policy["audit"]["source_digest"], source_receipt["source"]["source_digest"],
                       "audited recovered source digest")


@contextmanager
def exclusive_run(out):
    """An OS-held lock releases automatically if an interrupted process exits."""
    with (out / ".lock").open("a+b") as lock:
        if os.name == "nt":
            import msvcrt
            lock.seek(0)
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


def run_attempt(out, entries, trainer, arena, *, inventory_only=False, preflight_only=False):
    inventory_path = out / "inventory.json"
    publish(inventory_path, entries)
    if inventory_only:
        return True

    binding = dict(inventory_sha256=v.sha256(inventory_path), protocol_sha256=v.sha256(PROTOCOL),
                   supplemental_protocol_sha256=v.sha256(SUPPLEMENTAL_PROTOCOL))
    publish(out / "binding.json", binding)
    binding.update(trainer_sha256=v.sha256(trainer), arena_sha256=v.sha256(arena))
    attempt = out / datetime.now(timezone.utc).strftime("attempt-%Y%m%d-%H%M%S-%f")
    q = Qualification(attempt, trainer, ROOT / entries[0]["run"] / "cards")
    references = {item["source"]: item["export"]["metadata"]
                  for item in read(QUALIFIED / "blueprint-inventory.json") if item["encoding"] == "f32"}
    receipts = out / "receipts"
    first_stop = out / "host-stop-1.json"
    second_stop = out / "host-stop-2.json"
    retry_marker = out / "host-retry.json"
    retry_admitted = out / "host-retry-admitted.json"
    blocked = second_stop.exists() or (first_stop.exists() and not retry_admitted.exists())
    retry_used = retry_marker.exists()
    policies = {}
    statuses = {}
    for entry in entries:
        label = entry["label"]
        source_path = receipts / (label + ".source.json")
        policy_path = receipts / (label + ".qualification.json")
        reference = references[entry["reference"]]
        source = None
        try:
            if source_path.exists():
                source = read(source_path)
                verify_source(entry, source)
            if policy_path.exists():
                result = read(policy_path)
                verify_policy(entry, reference, result, source)
            elif source is not None:
                if preflight_only:
                    result = dict(status="open", reason="source already recovered; blueprint pending")
                else:
                    result = qualify(q, arena, entry, reference, source)
                    publish(policy_path, result)
            else:
                physical = physical_available()
                if blocked and not allow_host_retry(read(first_stop), physical, retry_used):
                    result = dict(status="open", reason="HOST_LIMIT: further restores withheld")
                else:
                    retrying = blocked
                    if retrying:
                        publish(retry_marker, dict(physical_available_bytes=physical, entry=label))
                        retry_used = True
                        blocked = False
                    pre = preflight(q, entry)
                    if retrying and pre["status"] == "ok":
                        publish(retry_admitted, pre)
                    if pre["status"] == "ok" and not preflight_only:
                        source = recover(q, entry)
                        if source["status"] == "ok":
                            publish(source_path, source)
                            result = qualify(q, arena, entry, reference, source)
                            publish(policy_path, result)
                        else:
                            result = source
                    elif pre["status"] == "ok":
                        result = dict(status="open", reason="certified preflight admitted; restore pending",
                                      preflight=pre)
                    else:
                        result = pre
                    if refusal(result):
                        stop = second_stop if first_stop.exists() else first_stop
                        publish(stop, headroom_record(result, physical_available()))
                        blocked = True
                        # Do not retry automatically in the invocation that hit HOST_LIMIT.
                        retry_used = True
        except (RuntimeError, OSError, ValueError, KeyError) as error:
            result = {"status": "open", "reason": str(error)}
        publish(attempt / (label + ".qualification.json"), result)
        statuses[label] = {key: result[key] for key in ("status", "reason") if key in result}
        if result["status"] == "ok":
            policies[label + "-f32"] = result["policy"]
        print(label, statuses[label], flush=True)
    receipt = dict(version="paired-arena-progression-v1", policies=policies, statuses=statuses,
                   inventory=relative(inventory_path), **binding)
    publish(attempt / "inputs.json", receipt)
    print("Immutable progression inputs:", attempt / "inputs.json", flush=True)
    return len(policies) == len(entries)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--trainer", type=Path, required=True)
    parser.add_argument("--arena", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--inventory-only", action="store_true")
    mode.add_argument("--preflight-only", action="store_true")
    args = parser.parse_args()
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    with exclusive_run(out):
        completed = run_attempt(out, plan(), args.trainer.resolve(), args.arena.resolve(),
                                inventory_only=args.inventory_only, preflight_only=args.preflight_only)
    if not completed:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
