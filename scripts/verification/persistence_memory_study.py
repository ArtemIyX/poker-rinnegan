"""Milestone 18.5 measured qualification with immutable per-command receipts.

Run from a committed integrated revision on Windows. The driver admits an exact
study once, without silently retrying failed or interrupted measurements.
"""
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
import sys
import time
import tomllib

import branch_occupancy_study as occupancy
from coverage_qualification import _lock_file
from job_launcher import run_job
from release_qualification import copy_verified, publish, read
import verify as v

ROOT = v.ROOT
PROTOCOL = ROOT / "docs/decisions/persistence-and-blueprint-memory-v1.json"
OCCUPANCY = ROOT / "docs/decisions/public-branch-occupancy-v1.json"
RELEASE = ROOT / "docs/decisions/release-qualification-v1.json"
GIB = 1 << 30
MIB = 1 << 20
DRIVER_RESERVE = 64 * MIB
ANCILLARY_RESERVE = 16 * MIB
# A common diagnostic admission cap above the measured 189,136,440-byte
# legacy primary index, leaving room for the reserved verified-block cache.
DIAGNOSTIC_INDEX_CAP = 224 * MIB


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def parse_command_json(text):
    """Success is a JSON object with at most one exact schema-2 planning warning."""
    first, end = json.JSONDecoder().raw_decode(text.lstrip())
    require(isinstance(first, dict), "expected an object command receipt")
    remainder = text.lstrip()[end:].strip()
    if not remainder:
        return first
    require(set(first) == {"save_policy", "export_blueprint", "retention", "loss_warning"}
            and first["loss_warning"] == ("Unexpected termination can lose all work after the last "
                                          "verified checkpoint. Blueprint files cannot resume training."),
            "unexpected preface in command log")
    final = json.loads(remainder)
    require(isinstance(final, dict), "expected final object command receipt")
    return final


def extent(path):
    total = 0
    for file in path.rglob("*"):
        try:
            if file.is_file():
                total += file.stat().st_size
        except FileNotFoundError:
            # Publication may remove superseded temporary files while a live
            # sample is walking the tree. Other I/O errors remain fatal.
            continue
    return total


def finite_positive(value):
    return isinstance(value, (int, float)) and math.isfinite(value) and value > 0


def reduction(control, candidate):
    require(finite_positive(control) and isinstance(candidate, (int, float))
            and math.isfinite(candidate) and candidate >= 0, "invalid ratio measurement")
    return 1 - candidate / control


def median(samples, field):
    return statistics.median(sample[field] for sample in samples)


def at_least(value, gate):
    return value >= gate or math.isclose(value, gate, rel_tol=0, abs_tol=1e-12)


def at_most(value, gate):
    return value <= gate or math.isclose(value, gate, rel_tol=0, abs_tol=1e-12)


def semantic(state):
    fields = ("next_pass", "logical_digest", "seat_passes", "next_deal", "counters",
              "rows", "slots", "next_opponent_words", "learning_fingerprint")
    require(all(field in state for field in fields), "missing learning parity fields")
    return {field: state[field] for field in fields}


def paired_training_gates(control, candidate, protocol, *, codec=False):
    """Report exact parity and medians using each complete paired repeat."""
    require(len(control) == len(candidate) == protocol["paired_repeats"], "missing paired repeats")
    parity = all(a["semantic"] == b["semantic"] for a, b in zip(control, candidate))
    result = {
        "parity": parity,
        "checkpoint_write_reduction": reduction(median(control, "checkpoint_write_bytes"),
                                                median(candidate, "checkpoint_write_bytes")),
        "checkpoint_size_reduction": reduction(median(control, "checkpoint_bytes"),
                                               median(candidate, "checkpoint_bytes")),
        "elapsed_reduction": reduction(median(control, "elapsed_seconds"),
                                       median(candidate, "elapsed_seconds")),
        "restore_slowdown": -reduction(median(control, "restore_seconds"),
                                       median(candidate, "restore_seconds")),
    }
    if codec:
        result["qualified"] = (parity
            and at_least(result["checkpoint_size_reduction"], protocol["compression_min_size_reduction"])
            and at_most(result["restore_slowdown"], protocol["compression_max_restore_slowdown"])
            and at_most(-result["elapsed_reduction"], protocol["compression_max_elapsed_regression"]))
    else:
        result["qualified"] = (parity
            and at_least(result["checkpoint_write_reduction"], protocol["on_exit_min_write_reduction"])
            and at_least(result["elapsed_reduction"], protocol["on_exit_min_elapsed_reduction"]))
    return result


def workload_measurement(receipt, name):
    return receipt["workloads"][name]["timing"]


def retained_memory(receipt):
    memory = receipt["final_memory"]
    return memory["index_bytes"] + max(memory["cache_bytes"], memory.get("peak_cache_bytes", 0)) + memory["scratch_bytes"]


def paired_inference_gates(control, candidate, layout, protocol):
    require(len(control) == len(candidate) == protocol["paired_repeats"], "missing paired repeats")
    keys = ("blueprint_digest", "row_stream_digest", "rows", "classification_sha256")
    parity = all(all(key in a and key in b and a[key] == b[key] for key in keys)
                 for a, b in zip(control, candidate))
    index_reduction = reduction(statistics.median(r["final_memory"]["index_bytes"] for r in control),
                                statistics.median(r["final_memory"]["index_bytes"] for r in candidate))
    memory_reduction = reduction(statistics.median(map(retained_memory, control)),
                                 statistics.median(map(retained_memory, candidate)))
    workloads = {}
    for name in ("random", "repeated", "sequential", "concurrent", "full-query"):
        a = [workload_measurement(r, name) for r in control]
        b = [workload_measurement(r, name) for r in candidate]
        loss = reduction(median(a, "queries_per_second"), median(b, "queries_per_second"))
        p95 = -reduction(median(a, "p95_ns"), median(b, "p95_ns"))
        workloads[name] = {"throughput_loss": loss, "p95_increase": p95,
                           "qualified": (parity and at_least(index_reduction, protocol["index_min_reduction"][layout])
                           and at_least(memory_reduction, protocol["total_memory_min_reduction"])
                           and at_most(loss, protocol["max_throughput_loss"]) and at_most(p95, protocol["max_p95_increase"]))}
    return {"parity": parity, "index_reduction": index_reduction, "memory_reduction": memory_reduction,
            "workloads": workloads, "qualified": all(w["qualified"] for w in workloads.values())}


@dataclass(frozen=True)
class TrainingMode:
    name: str
    save: str = "periodic"
    keep: int = 2
    zstd: int = 0
    export: bool = False
    segmented: bool = False
    legacy: bool = False


MODES = (
    TrainingMode("legacy-control", legacy=True),
    TrainingMode("segmented-periodic", segmented=True),
    TrainingMode("continuous-periodic"),
    TrainingMode("on-exit", save="on-exit"),
    TrainingMode("keep-one", keep=1),
    TrainingMode("zstd-1", zstd=1),
    TrainingMode("zstd-3", zstd=3),
    TrainingMode("interval", save="interval"),
    TrainingMode("memory-only", save="memory-only"),
    TrainingMode("blueprint-only", save="memory-only", export=True),
    TrainingMode("both", export=True),
)
LAYOUTS = ("shared-checksum", "relative32", "relative16")


