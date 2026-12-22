"""Milestone 18.6 immutable, bounded runtime inference study.

Launch once in a persistent process. Re-run the same command after interruption
to recover authenticated completed commands under the original resource budget.
"""
from __future__ import annotations

import argparse
from dataclasses import asdict, dataclass
from itertools import combinations
import json
import math
import os
from pathlib import Path
import platform
import shutil
import statistics
import subprocess
import sys
import time

from coverage_qualification import _lock_file
from persistence_memory_study import (
    Driver as PriorDriver, MIB, OCCUPANCY, RELEASE, archive_micro_inputs,
    extent, immutable_inputs, require, verify_completed_command,
    verify_release,
)
from release_qualification import publish, read
import verify as v

ROOT = v.ROOT
PROTOCOL = ROOT / "docs/decisions/runtime-inference-v1.json"
OCCUPANCY_STUDY = ROOT / "target/verification/m18/study-7582556"
RULES = ROOT / "configs/rules/sixmax-v1.toml"
PRIMARY = ("random", "concurrent", "full-query", "full-query-4")


class Refused(RuntimeError):
    """A configuration could not complete within the certified envelope."""


def immutable_receipt(path, data):
    if path.exists():
        require(read(path) == data, f"changed sealed receipt: {path}")
    else:
        publish(path, data)


