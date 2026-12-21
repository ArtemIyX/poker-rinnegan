"""Milestone 11.5: isolated performance experiments and durable parity matrix."""
from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
import math
import os
from pathlib import Path
import platform
import shutil
import statistics
import subprocess
import tempfile
import time

import verify as v
from local12_qualification import Qualification, WORKERS, MIB, copy_run
from resident_recovery import checkpoint_inventory, semantic_boundary

EPOCH = 384
WARMUP = 10
TIMED = 100
SUSTAINED = 750
STARTS = (1_000_320, 10_000_128)
CACHE_BUDGETS = (0, 32, 128, 512, 1024, None)
BASELINE_ENV = {
    "RINNEGAN_CANONICAL_ORACLE": "1",
    "RINNEGAN_M11_5_BASELINE_REPLAY": "1",
    "RINNEGAN_M11_5_BASELINE_PERSISTENCE": "1",
}
KNOWN_START_DIGESTS = {
    STARTS[0]: "791ca92bb6dc944765bf3be5d5dc5d211bfaebfff1199ae3df01f9fbc95b572f",
    STARTS[1]: "6b8d0371d3079ae7508df22d4cd04e4c88b07cc6e958cc330e2fba687cfd7f18",
}
LEARNING_FINGERPRINT = "c5805cd55e70dd59eaa706b2444e23966885686ca4f0eb9f3528391ace012624"
KNOWN_10M_END = "ca692af8c50280f661f42876f41c217340ea432b314cf2cf4fd9a6980d686639"


@dataclass(frozen=True)
class Variant:
    name: str
    executable: Path
    worker: str = "w0"
    cache_mib: int | None = None
    baseline_stages: tuple[str, ...] = ()
    legacy: bool = False
    detailed_profile: bool = True
    cache_bytes: int | None = None


def rates(observations):
    values = [item["rate"] for item in observations if item["status"] == "ok"]
    if len(values) != len(observations) or not values:
        return None
    return {"median": statistics.median(values), "range": [min(values), max(values)]}


def assert_positive(value, label):
    value = float(value)
    if value <= 0:
        raise RuntimeError(f"{label}: expected positive duration, got {value}")
    return value


def timing_boundaries(timings, mode, wall):
    """Validate disjoint coordinator intervals; worker totals can overlap."""
    profile = timings["profile"]
    elapsed = sum(int(profile[key]) for key in (
        "startup_nanos", "admission_nanos", "restore_nanos", "pre_training_nanos",
        "warmup_nanos", "timed_nanos", "executor_teardown_nanos", "finish_nanos"))
    v.require_matching(elapsed, int(profile["elapsed_nanos"]), "invocation timing reconciliation")
    for phase in ("warmup", "timed"):
        values = timings[phase]
        measured = sum(int(values[key]) for key in (
            "active_epoch_nanos", "logical_digest_nanos", "checkpoint_nanos", "other_nanos"))
        v.require_matching(measured, int(values["elapsed_nanos"]), f"{phase} timing reconciliation")
    expected = WARMUP if mode == "same" else 0
    v.require_matching(int(timings["warmup"]["epochs"]), expected, "warmup epoch count")
    expected_timed = SUSTAINED if mode == "sustained" else TIMED
    v.require_matching(int(timings["timed"]["epochs"]), expected_timed, "timed epoch count")
    active = assert_positive(timings["timed"]["active_epoch_nanos"], "active epoch time") / 1e9
    return {"active_seconds": active,
            "unexplained_command_seconds": max(0.0, wall - elapsed / 1e9),
            "persistence_seconds": (int(profile["startup_nanos"]) + int(profile["admission_nanos"])
                                    + int(profile["restore_nanos"]) + int(profile["finish_physical_report_nanos"])
                                    + int(timings["timed"]["logical_digest_nanos"])
                                    + int(timings["timed"]["checkpoint_nanos"])) / 1e9}


