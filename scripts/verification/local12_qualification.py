"""Milestone 11 local12 qualification; diagnostics and certified runs are distinct."""
import argparse
from datetime import datetime, timezone
from fractions import Fraction
import json
import math
import os
from pathlib import Path
import re
import shutil
import statistics
import tempfile
import tomllib

import verify as v
from job_launcher import run_job
from resident_recovery import semantic_boundary

MIB = 1 << 20
GIB = 1 << 30
PILOT = 100_032
PILOT_TARGETS = (1_000_032, 10_000_032)
BENCHMARK_TARGETS = (1_000_320, 10_000_128)
LAYOUTS = ("wide", "compact", "occupied")
WORKERS = (1, 8, 16, 32)
DISCOVERY_GEOMETRY = {
    "payload_slots": 262_144, "slots_per_shard": 2_048,
    "prefix_nodes": 262_144, "prefix_slots": 524_288,
}
DIAGNOSTIC_RESERVATIONS = {
    "payload": 128, "index": 128, "history": 128, "average": 8,
    "cards": 256, "workers": 512, "merge": 128, "other": 64,
}
PRODUCTION_RESERVATIONS = {
    "payload": 16 * 1024, "index": 10 * 1024, "history": 4 * 1024,
    "average": 2 * 1024, "cards": 2 * 1024, "workers": 2 * 1024,
    "merge": 2 * 1024, "other": 2 * 1024,
}


def replace_table(content, table, text):
    pattern = rf"(?ms)^\[{table}\]\s*\n.*?(?=^\[|\Z)"
    result, count = re.subn(pattern, f"[{table}]\n{text}\n\n", content)
    return result if count else content.rstrip() + f"\n\n[{table}]\n{text}\n"


def fixture(destination, model, *, epoch=96, layout="compact", geometry=None,
            certified=False, checkpoint_every=None):
    config_name = "local12-pilot.toml" if epoch == 96 else "local12-benchmark.toml"
    content = (v.ROOT / "configs" / config_name).read_text(encoding="utf-8")
    initial = tomllib.loads(content)
    if initial["training"]["epoch_passes"] != epoch:
        raise RuntimeError("local12 template schedule does not match requested experiment")
    if geometry is None:
        geometry = DISCOVERY_GEOMETRY
    geometry_text = "\n".join(f"{key} = {value}" for key, value in geometry.items())
    geometry_text += f'\naction_layout = "{layout}"\ncertified = {str(certified).lower()}'
    content = replace_table(content, "resident_geometry", geometry_text)
    if not certified:
        reservations = DIAGNOSTIC_RESERVATIONS
        memory = [f"environment_mib = 2048", f"internal_mib = {sum(reservations.values())}"]
        memory.extend(f"{category}_mib = {value}" for category, value in reservations.items())
        memory.extend(("max_load = 0.80", "shards = 256"))
        content = replace_table(content, "memory", "\n".join(memory))
    if checkpoint_every is not None:
        content = re.sub(r"(?m)^checkpoint_every_epochs = \d+$",
                         f"checkpoint_every_epochs = {checkpoint_every}", content)
    config = destination / "configs" / config_name
    (config.parent / "rules").mkdir(parents=True)
    shutil.copy2(v.ROOT / "configs/rules/sixmax-v1.toml", config.parent / "rules/sixmax-v1.toml")
    shutil.copytree(model, destination / "data/cards/local12")
    config.write_text(content, encoding="utf-8")
    resolved = tomllib.loads(content)
    return config, destination / "runs" / resolved["run_id"]


