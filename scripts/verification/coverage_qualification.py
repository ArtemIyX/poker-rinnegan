"""Milestone 16.5 frozen progression execution and persistent qualification stages."""
from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

import paired_arena as paired
import verify as v

ROOT = v.ROOT
BASE_PROTOCOL = ROOT / "docs/decisions/paired-arena-v1.json"
BASE_INPUTS = ROOT / "target/verification/m16/inputs.json"
BASE_OUT = BASE_INPUTS.parent
PROTOCOL = ROOT / "docs/decisions/coverage-progression-v1.json"
DEFAULT_OUT = ROOT / "target/verification/m16-5"
ARENA_LIMIT = 512 << 20


def claim_boundary(primary, probes, diagnostics):
    """Retain the archived primary's frozen promotion decision.

    Supplemental coverage and progression are descriptive. Neither supplies
    the matched-corpus gate or the actual-play gate of the frozen primary.
    """
    gates = {
        "statistical_gate": primary["statistics"]["superiority"] == "supported_improvement",
        "actual_coverage_gate": primary["coverage"]["actual_gate"] is True,
        "shared_corpus_coverage_gate": probes["combined_matched_gate"] is True,
    }
    return {
        **gates,
        "promoted": all(gates.values()),
        "diagnostics": diagnostics,
        "diagnostics_can_change_primary_promotion": False,
        "compression_promotion_unchanged": True,
    }


def contract():
    frozen = paired.read(PROTOCOL)
    v.require_matching(v.sha256(BASE_PROTOCOL), frozen["phase23"]["sha256"],
                       "preserved Phase 23 protocol")
    v.require_matching(v.sha256(ROOT / "docs/decisions/paired-arena-v1.md"),
                       frozen["phase23"]["decision_sha256"], "preserved Phase 23 decision")
    v.require_matching(frozen["gates"]["diagnostics_can_override"], False,
                       "diagnostic claim boundary")
    return frozen


def verify_claim_boundary(out):
    frozen = contract()
    primary = paired.read(BASE_OUT / "primary/analysis.json")
    probes = paired.read(BASE_OUT / "primary-probes.json")
    # Exercise even a hypothetical completely covered supplemental corpus.
    result = claim_boundary(primary, probes, {"hypothetical_exact_fraction": 1.0})
    archived = paired.read(BASE_OUT / "results-1797927070456027500.json")["results"]
    v.require_matching(result["promoted"], archived["primary"]["promoted"],
                       "preserved primary promotion decision")
    v.require_matching(result["promoted"], False, "primary remains unpromoted")
    for variant in ("r1", "r2", "r3"):
        compression = archived[f"compression-{variant}"]
        v.require_matching(compression["promoted"], False, f"{variant} compression promotion")
        v.require_matching(compression["compression"]["experimental"], True,
                           f"{variant} compression remains experimental")
        v.require_matching(compression["compression"]["statistical_gate"], False,
                           f"{variant} compression statistical gate")
    result["diagnostics"] = {"status": "descriptive"}
    result["defaults"] = frozen["defaults"]
    result["contract_sha256"] = v.sha256(PROTOCOL)
    result["primary_analysis_sha256"] = v.sha256(BASE_OUT / "primary/analysis.json")
    result["primary_probes_sha256"] = v.sha256(BASE_OUT / "primary-probes.json")
    paired.publish(out / "claim-boundary.json", result)
    return result


def frozen_studies(protocol):
    studies = [
        study for study in protocol["studies"]
        if study["id"].startswith(("progression-", "calibration-"))
    ]
    if len(studies) != 10 or len({study["id"] for study in studies}) != 10:
        raise RuntimeError("expected ten original progression studies")
    if any(study["groups"] != 128 for study in studies):
        raise RuntimeError("progression study group count differs from frozen protocol")
    return studies