def host_snapshot(path):
    snapshot = {
        "platform": platform.platform(), "processor": platform.processor(),
        "logical_cpus": os.cpu_count(), "disk_free_bytes": shutil.disk_usage(path).free,
        "affinity": sorted(os.sched_getaffinity(0)) if hasattr(os, "sched_getaffinity") else None,
        "load_average": os.getloadavg() if hasattr(os, "getloadavg") else None,
        "hardware_counters": "unavailable in this harness",
    }
    if os.name == "nt":
        command = [
            "powershell.exe", "-NoProfile", "-NonInteractive", "-Command",
            "Get-CimInstance Win32_Processor | Select-Object Name,NumberOfCores,"
            "NumberOfLogicalProcessors,MaxClockSpeed,CurrentClockSpeed,LoadPercentage "
            "| ConvertTo-Json -Compress",
        ]
        try:
            result = subprocess.run(command, capture_output=True, text=True, timeout=30, check=True)
            snapshot["cpu_topology"] = json.loads(result.stdout)
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            snapshot["cpu_topology_unavailable"] = str(error)
    return snapshot


def exact_boundary(state):
    return dict(semantic_boundary(state), next_opponent_words=state["next_opponent_words"],
                learning_fingerprint=state["learning_fingerprint"],
                rows=state["rows"], slots=state["slots"])


def historical_receipts(archive):
    """Reproduce the two accepted cohorts' original command-wall metric."""
    result = []
    for start in STARTS:
        reference = None
        for workers in WORKERS:
            for repeat in range(1, 4):
                label = f"benchmark-{start}-{workers}-{repeat}"
                states = {}
                for stage, expected in (("warmup", start + WARMUP * EPOCH),
                                        ("timed", start + (WARMUP + TIMED) * EPOCH)):
                    command = json.loads((archive / f"{label}-{stage}.command.json").read_text())
                    state = json.loads((archive / f"{label}-{stage}.state.json").read_text())
                    checked = Qualification.boundary(state, command, expected, EPOCH)
                    if checked["status"] != "ok":
                        raise RuntimeError(f"{label}-{stage}: archived failure")
                    states[stage] = exact_boundary(state)
                    v.require_matching(state["learning_fingerprint"], LEARNING_FINGERPRINT,
                                       "accepted learning identity")
                if reference is None:
                    reference = states
                v.require_matching(states, reference, "archived exact learning states")
                result.append({"start": start, "workers": workers, "repeat": repeat,
                               "rate": TIMED * EPOCH / assert_positive(command["elapsed_seconds"], label),
                               "warmup": states["warmup"], "timed": states["timed"]})
        if start == STARTS[1]:
            v.require_matching(reference["timed"]["logical_digest"], KNOWN_10M_END,
                               "accepted 10M endpoint")
    return result