def config_bytes(mode, name, interval, model, observation=False):
    template = (ROOT / "configs/local12-release.toml").read_text(encoding="utf-8")
    template = template.replace('run_id = "local12-release-seed17"', f'run_id = "{name}"')
    template = template.replace('artifact = "../data/cards/local12/manifest.json"',
                                f'artifact = {json.dumps(model.as_posix())}')
    if not mode.legacy:
        template = template.replace("schema = 1", "schema = 2")
        template = template.replace("keep_generations = 2", f"keep_generations = {mode.keep}")
        template += f'\nsave_policy = "{mode.save}"\n'
        template += f'export_blueprint = "{"on-success" if mode.export else "none"}"\n'
        template += f'checkpoint_codec = "{"zstd" if mode.zstd else "uncompressed"}"\n'
        if mode.zstd:
            template += f'zstd_level = {mode.zstd}\n'
        if mode.save == "interval":
            template += f'save_interval_seconds = {interval}\n'
        if observation:
            template += "observation_every_epochs = 250\n"
    decoded = tomllib.loads(template)
    require(decoded["training"]["stop_after_passes"] == 200000064, "schedule identity changed")
    return template.encode()


class Driver:
    def __init__(self, out, trainer, arena, revision, protocol=PROTOCOL, prior=None):
        self.out = out
        self.trainer = trainer
        self.arena = arena
        self.protocol_path = protocol
        self.protocol = read(protocol)
        self.resources = self.protocol["resources"]
        self.commands = out / "commands"
        self.commands.mkdir()
        self.prior_retained = 0 if prior is None else prior["retained_bytes"]
        self.prior_peak = 0 if prior is None else prior["peak_staging_bytes"]
        self.start = time.monotonic() - (0 if prior is None else prior["elapsed_seconds"])
        self.writes = 0 if prior is None else prior["application_write_bytes"]
        self.peak_staging = self.prior_peak
        self.sealed = False
        status = json.loads(subprocess.check_output(["grit", "status", "--json"], cwd=ROOT, text=True))
        require(status["branch"] == "P-18-fix" and status["head"] == revision
                and not status["staged"] and not status["unstaged"], "study requires clean integrated revision")
        self.binding = {
            "revision": revision, "workspace_sha256": v.source_digest(ROOT),
            "protocol_sha256": v.sha256(protocol), "trainer_sha256": v.sha256(trainer),
            "arena_sha256": v.sha256(arena), "occupancy_protocol_sha256": v.sha256(OCCUPANCY),
            "release_protocol_sha256": v.sha256(RELEASE), "lock_sha256": v.sha256(ROOT / "Cargo.lock"),
            "rustc": subprocess.check_output(["rustc", "-Vv"], cwd=ROOT, text=True),
            "python": sys.version,
            "host": {"os": platform.platform(), "cpu": os.environ.get("PROCESSOR_IDENTIFIER"),
                     "logical_processors": os.cpu_count(), "evidence_volume": str(out.anchor),
                     "initial_free_bytes": shutil.disk_usage(out).free},
            "verification_tools_sha256": {str(path.relative_to(ROOT)): v.sha256(path)
                                           for path in sorted((ROOT / "scripts/verification").glob("*.py"))},
            "driver_sha256": v.sha256(Path(__file__)),
        }
        self.binding["binary_revision"] = revision if prior is None else prior["binary_revision"]
        if prior is not None:
            require(self.binding["workspace_sha256"] == prior["workspace_sha256"],
                    "resume changes Rust/config workspace used to produce candidate binaries")
            publish(out / "prior-budget.json", prior)
        publish(out / "study-manifest.json", self.binding)

    def verify_build(self):
        for path, key in ((self.protocol_path, "protocol_sha256"), (self.trainer, "trainer_sha256"),
                          (self.arena, "arena_sha256"), (OCCUPANCY, "occupancy_protocol_sha256"),
                          (RELEASE, "release_protocol_sha256")):
            require(v.sha256(path) == self.binding[key], f"changed study input {path}")
        require(v.source_digest(ROOT) == self.binding["workspace_sha256"], "changed study source")
        for relative, expected in self.binding["verification_tools_sha256"].items():
            require(v.sha256(ROOT / relative) == expected, f"changed verification tool {relative}")

    def usage(self):
        retained = self.prior_retained + extent(self.out)
        self.peak_staging = max(self.peak_staging, retained)
        return {"elapsed_seconds": time.monotonic() - self.start, "application_write_bytes": self.writes,
                "retained_bytes": retained, "observed_peak_staging_bytes": self.peak_staging,
                "free_bytes": shutil.disk_usage(self.out).free}

    def admit(self, reserve, elapsed_reserve=0):
        require(not self.sealed, "study has stopped")
        usage = self.usage()
        require(usage["free_bytes"] >= self.resources["free_disk_floor_bytes"] + reserve,
                "free disk floor plus reserve would be crossed")
        require(usage["retained_bytes"] + reserve <= self.resources["evidence_staging_bytes"],
                "staging reserve would exceed budget")
        require(self.writes + reserve <= self.resources["application_writes_bytes"],
                "application write reserve would exceed budget")
        require(usage["elapsed_seconds"] + elapsed_reserve < self.resources["wall_seconds"],
                "wall time reserve would exceed budget")
        return usage

    def command(self, label, args, *, cwd=ROOT, trainer=False, reserve=GIB, outputs=(), cooperative=False):
        """No replay, bounded commands, preserve partial measurement on failure."""
        self.admit(reserve)
        self.verify_build()
        command_dir = self.commands / label
        command_dir.mkdir()
        argv = [str(x) for x in args]
        stop_file = command_dir / "stop-request"
        if cooperative:
            argv += ["--stop-file", str(stop_file)]
        publish(command_dir / "request.json", {"argv": argv, "cwd": str(cwd), "reserve_bytes": reserve,
                                              "build": self.binding})
        log = command_dir / "command.log"
        driver_peak = v.peak_working_set(os.getpid())
        arena_cap = self.resources["arena_aggregate_bytes"]
        cap = self.resources["environment_bytes"] if trainer else arena_cap - DRIVER_RESERVE
        require(os.name == "nt" and 0 < driver_peak <= DRIVER_RESERVE, "uncertified host or driver memory")
        starting_writes = self.writes
        last_usage_check = -float("inf")
        def guard(measurement):
            nonlocal last_usage_check
            measured = measurement["application_write_bytes"]
            require(measured is not None, "missing live application I/O measurement")
            require(starting_writes + measured + ANCILLARY_RESERVE <= self.resources["application_writes_bytes"],
                    "live application write budget exhausted")
            require(trainer or measurement["sampled_peak_job_working_set_bytes"] + driver_peak <= arena_cap,
                    "arena aggregate working set exceeded")
            now = time.monotonic()
            if now - last_usage_check >= 1:
                last_usage_check = now
                self.peak_staging = max(self.peak_staging, self.prior_retained + extent(self.out))
                require(self.peak_staging + ANCILLARY_RESERVE <= self.resources["evidence_staging_bytes"],
                        "live staging budget exhausted")
                require(shutil.disk_usage(self.out).free >= self.resources["free_disk_floor_bytes"] + ANCILLARY_RESERVE,
                        "live free disk floor approached")
        env = {k: val for k, val in os.environ.items() if not k.startswith("RINNEGAN_")}
        env.update(PYTHONDONTWRITEBYTECODE="1", TEMP=str(command_dir), TMP=str(command_dir),
                   TMPDIR=str(command_dir))
        print(label + ": " + " ".join(argv), flush=True)
        deadline = self.start + self.resources["wall_seconds"]
        options = {}
        if cooperative:
            options = {"stop_file": stop_file, "stop_after_seconds": max(0, deadline - time.monotonic() - 60)}
        measured = run_job(argv, cwd, env, log, cap, deadline=deadline,
                           sample_working_set=True, resource_guard=guard, **options)
        # Also charge failed attempts. Unknown I/O is never treated as zero.
        io = measured["application_write_bytes"]
        self.writes += max(io if io is not None else reserve, log.stat().st_size)
        self.peak_staging = max(self.peak_staging, self.prior_retained + extent(self.out))
        publish(command_dir / "measurement.json", measured)
        if measured["exit"] != 0 or measured["launch_error"] or not measured["job_verified"]:
            raise RuntimeError(f"{label} failed; evidence retained in {command_dir}")
        require(measured["job_limit_bytes"] == cap and 0 < measured["peak_job_memory_bytes"] <= cap,
                "uncertified Job cap")
        require(io is not None, "uncertified application writes")
        inventory = occupancy.output_inventory(list(outputs))
        receipt = {"measurement": measured, "log_sha256": v.sha256(log), "outputs": inventory,
                   "usage": self.usage()}
        publish(command_dir / "complete.json", receipt)
        self.writes += (command_dir / "request.json").stat().st_size + (command_dir / "complete.json").stat().st_size + (command_dir / "measurement.json").stat().st_size
        require(self.writes <= self.resources["application_writes_bytes"], "write budget exceeded")
        return log, measured

    def json_command(self, *args, **kwargs):
        log, measured = self.command(*args, **kwargs)
        return parse_command_json(log.read_text(encoding="utf-8")), measured

    def local_write(self, path, data):
        self.admit(len(data) + ANCILLARY_RESERVE)
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("xb") as stream:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        self.writes += len(data)

    def seal(self, status, reason=None):
        self.sealed = True
        publish(self.out / "study-summary.json", {"status": status, "reason": reason, "usage": self.usage()})