class Driver(PriorDriver):
    def __init__(self, out, arena, revision):
        started_epoch = time.time()
        self.out, self.arena = out, arena
        self.protocol_path = PROTOCOL
        self.protocol = read(PROTOCOL)
        self.resources = self.protocol["resources"]
        self.commands = out / "commands"
        self.commands.mkdir(exist_ok=True)
        self.prior_retained = self.prior_peak = self.peak_staging = 0
        self.sealed = False
        self.finalizing = False
        status = json.loads(subprocess.check_output(
            ["grit", "status", "--json"], cwd=ROOT, text=True))
        require(status["branch"] == self.protocol["branch"] and status["head"] == revision
                and not status["staged"] and not status["unstaged"],
                "study requires a clean committed candidate revision")
        self.binding = {
            "revision": revision, "workspace_sha256": v.source_digest(ROOT),
            "protocol_sha256": v.sha256(PROTOCOL), "arena_sha256": v.sha256(arena),
            "occupancy_protocol_sha256": v.sha256(OCCUPANCY),
            "release_protocol_sha256": v.sha256(RELEASE),
            "lock_sha256": v.sha256(ROOT / "Cargo.lock"),
            "rustc": subprocess.check_output(["rustc", "-Vv"], cwd=ROOT, text=True),
            "python": sys.version,
            "host": {"os": platform.platform(), "cpu": os.environ.get("PROCESSOR_IDENTIFIER"),
                     "logical_processors": os.cpu_count(), "volume": str(out.anchor)},
            "verification_tools_sha256": {str(path.relative_to(ROOT)): v.sha256(path)
                for path in sorted((ROOT / "scripts/verification").glob("*.py"))},
        }
        manifest = out / "study-manifest.json"
        if manifest.exists():
            old = read(manifest)
            self.binding["started_epoch"] = old["started_epoch"]
            require(self.binding == old, "resume build or machine identity changed")
        else:
            self.binding["started_epoch"] = started_epoch
            publish(manifest, self.binding)
        elapsed = time.time() - self.binding["started_epoch"]
        require(elapsed >= 0, "wall clock moved before original study")
        self.start = time.monotonic() - elapsed
        self.writes = extent(out)
        for folder in sorted(self.commands.iterdir()):
            request_path = folder / "request.json"
            if not request_path.exists():
                self.writes += self.resources["command_reserve_bytes"]
                continue
            request = read(request_path)
            require(request["build"] == self.binding, "prior command binding changed")
            if (folder / "complete.json").exists():
                verify_completed_command(folder, self.out)
                measurement = read(folder / "measurement.json")
                require(measurement["exit"] == 0 and measurement["job_verified"] and
                        not measurement["launch_error"] and measurement["job_limit_bytes"] == self.resources["reader_job_bytes"] and
                        0 < measurement["peak_job_memory_bytes"] <= self.resources["reader_job_bytes"] and
                        measurement["application_write_bytes"] is not None, "invalid completed command measurement")
                self.writes += measurement["application_write_bytes"]
            else:
                # Reserve the full interrupted command, including unknown I/O.
                self.writes += request["reserve_bytes"]

    def verify_build(self):
        for path, key in ((PROTOCOL, "protocol_sha256"), (self.arena, "arena_sha256"),
                          (OCCUPANCY, "occupancy_protocol_sha256"), (RELEASE, "release_protocol_sha256"),
                          (ROOT / "Cargo.lock", "lock_sha256")):
            require(v.sha256(path) == self.binding[key], f"changed study input: {path}")
        require(v.source_digest(ROOT) == self.binding["workspace_sha256"], "changed study source")
        for relative, expected in self.binding["verification_tools_sha256"].items():
            require(v.sha256(ROOT / relative) == expected, f"changed verification tool {relative}")

    def admit(self, reserve, elapsed_reserve=0):
        if not self.finalizing:
            reserve += self.resources["finalization_reserve_bytes"]
            elapsed_reserve += self.resources["finalization_reserve_seconds"]
        try:
            return super().admit(reserve, elapsed_reserve)
        except RuntimeError as error:
            raise Refused(str(error)) from error

    def command(self, label, args, *, cwd=ROOT, reserve=128 * MIB, outputs=(), **kwargs):
        folder = self.commands / label
        if folder.exists():
            if not (folder / "request.json").exists():
                raise Refused(f"interrupted before request publication: {label}")
            request = read(folder / "request.json")
            require(request["argv"] == [str(x) for x in args] and request["cwd"] == str(cwd)
                    and request["build"] == self.binding, "resume command identity changed")
            if (folder / "complete.json").exists():
                verify_completed_command(folder, self.out)
                return folder / "command.log", read(folder / "measurement.json")
            raise Refused(f"incomplete prior attempt retained: {label}")
        total_wall = self.resources["wall_seconds"]
        if not self.finalizing:
            self.resources["wall_seconds"] -= self.resources["finalization_reserve_seconds"]
        try:
            return super().command(label, args, cwd=cwd, reserve=reserve, outputs=outputs, **kwargs)
        except RuntimeError as error:
            # Distinguish typed run failures from a changed identity or receipt.
            if (folder / "measurement.json").exists():
                measured = read(folder / "measurement.json")
                if measured["exit"] != 0 and not measured.get("launch_error"):
                    raise Refused(str(error)) from error
            raise
        finally:
            self.resources["wall_seconds"] = total_wall

    def seal(self, status, reason=None):
        self.sealed = True
        usage = self.usage()
        if (usage["elapsed_seconds"] > self.resources["wall_seconds"] or
                usage["observed_peak_staging_bytes"] > self.resources["evidence_staging_bytes"] or
                usage["application_write_bytes"] > self.resources["application_writes_bytes"] or
                usage["free_bytes"] < self.resources["free_disk_floor_bytes"]):
            status, reason = "stopped", (reason or "") + "; final resource qualification failed"
        immutable_receipt(self.out / "study-summary.json", {
            "status": status, "reason": reason, "usage": usage})
        require(status == "complete", reason or "study stopped")


@dataclass(frozen=True)
class Arm:
    backend: str = "file"
    layout: str = "relative16"
    block: int = 256
    cache: int = 16
    strategy: str = "worker-local"
    incumbent: bool = False

    @property
    def name(self):
        mode = "control" if self.incumbent else self.strategy
        return f"{self.backend}-{self.layout}-{self.block}-{self.cache}-{mode}"

    def args(self, workers=4, diagnostic=False):
        result = ["--index-layout", self.layout, "--block-rows", self.block,
                  "--cache-mib", self.cache]
        if diagnostic:
            result += ["--index-bytes", 224 * MIB]
        if not self.incumbent:
            result += ["--runtime-backend", self.backend, "--cache-strategy", self.strategy,
                       "--workers", workers, "--runtime-memory-bytes", 448 * MIB]
        return result


