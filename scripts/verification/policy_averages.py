"""Milestone 13 archived continuation, deterministic policy and bounded cost qualification."""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import statistics
import struct
import tempfile

import verify as v
from local12_qualification import Qualification, copy_run
from scalability import exact_boundary
from mixed_precision import clear_worker_experiments

EPOCH = 384
WARMUP = 10
TIMED = 100
PASSES = (WARMUP + TIMED) * EPOCH
CADENCE = 250
MIB = 1 << 20
GIB = 1 << 30
STARTS = (1_000_320, 10_000_128)
EXPECTED = {
    STARTS[0]: "4cc58d96d7de6c5db345eddf1e9697484dd1486508b8de177155907e242e9af5",
    STARTS[1]: "f93602bb11d8dc5d08df56bea61ed8d30d7734aa137642a2d50c05f68d9125c9",
}
EXPORT_IDS = {"disabled": "current-v1", "preflop-only": "pf-sampled-v1",
              "postflop-only": "snapshot-v1", "combined": "combined-v1"}
MODES = tuple(EXPORT_IDS)
CURRENT_CONTRACT = b"current-v1/f32-le/exact-public-path-v1/BTN-SB-BB-UTG-HJ-CO/uniform-unseen-v1"
AVERAGED_CONTRACT = b"average-export-v1/f32-le/exact-public-path-v1/BTN-SB-BB-UTG-HJ-CO/uniform-unseen-and-undefined-v1"


def arguments(run, start, mode):
    args = ["resume", "--run", run, "--additional-epochs", WARMUP + TIMED,
            "--workers", 16, "--checkpoint-every-epochs", CADENCE,
            "--warmup-epochs", WARMUP, "--warmup-digest", "--worker-variant", "w2",
            "--aggregate-cache-bytes", 16 * MIB]
    if mode != "disabled":
        args += ["--average-mode", mode, "--average-first-pass", start + (WARMUP + 20) * EPOCH,
                 "--average-interval", 20 * EPOCH, "--average-count", 5]
    return args


def extent(path):
    return sum(file.stat().st_size for file in path.rglob("*") if file.is_file())


def spread(samples):
    return {"samples": samples, "median": statistics.median(samples),
            "range": [min(samples), max(samples)]} if samples else None


def cost_metrics(records):
    metrics = {}
    for mode in MODES:
        rows = [row for row in records if row["mode"] == mode and row["status"] == "ok"]
        if not rows:
            continue
        result = {key: spread([row[key] for row in rows]) for key in
                  ("wall_seconds", "wall_passes_per_second", "active_passes_per_second",
                   "process_peak_bytes", "retained_disk_bytes")}
        result["average_peak_bytes"] = spread([row["category_peak"]["average"] for row in rows])
        result["merge_peak_bytes"] = spread([row["category_peak"]["merge"] for row in rows])
        result["checkpoint_seconds"] = spread([int(row["durable_checkpoint"]["elapsed_nanos"]) / 1e9
                                                for row in rows])
        result["current_export_seconds"] = spread([row["current_export"]["seconds"] for row in rows])
        result["fresh_restore"] = next((row["fresh_restore"] for row in rows if "fresh_restore" in row), None)
        if mode != "disabled":
            result["average_export_seconds"] = spread([row["average_export"]["seconds"] for row in rows])
            result["average_retained_disk_bytes"] = spread([row["average_disk_bytes"] for row in rows])
            for key in ("sweep_nanos", "snapshot_nanos", "merge_nanos", "elapsed_nanos"):
                result[key.removesuffix("_nanos") + "_total_seconds"] = spread([
                    sum(int(event[key]) for event in row["averaging_events"]) / 1e9 for row in rows])
            result["cold_restore_and_export_peak_bytes"] = spread([
                row["average_export"]["state"]["os_process_peak_bytes"] for row in rows])
        metrics[mode] = result
    return metrics