def immutable_inputs(driver):
    frozen = driver.protocol["inputs"]
    require(v.sha256(OCCUPANCY) == frozen["occupancy_protocol_sha256"]
            and v.sha256(RELEASE) == frozen["release_contract_sha256"], "frozen predecessor protocols changed")
    old = read(OCCUPANCY)
    archive = ROOT / old["sources"]["archive"]
    corpus = ROOT / old["sources"]["corpus"]
    require(v.sha256(corpus) == frozen["corpus_sha256"], "immutable corpus changed")
    records = read(ROOT / old["sources"]["inputs"])["records"]
    snapshots = []
    for expected, record in zip(frozen["snapshots"], records, strict=True):
        blueprint = archive / f"r1-{expected['passes']}.blueprint"
        classification = archive / f"r1-{expected['passes']}-queries.jsonl"
        report = read(archive / f"r1-{expected['passes']}-coverage.json")
        require(v.sha256(blueprint) == expected["sha256"]
                and record["passes"] == expected["passes"]
                and record["header"]["rows"] == expected["rows"]
                and v.sha256(classification) == report["classification_sha256"],
                "immutable snapshot identity changed")
        snapshots.append({**expected, "blueprint": blueprint, "classification": classification,
                          "classification_sha256": report["classification_sha256"],
                          "report": report["report"], "model": Path(record["model"])})
    release = ROOT / old["release"]["root"]
    bundle = release / "bundle"
    approval = release / "reviewer-decision.json"
    manifest = bundle / "release-manifest.json"
    recovery = ROOT / "target/verification/m18/study-7582556/rollback-before.json"
    require(v.sha256(manifest) == frozen["release_manifest_sha256"]
            and v.sha256(approval) == frozen["approval_sha256"]
            and v.sha256(recovery) == frozen["rollback_receipt_sha256"], "release or rollback identity changed")
    old_recovery = read(recovery)
    for path, digest in old_recovery["highest_pair_manifests"].items():
        require(v.sha256(bundle / path) == digest, "verified highest checkpoint manifest changed")
    require(v.sha256(bundle / "predecessor-inventory.json") == old_recovery["predecessor_inventory_sha256"],
            "rollback inventory changed")
    return snapshots, corpus, bundle, approval


def verify_release(driver, label, bundle, approval):
    verifier = bundle / "verification/rinnegan.exe"
    publication = read(bundle.parent / "publication-receipt.json")
    require(v.sha256(verifier) == publication["verifier_sha256"], "release verifier identity changed")
    verified, _ = driver.json_command(label, [verifier, "qualify", "--bundle", bundle, "--review", approval],
                                      reserve=256 * MIB)
    require(verified["reviewer_approved"] and verified["publication_eligible"] and not verified["blockers"]
            and verified["candidate_id"] == driver.protocol["inputs"]["release_id"],
            "release verification failed")
    return verified


def doctor(driver, label, config):
    receipt, _ = driver.json_command(label, [driver.trainer, "doctor", "--config", config],
                                     cwd=config.parent.parent, trainer=True, reserve=256 * MIB)
    require(receipt["resident_geometry"]["certified"]
            and receipt["ledger"]["internal_bytes"] == driver.resources["trainer_internal_bytes"],
            "frozen trainer admission differs")


def export_policy(driver, label, run, state, reference):
    source = run.parent / "source.f32.bin"
    blueprint = run.parent / "output.blueprint"
    exported, export_measurement = driver.json_command(label + "-policy-source", [
        driver.trainer, "export", "--run", run, "--output", source,
    ], trainer=True, outputs=[source])
    require(exported["next_pass"] == state["next_pass"], "wrong final export boundary")
    _, blueprint_measurement = driver.json_command(label + "-policy-blueprint", [
        driver.arena, "export", "--source", source, "--encoding", "f32",
        "--buckets", "12,12,12", "--variant", "R1",
        "--variant-fingerprint", state["learning_fingerprint"],
        "--generation", exported["recovery"]["identity"]["generation"],
        "--expected-source-digest", exported["policy_digest"], "--output", blueprint,
    ], outputs=[blueprint])
    audit, audit_measurement = driver.json_command(label + "-policy-audit", [
        driver.arena, "audit", "--source", source, "--blueprint", blueprint,
    ])
    require(audit["rows"] == state["rows"] and audit["max_absolute_error"] == 0,
            "final independent export audit mismatch")
    comparison = None
    if reference is not None:
        comparison, _ = driver.json_command(label + "-policy-parity", [
            driver.arena, "compare-policy", "--blueprint", blueprint, "--reference", reference,
        ])
    return blueprint, audit, comparison, (export_measurement["elapsed_seconds"]
           + blueprint_measurement["elapsed_seconds"] + audit_measurement["elapsed_seconds"])


