"""Phase 24 certified training and recovery driver.

A completed command receipt is reusable only with the same arguments and executable.
An interrupted command is left for operator inspection; it is never silently replayed.
"""
import argparse
import json
import math
import os
import statistics
from pathlib import Path
import shutil
import tempfile
import time

import local12_qualification as local12
import paired_progression as progression
import verify as v
from job_launcher import run_job

ROOT = v.ROOT
CONTRACT_PATH = ROOT / "docs/decisions/release-qualification-v1.json"
CONTRACT = json.loads(CONTRACT_PATH.read_bytes())
BUDGET = CONTRACT["budgets"]
ARCHIVE = CONTRACT["archive"]
EPOCH = CONTRACT["epoch_passes"]


def read(path):
    return json.loads(path.read_bytes())


def scale_receipts(commands):
    return [path for path in commands.glob("scale-*.receipt.json")
            if path.name.removeprefix("scale-").removesuffix(".receipt.json").isdigit()]


def publish(path, value):
    """Publish a complete immutable receipt via a same-directory hard link."""
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as stream:
        temporary = Path(stream.name)
        stream.write((json.dumps(value, indent=2, sort_keys=True) + "\n").encode())
        stream.flush()
        os.fsync(stream.fileno())
    try:
        os.link(temporary, path)
    finally:
        temporary.unlink()


def verify_file(path, digest):
    v.require_matching(v.sha256(path), digest, str(path))


def copy_verified(source, destination, expected):
    verify_file(source, expected)
    if destination.exists():
        verify_file(destination, expected)
        return
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, destination)
    verify_file(destination, expected)


def stage(out):
    """Reconstruct the predecessor and independently stage the certified input."""
    entry = next(item for item in read(ROOT / "target/verification/m16-5/progression/inventory.json")
                 if item["label"] == "earlier-R1-17")
    progression.verify_archive(entry)
    original = ROOT / entry["run"]
    source = ROOT / "target/verification/m14-qualification-final/primary-R1-17-1-current.f32.bin"
    reference = ROOT / "target/verification/m15/qualification/primary-R1-17-1-f32.blueprint"
    predecessor = out / "protected-predecessor"
    fixture = out / "control"
    model = fixture / "data/cards/local12"
    for name, digest in ARCHIVE["model_components"].items():
        copy_verified(original / "cards" / name, model / name, digest)
    config = fixture / "configs/local12-release.toml"
    copy_verified(ROOT / "configs/local12-release.toml", config,
                  v.sha256(ROOT / "configs/local12-release.toml"))
    rules = ROOT / "configs/rules/sixmax-v1.toml"
    copy_verified(rules, fixture / "configs/rules/sixmax-v1.toml", v.sha256(rules))

    copy_verified(source, predecessor / "source.f32.bin", ARCHIVE["source_sha256"])
    reference_entry = next(item for item in read(ROOT / "target/verification/m15/qualification/blueprint-inventory.json")
                           if item["label"] == "primary-R1-17-1-f32")
    copy_verified(reference, predecessor / "reference.blueprint", reference_entry["sha256"])
    archived_exe = ROOT / "target/verification/m14-platform/rinnegan-windows.exe"
    if not archived_exe.is_file() or v.sha256(archived_exe) != ARCHIVE["trainer_sha256"]:
        matches = [path for path in (ROOT / "target/verification").glob("m14*/**/rinnegan*.exe")
                   if v.sha256(path) == ARCHIVE["trainer_sha256"]]
        if not matches:
            raise RuntimeError("verified Phase 21 executable absent")
        archived_exe = matches[0]
    copy_verified(archived_exe, predecessor / "rinnegan.exe", ARCHIVE["trainer_sha256"])
    preserved = predecessor / "run"
    if not preserved.exists():
        local12.copy_run(original, preserved)
    v.require_matching(v.inventory(preserved), entry["archive_sha256"], "protected predecessor")
    verify_file(preserved / "checkpoints/gen-000006/manifest.json", ARCHIVE["terminal_manifest_sha256"])
    copy_verified(ROOT / entry["config"], predecessor / "configs/local12-pilot.toml",
                  entry["config_sha256"])
    for name, digest in ARCHIVE["model_components"].items():
        copy_verified(original / "cards" / name, predecessor / "data/cards/local12" / name, digest)
    copy_verified(rules, predecessor / "configs/rules/sixmax-v1.toml", v.sha256(rules))
    record = {"files": v.inventory(predecessor), "candidate_model": v.inventory(model),
              "config_sha256": v.sha256(config), "archive_manifest_sha256": ARCHIVE["terminal_manifest_sha256"]}
    extent = sum(path.stat().st_size for path in out.rglob("*") if path.is_file())
    if extent > BUDGET["evidence_staging_bytes"]:
        raise RuntimeError("evidence and staging budget exceeded")
    receipt = out / "staging.json"
    if receipt.exists():
        v.require_matching(read(receipt), record, "staging receipt")
    else:
        publish(receipt, record)
    return config, fixture / "runs/local12-release-seed17", predecessor