class Scalability:
    def __init__(self, q, sources, historical, prior=None):
        self.q = q
        self.sources = sources
        self.original = {start: v.inventory(source) for start, source in sources.items()}
        self.references = {}
        for record in historical:
            start = record["start"]
            self.references[(start, "short")] = record["timed"]
            self.references[(start, "warmup")] = record["warmup"]
        self.observations = []
        self.previous_attempts = []
        self.admission_refusals = []
        if prior is not None:
            previous_inventory = json.loads((prior / "source-inventories.json").read_text())
            v.require_matching(previous_inventory, {str(k): value for k, value in self.original.items()},
                               "resumed benchmark input inventories")
            prior_observations = prior / "observations.json"
            if prior_observations.is_file():
                records = json.loads(prior_observations.read_text())
                self.observations = [row for row in records if row["status"] == "ok"]
                self.previous_attempts = [row for row in records if row["status"] != "ok"]
            older = prior / "failed-attempts.json"
            if older.is_file():
                self.previous_attempts.extend(json.loads(older.read_text()))
            admissions = prior / "admission-refusals.json"
            if admissions.is_file():
                self.admission_refusals = json.loads(admissions.read_text())
            for row in self.observations:
                if row["mode"] == "sustained":
                    key = (row["start"], "sustained")
                    v.require_matching(row["state"], self.references.setdefault(key, row["state"]),
                                       "resumed sustained parity")
            self.q.evidence.write_json("failed-attempts.json", self.previous_attempts)
        self.q.evidence.write_json("source-inventories.json", self.original)

    def verify_starting_boundaries(self, baseline, reuse=False):
        for start, source in self.sources.items():
            label = f"source-{baseline.name}-{start}"
            command_path = self.q.path / f"{label}.command.json"
            state_path = self.q.path / f"{label}.state.json"
            checked = None
            if reuse and command_path.is_file() and state_path.is_file():
                command = json.loads(command_path.read_text())
                state = json.loads(state_path.read_text())
                if command["exit"] == 0:
                    checked = Qualification.boundary(state, command, start, EPOCH)
                    v.require_matching(state["checkpoint_published"], False, "preserved zero-work receipt")
            if checked is None:
                with tempfile.TemporaryDirectory(prefix="preflight-", dir=self.q.path) as directory:
                    run = Path(directory) / "run"
                    copy_run(source, run)
                    checked = self.resume(baseline, label, run, start, 0, 16)
            if checked["status"] != "ok":
                raise RuntimeError(f"source checkpoint {start} refused")
            state = checked["state"]
            v.require_matching(state["logical_digest"], KNOWN_START_DIGESTS[start],
                               "accepted starting digest")
            v.require_matching(state["learning_fingerprint"], LEARNING_FINGERPRINT,
                               "accepted learning identity")
        self.verify_sources()

    def verify_sources(self):
        for start, source in self.sources.items():
            v.require_matching(v.inventory(source), self.original[start], f"immutable source {start}")

    def command(self, variant, label, arguments, run):
        self.q.executable = variant.executable
        for name in BASELINE_ENV:
            self.q.env.pop(name, None)
            if name in variant.baseline_stages:
                self.q.env[name] = BASELINE_ENV[name]
        self.q.env.pop("RINNEGAN_M11_5_PROFILE", None)
        if not variant.detailed_profile:
            self.q.env["RINNEGAN_M11_5_PROFILE"] = "0"
        return self.q.command(label, arguments, run)

    def resume(self, variant, label, run, start, epochs, workers, warmup=0, cadence=250):
        arguments = ["resume", "--run", run, "--additional-epochs", epochs]
        if epochs:
            arguments.extend(("--workers", workers, "--checkpoint-every-epochs", cadence))
        if epochs and not variant.legacy:
            arguments.extend(("--worker-variant", variant.worker))
        budget = variant.cache_bytes
        if budget is None and variant.cache_mib is not None:
            budget = variant.cache_mib * MIB
        if epochs and budget is not None:
            arguments.extend(("--aggregate-cache-bytes", budget))
        if warmup:
            arguments.extend(("--warmup-epochs", warmup, "--warmup-digest"))
        before = v.inventory(run) if epochs == 0 else None
        durable = checkpoint_inventory(run)
        for attempt in range(10):
            attempt_label = label if attempt == 0 else f"{label}-admission-{attempt}"
            value, command = self.command(variant, attempt_label, arguments, run)
            result = Qualification.boundary(value, command, start + epochs * EPOCH, EPOCH)
            result["receipt_label"] = attempt_label
            if result["status"] == "ok":
                v.require_matching(value["certified_profile"], True, "certified benchmark")
                if before is not None:
                    v.require_matching(v.inventory(run), before, "zero-work restore inventory")
                    v.require_matching(value["checkpoint_published"], False, "zero-work publication flag")
                return result
            record = {"status": "failed", "start": start, "refusal": value}
            if not initial_host_refusal(record) or attempt == 9:
                return result
            # The failed command never dispatched or advanced the checkpoint.
            # Retain this copy while the host settles instead of repeatedly
            # recopying gigabytes of checkpoint segments into the file cache.
            v.require_matching(checkpoint_inventory(run), durable, "unchanged refused checkpoint")
            self.admission_refusals.append({"receipt": attempt_label + ".state.json", **record})
            self.q.evidence.write_json("admission-refusals.json", self.admission_refusals)
            print("Waiting for certified host headroom before retrying the same durable copy", flush=True)
            time.sleep(60)
        return result

    def observe(self, variant, start, workers, mode, repeat, group):
        label = f"{group}-{variant.name}-{start}-{workers}-{mode}-{repeat}"
        for previous in self.observations:
            if previous["status"] == "ok" and (previous["variant"], previous["group"], previous["start"], previous["workers"],
                previous["mode"], previous["repeat"]) == (variant.name, group, start, workers, mode, repeat):
                v.require_matching(previous["cache_mib"], variant.cache_mib, "resumed cache budget")
                v.require_matching(previous.get("cache_override_bytes"), variant.cache_bytes,
                                   "resumed exact cache grant")
                v.require_matching(previous["worker_variant"], variant.worker, "resumed worker variant")
                v.require_matching(tuple(previous["baseline_stages"]), variant.baseline_stages,
                                   "resumed persistence configuration")
                return previous
        retry = 0
        while (self.q.path / f"{label}-timed.command.json").exists() or (self.q.path / f"{label}-warmup.command.json").exists():
            retry += 1
            label = f"{group}-{variant.name}-{start}-{workers}-{mode}-{repeat}-retry{retry}"
        record = {"variant": variant.name, "group": group, "start": start,
                  "workers": workers, "mode": mode, "repeat": repeat,
                  "cache_mib": variant.cache_mib, "worker_variant": variant.worker,
            "cache_override_bytes": variant.cache_bytes,
            "baseline_stages": variant.baseline_stages, "detailed_profile": variant.detailed_profile}
        try:
            with tempfile.TemporaryDirectory(prefix="scalability-", dir=self.q.path) as directory:
                run = Path(directory) / "run"
                copy_run(self.sources[start], run)
                warmup = None
                if mode == "restart":
                    warmup = self.resume(variant, label + "-warmup", run, start, WARMUP, workers)
                    if warmup["status"] != "ok":
                        record["refusal"] = warmup["state"]
                        raise RuntimeError("warmup refused; see command/state receipts")
                    outcome = self.resume(variant, label + "-timed", run, start + WARMUP * EPOCH,
                                          TIMED, workers)
                elif mode == "same":
                    outcome = self.resume(variant, label + "-timed", run, start,
                                          WARMUP + TIMED, workers, warmup=WARMUP)
                elif mode == "sustained":
                    outcome = self.resume(variant, label + "-timed", run, start,
                                          SUSTAINED, workers)
                else:
                    raise ValueError(mode)
                if outcome["status"] != "ok":
                    record["refusal"] = outcome["state"]
                    raise RuntimeError("training refused; see command/state receipts")
                state, command = outcome["state"], outcome["command"]
                endpoint = exact_boundary(state)
                reference_key = (start, "sustained" if mode == "sustained" else "short")
                reference = self.references.setdefault(reference_key, endpoint)
                v.require_matching(endpoint, reference, "benchmark learning state")
                if mode == "restart":
                    warmup_state = exact_boundary(warmup["state"])
                    reference = self.references.setdefault((start, "warmup"), warmup_state)
                    v.require_matching(warmup_state, reference, "restart warmup state")
                elif mode == "same":
                    digest = state["warmup_logical_digest"]
                    expected = self.references.get((start, "warmup"))
                    if expected is not None:
                        v.require_matching(digest, expected["logical_digest"], "same-process warmup digest")
                wall = assert_positive(command["elapsed_seconds"], label)
                epoch_count = SUSTAINED if mode == "sustained" else TIMED
                rate = epoch_count * EPOCH / wall
                stages = (timing_boundaries(state["timings"], mode, wall)
                          if not variant.legacy else {})
                if mode == "same":
                    rate = TIMED * EPOCH / stages["active_seconds"]
                record.update(status="ok", rate=rate, command_seconds=wall,
                              timing_breakdown=stages, state=endpoint,
                              timings=state["timings"], checkpoint=state["checkpoint"],
                              cache_granted_bytes=state.get("aggregate_cache_bytes"),
                              peak_category_charge=state["peak_category_charge"],
                              os_process_peak_bytes=state["os_process_peak_bytes"],
                              receipt=outcome["receipt_label"] + ".state.json")
                # Durable parity gets an independent zero-work reader and policy export.
                # Time neither operation as part of the observed command.
                if group == "parity":
                    zero = self.resume(variant, label + "-zero", run, endpoint["next_pass"], 0, workers)
                    v.require_matching(zero["status"], "ok", "zero-work restore")
                    v.require_matching(exact_boundary(zero["state"]), endpoint, "durable parity")
                    exported = self.q.export(label + "-policy", run, endpoint["next_pass"])
                    v.require_matching(exported["status"], "ok", "policy export")
                    record["policy_sha256"] = exported["sha256"]
        except Exception as error:
            record.update(status="failed", error=str(error))
        self.observations.append(record)
        self.q.evidence.write_json("observations.json", self.observations)
        self.q.evidence.write_json("summary.json", summarize(self.observations))
        self.q.evidence.write_json("targets.json", evaluate_targets(self.observations))
        print(label, record["status"], record.get("rate", record.get("error")), flush=True)
        return record

    def run_group(self, variants, starts, workers, modes, repetitions, group):
        records = []
        for repeat in range(1, repetitions + 1):
            # Alternating variant order makes thermal and cache drift less correlated.
            order = variants if repeat % 2 else tuple(reversed(variants))
            for start in starts:
                for count in workers:
                    for mode in modes:
                        for variant in order:
                            record = self.observe(variant, start, count, mode, repeat, group)
                            records.append(record)
                            if record["status"] != "ok":
                                # Cache admission may legitimately reject a candidate. All parity and
                                # benchmark errors must stop before more expensive observations.
                                refusal = record.get("refusal", {})
                                if group not in ("cache", "cache-recheck") or refusal.get("status") != "rejected":
                                    self.verify_sources()
                                    raise RuntimeError(f"qualification failed: {record['error']}; see {group} receipts")
        self.verify_sources()
        return records