def averaging_events(run, start):
    path = run / "events.jsonl"
    if not path.is_file():
        return []
    with path.open(encoding="utf-8") as stream:
        return [event for line in stream if (event := json.loads(line)).get("event") == "averaging"
                and event["next_pass"] > start]


def export(q, label, run, start, mode):
    path = q.path / f"{label}.f32.bin"
    value, command = q.command(label, ["export", "--run", run, "--policy", EXPORT_IDS[mode],
                                        "--output", path], run)
    if command["exit"] != 0:
        return {"status": "rejected", "state": value, "command": command}
    v.require_matching(value["next_pass"], start + PASSES, "export boundary")
    return {"status": "ok", "sha256": v.sha256(path), "bytes": path.stat().st_size,
            "seconds": command["elapsed_seconds"], "path": str(path), "state": value}


def row_digests(path):
    """Stream exact decoded keys, actions and probability bits; no full-table copy."""
    digests = [hashlib.sha256() for _ in range(4)]
    counts = [0] * 4
    undefined = [0] * 4
    probes = {}
    with Path(path).open("rb") as stream:
        def read(n):
            data = stream.read(n)
            if len(data) != n:
                raise RuntimeError(f"short policy record in {path}")
            return data
        magic = read(8)
        if magic not in (b"RNGPOL01", b"RNGPOL04"):
            raise RuntimeError(f"unexpected policy format: {magic!r}")
        averaged = magic == b"RNGPOL04"
        contract = AVERAGED_CONTRACT if averaged else CURRENT_CONTRACT
        if read(len(contract)) != contract:
            raise RuntimeError("unexpected policy contract")
        identity = read(144)
        boundary, = struct.unpack("<Q", read(8))
        provenance = None
        if averaged:
            mode, *streets = read(5)
            schedule = struct.unpack("<6Q", read(48))
            sources = []
            for _ in range(3):
                flag = read(1)[0]
                if flag > 1:
                    raise RuntimeError("invalid digest presence")
                sources.append(read(32).hex() if flag else None)
            provenance = {"mode": mode, "streets": streets, "schedule": schedule,
                          "sources": sources}
        total, *declared = struct.unpack("<5Q", read(40))
        for _ in range(total):
            length = read(2)
            tokens = read(struct.unpack("<H", length)[0] * 2)
            suffix = read(4)
            street = suffix[0]
            key = length + tokens + suffix
            width = read(1)
            actions = read(width[0] * 9)
            bits = read(width[0] * 4)
            marker = read(1)[0] if averaged else 0
            counts[street] += 1
            undefined[street] += marker
            digests[street].update(key + width + actions + bits + bytes([marker]))
            # Fixed, mode-independent probe selection for policy distance.
            if hashlib.blake2s(key, digest_size=4).digest()[0:2] < b"\x00\x10":
                probes[key.hex()] = [street, actions.hex(), list(struct.unpack(f"<{width[0]}f", bits)), marker]
        read(32)
        if stream.read(1):
            raise RuntimeError("policy trailing bytes")
    v.require_matching(counts, declared, "policy street counts")
    return {"boundary": boundary, "identity": identity.hex(), "counts": counts,
            "undefined": undefined, "row_sha256": [digest.hexdigest() for digest in digests],
            "provenance": provenance, "probes": probes}


def distances(current, candidate):
    data = [{"matched": 0, "missing_current": 0, "missing_candidate": 0, "undefined": 0,
             "sum_tv": 0., "max_tv": 0., "defined_sum_tv": 0., "undefined_sum_tv": 0.}
            for _ in range(4)]
    for key in current.keys() | candidate.keys():
        left, right = current.get(key), candidate.get(key)
        street = (left or right)[0]
        row = data[street]
        if left is None:
            row["missing_current"] += 1
        elif right is None:
            row["missing_candidate"] += 1
        else:
            v.require_matching(left[1], right[1], "probe action layout")
            row["matched"] += 1
            row["undefined"] += right[3]
            tv = sum(abs(a - b) for a, b in zip(left[2], right[2], strict=True)) / 2
            row["sum_tv"] += tv
            row["max_tv"] = max(row["max_tv"], tv)
            row["undefined_sum_tv" if right[3] else "defined_sum_tv"] += tv
    for row in data:
        row["mean_tv"] = row["sum_tv"] / row["matched"] if row["matched"] else None
        row["defined"] = row["matched"] - row["undefined"]
        row["defined_mean_tv"] = row["defined_sum_tv"] / row["defined"] if row["defined"] else None
        row["undefined_mean_tv"] = row["undefined_sum_tv"] / row["undefined"] if row["undefined"] else None
    return data