def run_progression(exe, out, progression_inputs):
    """Execute only the ten original progression study IDs under Phase 23 inputs."""
    out.mkdir(parents=True, exist_ok=True)
    frozen = contract()
    inputs = paired.read(BASE_INPUTS)
    frozen_hash = v.sha256(BASE_PROTOCOL)
    v.require_matching(inputs["protocol_sha256"], frozen_hash, "Phase 23 protocol")
    v.require_matching(v.sha256(ROOT / inputs["corpus"]), inputs["corpus_sha256"],
                       "Phase 22 corpus")
    v.require_matching(v.sha256(ROOT / inputs["rules"]), inputs["rules_sha256"],
                       "Phase 23 rules")
    recovered = paired.read(progression_inputs)
    v.require_matching(recovered["protocol_sha256"], frozen_hash,
                       "recovered policy protocol")
    policies = recovered["policies"]
    results = {}
    studies = frozen_studies(paired.read(BASE_PROTOCOL))
    v.require_matching([study["id"] for study in studies], frozen["progression"]["study_ids"],
                       "frozen progression study IDs")
    v.require_matching(sorted(set(policies) - {study["incumbent"] for study in studies}),
                       [], "unexpected recovered policies")
    for study in studies:
        label = study["id"]
        directory = out / label
        directory.mkdir(exist_ok=True)
        args = ["--protocol", BASE_PROTOCOL, "--inputs", BASE_INPUTS,
                "--study", label, "--out", directory,
                "--progression-inputs", progression_inputs]
        available = study["incumbent"] in policies
        if not available:
            results[label] = {"status": "open", "reason": "recovery not admitted",
                              "committed_groups": len(paired.group_files(directory))}
            continue
        try:
            binding = {
                "study": study,
                "phase23_protocol_sha256": frozen_hash,
                "phase23_inputs_sha256": v.sha256(BASE_INPUTS),
                "recovered_policy": policies[study["incumbent"]],
            }
            paired.publish(directory / "inputs.json", binding)
            validation, _ = paired.sampled_command(
                exe, ["paired-validate", *args], out / "attempts", label + "-validate")
            v.require_matching(validation["groups"], 128, "frozen study groups")
            paired.publish(directory / "validation.json", validation)
            completed = len(paired.group_files(directory))
            if completed > study["groups"]:
                raise RuntimeError("excess groups in frozen study")
            if completed < study["groups"]:
                disk = paired.disk_gate(out, study["groups"], completed)
                performance, memory = paired.sampled_command(
                    exe, ["paired-resume", *args, "--stop-after", 128],
                    out / "attempts", label + "-groups")
                v.require_matching(performance["committed_groups"], 128, "progression group count")
                paired.publish(directory / f"performance-{completed:05}-00128.json",
                               dict(performance=performance, measurement=memory, disk_admission=disk))
            report, _ = paired.sampled_command(
                exe, ["paired-analyze", *args], out / "attempts", label + "-analysis")
            paired.publish(directory / "analysis.json", report)
            v.require_matching(len(paired.group_files(directory)), 128, "complete progression groups")
            verification = subprocess.check_output(
                [sys.executable, str(ROOT / "scripts/verification/paired_statistics.py"),
                 "--report", str(directory / "analysis.json"),
                 "--groups", str(directory / "groups")], cwd=ROOT, stderr=subprocess.STDOUT)
            paired.publish(directory / "python-verification.json", json.loads(verification))
            results[label] = {"status": "complete", "committed_groups": 128,
                              "statistics": report["statistics"], "promoted": False}
        except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as error:
            results[label] = {"status": "open", "reason": str(error),
                              "committed_groups": len(paired.group_files(directory))}
    total = sum(result["committed_groups"] for result in results.values())
    if total > frozen["progression"]["maximum_groups"]:
        raise RuntimeError("progression workload exceeds frozen maximum")
    summary = {"protocol_sha256": frozen_hash,
               "recovered_inputs_sha256": v.sha256(progression_inputs),
               "results": results, "groups": total, "hands": total * 12,
               "status": "complete" if all(r["status"] == "complete" for r in results.values()) else "open"}
    paired.publish(out / f"summary-{time.time_ns()}.json", summary)
    print(json.dumps(summary), flush=True)
    return summary


def host_resources(path):
    usage = shutil.disk_usage(path)
    result = {"free_disk_bytes": usage.free, "disk_capacity_bytes": usage.total,
              "logical_cpus": os.cpu_count()}
    if os.name == "nt":
        import ctypes
        class MemoryStatus(ctypes.Structure):
            _fields_ = [("length", ctypes.c_uint32), ("load", ctypes.c_uint32),
                        *[(name, ctypes.c_uint64) for name in (
                            "total_phys", "avail_phys", "total_page", "avail_page",
                            "total_virtual", "avail_virtual", "avail_extended")]]
        memory = MemoryStatus()
        memory.length = ctypes.sizeof(memory)
        if ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(memory)):
            result.update(physical_total_bytes=memory.total_phys,
                          physical_available_bytes=memory.avail_phys)
    else:
        entries = {}
        for line in Path("/proc/meminfo").read_text().splitlines():
            key, _, value = line.partition(":")
            if key in {"MemTotal", "MemAvailable"}:
                entries[key] = int(value.split()[0]) * 1024
        result.update(physical_total_bytes=entries.get("MemTotal"),
                      physical_available_bytes=entries.get("MemAvailable"))
    return result


def verification_scripts():
    return {path.name: v.sha256(path) for path in sorted(
        (ROOT / "scripts/verification").glob("*.py"))}