def initial_host_refusal(record):
    refusal = record.get("refusal", {})
    return (record["status"] == "failed" and refusal.get("code") == "HOST_LIMIT"
            and refusal.get("last_committed_pass") in (0, record["start"])
            and refusal.get("last_durable_pass") in (None, record["start"])
            and refusal.get("attempted_epoch") is None
            and not refusal.get("checkpoint_published", False))


def compare_worker_profiles(records, reference_name, candidate_name):
    ratios = []
    for workers in (16, 32):
        reference, candidate = [rates([row for row in records if row["variant"] == name
                                       and row["workers"] == workers])
                                for name in (reference_name, candidate_name)]
        if reference is None or candidate is None:
            return None
        ratios.append(candidate["median"] / reference["median"])
    return {"ratios": ratios, "geometric_mean": math.sqrt(math.prod(ratios))}


def close_worker_profiles(records, variants, workers):
    measured = [(variant, rates([row for row in records if row["variant"] == variant.name
                                 and row["workers"] == workers])) for variant in variants]
    measured = [(variant, result) for variant, result in measured if result is not None]
    if not measured:
        return ()
    _, best = max(measured, key=lambda pair: pair[1]["median"])
    close = tuple(variant for variant, result in measured
                  if result["median"] >= 0.97 * best["median"]
                  and result["range"][1] >= best["range"][0])
    return close if len(close) > 1 else ()