def resident_args(trainer, mode, config, stop, imported):
    args = [trainer, "resident", "--config", config, "--checkpoint", "--until-pass", stop]
    if mode.legacy:
        args += ["--worker-variant", "w0"]
    if imported is not None:
        args += ["--import-run", imported[0]]
    return args


def training_trial(driver, mode, label, snapshot, *, boundaries=None, imported=None,
                   parity_reference=None, observation=False):
    settings = driver.protocol["training"]
    boundaries = boundaries or settings["durable_boundaries"]
    target = boundaries[-1]
    fixture = driver.out / "training" / label
    name = "rinnegan-m18-5-" + label
    model = snapshot["model"]
    components = read(RELEASE)["archive"]["model_components"]
    for filename, digest in components.items():
        require(v.sha256(model.parent / filename) == digest, "frozen model component changed")
    config = fixture / "configs/local12.toml"
    run = fixture / "runs" / name
    driver.local_write(config, config_bytes(mode, name, settings["interval_seconds"], model, observation))
    rules = ROOT / "configs/rules/sixmax-v1.toml"
    driver.local_write(config.parent / "rules/sixmax-v1.toml", rules.read_bytes())
    doctor(driver, label + "-doctor", config)
    steps = boundaries if mode.segmented else [target]
    elapsed = 0.0
    measurements = []
    states = []
    writes_before = driver.writes
    previous = imported[1] if imported is not None else 0
    for i, stop in enumerate(steps):
        if i == 0:
            args = resident_args(driver.trainer, mode, config, stop, imported)
        else:
            args = [driver.trainer, "resume", "--run", run, "--additional-epochs",
                    (stop - previous) // driver.protocol["identity"]["epoch_passes"]]
        state, measured = driver.json_command(f"{label}-train-{stop}", args, trainer=True, cwd=fixture,
                                              cooperative=True)
        require(state["status"] == "ok" and state["last_committed_pass"] == stop
                and state["learning_fingerprint"] == driver.protocol["identity"]["learning_fingerprint"]
                and state["configured_workers"] == driver.protocol["identity"]["workers"]
                and state["worker_variant"].upper() == driver.protocol["identity"]["executor"]
                and state["passes_this_invocation"] == stop - previous, "training boundary or identity changed")
        if stop == settings["control_passes"]:
            require(state["rows"] == settings["control_rows"], "control row count mismatch")
        if mode.save == "memory-only":
            require(state["last_durable_pass"] in (None, 0), "memory-only unexpectedly durable")
        else:
            require(state["last_durable_pass"] == stop, "final checkpoint missing")
        elapsed += measured["elapsed_seconds"]
        measurements.append(measured)
        states.append(semantic(state))
        previous = stop
    receipts = [read(path) for path in sorted(run.glob("generation-receipt-*.json"))]
    actual_boundaries = [r["manifest"]["next_pass"] for r in receipts]
    if mode.save == "periodic" and imported is None:
        expected = [n for n in settings["durable_boundaries"] if n < target] + [target]
        require(actual_boundaries == expected, "periodic checkpoint boundaries changed")
    if mode.save == "on-exit":
        require(actual_boundaries == [target], "on-exit wrote extra checkpoints")
    if mode.save == "memory-only":
        require(not receipts, "memory-only wrote a checkpoint")
    checkpoint_writes = sum(r["bytes_written"] for r in receipts)
    generation_dirs = sorted((run / "checkpoints").glob("gen-*")) if (run / "checkpoints").is_dir() else []
    require(len(generation_dirs) <= mode.keep, "retention cap exceeded")
    checkpoint_bytes = extent(generation_dirs[-1]) if generation_dirs else 0
    restore_seconds = None
    if mode.save != "memory-only":
        restored, restore = driver.json_command(label + "-restore", [
            driver.trainer, "resume", "--run", run, "--additional-epochs", 0,
        ], trainer=True, cwd=fixture)
        require(semantic(restored) == states[-1], "zero-work restore changed learning state")
        restore_seconds = restore["elapsed_seconds"]
    reference = parity_reference or snapshot["blueprint"]
    blueprint = None
    if mode.export:
        blueprint = run / "blueprints" / f"pass-{target:012d}.bp"
        require(blueprint.is_file() and (run / "BLUEPRINT_CURRENT").is_file()
                and state["last_exported_pass"] == target, "requested direct export missing")
        if reference is not None:
            driver.json_command(label + "-direct-policy-parity", [
                driver.arena, "compare-policy", "--blueprint", blueprint, "--reference", reference,
            ])
    elif mode.save != "memory-only":
        blueprint, _, comparison, export_elapsed = export_policy(driver, label, run, state, reference)
        elapsed += export_elapsed
    result = {"mode": mode.name, "semantic": states[-1], "boundary_states": states,
              "durable_boundaries": actual_boundaries, "checkpoint_write_bytes": checkpoint_writes,
              "checkpoint_bytes": checkpoint_bytes, "retained_checkpoint_bytes": sum(map(extent, generation_dirs)),
              "retained_run_bytes": extent(run), "elapsed_seconds": elapsed,
              "restore_seconds": restore_seconds, "application_write_bytes": driver.writes - writes_before,
              "peak_job_memory_bytes": max(m["peak_job_memory_bytes"] for m in measurements),
              "blueprint": str(blueprint) if blueprint else None}
    if observation:
        observed = []
        fields = ("next_pass", "logical_digest", "seat_passes", "next_deal", "counters",
                  "rows", "slots", "learning_fingerprint", "policy_digest", "next_opponent_words")
        with (run / "events.jsonl").open(encoding="utf-8") as stream:
            for line in stream:
                event = json.loads(line)
                if event.get("event") == "observation":
                    observed.append({field: event[field] for field in fields})
        require([entry["next_pass"] for entry in observed] == settings["durable_boundaries"],
                "untimed common observation boundaries changed")
        result["observations"] = observed
    publish(fixture / "trial.json", result)
    return result


def training_study(driver, snapshot, bundle):
    settings = driver.protocol["training"]
    legacy = training_trial(driver, MODES[0], MODES[0].name, snapshot)
    results = {"legacy-control": legacy}
    for mode in MODES[1:]:
        result = training_trial(driver, mode, mode.name, snapshot)
        require(result["semantic"] == legacy["semantic"], "100K semantic parity changed")
        results[mode.name] = result
    publish(driver.out / "training-screen.json", results)
    # Observation cadence is separate from publication and never included in
    # timed measurements. Reproduce the entire common-boundary trajectory.
    reference = training_trial(driver, MODES[2], "parity-control", snapshot, observation=True)
    observed = {}
    for mode in MODES[1:]:
        if mode == MODES[2]:
            continue
        trial = training_trial(driver, mode, f"parity-{mode.name}", snapshot, observation=True)
        require(trial["observations"] == reference["observations"]
                and trial["semantic"] == reference["semantic"], "untimed boundary parity mismatch")
        observed[mode.name] = trial["observations"]
    publish(driver.out / "training-parity.json", {"reference": reference["observations"], "observed": observed})
    baseline = results["continuous-periodic"]
    finalists = []
    for mode in MODES[3:7]:
        result = results[mode.name]
        if mode.name == "keep-one":
            viable = result["retained_checkpoint_bytes"] < baseline["retained_checkpoint_bytes"]
        elif mode.zstd:
            viable = result["checkpoint_bytes"] <= baseline["checkpoint_bytes"] * (1 - settings["compression_min_size_reduction"])
        else:
            viable = result["checkpoint_write_bytes"] <= baseline["checkpoint_write_bytes"] * (1 - settings["on_exit_min_write_reduction"])
        if viable:
            finalists.append(mode)
    verdicts = {}
    paired = []
    for mode in finalists:
        controls, candidates = [], []
        for ordinal in range(settings["paired_repeats"]):
            pair = {}
            # Interleave and reverse order every other pair to reduce launch order bias.
            order = (MODES[2], mode) if ordinal % 2 == 0 else (mode, MODES[2])
            for arm in order:
                pair[arm.name] = training_trial(driver, arm, f"pair-{mode.name}-{ordinal}-{arm.name}", snapshot)
            controls.append(pair[MODES[2].name])
            candidates.append(pair[mode.name])
        if mode.name == "keep-one":
            verdict = {"qualified": all(a["semantic"] == b["semantic"]
                                       and b["retained_checkpoint_bytes"] < a["retained_checkpoint_bytes"]
                                       for a, b in zip(controls, candidates))}
        else:
            verdict = paired_training_gates(controls, candidates, settings, codec=bool(mode.zstd))
        verdicts[mode.name] = verdict
        paired.append((mode, verdict, controls, candidates))
    publish(driver.out / "training-verdicts.json", verdicts)
    # One bounded continuation requires a measured forecast from the release's actual
    # scale history, in addition to the fresh screen. Refuse if those observations
    # or the storage-only import API are unavailable; retain the measured 100K verdicts.
    continuation_study(driver, paired, snapshot, bundle)


def continuation_study(driver, paired, snapshot, bundle):
    candidates = [p for p in paired if p[1]["qualified"] and p[0].name != "keep-one"]
    if not candidates:
        publish(driver.out / "continuation.json", {"status": "unmeasured", "reason": "no qualifying durable finalist"})
        return
    winner = max(candidates, key=lambda p: p[1]["checkpoint_write_reduction"])
    source = bundle / "candidate/highest-verified-run"
    settings = driver.protocol["training"]
    checkpoint = source / "checkpoints/gen-000080/manifest.json"
    manifest = read(checkpoint)
    require(manifest["next_pass"] == settings["continuation_start"]
            and manifest["trainer"]["learning_fingerprint"] == driver.protocol["identity"]["learning_fingerprint"],
            "1M continuation source identity")
    observations = read(ROOT / "target/verification/m17/candidate-final/target-forecast-1000032-10000032.json")["full_segment_observations"]
    require(len(observations) >= 8 and observations[-1][0] == settings["continuation_start"],
            "missing measured 1M scale forecast")
    # Conservative full-segment cost per arm despite only half a segment of new
    # learning. Include import copy, finalization and additional control restore.
    margin = 1 + driver.resources["growth_margin_percent"] / 100
    source_bytes = extent(source)
    measured_writes = max(row[2] for row in observations)
    measured_seconds = max(row[1] for row in observations)
    write_forecast = math.ceil(margin * (2 * source_bytes + 6 * measured_writes + 2 * GIB))
    elapsed_forecast = margin * (6 * measured_seconds + 120)
    forecast = {"mode": winner[0].name, "source_bytes": source_bytes,
                "source_manifest_sha256": v.sha256(checkpoint), "write_reserve_bytes": write_forecast,
                "wall_reserve_seconds": elapsed_forecast, "observations": observations}
    try:
        driver.admit(write_forecast, elapsed_forecast)
    except RuntimeError as error:
        publish(driver.out / "continuation.json", {"status": "unmeasured", "reason": str(error), "forecast": forecast})
        return
    publish(driver.out / "continuation-admission.json", forecast)
    original = v.inventory(source)
    copies = []
    for label in ("control", "candidate"):
        copy = driver.out / "continuation-sources" / label
        driver.admit(source_bytes + ANCILLARY_RESERVE)
        shutil.copytree(source, copy)
        driver.writes += extent(copy)
        require(v.inventory(copy) == original, "isolated checkpoint copy differs")
        copies.append(copy)
    target = settings["continuation_start"] + settings["continuation_passes_per_arm"]
    reference = training_trial(driver, MODES[2], "continuation-control", {**snapshot, "blueprint": None},
                               boundaries=[target], imported=(copies[0], settings["continuation_start"]))
    candidate = training_trial(driver, winner[0], "continuation-finalist", {**snapshot, "blueprint": None},
                               boundaries=[target], imported=(copies[1], settings["continuation_start"]),
                               parity_reference=reference["blueprint"])
    require(reference["semantic"] == candidate["semantic"], "1M continuation learning mismatch")
    require(v.inventory(source) == original and all(v.inventory(copy) == original for copy in copies),
            "immutable import source changed")
    publish(driver.out / "continuation.json", {"status": "measured", "forecast": forecast,
                                                "control": reference, "candidate": candidate})


def compact_args(layout, block, cache):
    return ["--index-layout", layout, "--block-rows", block, "--cache-mib", cache // MIB]


def diagnostic_args(layout, block, cache):
    return [*compact_args(layout, block, cache), "--index-bytes", DIAGNOSTIC_INDEX_CAP]


def reader_trial(driver, label, snapshot, layout="legacy", block=64, cache=0, corpus=None):
    args = compact_args(layout, block, cache)
    result, measurement = driver.json_command(label + "-row-benchmark", [
        driver.arena, "compact-index-benchmark", "--blueprint", snapshot["blueprint"],
        "--queries", 10000, *args,
    ], reserve=128 * MIB)
    require(result["rows"] == snapshot["rows"], "unexpected canonical row count")
    result["layout"] = layout
    result["block_rows"] = block
    result["cache_bytes"] = cache
    result["process_peak_bytes"] = measurement["peak_job_memory_bytes"]
    if corpus is not None:
        classification = driver.out / "classifications" / f"{label}.jsonl"
        classification.parent.mkdir(exist_ok=True)
        report, full_measurement = driver.json_command(label + "-full-query", [
            driver.arena, "coverage-diagnostics", "--blueprint", snapshot["blueprint"],
            "--rules", ROOT / "configs/rules/sixmax-v1.toml", "--model", snapshot["model"],
            "--corpus", corpus, "--format", "supplemental", "--output", classification,
            "--measure-latency", *diagnostic_args(layout, block, cache),
        ], reserve=512 * MIB, outputs=[classification])
        digest = v.sha256(classification)
        require(digest == snapshot["classification_sha256"], "full frozen query classifications differ")
        require(report["total"]["counts"] == snapshot["report"]["total"]["counts"]
                and report["by_street_seat"] == snapshot["report"]["by_street_seat"],
                "full frozen query counts differ")
        settings = driver.protocol["inference"]
        require(report["total"]["counts"]["attempts"] == settings["corpus_queries"]
                and report["total"]["counts"]["exact"] == settings["exact_results"],
                "primary query or exact-match count mismatch")
        result["classification_sha256"] = digest
        result["workloads"]["full-query"] = {"timing": report["lookup_latency"]}
        result["full_query_report"] = report
        result["full_query_process_peak_bytes"] = full_measurement["peak_job_memory_bytes"]
        # The full query uses the populated cache and model-bound reader. Do
        # not understate retained memory using only the preceding row workload.
        for key in ("index_bytes", "cache_bytes", "scratch_bytes", "peak_cache_bytes"):
            result["final_memory"][key] = max(result["final_memory"][key], report["reader_memory"][key])
    publish(driver.out / "commands" / f"{label}-row-benchmark" / "benchmark-result.json", result)
    return result


def same_rows(control, candidate):
    return all(control[key] == candidate[key] for key in ("rows", "row_stream_digest", "blueprint_digest"))


def screen_layouts(driver, snapshot, stage, layouts):
    protocol = driver.protocol["inference"]
    baseline = reader_trial(driver, f"{stage}-legacy", snapshot)
    admitted = {}
    evidence = [baseline]
    for layout, block, cache in layouts:
        try:
            candidate = reader_trial(driver, f"{stage}-{layout}-{block}-{cache}", snapshot, layout, block, cache)
        except RuntimeError as error:
            publish(driver.out / f"{stage}-{layout}-{block}-{cache}-refused.json", {"reason": str(error)})
            continue
        require(same_rows(baseline, candidate), f"canonical rows differ: {stage}/{layout}")
        evidence.append(candidate)
        index = reduction(baseline["final_memory"]["index_bytes"], candidate["final_memory"]["index_bytes"])
        if index >= protocol["index_min_reduction"][layout]:
            admitted[(layout, block, cache)] = candidate
    publish(driver.out / f"{stage}-screen.json", evidence)
    return baseline, admitted


def best_layouts(admitted):
    """Select per representation using measured random throughput then retained memory."""
    best = []
    for layout in LAYOUTS:
        candidates = [pair for pair in admitted.items() if pair[0][0] == layout]
        if candidates:
            selected = max(candidates, key=lambda pair: (
                workload_measurement(pair[1], "random")["queries_per_second"], -retained_memory(pair[1])))
            best.append(selected[0])
    return best


def archive_micro_inputs(snapshot):
    base = ROOT / "target/verification/m15/qualification"
    inventory = {item["label"]: item for item in read(base / "blueprint-inventory.json")}
    result = []
    for label, stage in (("micro-disabled-current-f32", "micro-f32"),
                         ("micro-disabled-current-u8", "micro-u8"),
                         ("primary-R1-17-1-u8", "100032-u8")):
        path = base / f"{label}.blueprint"
        require(v.sha256(path) == inventory[label]["sha256"], "immutable archived fixture mismatch")
        result.append((stage, path, inventory[label]["audit"]["rows"]))
    return result


def ranking_parity(driver, snapshot, corpus, layout, block, cache):
    label = f"ranking-{layout}-{block}-{cache}"
    diagnostic = driver.out / label
    _, _ = driver.command(label, [
        driver.arena, "occupancy-diagnostics", "--blueprint", snapshot["blueprint"], "--rules",
        ROOT / "configs/rules/sixmax-v1.toml", "--model", snapshot["model"], "--batch", "discovery",
        "--corpus", corpus, "--reference", snapshot["classification"],
        "--protocol-sha256", driver.binding["occupancy_protocol_sha256"], "--output", diagnostic,
        *diagnostic_args(layout, block, cache),
    ], reserve=3 * GIB, outputs=[diagnostic])
    selection = diagnostic / "selection.json"
    selected = diagnostic / "selected-branches.json"
    driver.command(label + "-selection", [
        sys.executable, Path(__file__).with_name("branch_occupancy.py"), "freeze", "--protocol", OCCUPANCY,
        "--discovery", diagnostic, "--output", selection, "--audit-branches", selected,
    ], reserve=3 * GIB, outputs=[selection, selected])
    previous = ROOT / "target/verification/m18/study-7582556/selection.json"
    require(v.sha256(previous) == driver.protocol["inference"]["ranking_sha256"], "frozen ranking identity")
    expected = read(previous)
    actual = read(selection)
    for field in ("ranking", "candidate", "controls", "candidate_sha256", "control_sha256", "control_digests"):
        require(expected[field] == actual[field], f"occupancy ranking changed: {field}")
    return {"selection_sha256": v.sha256(selection), "frozen_selection_sha256": v.sha256(previous),
            "candidate_sha256": actual["candidate_sha256"], "exact_ranking": True}


def inference_study(driver, snapshots, corpus, resumed=None):
    settings = driver.protocol["inference"]
    if resumed is not None:
        finalist, previous_pairs = resumed
        return inference_pairs(driver, snapshots[2], corpus, finalist, previous_pairs)
    layouts = [(layout, block, 0) for layout in LAYOUTS for block in settings["block_rows"]]
    micro = archive_micro_inputs(snapshots[0])
    # Fixture and micro screens establish streaming parity before 100K timings.
    for stage, path, rows in micro[:2]:
        _, _ = screen_layouts(driver, {"blueprint": path, "rows": rows}, stage, layouts)
    _, admitted = screen_layouts(driver, snapshots[0], "100032-f32", layouts)
    u8_stage, u8_path, u8_rows = micro[2]
    require(u8_rows == snapshots[0]["rows"], "archived u8 row count differs")
    _, u8_admitted = screen_layouts(driver, {"blueprint": u8_path, "rows": snapshots[0]["rows"]}, u8_stage, layouts)
    viable = [key for key in admitted if key in u8_admitted]
    cache_pairs = [(layout, block, cache) for layout, block, _ in viable
                   for cache in settings["cache_bytes"] if cache != 0]
    _, cached = screen_layouts(driver, snapshots[0], "100032-f32-cache", cache_pairs)
    selected = best_layouts({**{key: admitted[key] for key in viable}, **cached})
    _, medium = screen_layouts(driver, snapshots[1], "1042560-f32", selected)
    selected = best_layouts(medium)
    _, primary = screen_layouts(driver, snapshots[2], "10042368-f32", selected)
    finalist = best_layouts(primary)
    return inference_pairs(driver, snapshots[2], corpus, finalist)


def inference_pairs(driver, snapshot, corpus, finalist, previous_pairs=None):
    settings = driver.protocol["inference"]
    previous_pairs = previous_pairs or {}
    verdicts = {}
    for layout, block, cache in finalist:
        controls, candidates = [], []
        for ordinal in range(settings["paired_repeats"]):
            control = ("legacy", 64, 0)
            proposed = (layout, block, cache)
            order = (control, proposed) if ordinal % 2 == 0 else (proposed, control)
            labels = {arm: f"pair-{layout}-{ordinal}-{arm[0]}" for arm in order}
            # A complete paired sample can be reused exactly. An interrupted or
            # one-sided pair is rerun in full to preserve matched launch order.
            if all(label in previous_pairs for label in labels.values()):
                pair = {arm: previous_pairs[label] for arm, label in labels.items()}
            else:
                pair = {}
                for arm in order:
                    pair[arm] = reader_trial(driver, labels[arm], snapshot, *arm, corpus=corpus)
            controls.append(pair[control])
            candidates.append(pair[proposed])
        verdict = paired_inference_gates(controls, candidates, layout, settings)
        verdict["ranking"] = ranking_parity(driver, snapshot, corpus, layout, block, cache)
        verdict["block_rows"], verdict["cache_bytes"] = block, cache
        verdicts[layout] = verdict
    for layout in LAYOUTS:
        if layout not in verdicts:
            verdicts[layout] = {"qualified": False, "status": "unmeasured at primary", "reason": "screen or admission did not advance"}
    publish(driver.out / "inference-verdicts.json", verdicts)


def verify_completed_command(folder, study):
    request = read(folder / "request.json")
    measured = read(folder / "measurement.json")
    receipt = read(folder / "complete.json")
    require(receipt["measurement"] == measured and measured["argv"] == request["argv"]
            and measured["cwd"] == request["cwd"]
            and v.sha256(folder / "command.log") == receipt["log_sha256"],
            "prior complete receipt changed")
    for path, record in receipt["outputs"].items():
        path = Path(path)
        require(path.is_relative_to(study) and path.stat().st_size == record["bytes"]
                and v.sha256(path) == record["sha256"], "prior output changed")


def verified_screen_record(old, label, expected, blueprint=None, arena=None):
    folder = old / "commands" / (label + "-row-benchmark")
    require((folder / "complete.json").is_file(), "missing completed screen command")
    actual = parse_command_json((folder / "command.log").read_text(encoding="utf-8"))
    measurement = read(folder / "measurement.json")
    request = read(folder / "request.json")
    args = request["argv"]
    require(args[1] == "compact-index-benchmark", "prior benchmark command differs")
    if blueprint is not None:
        require(Path(args[args.index("--blueprint") + 1]).resolve() == blueprint.resolve(),
                "prior benchmark blueprint path differs")
    if arena is not None:
        require(Path(args[0]).resolve() == arena.resolve(), "prior benchmark executable path differs")
    actual.update(layout=args[args.index("--index-layout") + 1],
                  block_rows=int(args[args.index("--block-rows") + 1]),
                  cache_bytes=int(args[args.index("--cache-mib") + 1]) * MIB,
                  process_peak_bytes=measurement["peak_job_memory_bytes"])
    if "full_query_report" in expected:
        coverage = old / "commands" / (label + "-full-query")
        require((coverage / "complete.json").is_file(), "missing completed full query command")
        report = parse_command_json((coverage / "command.log").read_text(encoding="utf-8"))
        digest = v.sha256(old / "classifications" / (label + ".jsonl"))
        actual["classification_sha256"] = digest
        actual["workloads"]["full-query"] = {"timing": report["lookup_latency"]}
        actual["full_query_report"] = report
        actual["full_query_process_peak_bytes"] = read(coverage / "measurement.json")["peak_job_memory_bytes"]
        for key in ("index_bytes", "cache_bytes", "scratch_bytes", "peak_cache_bytes"):
            actual["final_memory"][key] = max(actual["final_memory"][key], report["reader_memory"][key])
    require(actual == expected == read(folder / "benchmark-result.json"),
            "prior screen or paired measurement no longer matches its sealed command")
    return actual


def resume_screen(old, trainer, arena, elapsed_floor, protocol_path=PROTOCOL):
    """Reuse only sealed exact-input evidence; account unknown interrupted writes by reserve."""
    require(finite_positive(elapsed_floor), "prior elapsed wall-time floor is required")
    old = old.resolve()
    settings = read(protocol_path)
    binding = read(old / "study-manifest.json")
    old_manifest_sha = v.sha256(old / "study-manifest.json")
    for path, key in ((trainer, "trainer_sha256"), (arena, "arena_sha256"),
                      (protocol_path, "protocol_sha256"), (OCCUPANCY, "occupancy_protocol_sha256"),
                      (RELEASE, "release_protocol_sha256")):
        require(v.sha256(path) == binding[key], f"resume binary or protocol mismatch: {path}")
    require(v.source_digest(ROOT) == binding["workspace_sha256"], "resume changed compiled Rust/config workspace")
    prior = read(old / "prior-budget.json") if (old / "prior-budget.json").is_file() else {}
    chain = [old]
    predecessor = prior
    while predecessor:
        parent = Path(predecessor["source_study"]).resolve()
        require(parent not in chain and parent.is_relative_to((ROOT / settings["evidence_root"]).resolve()),
                "invalid prior study chain")
        require(v.sha256(parent / "study-manifest.json") == predecessor["source_manifest_sha256"],
                "prior study manifest changed")
        parent_binding = read(parent / "study-manifest.json")
        for key in ("trainer_sha256", "arena_sha256", "protocol_sha256", "workspace_sha256",
                    "occupancy_protocol_sha256", "release_protocol_sha256"):
            require(parent_binding[key] == binding[key], "prior study chain identity mismatch")
        chain.append(parent)
        predecessor = read(parent / "prior-budget.json") if (parent / "prior-budget.json").is_file() else {}
    screen_root = chain[-1]
    carry_writes = prior.get("application_write_bytes", 0)
    carry_retained = prior.get("retained_bytes", 0)
    peak = prior.get("peak_staging_bytes", 0)
    completed = []
    interrupted = []
    reserved = 0
    elapsed = 0.0
    for folder in sorted((old / "commands").iterdir()):
        request = read(folder / "request.json")
        require(request["build"] == binding, "prior command is bound to another study")
        measured = None
        if (folder / "measurement.json").is_file():
            measured = read(folder / "measurement.json")
            require(measured["argv"] == request["argv"] and measured["cwd"] == request["cwd"],
                    "prior command measurement changed")
            elapsed += measured["elapsed_seconds"]
        if measured is None or measured["application_write_bytes"] is None:
            reserved += request["reserve_bytes"]
        else:
            carry_writes += measured["application_write_bytes"]
        complete = folder / "complete.json"
        if complete.is_file():
            verify_completed_command(folder, old)
            receipt = read(complete)
            peak = max(peak, receipt["usage"]["observed_peak_staging_bytes"])
            completed.append(folder.name)
        else:
            interrupted.append({"command": folder.name, "reserve_bytes": request["reserve_bytes"],
                                "measured": measured is not None})
    current = extent(old)
    # Conservatively count all retained files in addition to measured child
    # writes (including logs) and the full reserve for unknown interrupted I/O.
    summary_path = old / "study-summary.json"
    previous_usage = read(summary_path)["usage"] if summary_path.is_file() else {}
    # Include the entire recovery delay and conservatively allow five seconds
    # for the original launch/setup preceding the first immutable manifest.
    elapsed_floor = max(elapsed_floor,
                        math.ceil(time.time() - (old / "study-manifest.json").stat().st_mtime) + 5,
                        elapsed, previous_usage.get("elapsed_seconds", 0) - prior.get("elapsed_seconds", 0))
    ledger = {
        "source_study": str(old), "source_manifest_sha256": old_manifest_sha,
        "screen_study": str(screen_root), "prior_study_chain": [str(item) for item in chain],
        "training_stopped_reason": (read(screen_root / "training-stopped.json")["reason"]
                                    if (screen_root / "training-stopped.json").is_file() else None),
        "binary_revision": binding.get("binary_revision", binding["revision"]),
        "workspace_sha256": binding["workspace_sha256"],
        "completed_commands": completed, "interrupted_commands": interrupted,
        "interrupted_write_reserve_bytes": reserved,
        "application_write_bytes": max(carry_writes + current + reserved,
                                       previous_usage.get("application_write_bytes", 0) + reserved),
        "retained_bytes": carry_retained + current,
        "peak_staging_bytes": max(peak, carry_retained + current + reserved,
                                  previous_usage.get("observed_peak_staging_bytes", 0)),
        "elapsed_seconds": prior.get("elapsed_seconds", 0) + elapsed_floor,
    }
    # Reconstruct each completed screen from the actual receipts before
    # trusting the selections carried forward to the primary pairs.
    screened = {}
    archive = ROOT / read(OCCUPANCY)["sources"]["archive"]
    snapshots = {f'{item["passes"]}-f32': (archive / f'r1-{item["passes"]}.blueprint', item["sha256"])
                 for item in settings["inputs"]["snapshots"]}
    snapshots["100032-f32-cache"] = snapshots["100032-f32"]
    micro = {label: (path, v.sha256(path)) for label, path, _ in archive_micro_inputs(None)}
    for stage in ("micro-f32", "micro-u8", "100032-f32", "100032-u8", "100032-f32-cache",
                  "1042560-f32", "10042368-f32"):
        blueprint, digest = (micro | snapshots)[stage]
        require(v.sha256(blueprint) == digest, "resume screen blueprint bytes changed")
        result = read(screen_root / f"{stage}-screen.json")
        require(result and result[0]["layout"] == "legacy", "prior screen has no legacy reference")
        for record in result:
            layout, block, cache = record["layout"], record["block_rows"], record["cache_bytes"]
            label = f"{stage}-legacy" if layout == "legacy" else f"{stage}-{layout}-{block}-{cache}"
            verify_completed_command(screen_root / "commands" / (label + "-row-benchmark"), screen_root)
            verified_screen_record(screen_root, label, record, blueprint=blueprint, arena=arena)
            require(same_rows(result[0], record), "prior screen contains semantic mismatch")
        screened[stage] = result
    primary = screened["10042368-f32"]
    require(primary[0]["rows"] == settings["inference"]["primary_rows"], "prior primary row count differs")
    admitted = {}
    for record in primary[1:]:
        layout, block, cache = record["layout"], record["block_rows"], record["cache_bytes"]
        index = reduction(primary[0]["final_memory"]["index_bytes"], record["final_memory"]["index_bytes"])
        if at_least(index, settings["inference"]["index_min_reduction"][layout]):
            admitted[(layout, block, cache)] = record
    finalists = best_layouts(admitted)
    previous_pairs = {}
    for layout, _, _ in finalists:
        for ordinal in range(settings["inference"]["paired_repeats"]):
            labels = [f"pair-{layout}-{ordinal}-{arm}" for arm in ("legacy", layout)]
            for study in chain:
                pair = {}
                for label in labels:
                    row_command = study / "commands" / (label + "-row-benchmark")
                    query_command = study / "commands" / (label + "-full-query")
                    result = row_command / "benchmark-result.json"
                    if not result.is_file():
                        continue
                    value = read(result)
                    if "full_query_report" not in value:
                        continue
                    args = read(query_command / "request.json")["argv"]
                    # A different admission bound means the matched pair must
                    # be rerun under the common frozen diagnostic ceiling.
                    if "--index-bytes" not in args or int(args[args.index("--index-bytes") + 1]) != DIAGNOSTIC_INDEX_CAP:
                        continue
                    verify_completed_command(row_command, study)
                    verify_completed_command(query_command, study)
                    verified = verified_screen_record(study, label, value,
                                                      blueprint=snapshots["10042368-f32"][0], arena=arena)
                    require(same_rows(primary[0], verified)
                            and verified["classification_sha256"] == read(OCCUPANCY)["sources"]["primary_queries_sha256"]
                            and verified["full_query_report"]["total"]["counts"]["exact"] == settings["inference"]["exact_results"],
                            "prior paired result differs from the frozen primary")
                    pair[label] = verified
                if len(pair) == 2:
                    previous_pairs.update(pair)
                    break
    ledger["primary_finalists"] = [list(item) for item in finalists]
    ledger["screen_file_sha256"] = {f"{stage}-screen.json": v.sha256(screen_root / f"{stage}-screen.json")
                                         for stage in screened}
    ledger["reusable_completed_pair_arms"] = sorted(previous_pairs)
    return ledger, (finalists, previous_pairs)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--trainer", required=True, type=Path)
    parser.add_argument("--arena", required=True, type=Path)
    parser.add_argument("--revision", required=True)
    parser.add_argument("--stage", choices=("all", "training", "inference"), default="all")
    parser.add_argument("--resume-screen", type=Path, help="Reuse a prior exact-input screen and complete pairs")
    parser.add_argument("--prior-wall-seconds", type=float, help="Conservative elapsed time floor for interrupted study")
    args = parser.parse_args()
    out = args.out.resolve()
    evidence_root = (ROOT / read(PROTOCOL)["evidence_root"]).resolve()
    require(out.is_relative_to(evidence_root) and out != evidence_root, "study must have an isolated evidence root")
    trainer, arena = args.trainer.resolve(), args.arena.resolve()
    prior, resumed = None, None
    if args.resume_screen is not None:
        require(args.stage == "inference" and args.resume_screen.resolve().is_relative_to(evidence_root),
                "resume must continue inference in the same evidence envelope")
        prior, resumed = resume_screen(args.resume_screen, trainer, arena, args.prior_wall_seconds)
    else:
        require(args.prior_wall_seconds is None, "prior elapsed floor requires a prior study")
    out.mkdir(parents=True, exist_ok=False)
    with _lock_file(out / "study.lock"):
        driver = Driver(out, trainer, arena, args.revision, prior=prior)
        errors = {}
        if prior is not None and prior["training_stopped_reason"]:
            errors["training"] = prior["training_stopped_reason"]
        try:
            snapshots, corpus, bundle, approval = immutable_inputs(driver)
            before = verify_release(driver, "release-before", bundle, approval)
            for name in ("training", "inference"):
                if args.stage not in ("all", name):
                    continue
                try:
                    if name == "training":
                        training_study(driver, snapshots[0], bundle)
                    else:
                        inference_study(driver, snapshots, corpus, resumed)
                except RuntimeError as error:
                    errors[name] = str(error)
                    publish(out / f"{name}-stopped.json", {"reason": str(error), "usage": driver.usage()})
                    print(f"{name} stopped: {error}", flush=True)
            after = verify_release(driver, "release-after", bundle, approval)
            require(before == after, "release verification result changed")
            require(immutable_inputs(driver) == (snapshots, corpus, bundle, approval), "immutable study inputs changed")
            driver.verify_build()
            driver.seal("partial" if errors else "complete", errors or None)
        except Exception as error:
            if not driver.sealed:
                driver.seal("stopped", str(error))
            raise
        return 2 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())