LEGACY = Arm(layout="legacy", block=64, cache=0, strategy="linear-fifo", incumbent=True)
RELATIVE16 = Arm(strategy="linear-fifo", incumbent=True)


def measurement(receipt, name):
    return receipt["workloads"][name]["timing"]


def positive(value):
    require(isinstance(value, (int, float)) and math.isfinite(value) and value > 0,
            "missing or invalid timing")
    return value


def retained(result):
    def memory_sum(memory):
        fields = ("index_bytes", "payload_bytes", "mapped_bytes", "worker_stack_bytes",
                  "scratch_bytes", "worker_scratch_bytes")
        return (sum(memory.get(key, 0) for key in fields) +
                max(memory.get("cache_bytes", 0), memory.get("peak_cache_bytes", 0)))
    return max([memory_sum(result["final_memory"])] + [
        memory_sum(query["reader_memory"]) + query["model_bytes"] + query["card_scratch_bytes"]
        for query in result.get("query_receipts", [])])


def screen_rank(result):
    random, concurrent = (measurement(result, name) for name in ("random", "concurrent"))
    return (math.sqrt(positive(random["queries_per_second"]) * positive(concurrent["queries_per_second"])),
            -max(random["p95_ns"], concurrent["p95_ns"]), -retained(result))


def run_rows(driver, label, snap, arm, *, trace="original", workers=4, batch_size=1, scan=True, profile=False):
    queries = driver.protocol["workloads"]["original" if trace == "original" else trace]["requests"]
    args = [driver.arena, "compact-index-benchmark", "--blueprint", snap["blueprint"],
            "--queries", queries, *arm.args(workers)]
    if trace != "original" or batch_size != 1 or not scan or workers != 4:
        args += ["--trace", trace, "--batch-size", batch_size]
        if not scan:
            args += ["--skip-scan"]
        if arm.incumbent:
            args += ["--workers", workers]
    if profile:
        args += ["--profile-locks"]
    result, job = driver.json_command(label, args)
    require(result["rows"] == snap["rows"], f"row count mismatch {label}")
    if scan and snap["rows"] == 4728411:
        require(result["row_stream_digest"] == driver.protocol["workloads"]["visible"]["row_stream_digest"],
                "primary canonical row stream changed")
    result["arm"] = asdict(arm)
    result["job"] = job
    return result


def same_rows(control, candidate):
    return all(control[key] == candidate[key] for key in ("rows", "row_stream_digest", "blueprint_digest"))


def screen(driver, stage, snap, arms, reference=None):
    """Preserve refusals individually; integrity mismatches terminate the study."""
    reference = reference or run_rows(driver, stage + "-" + LEGACY.name, snap, LEGACY)
    results = {}
    seen = set()
    for arm in arms:
        if arm in seen or arm == LEGACY:
            continue
        seen.add(arm)
        try:
            result = run_rows(driver, stage + "-" + arm.name, snap, arm)
        except Refused as error:
            immutable_receipt(driver.out / "refusals" / f"{stage}-{arm.name}.json",
                              {"arm": asdict(arm), "reason": str(error)})
            continue
        require(same_rows(reference, result), f"canonical rows differ: {stage}/{arm.name}")
        for name in ("random", "concurrent", "repeated", "sequential"):
            require(reference["workloads"][name]["query_stream_digest"] ==
                    result["workloads"][name]["query_stream_digest"], f"screen row request mismatch: {stage}/{arm.name}/{name}")
        results[arm] = result
    immutable_receipt(driver.out / "screens" / (stage + ".json"), {
        "control": LEGACY.name,
        "arm_status": {arm.name: ("measured" if arm in results else "refused") for arm in seen if arm != LEGACY},
        "results": {arm.name: {"score": screen_rank(result)[0], "retained_bytes": retained(result),
                               "index_bytes": result["final_memory"]["index_bytes"]} for arm, result in results.items()},
    })
    return reference, results


def best_disk(control, results, count=2):
    qualified = [(arm, result) for arm, result in results.items()
                 if arm.backend == "file" and not arm.incumbent
                 and result["final_memory"]["index_bytes"] <= 0.15 * control["final_memory"]["index_bytes"]]
    return [arm for arm, _ in sorted(qualified, key=lambda pair: screen_rank(pair[1]), reverse=True)[:count]]


