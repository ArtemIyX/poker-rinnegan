"""Inventory retained Phase 21 checkpoints and qualify zero-work earlier policies."""
from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import tempfile

import blueprint_export as blueprint
from local12_qualification import Qualification, copy_run
import verify as v

ROOT = v.ROOT
FINAL = ROOT / "target/verification/m14-qualification-final"
QUALIFIED = ROOT / "target/verification/m15/qualification"
DEFAULT_OUT = ROOT / "target/verification/m16/progression"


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
                            segments=manifest["segments"], parent=manifest["parent"]))
    return records


def plan():
    sources = [item for item in read(QUALIFIED / "source-inventory.json")
               if item["committed_pass"] == 100032]
    v.require_matching(len(sources), 9, "distinct local12 sources")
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
        if selection:
            v.require_matching(selection["generation"], parent["generation"], "latest earlier checkpoint parent")
            v.require_matching(selection["validation"], "sealed", "earlier sealed checkpoint")
            v.require_matching(selection["namespace"], current["namespace"], "earlier namespace")
            v.require_matching(selection["variant_fingerprint"], item["variant_fingerprint"], "earlier learning fingerprint")
        plans.append(dict(label=f"earlier-{item['variant']}-{item['seed']}",
                          reference=item["label"], source=item, run=relative(run), inventory=records,
                          selected=selection, selected_digest=parent["manifest_digest"] if selection else None))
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
    plans.append(dict(label="calibration-R1-17", reference=reference["label"], source=reference,
                      run=relative(run), inventory=records, selected=selected, selected_digest=pointer[2]))
    return plans


def compatible(metadata, reference):
    for field in ("buckets", "variant", "variant_fingerprint", "encoding", "street_policy_ids",
                  "namespace", "seat_order", "fallback", "byte_order"):
        v.require_matching(metadata[field], reference[field], f"earlier compatibility {field}")
    v.require_matching(metadata["source"]["identity"], reference["source"]["identity"], "earlier policy identity")


def qualify(q, arena, entry, reference):
    label = entry["label"]
    selected = entry["selected"]
    if selected is None:
        return {"status": "open", "reason": "no earlier sealed generation"}
    original = ROOT / entry["run"]
    model = original / "cards/manifest.json"
    before = v.inventory(original)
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
            if result["status"] != "ok":
                return {"status": "open", "reason": "zero-work admission refused", "recovery": result}
            state = result["state"]
            v.require_matching(state["recovery"]["identity"], identity, "exact earlier generation")
            v.require_matching(state["recovery"]["fallback"], False, "earlier authoritative pointer")
            v.require_matching(state["logical_digest"], selected["logical_digest"], "earlier logical digest")
            v.require_matching(state["native_state_digest"], selected["physical_digest"], "earlier physical digest")
            exported = q.export(label + "-source", copied, boundary)
            if exported["status"] != "ok":
                return {"status": "open", "reason": "source export refused", "export": exported}
            v.require_matching(exported["state"]["recovery"]["identity"], identity, "export generation")
            v.require_matching(exported["state"]["recovery"]["fallback"], False, "export authoritative pointer")
            v.require_matching(v.inventory(copied), snapshot, "zero-work recovery and export preserve snapshot")
            source = q.path / f"{label}-source.f32.bin"
            record = dict(label=label, source=str(source), sha256=exported["sha256"],
                          source_digest=exported["state"]["policy_digest"], bytes=source.stat().st_size,
                          variant=entry["source"]["variant"], seed=entry["source"]["seed"],
                          committed_pass=boundary, generation=identity["generation"],
                          variant_fingerprint=selected["variant_fingerprint"], buckets=selected["namespace"]["buckets"][1:])
            with source.open("rb") as stream:
                stream.seek(-32, 2)
                v.require_matching(stream.read(32).hex(), record["source_digest"], "source trailer")
            disk = blueprint.disk_gate(q.path, source.stat().st_size)
            qualified = blueprint.qualify_source(record, arena, q.evidence, "f32")
            qualified["disk_admission"] = disk
            metadata = qualified["export"]["metadata"]
            compatible(metadata, reference)
            v.require_matching(metadata["source"]["source_boundary"], boundary, "earlier blueprint boundary")
            return dict(status="ok", source=record, recovery=result, export=exported,
                        qualification=qualified, policy=dict(
                            path=relative(Path(qualified["path"])), digest=qualified["export"]["digest"],
                            sha256=qualified["sha256"], model=relative(model), model_sha256=v.sha256(model),
                            metadata=metadata, audit=qualified["audit"]))
    finally:
        v.require_matching(v.inventory(original), before, "preserved original archived run")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--trainer", type=Path, required=True)
    parser.add_argument("--arena", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument("--inventory-only", action="store_true")
    args = parser.parse_args()
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    attempt = out / datetime.now(timezone.utc).strftime("attempt-%Y%m%d-%H%M%S")
    entries = plan()
    if args.inventory_only:
        evidence = v.Evidence(attempt)
        evidence.write_json("inventory.json", entries)
        return
    if (out / "inputs.json").exists():
        raise FileExistsError("progression input receipt already published")
    # Use the same verified Job Object and trainer-side limits as Phase 21.
    q = Qualification(attempt, args.trainer.resolve(), ROOT / entries[0]["run"] / "cards")
    q.evidence.write_json("inventory.json", entries)
    references = {item["source"]: item["export"]["metadata"]
                  for item in read(QUALIFIED / "blueprint-inventory.json") if item["encoding"] == "f32"}
    policies = {}
    statuses = {}
    for entry in entries:
        label = entry["label"]
        try:
            result = qualify(q, args.arena.resolve(), entry, references[entry["reference"]])
        except (RuntimeError, OSError, ValueError, KeyError) as error:
            result = {"status": "open", "reason": str(error)}
        q.evidence.write_json(label + ".qualification.json", result)
        statuses[label] = {key: result[key] for key in ("status", "reason") if key in result}
        if result["status"] == "ok":
            policies[label + "-f32"] = result["policy"]
        print(label, statuses[label], flush=True)
    receipt = dict(version="paired-arena-progression-v1", policies=policies, statuses=statuses,
                   inventory=relative(attempt / "inventory.json"), inventory_sha256=v.sha256(attempt / "inventory.json"),
                   protocol_sha256=v.sha256(ROOT / "docs/decisions/paired-arena-v1.json"),
                   trainer_sha256=v.sha256(args.trainer.resolve()), arena_sha256=v.sha256(args.arena.resolve()))
    q.evidence.write_json("inputs.json", receipt)
    if policies:
        # A hard link publishes a complete immutable receipt without replacement.
        (out / "inputs.json").hardlink_to(attempt / "inputs.json")
    if len(policies) != len(entries):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