class Qualification:
    def __init__(self, path, executable, model):
        self.evidence = v.Evidence(path)
        self.path = self.evidence.path
        self.executable = executable
        self.model = model
        self.env = os.environ.copy()
        self.env.pop("RINNEGAN_EPOCH_FAILPOINT", None)
        self.env.pop("RINNEGAN_CHECKPOINT_FAILPOINT", None)
        self.env.pop("RINNEGAN_CHECKPOINT_ERRORPOINT", None)
        v.write_source_receipt(self.evidence)
        self.evidence.write_json("qualification-inputs.json", {
            "executable_sha256": v.sha256(executable),
            "model_components": v.artifact_component_bytes(model),
            "started_at_utc": datetime.now(timezone.utc).isoformat(),
        })

    def command(self, label, arguments, cwd):
        args = [str(self.executable), *map(str, arguments)]
        log = self.path / f"{label}.log"
        print(label, args, flush=True)
        started = datetime.now(timezone.utc).isoformat()
        receipt = run_job(args, cwd, self.env, log)
        receipt.update({"argv": args, "started_at_utc": started})
        self.evidence.write_json(f"{label}.command.json", receipt)
        if receipt["exit"] is None:
            value = {"status": "rejected", "code": "HOST_LIMIT",
                     "message": receipt["launch_error"]}
        else:
            output = log.read_text(encoding="utf-8", errors="replace")
            try:
                value = json.loads(output)
            except ValueError:
                # The CLI prefixes JSON failure receipts with a typed error code.
                first = output.find("{")
                if first >= 0:
                    value = json.loads(output[first:])
                elif receipt["exit"] == 3:
                    value = {"status": "rejected", "code": "HOST_LIMIT", "message": output.strip()}
                else:
                    raise RuntimeError(f"{label}: non-JSON result: {output[-4000:]}")
        self.evidence.write_json(f"{label}.state.json", value)
        if receipt["exit"] == 0:
            return value, receipt
        if receipt["exit"] in (None, 3):
            return value, receipt
        raise RuntimeError(f"{label}: unexpected exit {receipt['exit']} with {value}")

    def train(self, label, config, target, epoch):
        value, command = self.command(label, (
            "resident", "--config", config, "--checkpoint", "--until-pass", target,
        ), config.parent.parent)
        return self.boundary(value, command, target, epoch)

    def resume(self, label, run, start, target, epoch, workers=None, cadence=None):
        if target < start or (target - start) % epoch:
            raise RuntimeError("unaligned local12 continuation")
        arguments = ["resume", "--run", run, "--additional-epochs", (target - start) // epoch]
        if workers is not None:
            arguments.extend(("--workers", workers))
        if cadence is not None:
            arguments.extend(("--checkpoint-every-epochs", cadence))
        before = v.inventory(run) if target == start else None
        value, command = self.command(label, arguments, run)
        result = self.boundary(value, command, target, epoch)
        if before is not None and value.get("status") == "ok":
            v.require_matching(before, v.inventory(run), "local12 zero-work inventory")
            v.require_matching(value["checkpoint_published"], False, "zero-work publication flag")
        return result

    @staticmethod
    def boundary(value, command, target, epoch):
        if command["exit"] != 0:
            return {"status": "rejected", "state": value, "command": command}
        for field in ("next_pass", "last_committed_pass", "last_durable_pass"):
            v.require_matching(value[field], target, f"local12 {field}")
        v.require_matching(value["seat_passes"], [target // 6] * 6, "local12 seat rotation")
        v.require_matching(value["committed_epoch"], target // epoch, "committed epoch")
        v.require_matching(value["trainer_generation"], target // epoch, "trainer generation")
        v.require_matching(value["potential_lost_passes"], 0, "durable boundary")
        if not re.fullmatch(r"[a-f0-9]{64}", value["logical_digest"]):
            raise RuntimeError("missing canonical local12 logical digest")
        for field in ("missing_passes", "duplicate_passes", "dropped_updates"):
            v.require_matching(value[field], 0, field)
        if value["certified_profile"]:
            if os.name == "nt" and (not command["job_verified"] or command["job_limit_bytes"] != 48 * GIB):
                raise RuntimeError("certified Windows process escaped the 48 GiB job")
            monitor = value.get("host_monitor")
            if not monitor or monitor.get("failure") is not None:
                raise RuntimeError("certified local12 host monitor receipt missing or failed")
            v.require_matching(monitor["first"]["environment_cap_bytes"], 48 * GIB, "certified hard environment cap")
            if not 0 < monitor["maximum_environment_charge_bytes"] <= 48 * GIB:
                raise RuntimeError("missing or excessive certified environment peak")
            if command.get("peak_job_memory_bytes") is not None and command["peak_job_memory_bytes"] > 48 * GIB:
                raise RuntimeError("certified Job Object peak exceeded hard environment cap")
        reservation = PRODUCTION_RESERVATIONS if value["certified_profile"] else DIAGNOSTIC_RESERVATIONS
        for category, maximum in reservation.items():
            if not 0 <= value["peak_category_charge"][category] <= maximum * MIB:
                raise RuntimeError(f"local12 {category} charge exceeded configured reservation")
        return {"status": "ok", "state": value, "command": command}

    def export(self, label, run, expected):
        path = self.path / f"{label}.f32.bin"
        value, command = self.command(label, ("export", "--run", run, "--output", path), run)
        if command["exit"] != 0:
            return {"status": "rejected", "state": value, "command": command}
        v.require_matching(value["next_pass"], expected, "export pass boundary")
        return {"status": "ok", "sha256": v.sha256(path), "state": value}

    @staticmethod
    def successful(result):
        if result["status"] != "ok":
            raise RuntimeError(f"diagnostic qualification refused: {result}")
        return result["state"]


def layout_epoch_parity(q):
    """Compare every committed epoch of a real local12 run before timing layouts."""
    expected = None
    results = {}
    for layout in LAYOUTS:
        config, run = fixture(q.path / f"epoch-parity-{layout}", q.model, layout=layout,
                              checkpoint_every=1)
        boundaries = []
        for target in range(96, 961, 96):
            label = f"parity-{layout}-{target}"
            result = q.train(label, config, target, 96) if target == 96 else q.resume(label, run, target - 96, target, 96)
            boundaries.append(semantic_boundary(q.successful(result)))
        if expected is None:
            expected = boundaries
        else:
            v.require_matching(boundaries, expected, "real local12 exact state every optimized epoch")
        results[layout] = boundaries
    q.evidence.write_json("layout-epoch-parity.json", results)


def layout_experiments(q):
    """Three fresh repeats per layout with equal physical geometry and pass IDs."""
    measurements = {}
    reference_warmup = reference_final = None
    for layout in LAYOUTS:
        repeats = []
        for repeat in range(3):
            label = f"layout-{layout}-{repeat + 1}"
            config, run = fixture(q.path / label, q.model, layout=layout,
                                  checkpoint_every=25)
            warmup = q.train(f"{label}-warmup", config, 960, 96)
            a = q.successful(warmup)
            timed = q.resume(f"{label}-timed", run, 960, 9_600, 96)
            b = q.successful(timed)
            if reference_warmup is None:
                reference_warmup = semantic_boundary(a)
                reference_final = semantic_boundary(b)
            v.require_matching(semantic_boundary(a), reference_warmup, "layout warmup learning state")
            v.require_matching(semantic_boundary(b), reference_final, "layout timed learning state")
            repeats.append({
                "index_allocated_bytes": b["store"]["allocated"]["index"],
                "os_process_peak_bytes": b["os_process_peak_bytes"],
                "probes": b["store"]["probes"], "probe_histogram": b["store"]["probe_histogram"],
                "effective_passes_per_second": (9_600 - 960) / timed["command"]["elapsed_seconds"],
                "state": semantic_boundary(b), "checkpoint": b["checkpoint"],
            })
        median_rate = statistics.median(r["effective_passes_per_second"] for r in repeats)
        measurements[layout] = {
            "repeats": repeats, "median_rate": median_rate,
            "rate_range": [min(r["effective_passes_per_second"] for r in repeats),
                           max(r["effective_passes_per_second"] for r in repeats)],
            "median_index_bytes": statistics.median(r["index_allocated_bytes"] for r in repeats),
        }

    baseline = measurements["wide"]
    for layout, value in measurements.items():
        value["index_reduction_fraction"] = 1 - value["median_index_bytes"] / baseline["median_index_bytes"]
        value["throughput_ratio"] = value["median_rate"] / baseline["median_rate"]
    # Prefer the smallest measured index among candidates with useful savings.
    # Treat a slower candidate as an explicit measured trade-off; keep wide if
    # neither exact compact representation meets the allocation target.
    viable = [name for name in ("compact", "occupied")
              if measurements[name]["index_reduction_fraction"] >= 0.5]
    near_baseline = [name for name in viable if measurements[name]["throughput_ratio"] >= 0.95]
    candidates = near_baseline or viable
    selected = min(candidates, key=lambda name: measurements[name]["median_index_bytes"]) if candidates else "wide"
    q.evidence.write_json("layout-comparison.json", {
        "geometry": DISCOVERY_GEOMETRY, "certified": False, "measurements": measurements,
        "selected": selected, "selection": "minimum measured index among parity-passing candidates with >=50% reduction; prefer within 5% of baseline throughput",
        "throughput_tradeoff": measurements[selected]["throughput_ratio"] < 0.95,
    })
    return selected


def growth(samples, target, read):
    values = [(sample["next_pass"], read(sample)) for sample in samples]
    if len(values) < 5:
        raise RuntimeError("geometry planning requires four complete observation intervals")
    slopes = [Fraction(max(0, b[1] - a[1]), b[0] - a[0])
              for a, b in zip(values[-5:], values[-4:])]
    return values[-1][1] + math.ceil(Fraction(6, 5) * max(slopes) * (target - values[-1][0]))


def round_up(value, quantum):
    return max(quantum, ((value + quantum - 1) // quantum) * quantum)


def discover_geometry(q, layout):
    config, run = fixture(q.path / "geometry-discovery", q.model, layout=layout,
                          checkpoint_every=25)
    samples = [{"next_pass": 0, "store": {"payload_slots": 0, "prefix_count": 1,
                                             "occupancy": [0] * 256}}]
    for target in (2_400, 4_800, 7_200, 9_600):
        start = samples[-1]["next_pass"]
        label = f"geometry-{target}"
        result = q.train(label, config, target, 96) if start == 0 else q.resume(label, run, start, target, 96)
        samples.append(q.successful(result))
    # Size toward the complete 10M horizon from the measured worst recent
    # increase. Include conservative header slack and enforce category caps.
    # Geometry is immutable during each admitted segment.
    target = PILOT_TARGETS[-1]
    overhead = MIB
    payload_cap = (16 * GIB - overhead) // 8
    payload = min(payload_cap, round_up(growth(samples, target, lambda s: s["store"]["payload_slots"]), 4096))
    prefix_cap = (4 * GIB - overhead) // 32  # 16-byte nodes and two 8-byte lookup cells
    prefixes = min(prefix_cap, round_up(growth(samples, target, lambda s: s["store"]["prefix_count"]), 4096))
    planned_rows_per_shard = max(growth(samples, target, lambda s, shard=shard: s["store"]["occupancy"][shard])
                                 for shard in range(256))
    stride = {"wide": 96, "compact": 26, "occupied": 16}[layout]
    # Occupied codes can consume up to two bytes per initialized payload slot.
    occupied_reserve = 2 * payload if layout == "occupied" else 0
    index_cap = (10 * GIB - overhead - occupied_reserve) // (stride * 256)
    slots_per_shard = min(index_cap, round_up(math.ceil(Fraction(5, 4) * planned_rows_per_shard), 256))
    geometry = {"payload_slots": payload, "slots_per_shard": slots_per_shard,
                "prefix_nodes": prefixes, "prefix_slots": 2 * prefixes}
    if any(value <= 0 for value in geometry.values()):
        raise RuntimeError("projected geometry has no feasible allocation")
    q.evidence.write_json("geometry-discovery.json", {
        "horizon": target, "samples": [{"next_pass": s["next_pass"], "store": s["store"]} for s in samples],
        "layout": layout, "geometry": geometry, "header_slack_bytes": overhead,
        "margin": "1.20", "worst_projected_rows_per_shard": planned_rows_per_shard,
        "prefix_lookup_cells_per_node": 2,
    })
    return geometry


def verify_pilot_events(run, final_state):
    events = [json.loads(line) for line in (run / "events.jsonl").read_text(encoding="utf-8").splitlines()]
    saves = [event for event in events if event["event"] == "checkpoint"]
    expected = [24_000, 48_000, 72_000, 96_000, PILOT]
    v.require_matching([event["next_pass"] for event in saves], expected, "five pilot checkpoint events")
    for number, (event, passes) in enumerate(zip(saves, expected), 1):
        v.require_matching(event["trainer_generation"], passes // 96, "pilot trainer generation")
        v.require_matching(event["last_durable_pass"], passes, "pilot durable boundary")
        v.require_matching(event["receipt"]["identity"]["generation"], number, "pilot publication generation")
        for digest in (event["logical_digest"], event["receipt"]["identity"]["manifest_digest"]):
            if not re.fullmatch(r"[a-f0-9]{64}", digest):
                raise RuntimeError("verified save has invalid digest")
    v.require_matching(saves[-1]["logical_digest"], final_state["logical_digest"], "pilot live/save digest")
    return saves


def copy_run(source, destination):
    extent = sum(path.stat().st_size for path in source.rglob("*") if path.is_file())
    available = shutil.disk_usage(destination.parent).free
    if extent + 50 * GIB > available:
        raise RuntimeError(f"checkpoint copy would violate disk floor: required={extent + 50 * GIB}, available={available}")
    shutil.copytree(source, destination)


def continue_from(q, source, start, target, epoch, label, *, workers=None):
    # Isolated temporary copy, with exact source inventory and per-command
    # receipts retained. TemporaryDirectory owns and removes only its own copy.
    before = v.inventory(source)
    with tempfile.TemporaryDirectory(prefix="cohort-", dir=q.path) as work:
        run = Path(work) / "run"
        copy_run(source, run)
        result = q.resume(label, run, start, target, epoch, workers)
    v.require_matching(v.inventory(source), before, "common checkpoint inventory")
    return result


def promote(q, label, run, start, target, epoch, cadence=None):
    """Attempt a promotion; acquire bounded measured intervals when the forecast refuses."""
    result = q.resume(label, run, start, target, epoch, cadence=cadence)
    measured = []
    for attempt in range(4):
        if result["status"] == "ok":
            break
        state = result["state"]
        safe = state.get("safe_diagnostic_passes")
        forecast = state.get("forecast") or {}
        if safe is None and forecast.get("admitted") is False:
            safe = forecast.get("safe_passes")
        durable = state.get("last_durable_pass")
        if not isinstance(safe, int) or safe <= 0 or durable is None or durable >= target:
            break
        # A refusal is retained. Only train the safe whole-epoch span, capped
        # at four ordinary 25-epoch observation intervals, then request a new
        # forecast for the original target under the same geometry and ledger.
        span = min(safe, 100 * epoch, target - durable)
        span = span // epoch * epoch
        if span == 0:
            break
        next_pass = durable + span
        diagnostic = q.resume(f"{label}-measure-{attempt + 1}", run, durable, next_pass, epoch, cadence=cadence)
        measured.append(diagnostic)
        if diagnostic["status"] != "ok":
            result = diagnostic
            break
        if next_pass == target:
            result = diagnostic
            break
        result = q.resume(f"{label}-retry-{attempt + 1}", run, next_pass, target, epoch, cadence=cadence)
    if measured:
        result["additional_measurements"] = measured
    return result


def production_pilot(q, layout, geometry):
    config, run = fixture(q.path / "pilot", q.model, layout=layout, geometry=geometry,
                          certified=True)
    manifest, doctor_command = q.command("pilot-doctor", ("doctor", "--config", config), config.parent.parent)
    if doctor_command["exit"] != 0:
        return {"status": "rejected", "stage": "host preflight", "state": manifest}
    card, card_command = q.command("pilot-model-verify", ("cards", "verify", "--config", config), config.parent.parent)
    if card_command["exit"] != 0:
        return {"status": "rejected", "stage": "model preflight", "state": card}
    first = q.train("pilot-save-96000", config, 96_000, 96)
    if first["status"] != "ok":
        return {"status": "rejected", "stage": "96,000-pass prefix of pilot", **first}
    archive = q.path / "pilot-boundary-96000"
    copy_run(run, archive)
    final = q.resume("pilot-save-100032", run, 96_000, PILOT, 96)
    if final["status"] != "ok":
        return {"status": "rejected", "stage": "final pilot epoch segment", **final}
    v.require_matching(first["state"]["certified_profile"], True, "certified pilot prefix")
    v.require_matching(final["state"]["certified_profile"], True, "certified pilot final")
    saves = verify_pilot_events(run, final["state"])
    zero = q.resume("pilot-zero-100032", run, PILOT, PILOT, 96)
    comparison = continue_from(q, archive, 96_000, PILOT, 96, "pilot-isolated-continuation")
    if zero["status"] != "ok" or comparison["status"] != "ok":
        return {"status": "rejected", "stage": "pilot recovery", "zero": zero, "continuation": comparison}
    for actual in (zero, comparison):
        v.require_matching(semantic_boundary(actual["state"]), semantic_boundary(final["state"]), "pilot exact recovery")
    exported = q.export("pilot-export-100032", run, PILOT)
    if exported["status"] != "ok":
        return {"status": "rejected", "stage": "pilot export", "export": exported}
    accepted = {"status": "ok", "certified": True, "pilot": final, "saves": saves,
                "export": exported, "extensions": []}
    q.evidence.write_json("pilot-receipt.json", accepted)
    start = PILOT
    duration = first["command"]["elapsed_seconds"] + final["command"]["elapsed_seconds"]
    pause = sum(int(save["elapsed_nanos"]) for save in saves) / 1e9
    pause_fraction = pause / duration
    cadence = 250
    for target in PILOT_TARGETS:
        # Keep the original cadence when it is adequate. If persistence consumes
        # more than 5% of wall time, price a longer cadence up to 1% of the new
        # segment (and never below the accepted 250-epoch recovery exercise).
        ceiling = max(250, (target - start) // 96 // 100)
        proposed = min(ceiling, max(250, math.ceil(cadence * pause_fraction / 0.05)))
        cadence = max(250, (proposed // 25) * 25)
        q.evidence.write_json(f"cadence-{target}.json", {
            "previous_pause_fraction": pause_fraction, "checkpoint_every_epochs": cadence,
            "maximum_lost_passes": cadence * 96, "target": target,
        })
        result = promote(q, f"pilot-extension-{target}", run, start, target, 96, cadence=cadence)
        accepted["extensions"].append({"target": target, "checkpoint_every_epochs": cadence, **result})
        q.evidence.write_json("pilot-receipt.json", accepted)
        if result["status"] != "ok":
            break
        start = target
        pause_fraction = int(result["state"]["timings"]["checkpoint_nanos"]) / 1e9 / result["command"]["elapsed_seconds"]
        zero = q.resume(f"pilot-zero-{target}", run, target, target, 96)
        if zero["status"] != "ok":
            accepted["extensions"].append({"target": target, "restore": zero})
            break
        v.require_matching(semantic_boundary(zero["state"]), semantic_boundary(result["state"]), "extension zero-work restore")
    return accepted


def worker_cohort(q, run, start, *, warmup_epochs, timed_epochs, label):
    repeats = {}
    reference_warmup = reference_timed = None
    original = v.inventory(run)
    for workers in WORKERS:
        values = []
        for repeat in range(3):
            prefix = f"{label}-{workers}-{repeat + 1}"
            with tempfile.TemporaryDirectory(prefix="cohort-", dir=q.path) as work:
                cohort = Path(work) / "run"
                copy_run(run, cohort)
                warmup_target = start + 384 * warmup_epochs
                end = warmup_target + 384 * timed_epochs
                warmup = q.resume(f"{prefix}-warmup", cohort, start, warmup_target, 384, workers)
                if warmup["status"] != "ok":
                    values.append(warmup)
                    continue
                timed = q.resume(f"{prefix}-timed", cohort, warmup_target, end, 384, workers)
                if timed["status"] != "ok":
                    values.append(timed)
                    continue
                a = semantic_boundary(warmup["state"])
                b = semantic_boundary(timed["state"])
                if reference_warmup is None:
                    reference_warmup, reference_timed = a, b
                v.require_matching(a, reference_warmup, "benchmark warmup state")
                v.require_matching(b, reference_timed, "benchmark timed state")
                values.append({"status": "ok", "effective_passes_per_second": 384 * timed_epochs / timed["command"]["elapsed_seconds"],
                               "state": b, "peak_process_bytes": timed["state"]["os_process_peak_bytes"],
                               "active_workers": timed["state"]["active_workers"],
                               "checkpoint": timed["state"]["checkpoint"], "timings": timed["state"]["timings"]})
        rates = [r["effective_passes_per_second"] for r in values if r["status"] == "ok"]
        repeats[str(workers)] = {"repeats": values, "median_rate": statistics.median(rates) if len(rates) == 3 else None,
                                 "range": [min(rates), max(rates)] if rates else None}
    baseline = repeats["1"]["median_rate"]
    for workers, value in repeats.items():
        if baseline is not None and value["median_rate"] is not None:
            value["speedup"] = value["median_rate"] / baseline
            value["efficiency"] = value["speedup"] / int(workers)
    v.require_matching(v.inventory(run), original, "unchanged common benchmark checkpoint")
    completed = [(int(workers), value["median_rate"]) for workers, value in repeats.items()
                 if value["median_rate"] is not None]
    result = {"start": start, "warmup_epochs": warmup_epochs, "timed_epochs": timed_epochs,
              "matrix": repeats, "complete": len(completed) == len(WORKERS),
              "best_workers": max(completed, key=lambda pair: pair[1])[0] if completed else None}
    q.evidence.write_json(f"{label}-matrix.json", result)
    return result


def benchmark(q, layout, geometry, certified):
    config, run = fixture(q.path / ("production-benchmark" if certified else "diagnostic-benchmark"),
                          q.model, epoch=384, layout=layout, geometry=geometry,
                          certified=certified, checkpoint_every=250 if certified else 5)
    initial = 100_224 if certified else 9_600
    if certified:
        manifest, doctor_command = q.command("benchmark-doctor", ("doctor", "--config", config), config.parent.parent)
        if doctor_command["exit"] != 0:
            return {"status": "rejected", "certified": True, "stage": "host preflight", "state": manifest}
    first = q.train("benchmark-certified-initial" if certified else "benchmark-diagnostic-initial",
                    config, initial, 384)
    if first["status"] != "ok":
        return {"status": "rejected", "certified": certified, "initial": first}
    v.require_matching(first["state"]["certified_profile"], certified, "benchmark certification")
    if not certified:
        return {"status": "ok", "certified": False, "cohorts": [
            worker_cohort(q, run, initial, warmup_epochs=5, timed_epochs=10, label="benchmark-diagnostic"),
        ]}
    result = {"status": "ok", "certified": True, "cohorts": [], "extensions": []}
    start = initial
    for target in BENCHMARK_TARGETS:
        advanced = promote(q, f"benchmark-common-{target}", run, start, target, 384)
        result["extensions"].append({"target": target, **advanced})
        q.evidence.write_json("production-benchmark.json", result)
        if advanced["status"] != "ok":
            break
        start = target
        cohort = worker_cohort(q, run, start, warmup_epochs=10, timed_epochs=100,
                               label=f"benchmark-{target}")
        result["cohorts"].append(cohort)
        q.evidence.write_json("production-benchmark.json", result)
    return result


def reassess(q, run, target, cadence=None, cohort=False):
    """Continue an existing verified snapshot after a retained capacity refusal."""
    snapshot = tomllib.loads((run / "config/micro-r0.toml").read_text(encoding="utf-8"))
    epoch = snapshot["training"]["epoch_passes"]
    if snapshot["profile"] != "local12" or epoch not in (96, 384):
        raise RuntimeError("reassessment requires a supported local12 frozen schedule")
    if cohort and epoch != 384:
        raise RuntimeError("benchmark cohorts require the 384-pass identity")
    before = v.inventory(run)
    zero_state, zero_command = q.command("reassess-zero", ("resume", "--run", run, "--additional-epochs", 0), run)
    if zero_command["exit"] != 0:
        q.evidence.write_json("reassessment.json", {"status": "rejected", "zero": zero_state})
        q.evidence.write_json("completed.json", {"mode": "local12-reassessment", "accepted": False})
        return False
    start = zero_state["next_pass"]
    q.boundary(zero_state, zero_command, start, epoch)
    v.require_matching(before, v.inventory(run), "reassessment zero-work inventory")
    if target <= start or target % epoch:
        raise RuntimeError("reassessment target must be a later whole-epoch boundary")
    result = promote(q, f"reassess-{target}", run, start, target, epoch, cadence=cadence)
    accepted = result["status"] == "ok" and not result["state"].get("capacity_diagnostic_only")
    receipt = {"run": str(run), "start": start, "target": target, "epoch": epoch,
               "result": result, "accepted": accepted}
    q.evidence.write_json("reassessment.json", receipt)
    if accepted:
        zero = q.resume(f"reassess-zero-{target}", run, target, target, epoch)
        receipt["zero"] = zero
        if zero["status"] != "ok":
            accepted = False
        else:
            v.require_matching(semantic_boundary(zero["state"]), semantic_boundary(result["state"]), "reassessment exact restore")
        if cohort and accepted:
            receipt["cohort"] = worker_cohort(q, run, target, warmup_epochs=10, timed_epochs=100,
                                              label=f"reassess-benchmark-{target}")
            accepted &= receipt["cohort"]["complete"]
        receipt["accepted"] = accepted
        q.evidence.write_json("reassessment.json", receipt)
    q.evidence.write_json("completed.json", {"mode": "local12-reassessment", "accepted": accepted})
    return accepted


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--executable", type=Path, required=True)
    parser.add_argument("--model-directory", type=Path, required=True)
    parser.add_argument("--diagnostic", action="store_true", help="run bounded noncertified experiments only")
    parser.add_argument("--reassess-run", type=Path, help="existing local12 snapshot with a retained refusal")
    parser.add_argument("--target", type=int, help="cumulative whole-epoch target when reassessing")
    parser.add_argument("--checkpoint-every-epochs", type=int, help="operational cadence for reassessment")
    parser.add_argument("--benchmark-cohort", action="store_true", help="run mature 384-pass benchmark after reassessment")
    args = parser.parse_args()
    if args.reassess_run is not None and (args.target is None or args.diagnostic):
        parser.error("--reassess-run requires --target and uses the existing snapshot's certification")
    if args.reassess_run is None and (args.target is not None or args.checkpoint_every_epochs is not None or args.benchmark_cohort):
        parser.error("reassessment options require --reassess-run")
    if args.checkpoint_every_epochs is not None and args.checkpoint_every_epochs <= 0:
        parser.error("--checkpoint-every-epochs must be positive")
    q = Qualification(args.out.resolve(), args.executable.resolve(), args.model_directory.resolve())
    if args.reassess_run is not None:
        reassess(q, args.reassess_run.resolve(), args.target, args.checkpoint_every_epochs, args.benchmark_cohort)
        return
    layout_epoch_parity(q)
    selected = layout_experiments(q)
    geometry = discover_geometry(q, selected)
    diagnostic = benchmark(q, selected, DISCOVERY_GEOMETRY, False)
    summary = {"layout": selected, "geometry": geometry, "diagnostic_benchmark": diagnostic,
               "pilot": None, "production_benchmark": None, "phase18_accepted": False}
    q.evidence.write_json("qualification.json", summary)
    if not args.diagnostic:
        pilot = production_pilot(q, selected, geometry)
        summary["pilot"] = pilot
        q.evidence.write_json("qualification.json", summary)
        if pilot["status"] == "ok":
            bench = benchmark(q, selected, geometry, True)
            summary["production_benchmark"] = bench
            summary["phase18_accepted"] = (
                len(pilot.get("extensions", [])) == 2
                and all(x.get("status") == "ok" and not x["state"].get("capacity_diagnostic_only") for x in pilot["extensions"])
                and len(bench.get("extensions", [])) == 2
                and all(x.get("status") == "ok" and not x["state"].get("capacity_diagnostic_only") for x in bench["extensions"])
                and len(bench.get("cohorts", [])) == 2
                and all(x["complete"] for x in bench["cohorts"])
            )
    q.evidence.write_json("qualification.json", summary)
    q.evidence.write_json("completed.json", {
        "mode": "local12-diagnostic" if args.diagnostic else "local12-qualification",
        "phase18_accepted": summary["phase18_accepted"],
        "diagnostics_completed": True,
    })


if __name__ == "__main__":
    main()