def query_trial(driver, label, snap, arm, corpus, workers, batch_size=1, corpus_format="supplemental", profile=False):
    args = [driver.arena, "runtime-query-benchmark", "--blueprint", snap["blueprint"],
            "--model", snap["model"], "--rules", RULES, "--format", corpus_format,
            "--corpus", corpus, "--batch-size", batch_size, *arm.args(workers)]
    if arm.incumbent:
        args += ["--workers", workers]
    if profile:
        args += ["--profile-locks"]
    result, job = driver.json_command(label, args)
    result["job"] = job
    return result


def pair_trial(driver, label, snap, arm, corpus):
    row = run_rows(driver, label + "-rows", snap, arm)
    heldout = run_rows(driver, label + "-heldout", snap, arm, trace="heldout", scan=False)
    mixed = run_rows(driver, label + "-mixed", snap, arm, trace="mixed", scan=False)
    full = query_trial(driver, label + "-visible-1", snap, arm, corpus, 1)
    full4 = query_trial(driver, label + "-visible-4", snap, arm, corpus, 4)
    require(full["query_stream_digest"] == full4["query_stream_digest"], "single/four-worker digest mismatch")
    require(full["timing"]["queries"] == full4["timing"]["queries"] == 87038,
            "frozen query count differs")
    row["workloads"]["full-query"] = {"timing": full["timing"]}
    row["workloads"]["full-query-4"] = {"timing": full4["timing"]}
    row["query_stream_digest"] = full["query_stream_digest"]
    require(full["counts"] == full4["counts"], "single/four-worker counts mismatch")
    require(full["counts"]["attempts"] == 87038 and full["counts"]["exact"] == 38885,
            "production lookup frozen counts changed")
    row["query_receipts"] = [full, full4]
    row["heldout"] = heldout
    row["mixed"] = mixed
    return row


def paired_verdict(controls, candidates, gates):
    require(len(controls) == len(candidates) and len(controls) in gates["pair_counts"], "invalid pair count")
    parity = all(same_rows(a, b) and a["query_stream_digest"] == b["query_stream_digest"]
                 for a, b in zip(controls, candidates))
    for a, b in zip(controls, candidates):
        for trace in (None, "heldout", "mixed"):
            left, right = (a[trace], b[trace]) if trace else (a, b)
            for name in ("random", "concurrent", "sequential", "repeated"):
                require(left["workloads"][name]["query_stream_digest"] ==
                        right["workloads"][name]["query_stream_digest"], f"{trace}/{name} row request mismatch")
    require(parity, "paired semantic mismatch")
    outcomes = {}
    noisy = False
    for name in PRIMARY:
        throughput = [positive(measurement(b, name)["queries_per_second"]) /
                      positive(measurement(a, name)["queries_per_second"]) for a, b in zip(controls, candidates)]
        p95 = [positive(measurement(b, name)["p95_ns"]) /
               positive(measurement(a, name)["p95_ns"]) for a, b in zip(controls, candidates)]
        threshold = gates["primary_throughput_min"][name]
        tail = gates["primary_p95_ratio_max"]
        unstable = any((min(values) < gate < max(values)
                        or max(values) / min(values) > gates["range_noise_ratio"])
                       for values, gate in ((throughput, threshold), (p95, tail)))
        noisy |= unstable
        outcomes[name] = {"throughput_ratios": throughput, "p95_ratios": p95,
                          "throughput_ratio": statistics.median(throughput),
                          "p95_ratio": statistics.median(p95), "noisy": unstable,
                          "qualified": statistics.median(throughput) >= threshold and statistics.median(p95) <= tail}
    index = min(1 - b["final_memory"]["index_bytes"] / a["final_memory"]["index_bytes"]
                for a, b in zip(controls, candidates))
    descriptive = {name: statistics.median([
        positive(measurement(b, name)["queries_per_second"]) / positive(measurement(a, name)["queries_per_second"])
        for a, b in zip(controls, candidates)]) for name in ("repeated", "sequential")}
    return {"parity": parity, "index_reduction": index, "workloads": outcomes, "descriptive_ratios": descriptive, "noisy": noisy,
            "score": math.prod(result["throughput_ratio"] for result in outcomes.values()) ** 0.25,
            "retained_bytes": statistics.median(map(retained, candidates)),
            "p95_ratio": max(r["p95_ratio"] for r in outcomes.values()),
            "qualified": not noisy and index >= gates["index_reduction_min"]
                         and all(r["qualified"] for r in outcomes.values())}