class Driver:
    def __init__(self, out, executable, config):
        self.out = out
        self.executable = executable
        self.config = config
        self.env = {key: value for key, value in os.environ.items()
                    if not key.startswith("RINNEGAN_")}
        self.commands = out / "commands"
        self.commands.mkdir(exist_ok=True)
        self.blocked = None
        self.identity = v.sha256(executable)
        # A previous certified refusal remains a launch blocker across restarts.
        for path in sorted(self.commands.glob("*.receipt.json")):
            receipt = read(path)
            if receipt["state"].get("code") == "HOST_LIMIT":
                log = path.with_name(path.name.replace(".receipt.json", ".log"))
                verify_file(log, receipt["log_sha256"])
                self.blocked = receipt

    def usage(self):
        elapsed = 0.0
        writes = 0
        first_started = None
        for path in self.commands.glob("*.receipt.json"):
            item = read(path)
            operation = item["argv"][1]
            if not item["budgeted"] and operation not in {"export", "audit", "compare-policy"}:
                continue
            elapsed += item["command"]["elapsed_seconds"]
            started = path.with_name(path.name.replace(".receipt.json", ".started.json"))
            stamp = started.stat().st_mtime
            first_started = stamp if first_started is None else min(first_started, stamp)
            accounted = item["command"].get("application_write_bytes") or 0
            if item["command"].get("application_write_accounting") != "windows-job-basic-and-io-accounting-v1":
                latest = (item["state"].get("host_monitor") or {}).get("latest") or {}
                accounted = max(accounted, latest.get("process_write_bytes") or 0,
                                latest.get("process_storage_write_bytes") or 0)
                telemetry = path.with_name(path.name.replace(".receipt.json", ".telemetry.jsonl"))
                if telemetry.exists():
                    with telemetry.open(encoding="utf-8") as stream:
                        for line in stream:
                            sample = json.loads(line)["sample"]
                            accounted = max(accounted, sample.get("process_write_bytes") or 0,
                                            sample.get("process_storage_write_bytes") or 0)
                if "output_file" in item:
                    accounted = max(accounted, Path(item["output_file"]).stat().st_size)
                accounted += path.with_name(path.name.replace(".receipt.json", ".log")).stat().st_size
            writes += accounted
        if first_started is not None:
            elapsed = max(elapsed, time.time() - first_started)
        return elapsed, writes

    def command(self, label, args, *, executable=None, budgeted=False, telemetry=False,
                expected_stop=None):
        exe = executable or self.executable
        argv = [str(exe), *map(str, args)]
        path = self.commands / (label + ".receipt.json")
        log = self.commands / (label + ".log")
        begin = self.commands / (label + ".started.json")
        inputs = {"argv": argv, "executable_sha256": v.sha256(exe),
                  "config_sha256": v.sha256(self.config), "budgeted": budgeted}
        if path.exists():
            receipt = read(path)
            for key, value in inputs.items():
                v.require_matching(receipt[key], value, label + " " + key)
            verify_file(log, receipt["log_sha256"])
            if "output_file" in receipt:
                verify_file(Path(receipt["output_file"]), receipt["output_sha256"])
            if receipt["state"].get("code") == "HOST_LIMIT":
                self.blocked = receipt
            return receipt
        if begin.exists():
            raise RuntimeError(f"interrupted command {label}; inspect its durable boundary")
        if self.blocked is not None:
            raise RuntimeError("trainer launch suspended after HOST_LIMIT")
        elapsed, writes = self.usage()
        if budgeted and (elapsed >= BUDGET["training_recovery_export_seconds"]
                         or writes >= BUDGET["application_writes_bytes"]):
            raise RuntimeError("qualification budget exhausted")
        if shutil.disk_usage(self.out).free < BUDGET["free_disk_floor_bytes"]:
            raise RuntimeError("disk floor refusal")
        if sum(path.stat().st_size for path in self.out.rglob("*") if path.is_file()) > BUDGET["evidence_staging_bytes"]:
            raise RuntimeError("evidence and staging budget exhausted")
        env = self.env.copy()
        if telemetry:
            env["RINNEGAN_TELEMETRY_FILE"] = str(self.commands / (label + ".telemetry.jsonl"))
        run_path = Path(argv[argv.index("--run") + 1]) if "--run" in argv else None
        if run_path is not None:
            prior = [read(path) for path in self.commands.glob("*.receipt.json")]
            prior = [item for item in prior if item.get("run") == str(run_path)]
            if prior:
                latest = max(prior, key=lambda item: item["completed_ns"])
                v.require_matching(v.inventory(run_path), latest["run_inventory"],
                                   "verified continuation input")
        publish(begin, inputs)
        options = {}
        if expected_stop is not None:
            options["stop_file"] = expected_stop
            options["stop_after_seconds"] = 1.0
        if budgeted:
            options["deadline"] = time.monotonic() + max(1, BUDGET["training_recovery_export_seconds"] - elapsed)
        command = run_job(argv, self.config.parent.parent, env, log, **options)
        output = log.read_text(encoding="utf-8", errors="replace")
        try:
            state = json.loads(output[output.index("{"):])
        except (ValueError, json.JSONDecodeError):
            state = {"status": "rejected", "message": output.strip()}
            if output.startswith("HOST_LIMIT") or command.get("launch_error"):
                state["code"] = "HOST_LIMIT"
            elif command.get("timed_out"):
                state["code"] = "WALL_LIMIT"
        receipt = dict(inputs, command=command, state=state, log_sha256=v.sha256(log),
                       physical_available_bytes=progression.physical_available(),
                       completed_ns=time.time_ns())
        if run_path is not None:
            receipt.update(run=str(run_path), run_inventory=v.inventory(run_path))
        if "--output" in argv and command["exit"] == 0:
            output_file = Path(argv[argv.index("--output") + 1])
            receipt.update(output_file=str(output_file), output_sha256=v.sha256(output_file))
        publish(path, receipt)
        if state.get("code") == "HOST_LIMIT":
            self.blocked = receipt
        return receipt

    def doctor(self, label, *, executable=None, config=None):
        receipt = self.command(label, ["doctor", "--config", config or self.config],
                               executable=executable)
        command, state = receipt["command"], receipt["state"]
        if command["exit"] != 0:
            return False
        if os.name == "nt":
            v.require_matching(command["job_verified"], True, "certified job enforcement")
            v.require_matching(command["job_limit_bytes"], BUDGET["environment_bytes"], "job cap")
        v.require_matching(state["resident_geometry"]["certified"], True, "certified geometry")
        v.require_matching(state["ledger"]["internal_bytes"], BUDGET["trainer_internal_bytes"],
                           "internal capacity")
        return True

    def resume(self, label, run, start, target, *, executable=None, config=None,
               stop_file=None, expected_failure=False):
        if not self.doctor(label + "-doctor", executable=executable, config=config):
            return None
        args = ["resume", "--run", run, "--additional-epochs", (target - start) // EPOCH]
        if stop_file is not None:
            args.extend(["--stop-file", stop_file])
        receipt = self.command(label, args, executable=executable, budgeted=True,
                               telemetry=executable is None, expected_stop=stop_file)
        if expected_failure:
            if receipt["command"]["exit"] == 0:
                raise RuntimeError("invalid generation pair restored unexpectedly")
            return receipt
        if receipt["command"]["exit"] != 0:
            return None
        state = receipt["state"]
        if stop_file is None:
            local12.Qualification.boundary(state, receipt["command"], target, EPOCH)
        else:
            if not start < state["last_durable_pass"] < target or not state["cooperative_stop"]:
                raise RuntimeError("cooperative stop did not publish an intermediate boundary")
        return state

    def export(self, label, run, boundary, *, executable=None, config=None):
        if not self.doctor(label + "-doctor", executable=executable, config=config):
            return None
        path = self.out / (label + ".f32.bin")
        result = self.command(label, ["export", "--run", run, "--output", path],
                              executable=executable, budgeted=True)
        if result["command"]["exit"] != 0:
            return None
        v.require_matching(result["state"]["next_pass"], boundary, "export boundary")
        return path


def clone(source, destination):
    before = v.inventory(source)
    receipt = destination.with_name(destination.name + ".clone.json")
    if not destination.exists():
        if receipt.exists():
            raise RuntimeError("clone receipt exists without copied run")
        local12.copy_run(source, destination)
        v.require_matching(v.inventory(destination), before, "independent copied run")
        publish(receipt, {"source": str(source), "inventory": before})
    else:
        v.require_matching(read(receipt), {"source": str(source), "inventory": before},
                           "clone source identity")
        # A mutated drill must have its latest measured inventory.
        if destination.parent.name == "recovery":
            commands = destination.parent.parent / "commands"
        else:
            commands = destination.parent / "commands"
        measured = [read(path) for path in commands.glob("*.receipt.json")]
        measured = [item for item in measured if item.get("run") == str(destination)]
        expected = max(measured, key=lambda item: item["completed_ns"])["run_inventory"] if measured else before
        v.require_matching(v.inventory(destination), expected, "verified recovery copy")
    return destination


def state_match(actual, expected):
    for key in ["logical_digest", "native_state_digest", "next_pass", "seat_passes",
                "trainer_generation", "committed_epoch"]:
        v.require_matching(actual[key], expected[key], "recovery " + key)


def corrupt(path):
    """Flip a single byte in a disposable segment, idempotently."""
    marker = path.with_suffix(path.suffix + ".corruption.json")
    if marker.exists():
        verify_file(path, read(marker)["after"])
        return
    before = v.sha256(path)
    with path.open("r+b") as stream:
        stream.seek(80)
        value = stream.read(1)
        if not value:
            raise RuntimeError("segment too small for corruption drill")
        stream.seek(80)
        stream.write(bytes([value[0] ^ 1]))
        stream.flush()
        os.fsync(stream.fileno())
    publish(marker, {"before": before, "after": v.sha256(path)})


def recover(driver, protected, control, candidate_source):
    start, end = 96000, CONTRACT["initial_stop"]
    base = driver.out / "recovery"
    base.mkdir(exist_ok=True)
    old, new = sorted((protected / "checkpoints").glob("gen-*"))
    previous_manifest = read(old / "manifest.json")
    newest_manifest = read(new / "manifest.json")
    v.require_matching(previous_manifest["next_pass"], start, "previous checkpoint")
    v.require_matching(newest_manifest["next_pass"], end, "final checkpoint")
    previous_pointer = (f"resident-current-v1\n{old.name}\n"
                        f"{newest_manifest['parent']['manifest_digest']}\n").encode()
    for drill in CONTRACT["recovery_drills"]:
        branch = clone(protected, base / drill)
        if drill in ("deterministic-continuation", "controlled-shutdown"):
            pointer = branch / "checkpoints/CURRENT"
            if not (driver.commands / (drill + ".started.json")).exists():
                pointer.write_bytes(previous_pointer)
            boundary = start
        elif drill == "corrupt-current":
            pointer = branch / "checkpoints/CURRENT"
            if not (driver.commands / (drill + ".started.json")).exists():
                pointer.write_bytes(b"invalid CURRENT\n")
            boundary = end
        elif drill in ("corrupt-newest", "both-invalid"):
            corrupt(branch / "checkpoints" / new.name / "regrets-0000.bin")
            if drill == "both-invalid":
                corrupt(branch / "checkpoints" / old.name / "regrets-0000.bin")
            boundary = start
        else:
            boundary = end

        if drill == "both-invalid":
            result = driver.resume(drill, branch, start, start, expected_failure=True)
            if result is None:
                return False
            v.require_matching(result["command"]["exit"], 4, "both-invalid fail closed")
            continue
        if drill == "controlled-shutdown":
            stopped = driver.resume(drill, branch, start, end,
                                    stop_file=base / "stop-request")
            if stopped is None:
                return False
            finished = driver.resume(drill + "-finish", branch, stopped["next_pass"], end)
        else:
            restored = driver.resume(drill, branch, boundary, boundary)
            if restored is None:
                return False
            if drill == "corrupt-newest":
                v.require_matching(restored["recovery"]["lost_pass_range"], [start, end],
                                   "corrupt newest exact lost work")
            if boundary < end:
                finished = driver.resume(drill + "-finish", branch, boundary, end)
            else:
                finished = restored
        if finished is None:
            return False
        state_match(finished, control)
        exported = driver.export(drill + "-policy", branch, end)
        if exported is None:
            return False
        v.require_matching(v.sha256(exported), v.sha256(candidate_source), "restored policy bits")
    return True


def rollback(driver, predecessor):
    branch = clone(predecessor / "run", driver.out / "rollback-fresh")
    exe = predecessor / "rinnegan.exe"
    config = predecessor / "configs/local12-pilot.toml"
    state = driver.resume("rollback-zero", branch, 100032, 100032, executable=exe, config=config)
    if state is None:
        return False
    source = driver.export("rollback-export", branch, 100032, executable=exe, config=config)
    if source is None:
        return False
    verify_file(source, ARCHIVE["source_sha256"])
    v.require_matching(v.inventory(predecessor), read(driver.out / "staging.json")["files"],
                       "protected predecessor after rollback")
    return True


def audit_blueprint(driver, label, source, reference=None):
    export_state = read(driver.commands / (label + ".receipt.json"))["state"]
    arena = driver.executable.with_name("rinnegan-arena" + driver.executable.suffix)
    output = driver.out / (label + ".blueprint")
    args = ["export", "--source", source, "--encoding", "f32", "--buckets", 12, 12, 12,
            "--variant", "R1", "--variant-fingerprint",
            read(driver.commands / "control.receipt.json")["state"]["learning_fingerprint"],
            "--generation", export_state["recovery"]["identity"]["generation"],
            "--expected-source-digest", export_state["policy_digest"], "--output", output]
    checks = [("blueprint", args), ("audit", ["audit", "--source", source, "--blueprint", output])]
    if reference is not None:
        checks.append(("compare", ["compare-policy", "--blueprint", output, "--reference", reference]))
    for suffix, arguments in checks:
        result = driver.command(label + "-" + suffix, arguments, executable=arena, budgeted=True)
        if result["command"]["exit"] != 0:
            raise RuntimeError("candidate blueprint failed " + suffix)
    return output


def target_resource_forecast(driver, current, target):
    """Project measured full-segment wall and application writes to the next stop."""
    observations = []
    span = CONTRACT["segment_max_epochs"] * EPOCH
    for path in scale_receipts(driver.commands):
        item = read(path)
        state = item["state"]
        if item["command"]["exit"] != 0 or state["passes_this_invocation"] != span:
            continue
        telemetry = path.with_name(path.name.replace(".receipt.json", ".telemetry.jsonl"))
        with telemetry.open(encoding="utf-8") as stream:
            writes = max((max(sample.get("process_write_bytes") or 0,
                              sample.get("process_storage_write_bytes") or 0)
                          for line in stream if (sample := json.loads(line)["sample"])), default=0)
        writes = max(writes, item["command"].get("application_write_bytes") or 0)
        observations.append((state["next_pass"], item["command"]["elapsed_seconds"], writes))
    observations.sort()
    if len(observations) < 8:
        return None
    x_mean = statistics.mean(row[0] for row in observations)
    variance = sum((row[0] - x_mean) ** 2 for row in observations)
    if variance == 0 or len({row[0] for row in observations}) != len(observations):
        raise RuntimeError("target forecast requires distinct measured boundaries")

    def slope_and_intercept(index):
        y_mean = statistics.mean(row[index] for row in observations)
        slope = max(0.0, sum((row[0] - x_mean) * (row[index] - y_mean)
                             for row in observations) / variance)
        return slope, y_mean - slope * x_mean

    time_slope, time_intercept = slope_and_intercept(1)
    write_slope, write_intercept = slope_and_intercept(2)
    segments = math.ceil((target - current) / span)
    margin = 1 + CONTRACT["growth_margin_percent"] / 100
    def projected(index, slope, intercept):
        return sum(max(observations[-1][index], slope * (current + step * span) + intercept)
                   for step in range(1, segments + 1)) * margin

    elapsed, accounted = driver.usage()
    seconds = projected(1, time_slope, time_intercept)
    writes = math.ceil(projected(2, write_slope, write_intercept))
    # Refuse even before reserving recovery/export when the measured target
    # projection alone exceeds either frozen remaining budget.
    return {"schema": "release-target-forecast-v1", "from_pass": current, "target": target,
            "full_segment_observations": observations, "remaining_segments": segments,
            "growth_margin_percent": CONTRACT["growth_margin_percent"],
            "time_slope_seconds_per_pass": time_slope, "write_slope_bytes_per_pass": write_slope,
            "elapsed_seconds": elapsed, "accounted_writes": accounted,
            "projected_remaining_seconds": seconds, "projected_remaining_writes": writes,
            "admitted": elapsed + seconds < BUDGET["training_recovery_export_seconds"]
                        and accounted + writes < BUDGET["application_writes_bytes"]}


def qualification(driver, config, run, predecessor):
    end = CONTRACT["initial_stop"]
    if not driver.doctor("control-doctor"):
        return {"status": "pending", "reason": "certified doctor refused", "highest_verified_pass": 0}
    result = driver.command("control", ["resident", "--config", config, "--checkpoint",
                                        "--until-pass", end, "--worker-variant", "w0"],
                            budgeted=True, telemetry=True)
    if result["command"]["exit"] != 0:
        return {"status": "pending", "reason": "control refused", "highest_verified_pass": 0}
    state = result["state"]
    local12.Qualification.boundary(state, result["command"], end, EPOCH)
    protected = driver.out / "control-final-pair"
    if protected.exists():
        frozen = read(protected.with_name(protected.name + ".clone.json"))
        v.require_matching(v.inventory(protected), frozen["inventory"], "preserved control final pair")
    else:
        protected = clone(run, protected)
    local12.verify_pilot_events(protected, state)
    generation_receipts = sorted(protected.glob("generation-receipt-*.json"))
    v.require_matching(len(generation_receipts), len(CONTRACT["durable_boundaries"]),
                       "immutable generation receipts")
    source = driver.export("control-export", run, end)
    if source is None:
        return {"status": "pending", "reason": "export refused", "highest_verified_pass": end}
    reference = predecessor / "reference.blueprint"
    candidate_blueprint = audit_blueprint(driver, "control-export", source, reference)
    if not recover(driver, protected, state, source) or not rollback(driver, predecessor):
        return {"status": "pending", "reason": "recovery refused", "highest_verified_pass": end}
    restored_blueprint = audit_blueprint(driver, "zero-work-policy",
                                         driver.out / "zero-work-policy.f32.bin",
                                         candidate_blueprint)
    # Both independent blueprints must have passed the full archived/current comparison.
    if not restored_blueprint.is_file():
        raise RuntimeError("restored blueprint missing")
    # Segmented extension is admitted by native forecasts at every requested boundary.
    highest = end
    completed_segments = [read(path) for path in scale_receipts(driver.commands)]
    completed_segments = sorted((item["state"] for item in completed_segments
                                 if item["command"]["exit"] == 0), key=lambda item: item["next_pass"])
    for segment in completed_segments:
        v.require_matching(segment["next_pass"] - segment["passes_this_invocation"], highest,
                           "resumed extension chain")
        if not (segment.get("forecast") or {}).get("admitted"):
            raise RuntimeError("previous extension lacks admitted forecast")
        highest = segment["next_pass"]
    for target in CONTRACT["scale_stops"][1:]:
        if highest >= target:
            continue
        forecast = target_resource_forecast(driver, highest, target)
        if forecast is not None:
            receipt = driver.out / f"target-forecast-{highest}-{target}.json"
            if not receipt.exists():
                publish(receipt, forecast)
            if not read(receipt)["admitted"]:
                return {"status": "pending", "reason": "next target exceeds measured resource forecast",
                        "highest_verified_pass": highest, "refused_target": target}
        while highest < target:
            elapsed, writes = driver.usage()
            remaining = BUDGET["training_recovery_export_seconds"] - elapsed
            # Reserve at least the measured control/recovery/export cost for final recovery.
            if remaining <= elapsed or writes * 2 >= BUDGET["application_writes_bytes"]:
                return {"status": "pending", "reason": "remaining budget reserved for recovery/export",
                        "highest_verified_pass": highest}
            span = min(target - highest, CONTRACT["segment_max_epochs"] * EPOCH)
            result = driver.resume(f"scale-{highest + span}", run, highest, highest + span)
            if result is None:
                return {"status": "pending", "reason": "segment admission refused",
                        "highest_verified_pass": highest}
            forecast = result.get("forecast")
            if not forecast or not forecast.get("admitted"):
                return {"status": "pending", "reason": "segment lacks admitted forecast",
                        "highest_verified_pass": highest}
            highest += span
    return {"status": "measured", "highest_verified_pass": highest}


def finalize_highest(driver, run, highest):
    """Independently preserve, restore and export the last measured scale boundary."""
    if highest <= CONTRACT["initial_stop"]:
        return
    record = read(driver.commands / f"scale-{highest}.receipt.json")
    v.require_matching(record["command"]["exit"], 0, "highest segment success")
    v.require_matching(record["state"]["last_durable_pass"], highest, "highest durable pass")
    measured_snapshot = {name: digest for name, digest in record["run_inventory"].items()
                         if name.startswith(("checkpoints/", "cards/"))}
    current_snapshot = {name: digest for name, digest in v.inventory(run).items()
                        if name.startswith(("checkpoints/", "cards/"))}
    v.require_matching(current_snapshot, measured_snapshot, "highest retained checkpoint/model pair")
    protected = clone(run, driver.out / "highest-verified-pair")
    fresh = clone(protected, driver.out / "highest-recovery-fresh")
    restored = driver.resume("highest-zero", fresh, highest, highest)
    if restored is None:
        return
    state_match(restored, record["state"])
    v.require_matching(restored["selected_generation"], record["state"]["selected_generation"],
                       "highest zero-work generation")
    source = driver.export("highest-export", fresh, highest)
    if source is None:
        return
    output = audit_blueprint(driver, "highest-export", source)
    receipt = driver.out / "highest-recovery.json"
    value = {"status": "pass", "boundary": highest, "generation": restored["selected_generation"],
             "logical_digest": restored["logical_digest"], "source_sha256": v.sha256(source),
             "blueprint_sha256": v.sha256(output), "preserved_run": v.inventory(protected)}
    if receipt.exists():
        v.require_matching(read(receipt), value, "highest recovery receipt")
    else:
        publish(receipt, value)


def retry_preflight(previous, out):
    if previous == out:
        raise RuntimeError("retry requires a new attempt directory")
    previous_commands = [read(path) for path in (previous / "commands").glob("*.receipt.json")]
    refusals = [item for item in previous_commands if item["state"].get("code") == "HOST_LIMIT"]
    if not refusals:
        raise RuntimeError("retry requires a measured HOST_LIMIT refusal")
    if any(item["budgeted"] for item in previous_commands):
        raise RuntimeError("automatic fresh retry prohibited after budgeted work; preserve the verified boundary")
    last_available = max(item["physical_available_bytes"] for item in refusals)
    current_available = progression.physical_available()
    if (current_available <= last_available
            or current_available - BUDGET["host_guard_bytes"] < BUDGET["trainer_internal_bytes"]):
        raise RuntimeError("guarded host availability has not improved enough for retry")
    retry_receipt = out / "retry.json"
    if not retry_receipt.exists():
        publish(retry_receipt, {"previous": str(previous), "previous_available": last_available,
                                "measured_available": current_available})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--trainer", type=Path, required=True)
    parser.add_argument("--stage-only", action="store_true")
    parser.add_argument("--finalize-highest", action="store_true",
                        help="restore/export independently from a completed measured scale boundary")
    parser.add_argument("--retry-from", type=Path,
                        help="previous refused attempt; a new attempt requires improved guarded headroom")
    args = parser.parse_args()
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    with progression.exclusive_run(out):
        if args.retry_from is not None:
            retry_preflight(args.retry_from.resolve(), out)
        config, run, predecessor = stage(out)
        if args.stage_only:
            return
        driver = Driver(out, args.trainer.resolve(), config)
        summary_path = out / "training-summary.json"
        if summary_path.exists():
            summary = read(summary_path)
            if read(driver.commands / "control-doctor.receipt.json")["executable_sha256"] != driver.identity:
                raise RuntimeError("completed qualification has another executable identity")
        else:
            summary = qualification(driver, config, run, predecessor)
            publish(summary_path, summary)
        if args.finalize_highest:
            finalize_highest(driver, run, summary["highest_verified_pass"])
        print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