class Driver:
    def __init__(self, q, sources):
        self.q = q
        self.sources = sources
        self.original = {str(start): v.inventory(source) for start, source in sources.items()}
        q.evidence.write_json("source-inventories.json", self.original)
        self.records = []
        self.references = {}
        self.exports = {}

    def record(self, record):
        self.records.append(record)
        self.q.evidence.write_json("observations.json", self.records)
        print(record["label"], record["status"], flush=True)
        return record

    def observe(self, start, mode, repetition, phase):
        label = f"{phase}-{start}-{mode}-{repetition}"
        record = {"label": label, "start": start, "mode": mode, "repetition": repetition,
                  "phase": phase}
        try:
            with tempfile.TemporaryDirectory(prefix=label + "-", dir=self.q.path) as work:
                run = Path(work) / "run"
                copy_run(self.sources[start], run)
                value, command = self.q.command(label, arguments(run, start, mode), run)
                result = self.q.boundary(value, command, start + PASSES, EPOCH)
                if result["status"] != "ok":
                    record.update(status="rejected", refusal=value, command=command,
                                  averaging_events=averaging_events(run, start))
                    return self.record(record)
                v.require_matching(value["certified_profile"], True, "certified local12 continuation")
                boundary = exact_boundary(value)
                boundary["warmup_logical_digest"] = value["warmup_logical_digest"]
                if start in self.references:
                    v.require_matching(boundary, self.references[start], "exact learning parity")
                elif mode == "disabled":
                    self.references[start] = boundary
                else:
                    raise RuntimeError("missing disabled reference")
                timings = value["timings"]
                record.update(wall_seconds=command["elapsed_seconds"],
                              wall_passes_per_second=PASSES / command["elapsed_seconds"],
                              active_passes_per_second=TIMED * EPOCH * 1e9 / int(timings["timed"]["active_epoch_nanos"]),
                              category_peak=value["peak_category_charge"], durable_checkpoint=value["checkpoint"],
                              process_peak_bytes=value.get("os_process_peak_bytes"),
                              retained_disk_bytes=extent(run), averaging_window=value.get("averaging_window"),
                              boundary=boundary)
                current = export(self.q, label + "-current", run, start, "disabled")
                v.require_matching(current["status"], "ok", "current policy export")
                v.require_matching(current["sha256"], EXPECTED[start], "archived current policy digest")
                record["current_export"] = current
                if phase == "scale" and repetition == 1:
                    restored = self.q.resume(label + "-restore", run, start + PASSES,
                                              start + PASSES, EPOCH)
                    v.require_matching(restored["status"], "ok", "fresh-process zero-work restore")
                    v.require_matching(exact_boundary(restored["state"]), exact_boundary(value),
                                       "fresh-process learning parity")
                    record["fresh_restore"] = {"seconds": restored["command"]["elapsed_seconds"],
                                                "process_peak_bytes": restored["state"].get("os_process_peak_bytes"),
                                                "job_peak_bytes": restored["command"].get("peak_job_memory_bytes")}
                if mode != "disabled":
                    events = averaging_events(run, start)
                    v.require_matching([event["next_pass"] for event in events],
                                       [start + (WARMUP + index * 20) * EPOCH for index in range(1, 6)],
                                       "absolute averaging boundaries")
                    v.require_matching([event["completed"] for event in events], list(range(1, 6)),
                                       "completed averaging samples")
                    if mode in ("preflop-only", "combined"):
                        v.require_matching([event["sweep"]["walks"] for event in events], [1014] * 5,
                                           "balanced preflop walks")
                    record["averaging_events"] = events
                    candidate = export(self.q, label + "-average", run, start, mode)
                    v.require_matching(candidate["status"], "ok", "average export")
                    for previous in self.records:
                        if previous["status"] == "ok" and previous["start"] == start and previous["mode"] == mode:
                            v.require_matching(candidate["sha256"], previous["average_export"]["sha256"],
                                               "repeated averaged policy bytes")
                    record["average_export"] = candidate
                    record["average_disk_bytes"] = extent(run / "averaging")
                self.exports[(start, mode)] = (record.get("average_export") or current)["path"]
                record["status"] = "ok"
        except Exception as error:
            record.update(status="failed", error=str(error))
        return self.record(record)

    def verify_sources(self):
        for start, source in self.sources.items():
            v.require_matching(v.inventory(source), self.original[str(start)], f"immutable archive {start}")

    def control(self):
        results = [self.observe(start, "disabled", 1, "control") for start in STARTS]
        return all(result["status"] == "ok" for result in results)

    def import_controls(self, path):
        inputs = json.loads((path / "qualification-inputs.json").read_text())
        v.require_matching(inputs["executable_sha256"], v.sha256(self.q.executable), "control executable hash")
        v.require_matching(inputs["model_components"], v.artifact_component_bytes(self.q.model),
                           "control model components")
        v.require_matching(json.loads((path / "source-inventories.json").read_text()), self.original,
                           "control source inventories")
        results = json.loads((path / "observations.json").read_text())
        for start in STARTS:
            result = next(row for row in results if row["start"] == start and row["mode"] == "disabled"
                          and row["phase"] == "control")
            v.require_matching(result["status"], "ok", "imported control status")
            v.require_matching(v.sha256(Path(result["current_export"]["path"])), EXPECTED[start],
                               "imported control export bytes")
            self.references[start] = result["boundary"]
            self.exports[(start, "disabled")] = result["current_export"]["path"]
            self.record(result | {"imported_from": str(path)})
        return True

    def cohort(self, start):
        admitted = set(MODES[1:])
        ratios = {mode: [] for mode in MODES[1:]}
        for repetition in range(1, 4):
            if not admitted:
                break
            order = [mode for mode in MODES if mode == "disabled" or mode in admitted]
            if repetition % 2 == 0:
                order.reverse()
            rows = {mode: self.observe(start, mode, repetition, "scale") for mode in order}
            control = rows["disabled"]
            if control["status"] != "ok":
                return {"qualified": False, "reason": "disabled control refused or failed"}
            for mode in tuple(admitted):
                row = rows[mode]
                if row["status"] != "ok":
                    admitted.remove(mode)
                else:
                    ratios[mode].append(100 * (row["wall_seconds"] / control["wall_seconds"] - 1))
        report = {"overhead": {mode: {"samples": samples,
                  "median": statistics.median(samples) if samples else None,
                  "range": [min(samples), max(samples)] if samples else None}
                  for mode, samples in ratios.items()},
                  "qualified": False,
                  "cost": cost_metrics([row for row in self.records if row["start"] == start
                                        and row["phase"] == "scale"])}
        decoded = {mode: row_digests(self.exports[(start, mode)]) for mode in MODES
                   if (start, mode) in self.exports}
        if "preflop-only" in decoded:
            v.require_matching(decoded["preflop-only"]["row_sha256"][1:],
                               decoded["disabled"]["row_sha256"][1:], "unchanged postflop rows")
        if "postflop-only" in decoded:
            v.require_matching(decoded["postflop-only"]["row_sha256"][0],
                               decoded["disabled"]["row_sha256"][0], "unchanged preflop rows")
        if "combined" in decoded and "preflop-only" in decoded:
            v.require_matching(decoded["combined"]["row_sha256"][0],
                               decoded["preflop-only"]["row_sha256"][0], "combined preflop rows")
        if "combined" in decoded and "postflop-only" in decoded:
            v.require_matching(decoded["combined"]["row_sha256"][1:],
                               decoded["postflop-only"]["row_sha256"][1:], "combined postflop rows")
        report["mode_verdicts"] = {
            mode: {"status": "qualified" if len(samples) == 3 and statistics.median(samples) <= 10
                   else "experimental" if len(samples) == 3 else "unqualified",
                   "completed_pairs": len(samples)}
            for mode, samples in ratios.items()
        }
        report["policy_rows"] = decoded
        report["probe_distances"] = {mode: distances(decoded["disabled"]["probes"], decoded[mode]["probes"])
                                     for mode in MODES[1:] if mode in decoded}
        if len(admitted) != 3:
            report["reason"] = "one or more averaging arms refused or failed"
        else:
            report["qualified"] = all(len(samples) == 3 for samples in ratios.values()) and (
                report["overhead"]["combined"]["median"] <= 10)
            if not report["qualified"]:
                report["reason"] = "combined wall overhead exceeds 10%"
        return report

    def mature_forecast(self):
        rows = [r for r in self.records if r["start"] == STARTS[0] and r["mode"] == "combined"
                and r["status"] == "ok"]
        if not rows:
            return {"admitted": False, "reason": "no qualified 1M combined observation"}
        average = max(r["category_peak"]["average"] for r in rows) * 1.2
        merge = max(r["category_peak"]["merge"] for r in rows) * 1.2
        # Conservatively scale retained averaging disk by archived row counts.
        disk = max(r["average_disk_bytes"] for r in rows) * 4 * 1.2
        exports = max(r["average_export"]["bytes"] + r["current_export"]["bytes"] for r in rows) * 4 * 1.2
        available = shutil.disk_usage(self.q.path).free
        mature_copy = extent(self.sources[STARTS[1]])
        admitted = (average <= 2 * GIB and merge <= 2 * GIB
                    and disk + exports + mature_copy * 3 + 50 * GIB <= available)
        return {"admitted": admitted, "average_bytes": average, "merge_bytes": merge,
                "retained_disk_bytes": disk, "export_bytes": exports,
                "mature_copy_bytes": mature_copy, "free_bytes": available}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--executable", type=Path, required=True)
    parser.add_argument("--one-million", type=Path, required=True)
    parser.add_argument("--ten-million", type=Path, required=True)
    parser.add_argument("--model-directory", type=Path, required=True)
    parser.add_argument("--controls-only", action="store_true")
    parser.add_argument("--controls-from", type=Path, help="Reuse matching disabled receipts for the same executable")
    args = parser.parse_args()
    q = Qualification(args.out.resolve(), args.executable.resolve(), args.model_directory.resolve())
    clear_worker_experiments(q.env)
    for name in ("RINNEGAN_M11_5_BASELINE_REPLAY", "RINNEGAN_M11_5_BASELINE_PERSISTENCE",
                 "RINNEGAN_CANONICAL_ORACLE", "RINNEGAN_M11_5_PROFILE"):
        q.env.pop(name, None)
    driver = Driver(q, dict(zip(STARTS, (args.one_million.resolve(), args.ten_million.resolve()))))
    summary = {"controls_ok": False, "windows": {}}
    try:
        summary["controls_ok"] = (driver.import_controls(args.controls_from.resolve())
                                  if args.controls_from else driver.control())
        if summary["controls_ok"] and not args.controls_only:
            summary["windows"][str(STARTS[0])] = driver.cohort(STARTS[0])
            forecast = driver.mature_forecast()
            summary["mature_forecast"] = forecast
            if summary["windows"][str(STARTS[0])]["qualified"] and forecast["admitted"]:
                summary["windows"][str(STARTS[1])] = driver.cohort(STARTS[1])
            else:
                summary["windows"][str(STARTS[1])] = {"qualified": False, "reason": "1M gate or mature forecast failed"}
    finally:
        driver.verify_sources()
        q.evidence.write_json("summary.json", summary)
    return 0 if summary["controls_ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