def ranking_parity(driver, snap, corpus, arm):
    label = "ranking-" + arm.name
    diagnostic = driver.out / "ranking" / arm.name
    driver.command(label, [driver.arena, "occupancy-diagnostics", "--blueprint", snap["blueprint"],
        "--rules", RULES, "--model", snap["model"], "--batch", "discovery", "--corpus", corpus,
        "--reference", snap["classification"], "--protocol-sha256", driver.binding["occupancy_protocol_sha256"],
        "--output", diagnostic, *arm.args(1, diagnostic=True)], reserve=3 << 30, outputs=[diagnostic])
    selection = diagnostic / "selection.json"
    selected = diagnostic / "selected-branches.json"
    driver.command(label + "-selection", [sys.executable, Path(__file__).with_name("branch_occupancy.py"),
        "freeze", "--protocol", OCCUPANCY, "--discovery", diagnostic, "--output", selection,
        "--audit-branches", selected], reserve=3 << 30, outputs=[selection, selected])
    require(v.sha256(selection) == driver.protocol["workloads"]["visible"]["ranking_sha256"],
            "frozen ranking digest mismatch")


def diagnostic_parity(driver, snap, corpus, arm):
    path = driver.out / "classifications" / (arm.name + ".jsonl")
    path.parent.mkdir(exist_ok=True)
    receipt, _ = driver.json_command("diagnostic-" + arm.name, [
        driver.arena, "coverage-diagnostics", "--blueprint", snap["blueprint"],
        "--model", snap["model"], "--rules", RULES, "--corpus", corpus, "--format", "supplemental",
        "--output", path, "--measure-latency", *arm.args(1, diagnostic=True)],
        reserve=512 * MIB, outputs=[path])
    require(v.sha256(path) == driver.protocol["workloads"]["visible"]["classification_sha256"],
            "frozen classification bytes changed")
    counts = receipt["total"]["counts"]
    require(counts["attempts"] == 87038 and counts["exact"] == 38885, "frozen counts differ")
    return receipt


def optional_trial(driver, label, execute):
    try:
        return execute()
    except Refused as error:
        immutable_receipt(driver.out / "refusals" / (label + ".json"), {"reason": str(error)})
        return None


def private_range(driver, corpus):
    """Freeze lexicographically ordered legal alternatives on the first flop query."""
    with corpus.open(encoding="utf-8") as stream:
        query = next(q for line in stream for q in json.loads(line)["queries"] if q["street"].lower() == "flop")
    alternatives = [{**query, "hole_cards": list(cards)}
                    for cards in combinations((card for card in range(52) if card not in query["board"]), 2)]
    path = driver.out / "private-range.json"
    content = (json.dumps(alternatives, separators=(",", ":")) + "\n").encode()
    if path.exists():
        require(path.read_bytes() == content, "frozen private-card range changed")
    else:
        driver.local_write(path, content)
    return path, len(alternatives)