def _lock_file(path):
    """Nonblocking process lock automatically released when the process exits."""
    handle = path.open("a+b")
    try:
        if path.stat().st_size == 0:
            handle.write(b"\0")
            handle.flush()
        handle.seek(0)
        if os.name == "nt":
            import msvcrt
            msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        handle.close()
        raise RuntimeError(f"qualification already running: {path}") from None
    return handle


def run_stage(out, stage, command):
    """Persist a stage intent, logs and immutable completion receipt."""
    out.mkdir(parents=True, exist_ok=True)
    request = {
        "command": command, "cwd": str(ROOT),
        "workspace_sha256": v.source_digest(ROOT),
        "verification_scripts": verification_scripts(),
        "protocol_sha256": v.sha256(PROTOCOL),
    }
    with _lock_file(out / "qualification.lock"):
        stage_dir = out / stage
        stage_dir.mkdir(exist_ok=True)
        paired.publish(stage_dir / "request.json", request)
        complete = stage_dir / "complete.json"
        if complete.exists():
            receipt = paired.read(complete)
            v.require_matching(receipt["request_sha256"],
                               v.sha256(stage_dir / "request.json"), "stage request")
            v.require_matching(v.sha256(stage_dir / receipt["log"]),
                               receipt["log_sha256"], "completed stage log")
            return receipt
        name = f"attempt-{time.time_ns()}"
        log = stage_dir / (name + ".log")
        started = time.monotonic()
        before = host_resources(out)
        started_at = datetime.now(timezone.utc).isoformat()
        with log.open("xb") as stream:
            result = subprocess.run(command, cwd=ROOT, stdout=stream, stderr=subprocess.STDOUT)
        receipt = {"request_sha256": v.sha256(stage_dir / "request.json"),
                   "started_at_utc": started_at, "elapsed_seconds": time.monotonic() - started,
                   "exit": result.returncode, "log": log.name, "log_sha256": v.sha256(log),
                   "resources_before": before, "resources_after": host_resources(out)}
        paired.publish(stage_dir / (name + ".json"), receipt)
        if result.returncode == 0:
            v.require_matching(v.source_digest(ROOT), request["workspace_sha256"],
                               "stage workspace source")
            v.require_matching(verification_scripts(),
                               request["verification_scripts"], "stage verification scripts")
            v.require_matching(v.sha256(PROTOCOL), request["protocol_sha256"],
                               "stage protocol")
            paired.publish(complete, receipt)
        return receipt


def launch_stage(out, stage, command):
    """Start a persistent background process outside the command-wrapper lifetime."""
    out.mkdir(parents=True, exist_ok=True)
    log = out / f"launch-{stage}-{time.time_ns()}.log"
    arguments = [sys.executable, str(Path(__file__).resolve()), "--out", str(out),
                 "run-stage", "--stage", stage, "--", *command]
    options = ({"creationflags": subprocess.DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP}
               if os.name == "nt" else {"start_new_session": True})
    with log.open("xb") as stream:
        process = subprocess.Popen(arguments, cwd=ROOT, stdin=subprocess.DEVNULL,
                                   stdout=stream, stderr=subprocess.STDOUT, close_fds=True, **options)
    receipt = {"pid": process.pid, "stage": stage, "log": log.name, "command": command}
    paired.publish(out / f"launch-{stage}-{process.pid}-{time.time_ns()}.json", receipt)
    print(json.dumps(receipt), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    commands = parser.add_subparsers(dest="action", required=True)
    progression = commands.add_parser("progression")
    progression.add_argument("--arena", type=Path, required=True)
    progression.add_argument("--progression-inputs", type=Path, required=True)
    commands.add_parser("claim-boundary")
    commands.add_parser("host-resources")
    for action in ("run-stage", "launch-stage"):
        command = commands.add_parser(action)
        command.add_argument("--stage", required=True)
        command.add_argument("argv", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    out = args.out.resolve()
    if args.action == "progression":
        result = run_progression(args.arena.resolve(), out / "comparisons",
                                 args.progression_inputs.resolve())
        if result["status"] != "complete":
            raise SystemExit(1)
    elif args.action == "claim-boundary":
        verify_claim_boundary(out)
    elif args.action == "host-resources":
        out.mkdir(parents=True, exist_ok=True)
        resources = host_resources(out)
        paired.publish(out / f"host-resources-{time.time_ns()}.json", resources)
        print(json.dumps(resources), flush=True)
    else:
        if not args.stage or Path(args.stage).name != args.stage or args.stage in {".", ".."}:
            parser.error("stage must be a single directory name")
        command = args.argv[1:] if args.argv[:1] == ["--"] else args.argv
        if not command:
            parser.error("stage requires an argv after --")
        if args.action == "launch-stage":
            launch_stage(out, args.stage, command)
        else:
            result = run_stage(out, args.stage, command)
            print(json.dumps(result), flush=True)
            raise SystemExit(result["exit"])


if __name__ == "__main__":
    main()