def choose_worker(records, variants):
    comparisons = [(variant, compare_worker_profiles(records, variants[0].name, variant.name))
                   for variant in variants]
    feasible = [(variant, result) for variant, result in comparisons
                if result and min(result["ratios"]) >= 0.97]
    if not feasible:
        raise RuntimeError("no feasible worker variant")
    best = max(result["geometric_mean"] for _, result in feasible)
    # Favor the simplest lifetime when the improvement is statistically close.
    return next(variant for variant, result in feasible if result["geometric_mean"] >= 0.98 * best)


def choose_cache(records):
    candidates = []
    for budget in CACHE_BUDGETS:
        result = rates([row for row in records if row["cache_mib"] == budget])
        if result:
            candidates.append((budget, result["median"]))
    if not candidates:
        raise RuntimeError("no feasible cache budget")
    best = max(rate for _, rate in candidates)
    eligible = [pair for pair in candidates if pair[1] >= 0.98 * best]
    def granted_bytes(pair):
        grants = [row["cache_granted_bytes"] for row in records
                  if row["cache_mib"] == pair[0] and row.get("cache_granted_bytes") is not None]
        if not grants:
            return float("inf") if pair[0] is None else pair[0] * MIB
        return max(grants)
    return min(eligible, key=granted_bytes)


def summarize(records):
    cells = {}
    for row in records:
        cell = (row["group"], row["variant"], row["start"], row["mode"], row["workers"])
        cells.setdefault(cell, []).append(row)
    result = []
    for (group, variant, start, mode, workers), observations in cells.items():
        stats = rates(observations)
        serial = rates(cells.get((group, variant, start, mode, 1), []))
        speedup = stats["median"] / serial["median"] if stats and serial else None
        result.append(dict(group=group, variant=variant, start=start, mode=mode,
                           workers=workers, statistics=stats, speedup=speedup,
                           efficiency=speedup / workers if speedup else None))
    return result