def study(driver, snapshots, corpus):
    settings = driver.protocol["screen"]
    config = [Arm(block=block, strategy="linear-fifo") for block in settings["block_rows"]]
    micro = archive_micro_inputs(snapshots[0])
    for name, path, rows in micro[:2]:
        screen(driver, name, {"blueprint": path, "rows": rows}, [RELATIVE16, *config])
    base, first = screen(driver, "100032-f32-blocks", snapshots[0], [RELATIVE16, *config])
    u8_name, u8_path, u8_rows = micro[2]
    u8_base, u8 = screen(driver, u8_name + "-blocks", {"blueprint": u8_path, "rows": u8_rows},
                         [RELATIVE16, *config])
    viable = {key: first[key] for key in first if key in u8}
    blocks = best_disk(base, viable)
    sweep = [Arm(block=a.block, cache=cache, strategy="linear-fifo")
             for a in blocks for cache in settings["cache_mib"]]
    sweep += [Arm(block=a.block, cache=cache, strategy=strategy)
              for a in blocks for cache in (0, 16) for strategy in settings["cache_strategies"]]
    payload = [Arm(backend=backend, block=blocks[0].block if blocks else 256, cache=0)
               for backend in ("resident", "mapped")]
    _, combinations = screen(driver, "100032-f32-cache", snapshots[0], [*sweep, *payload], base)
    _, u8_combinations = screen(driver, u8_name + "-cache", {"blueprint": u8_path, "rows": u8_rows},
                                [*sweep, *payload], u8_base)
    viable = {key: combinations[key] for key in combinations if key in u8_combinations}
    chosen = best_disk(base, viable)
    _, medium = screen(driver, "1042560-f32", snapshots[1], [RELATIVE16, *chosen, *payload])
    primary = snapshots[2]
    control, large = screen(driver, "10042368-f32", primary,
                            [RELATIVE16, *config, *(arm for arm in chosen + payload if arm in medium)])
    finalists = best_disk(control, large)
    for backend in ("resident", "mapped"):
        options = [arm for arm in large if arm.backend == backend
                   and retained(large[arm]) <= driver.resources["reader_job_bytes"]]
        finalists += sorted(options, key=lambda arm: screen_rank(large[arm]), reverse=True)[:1]
    immutable_receipt(driver.out / "finalists.json", [asdict(arm) for arm in finalists])
    range_path, range_count = private_range(driver, corpus)
    # Instrumented lock measurements never enter clean timing comparisons.
    for arm in [LEGACY, RELATIVE16, *finalists]:
        try:
            run_rows(driver, "profile-rows-" + arm.name, primary, arm, profile=True)
            query_trial(driver, "profile-visible-" + arm.name, primary, arm, corpus, 4, profile=True)
        except Refused as error:
            immutable_receipt(driver.out / "profile-refusals" / (arm.name + ".json"), {"reason": str(error)})
    verdicts = {}
    # Reproduce incumbent production lookup and diagnostics independently.
    diagnostic_parity(driver, primary, corpus, LEGACY)
    diagnostic_parity(driver, primary, corpus, RELATIVE16)
    for arm in [RELATIVE16, *finalists]:
        try:
            controls, candidates = [], []
            gates = driver.protocol["gates"]
            verdict = None
            for pair in range(max(gates["pair_counts"])):
                labels = {a: f"pair-{arm.name}-{pair}-{a.name}" for a in (LEGACY, arm)}
                order = (LEGACY, arm) if pair % 2 == 0 else (arm, LEGACY)
                records = {a: pair_trial(driver, labels[a], primary, a, corpus) for a in order}
                controls.append(records[LEGACY])
                candidates.append(records[arm])
                if len(controls) in gates["pair_counts"]:
                    verdict = paired_verdict(controls, candidates, gates)
                    if not verdict["noisy"]:
                        break
            if arm != RELATIVE16:
                diagnostic_parity(driver, primary, corpus, arm)
                ranking_parity(driver, primary, corpus, arm)
            verdict["status"] = "inconclusive" if verdict["noisy"] else ("qualified" if verdict["qualified"] else "rejected")
            verdicts[arm.name] = verdict
            if arm != RELATIVE16:
                # Held-out input traces never participate in selecting finalists.
                for ordinal in (1, 2):
                    heldout = OCCUPANCY_STUDY / "corpora" / f"holdout{ordinal}.jsonl"
                    baseline = query_trial(driver, f"holdout-{arm.name}-{ordinal}-legacy", primary, LEGACY, heldout, 1,
                                           corpus_format=f"holdout{ordinal}")
                    actual = query_trial(driver, f"holdout-{arm.name}-{ordinal}", primary, arm, heldout, 4,
                                         corpus_format=f"holdout{ordinal}")
                    require(actual["query_stream_digest"] == baseline["query_stream_digest"], "held-out visible mismatch")
                row_scaling, full_scaling = {}, {}
                # Same global trace/corpus and equal aggregate work at each count.
                scale_corpus = OCCUPANCY_STUDY / "corpora" / "holdout1.jsonl"
                for workers in driver.protocol["workloads"]["scaling_workers"]:
                    label = f"scale-{arm.name}-{workers}"
                    result = optional_trial(driver, label, lambda: run_rows(
                        driver, label, primary, arm, trace="heldout", workers=workers, scan=False))
                    if result:
                        row_scaling[workers] = result["workloads"]["concurrent"]
                    label = f"full-scale-{arm.name}-{workers}"
                    result = optional_trial(driver, label, lambda: query_trial(
                        driver, label, primary, arm, scale_corpus, workers, corpus_format="holdout1"))
                    if result:
                        full_scaling[workers] = result
                for field, scaling in (("recommended_workers", row_scaling),
                                       ("recommended_full_query_workers", full_scaling)):
                    require(len({result["query_stream_digest"] for result in scaling.values()}) <= 1,
                            f"{field} digest changed")
                    rates = {workers: item["timing"]["queries_per_second"] for workers, item in scaling.items()}
                    best = max(rates.values(), default=0)
                    verdict[field] = next((workers for workers, rate in rates.items()
                                           if rate >= best * (1 - gates["worker_tie_fraction"])), None)
                    verdict[field + "_measured"] = sorted(rates)
                label = f"private-range-{arm.name}-legacy"
                range_reference = optional_trial(driver, label, lambda: query_trial(
                    driver, label, primary, LEGACY, range_path, 1, corpus_format="array"))
                if range_reference:
                    require(range_reference["timing"]["queries"] == range_count and
                            range_reference["counts"]["invalid"] == 0, "private range inputs invalid")
                measured_batches = []
                for batch in driver.protocol["workloads"]["batch_sizes"]:
                    label = f"batch-{arm.name}-{batch}"
                    optional_trial(driver, label, lambda: run_rows(
                        driver, label, primary, arm, trace="heldout", batch_size=batch, scan=False))
                    if range_reference:
                        label = f"private-range-{arm.name}-{batch}"
                        actual = optional_trial(driver, label, lambda: query_trial(
                            driver, label, primary, arm, range_path, 1, batch_size=batch, corpus_format="array"))
                        if actual:
                            require(actual["query_stream_digest"] == range_reference["query_stream_digest"],
                                    "ordered private-card alternatives differ from scalar reference")
                            measured_batches.append(batch)
                verdict["private_range_batches_measured"] = measured_batches
        except Refused as error:
            verdicts[arm.name] = {"qualified": False, "status": "incomplete", "reason": str(error)}
        immutable_receipt(driver.out / "verdicts" / (arm.name + ".json"), verdicts[arm.name])
    qualified = [(a, verdicts[a.name]) for a in finalists if verdicts[a.name]["qualified"]]
    best = max((value["score"] for _, value in qualified), default=0)
    tied = [(arm, value) for arm, value in qualified
            if value["score"] >= best * (1 - driver.protocol["gates"]["score_tie_fraction"])]
    general = min(tied, key=lambda pair: (pair[1]["p95_ratio"], pair[1]["retained_bytes"]), default=None)
    disk = min((pair for pair in qualified if pair[0].backend == "file"),
               key=lambda pair: pair[1]["retained_bytes"], default=None)
    incumbent = verdicts.get(RELATIVE16.name, {})
    preserve = {}
    if "workloads" in incumbent:
        for name in ("full-query", "full-query-4"):
            incumbent_ratio = incumbent["workloads"][name]["throughput_ratio"]
            preserve[name] = incumbent_ratio >= max((value["workloads"][name]["throughput_ratio"]
                                                      for _, value in qualified), default=0)
        for name in ("repeated", "sequential"):
            incumbent_ratio = incumbent["descriptive_ratios"][name]
            preserve[name] = incumbent_ratio >= max((value["descriptive_ratios"][name]
                                                      for _, value in qualified), default=0)
    immutable_receipt(driver.out / "recommendation.json", {
        "general": general[0].name if general else None,
        "lowest_memory_disk": disk[0].name if disk else None,
        "preserve_m18_5_workload_recommendations": preserve,
        "verdicts": verdicts, "default": "legacy"})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--arena", required=True, type=Path)
    parser.add_argument("--revision", required=True)
    parser.add_argument("--preflight", action="store_true", help="verify immutable inputs and exit without timing")
    parser.add_argument("--launch", action="store_true", help="launch persistent child and return PID")
    args = parser.parse_args()
    out, arena = args.out.resolve(), args.arena.resolve()
    require(out.is_relative_to(ROOT / "target/verification/m18-6"), "evidence outside frozen root")
    if args.preflight:
        class InputsOnly:
            protocol = read(PROTOCOL)
        snapshots, corpus, bundle, approval = immutable_inputs(InputsOnly())
        archive_micro_inputs(snapshots[0])
        print("preflight verified", len(snapshots), "snapshots;", corpus, bundle, approval)
        return
    out.mkdir(parents=True, exist_ok=True)
    if args.launch:
        argv = [sys.executable, str(Path(__file__)), "--out", str(out), "--arena", str(arena),
                "--revision", args.revision]
        options = ({"creationflags": subprocess.DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP}
                   if os.name == "nt" else {"start_new_session": True})
        with (out / "driver.log").open("ab") as log:
            process = subprocess.Popen(argv, cwd=ROOT, stdin=subprocess.DEVNULL,
                                       stdout=log, stderr=subprocess.STDOUT, **options)
        print(f"persistent qualification PID {process.pid}; log {out / 'driver.log'}")
        return
    with _lock_file(out / "study.lock"):
        if (out / "study-summary.json").exists():
            require(read(out / "study-summary.json")["status"] == "complete", "study is sealed")
            print("study already complete")
            return
        driver = Driver(out, arena, args.revision)
        immutable_receipt(driver.out / "profiling-status.json", {
            "clean_timings": "Job CPU time and page faults, reader counters and timing receipts",
            "instrumented_lock_profile": "separate profile-rows and profile-visible commands, excluded from clean timings",
            "instrumented_cpu_profile": "unmeasured: no component sampling profile in this candidate",
            "simd": "deferred: probability decode CPU share not established",
            "affinity": "unmeasured: no verified physical-core/SMT/L3 affinity masks",
            "os_cache_state": "unknown",
        })
        snapshots, corpus, bundle, approval = immutable_inputs(driver)
        evidence = {str(snap["blueprint"]): v.sha256(snap["blueprint"]) for snap in snapshots}
        for _, path, _ in archive_micro_inputs(snapshots[0]):
            evidence[str(path)] = v.sha256(path)
        for path in (corpus, RULES):
            evidence[str(path)] = v.sha256(path)
        for ordinal in (1, 2):
            heldout = OCCUPANCY_STUDY / "corpora" / f"holdout{ordinal}.jsonl"
            prior = read(OCCUPANCY_STUDY / "commands" / f"corpus-holdout{ordinal}-complete.json")
            recorded = prior["outputs"][str(heldout)]
            require(v.sha256(heldout) == recorded["sha256"] and heldout.stat().st_size == recorded["bytes"],
                    "held-out corpus identity differs from prior sealed receipt")
            evidence[str(heldout)] = recorded["sha256"]
        for snapshot in snapshots:
            for path in sorted(snapshot["model"].parent.rglob("*")):
                if path.is_file():
                    evidence[str(path)] = v.sha256(path)
        immutable_receipt(out / "inputs.json", evidence)
        try:
            verify_release(driver, "release-before", bundle, approval)
            study(driver, snapshots, corpus)
        except (RuntimeError, OSError, ValueError, KeyError) as error:
            reason = str(error)
        else:
            reason = None
        driver.finalizing = True
        try:
            immutable_inputs(driver)
            for path, digest in evidence.items():
                require(v.sha256(Path(path)) == digest, f"input changed: {path}")
            verify_release(driver, "release-after", bundle, approval)
        except (RuntimeError, OSError, ValueError, KeyError) as error:
            reason = f"{reason or 'study complete'}; final verification: {error}"
        driver.seal("stopped" if reason else "complete", reason)
        if reason:
            raise RuntimeError(reason)


if __name__ == "__main__":
    main()