def evaluate_targets(records):
    def median(group, name, start, workers, mode, field):
        rows = [row for row in records if (row["group"], row["variant"], row["start"],
                                          row["workers"], row["mode"]) == (group, name, start, workers, mode)]
        if len(rows) < 3 or any(row["status"] != "ok" for row in rows):
            return None
        values = [row["timing_breakdown"].get(field) if field == "persistence_seconds"
                  else row[field] for row in rows]
        return statistics.median(values) if all(value is not None for value in values) else None

    def change(before, after, required, reduction=False):
        if before is None or after is None:
            return {"status": "unmeasured", "target": required}
        fraction = (before - after) / before if reduction else (after - before) / before
        return dict(status="met" if fraction >= required else "missed", target=required,
                    change=fraction, before=before, after=after)

    result = {}
    for workers in WORKERS:
        for mode, field, target, reduction in (
                ("restart", "rate", 0.15, False), ("restart", "persistence_seconds", 0.25, True),
                ("same", "rate", 0.10, False)):
            if mode == "same" and workers < 16:
                continue
            before, after = [median("primary", build, STARTS[1], workers, mode, field)
                             for build in ("baseline", "optimized")]
            result[f"{workers}-{mode}-{field}"] = change(before, after, target, reduction)
    sustained = [(workers, median("sustained", "optimized", STARTS[0], workers, "sustained", "rate"))
                 for workers in WORKERS]
    if all(rate is not None for _, rate in sustained):
        best = max(rate for _, rate in sustained)
        result["sustained_workers"] = min(workers for workers, rate in sustained if rate >= 0.97 * best)
    else:
        result["sustained_workers"] = None
    off, on = [median("overhead", name, STARTS[1], 16, "restart", "command_seconds")
               for name in ("profile-off", "baseline")]
    if off and on:
        overhead = (on - off) / off
        result["instrumentation_overhead"] = dict(status="met" if overhead <= 0.02 else "missed",
                                                  change=overhead)
    else:
        result["instrumentation_overhead"] = {"status": "unmeasured"}
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--continue-from", type=Path,
                        help="copy receipts from a prior attempt and reuse successful same-configuration observations")
    parser.add_argument("--baseline", type=Path, required=True,
                        help="telemetry-enabled baseline executable (oracle switches enabled)")
    parser.add_argument("--optimized", type=Path, required=True)
    parser.add_argument("--qualified-baseline", type=Path,
                        help="unmodified pinned 3ca77e5 build for restart and overhead controls")
    parser.add_argument("--one-million", type=Path, required=True)
    parser.add_argument("--ten-million", type=Path, required=True)
    parser.add_argument("--model-directory", type=Path, required=True)
    parser.add_argument("--historical-receipts", type=Path, required=True)
    parser.add_argument("--phase", choices=("all", "preflight", "smoke", "matrix", "sustained", "parity", "overhead"),
                        default="all")
    parser.add_argument("--worker-variant", choices=("w0", "w1", "w2", "w3"), default="w3")
    parser.add_argument("--cache-mib", type=int)
    args = parser.parse_args()
    if args.cache_mib is not None and args.cache_mib < 0:
        parser.error("--cache-mib must be nonnegative")
    baseline = Variant("baseline", args.baseline.resolve(), baseline_stages=tuple(BASELINE_ENV))
    optimized = Variant("optimized", args.optimized.resolve(), args.worker_variant, args.cache_mib)
    qualified = (Variant("qualified", args.qualified_baseline.resolve(), legacy=True)
                 if args.qualified_baseline else None)
    if args.phase == "overhead" and qualified is None:
        parser.error("--phase overhead requires --qualified-baseline")
    q = Qualification(args.out.resolve(), optimized.executable, args.model_directory.resolve())
    inputs = {
        "baseline_sha256": v.sha256(baseline.executable),
        "optimized_sha256": v.sha256(optimized.executable),
        "qualified_baseline_sha256": v.sha256(qualified.executable) if qualified else None,
        "baseline_switches": BASELINE_ENV,
        "host": host_snapshot(q.path), "epoch_passes": EPOCH,
        "script_sha256": v.sha256(Path(__file__)),
    }
    prior = args.continue_from.resolve() if args.continue_from else None
    if prior is not None:
        previous_inputs = json.loads((prior / "scalability-inputs.json").read_text())
        for field in ("baseline_sha256", "optimized_sha256", "qualified_baseline_sha256",
                      "baseline_switches", "epoch_passes"):
            v.require_matching(inputs[field], previous_inputs[field], f"resumed {field}")
        for path in prior.iterdir():
            if path.is_file() and path.suffix in (".json", ".log", ".bin") and not (q.path / path.name).exists():
                shutil.copy2(path, q.path / path.name)
    q.evidence.write_json("scalability-inputs.json", inputs)
    historical = historical_receipts(args.historical_receipts.resolve())
    q.evidence.write_json("historical-rates.json", historical)
    experiment = Scalability(q, {STARTS[0]: args.one_million.resolve(),
                                 STARTS[1]: args.ten_million.resolve()}, historical, prior)
    experiment.verify_starting_boundaries(qualified or baseline, reuse=prior is not None)
    experiment.verify_starting_boundaries(optimized, reuse=prior is not None)
    if args.phase == "preflight":
        return
    if args.phase == "smoke":
        experiment.run_group((baseline, optimized), (STARTS[0],), (16,), ("same",), 1, "smoke")
    if qualified is not None and args.phase in ("all", "overhead"):
        no_detail = Variant("profile-off", baseline.executable, baseline_stages=tuple(BASELINE_ENV),
                            detailed_profile=False)
        experiment.run_group((qualified, no_detail, baseline), (STARTS[1],), (16,), ("restart",), 3, "overhead")
    if args.phase == "all":
        stages = tuple(BASELINE_ENV)
        isolated = (baseline, *(Variant(name, optimized.executable,
                                       baseline_stages=tuple(s for s in stages if s != stage))
                                for name, stage in zip(("canonical", "replay", "persistence"), stages)))
        persistence = experiment.run_group(isolated, STARTS, (16,), ("restart",), 3, "persistence")
        baseline_rate = rates([row for row in persistence if row["start"] == STARTS[1]
                               and row["variant"] == "baseline"])
        if not baseline_rate:
            raise RuntimeError("persistence baseline unavailable")
        retained_stages = []
        for name, stage in zip(("canonical", "replay", "persistence"), stages):
            stats = rates([row for row in persistence if row["start"] == STARTS[1]
                           and row["variant"] == name])
            if not stats or stats["median"] <= baseline_rate["median"]:
                retained_stages.append(stage)
        variants = tuple(Variant(name, optimized.executable, name, args.cache_mib,
                                 baseline_stages=stages)
                         for name in ("w0", "w1", "w2", "w3"))
        worker_results = experiment.run_group(variants, (STARTS[1],), (16, 32), ("same",), 3, "workers")
        for workers in (16, 32):
            close = close_worker_profiles(worker_results, variants, workers)
            if close:
                repeated = tuple(dict.fromkeys((variants[0], *close)))
                experiment.run_group(repeated, (STARTS[1],), (workers,), ("same",), 5, "workers")
        worker_results = [row for row in experiment.observations if row["group"] == "workers"]
        chosen_worker = choose_worker(worker_results, variants).worker
        cache_variants = tuple(Variant(f"cache-{budget}", optimized.executable, "w3", budget)
                               for budget in CACHE_BUDGETS)
        cache = experiment.run_group(cache_variants, (STARTS[1],), (16,), ("same",), 3, "cache")
        selected_budget, _ = choose_cache(cache)
        feasible = sorted(((rates([r for r in cache if r["cache_mib"] == variant.cache_mib]), variant)
                           for variant in cache_variants),
                          key=lambda pair: pair[0]["median"] if pair[0] else -1, reverse=True)
        best_two = tuple(variant for stat, variant in feasible[:2] if stat)
        selected_variant = next(variant for variant in cache_variants if variant.cache_mib == selected_budget)
        recheck_variants = tuple(dict.fromkeys((*best_two, selected_variant)))
        # The existing default is priced at 16 workers in the initial sweep.
        # Hold its observed aggregate grant fixed when rechecking other counts.
        default_grants = {row["cache_granted_bytes"] for row in cache
                          if row["cache_mib"] is None and row["status"] == "ok"}
        if any(variant.cache_mib is None for variant in recheck_variants):
            if len(default_grants) != 1 or None in default_grants:
                raise RuntimeError("default cache budget has no stable measured aggregate grant")
            default_grant = next(iter(default_grants))
            recheck_variants = tuple(Variant(variant.name, variant.executable, variant.worker,
                                             cache_bytes=default_grant) if variant.cache_mib is None
                                     else variant for variant in recheck_variants)
        checked = experiment.run_group(recheck_variants, STARTS, WORKERS, ("same",), 3, "cache-recheck")
        feasible_rechecks = [variant for variant in recheck_variants
                             if all(row["status"] == "ok" for row in checked if row["variant"] == variant.name)]
        if not feasible_rechecks:
            raise RuntimeError("no feasible rechecked cache budget")
        qualified_rows = [row for row in checked if row["start"] == STARTS[1] and row["workers"] == 16
                          and row["variant"] in {variant.name for variant in feasible_rechecks}]
        selected_budget, _ = choose_cache(qualified_rows)
        selected = next(variant for variant in feasible_rechecks if variant.cache_mib == selected_budget)
        # Compare actual combinations. A cache budget selected with W3 must
        # never be transferred to a fresh-cache executor without measurement.
        worker_candidate = Variant("worker-default", optimized.executable, chosen_worker,
                                   args.cache_mib, tuple(retained_stages))
        cache_candidate = Variant("worker-cache", optimized.executable, "w3", selected_budget,
                                  tuple(retained_stages), cache_bytes=selected.cache_bytes)
        combined = experiment.run_group((worker_candidate, cache_candidate), (STARTS[1],),
                                        (16, 32), ("same",), 3, "combined")
        comparison = compare_worker_profiles(combined, worker_candidate.name, cache_candidate.name)
        if comparison is None:
            raise RuntimeError("combined worker/cache comparison incomplete")
        chosen = (cache_candidate if min(comparison["ratios"]) >= 0.97
                  and comparison["geometric_mean"] > 1.02 else worker_candidate)
        optimized = Variant("optimized", optimized.executable, chosen.worker, chosen.cache_mib,
                            tuple(retained_stages), cache_bytes=chosen.cache_bytes)
        q.evidence.write_json("selected-candidate.json", {
            "worker_variant": optimized.worker, "aggregate_cache_mib": optimized.cache_mib,
            "aggregate_cache_bytes": (optimized.cache_bytes if optimized.cache_bytes is not None else
                                      optimized.cache_mib * MIB if optimized.cache_mib is not None else None),
            "retained_baseline_stages": retained_stages,
            "selected_w3_cache_mib": selected_budget,
            "selected_combination": chosen.name, "combined_comparison": comparison,
            "selection": "smallest W3 cache within 2% of the best rechecked 10M median; "
                         "then compare two complete worker/cache configurations at 16 and 32 workers",
        })
    if args.phase in ("all", "matrix"):
        experiment.run_group((baseline, optimized), STARTS, WORKERS, ("restart", "same"), 3, "primary")
    if args.phase in ("all", "sustained"):
        experiment.run_group((baseline, optimized), (STARTS[0],), WORKERS, ("sustained",), 3, "sustained")
    if args.phase in ("all", "parity"):
        parity_variants = (baseline, optimized, *(Variant(name, optimized.executable, name, optimized.cache_mib,
                                                          optimized.baseline_stages, cache_bytes=optimized.cache_bytes)
                                                for name in ("w0", "w1", "w2", "w3")))
        parity = experiment.run_group(parity_variants, STARTS, (16,), ("restart", "same"), 1, "parity")
        for start in STARTS:
            hashes = {row["policy_sha256"] for row in parity if row["start"] == start and row["status"] == "ok"}
            if len(hashes) != 1:
                raise RuntimeError(f"policy parity unavailable or mismatched at {start}")
    q.evidence.write_json("summary.json", summarize(experiment.observations))
    q.evidence.write_json("targets.json", evaluate_targets(experiment.observations))
    if any(row["status"] != "ok" for row in experiment.observations
           if row["group"] not in ("cache", "cache-recheck")):
        raise SystemExit("One or more required observations failed; inspect observations.json and raw receipts.")


if __name__ == "__main__":
    main()
