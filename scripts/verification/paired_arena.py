"""Verify archived inputs and execute the frozen Phase 23 matrix."""
from __future__ import annotations

import argparse
import json
import math
import statistics as py_statistics
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

import blueprint_export as archive
import verify as v

ROOT = v.ROOT
QUALIFICATION = ROOT / "target/verification/m15/qualification"
PROTOCOL = ROOT / "docs/decisions/paired-arena-v1.json"
DEFAULT_OUT = ROOT / "target/verification/m16"


def read(path):
    return json.loads(path.read_text(encoding="utf-8"))


def publish(path, value):
    """Publish immutable evidence, accepting a byte-identical prior receipt."""
    data = (json.dumps(value, sort_keys=True, indent=2) + "\n").encode()
    if path.exists():
        if path.read_bytes() != data:
            raise RuntimeError(f"immutable receipt differs: {path}")
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as stream:
        temporary = Path(stream.name)
        stream.write(data)
        stream.flush()
    try:
        # Windows rename will reject an existing destination; hard link provides
        # the same no-clobber publication semantics on both qualified platforms.
        path.hardlink_to(temporary)
    finally:
        temporary.unlink()


def archive_path(value):
    # Phase 22 receipts were produced on Windows. Locate the same immutable
    # artifacts in the current repository on native Linux as well.
    parts = value.replace("\\", "/").split("/")
    index = parts.index("target")
    return ROOT.joinpath(*parts[index:])


def relative(path):
    return path.relative_to(ROOT).as_posix()


def checked_file(value, expected_hash, size=None):
    path = archive_path(value)
    v.require_matching(v.sha256(path), expected_hash, str(path))
    if size is not None:
        v.require_matching(path.stat().st_size, size, str(path) + " size")
    return path


def invoke(exe, arguments):
    return json.loads(subprocess.check_output([str(exe), *map(str, arguments)], cwd=ROOT))


def verify_inputs(exe, out):
    inventory = read(QUALIFICATION / "source-inventory.json")
    blueprints = read(QUALIFICATION / "blueprint-inventory.json")
    v.require_matching(len(inventory), 13, "source count")
    v.require_matching(len(blueprints), 20, "blueprint count")
    sources = {}
    for item in inventory:
        source = checked_file(item["source"], item["sha256"], item["bytes"])
        manifest = checked_file(item["manifest"], item["manifest_sha256"])
        generation = read(manifest)
        for key, expected in {
            "next_pass": item["committed_pass"],
            "generation": item["generation"],
            "validation": "sealed",
        }.items():
            v.require_matching(generation[key], expected, f"{item['label']} {key}")
        v.require_matching(generation["trainer"]["learning_fingerprint"],
                           item["variant_fingerprint"], "learning fingerprint")
        v.require_matching(generation["namespace"]["buckets"][1:], item["buckets"],
                           "bucket configuration")
        with source.open("rb") as stream:
            stream.seek(-32, 2)
            v.require_matching(stream.read(32).hex(), item["source_digest"],
                               "source trailer")
        for duplicate in item.get("duplicate_sources", []):
            checked_file(duplicate, item["sha256"], item["bytes"])
        model = archive_path(item["model"])
        if item["label"] in sources:
            raise RuntimeError("duplicate source label")
        sources[item["label"]] = {
            **item, "source": relative(source), "manifest": relative(manifest),
            "model": relative(model),
            "model_sha256": v.sha256(model),
        }
    policies = {}
    for item in blueprints:
        label = item["label"]
        source = sources[item["source"]]
        path = checked_file(item["path"], item["sha256"], item["bytes"])
        inspection = invoke(exe, ["inspect", "--blueprint", path])
        metadata = inspection["metadata"]
        v.require_matching(metadata, item["export"]["metadata"], label + " metadata")
        v.require_matching(inspection["digest"], item["export"]["digest"], label + " digest")
        v.require_matching(inspection["digest"], item["repeat"]["digest"], label + " repeated digest")
        for key, expected in {
            "variant": source["variant"], "encoding": item["encoding"],
            "generation": str(source["generation"]), "buckets": source["buckets"],
            "variant_fingerprint": source["variant_fingerprint"],
            "namespace": "exact-public-path-v1", "seat_order": "BTN-SB-BB-UTG-HJ-CO",
            "fallback": "uniform-unseen-and-undefined-v1",
        }.items():
            v.require_matching(metadata[key], expected, label + " " + key)
        v.require_matching(metadata["source"]["source_boundary"], source["committed_pass"],
                           label + " source boundary")
        v.require_matching(metadata["source"]["identity"]["seed"], source["seed"],
                           label + " training seed")
        audit = invoke(exe, ["audit", "--source", ROOT / source["source"], "--blueprint", path])
        for key, expected in {
            "digest": inspection["digest"], "source_digest": source["source_digest"],
            "rows": metadata["source"]["rows"], "encoding": item["encoding"],
            "file_bytes": item["bytes"], "index_bytes": inspection["index_bytes"],
        }.items():
            v.require_matching(audit[key], expected, label + " audited " + key)
        # Compare all deterministic support and strategy-error fields to Phase 22.
        v.require_matching(audit["streets"], item["audit"]["streets"], label + " street audits")
        v.require_matching(audit["max_absolute_error"], item["audit"]["max_absolute_error"],
                           label + " max absolute error")
        if label in policies:
            raise RuntimeError("duplicate blueprint label")
        policies[label] = dict(path=relative(path), digest=inspection["digest"],
                               sha256=item["sha256"], model=source["model"],
                               model_sha256=source["model_sha256"],
                               metadata=metadata, audit=audit)
        print(f"verified {label}: {audit['rows']} rows", flush=True)
    v.require_matching(sorted(sources), sorted({item["source"] for item in blueprints}),
                       "all sources represented")
    corpus = QUALIFICATION / "corpus.json"
    v.require_matching(v.sha256(corpus), archive.CORPUS_SHA256, "frozen corpus SHA-256")
    v.require_matching(len(read(corpus)), 1303, "frozen corpus query count")
    rules = ROOT / "configs/rules/sixmax-v1.toml"
    receipt = dict(version="paired-arena-inputs-v1", sources=sources, policies=policies,
                   corpus=relative(corpus), corpus_sha256=archive.CORPUS_SHA256,
                   rules=relative(rules), rules_sha256=v.sha256(rules),
                   archive_receipts={name: v.sha256(QUALIFICATION / name) for name in (
                       "source-inventory.json", "blueprint-inventory.json",
                       "compression-pairs.json", "coverage.json", "matched-coverage.json")},
                   protocol_sha256=v.sha256(PROTOCOL))
    publish(out / "inputs.json", receipt)
    return receipt


def sampled_command(exe, arguments, directory, label):
    directory.mkdir(parents=True, exist_ok=True)
    name = f"{label}-{time.time_ns()}"
    command = [str(exe), *map(str, arguments)]
    start = time.monotonic()
    print(f"{label}: {arguments[0]}", flush=True)
    result, memory = v.run_with_memory_sample(command, ROOT, None)
    (directory / (name + ".log")).write_bytes(result.stdout)
    receipt = dict(command=command, elapsed_seconds=time.monotonic() - start,
                   exit=result.returncode, process_memory=memory)
    publish(directory / (name + ".json"), receipt)
    if result.returncode:
        raise RuntimeError(result.stdout.decode(errors="replace")[-2000:])
    if memory["sampled_peak_working_set_bytes"] <= 0:
        raise RuntimeError("peak working set sampler unavailable; resource admission remains open")
    if memory["sampled_peak_working_set_bytes"] > 512 * (1 << 20):
        raise RuntimeError("arena sampled working set exceeded 512 MiB at completed batch")
    return json.loads(result.stdout), receipt


def disk_gate(out, groups, completed=0, bytes_per_group=2 * (1 << 20)):
    free = shutil.disk_usage(out).free
    forecast = max(0, groups - completed) * bytes_per_group
    required = 50 * (1 << 30) + forecast + 64 * (1 << 20)
    if free < required:
        raise RuntimeError(f"disk admission blocked: {free} free, {required} required")
    return dict(free_bytes=free, required_free_bytes=required,
                projected_group_record_bytes=forecast, conservative_bytes_per_group=bytes_per_group)


def group_files(directory):
    return sorted((directory / "groups").glob("group-*.json"))


def admit_primary(out, directory, report):
    pilot = report["pilot_admission"]
    if len(group_files(directory)) != 256 or pilot["pilot_groups"] != 256:
        raise RuntimeError("pilot admission requires all 256 complete groups")
    measurements = [read(path) for path in directory.glob("performance-*.json")]
    measured_groups = sum(item["performance"]["new_groups"] for item in measurements)
    if measured_groups <= 0:
        raise RuntimeError("pilot performance measurements unavailable")
    measured_elapsed = sum(item["performance"]["elapsed_seconds"] for item in measurements)
    peak = max(item["measurement"]["process_memory"]["sampled_peak_working_set_bytes"]
               for item in measurements)
    if not 0 < peak <= 512 * (1 << 20):
        raise RuntimeError("pilot working set outside admission limits")
    maximum_record = max(path.stat().st_size for path in group_files(directory))
    disk = disk_gate(out, pilot["admitted_groups"],
                     bytes_per_group=max(2 * maximum_record, 2 * (1 << 20)))
    publish(out / "primary-admission.json", dict(
        protocol_hash=report["protocol_hash"], pilot_study="primary-pilot",
        pilot_study_hash=report["study_hash"], admitted=True,
        admitted_groups=pilot["admitted_groups"], pilot=pilot,
        projected_elapsed_seconds=measured_elapsed / measured_groups * pilot["admitted_groups"],
        measured_pilot_groups=measured_groups,
        projected_peak_working_set_bytes=peak, disk_admission=disk,
        pilot_max_group_bytes=maximum_record))


def run_matrix(exe, out, requested):
    protocol = read(PROTOCOL)
    inputs = out / "inputs.json"
    if not inputs.is_file():
        raise FileNotFoundError("verify-inputs must complete before paired studies")
    frozen_inputs = read(inputs)
    v.require_matching(v.sha256(PROTOCOL), frozen_inputs["protocol_sha256"],
                       "protocol frozen in archive verification receipt")
    v.require_matching(v.sha256(ROOT / frozen_inputs["corpus"]), frozen_inputs["corpus_sha256"],
                       "original frozen Phase 22 corpus")
    v.require_matching(v.sha256(ROOT / frozen_inputs["rules"]), frozen_inputs["rules_sha256"],
                       "frozen rules")
    model_receipts = {(policy["model"], policy["model_sha256"])
                      for policy in frozen_inputs["policies"].values()}
    for path, digest in sorted(model_receipts):
        v.require_matching(v.sha256(ROOT / path), digest, "frozen card model manifest")
    available = {study["id"]: study for study in protocol["studies"]}
    chosen = set(requested or available)
    if not chosen <= available.keys():
        raise RuntimeError("requested study absent from protocol")
    if "primary" in chosen:
        chosen.add("primary-pilot")
    admission = out / "primary-admission.json"
    progression = out / "progression/inputs.json"
    attempts = out / "attempts"
    attempts.mkdir(exist_ok=True)
    failures = {}
    primary_pilot = out / "primary-pilot"
    # Freeze diagnostic corpus/probes from candidate-independent deals before
    # opening any held-out result. Archive their full outputs separately.
    probe_path = out / "primary-probes.json"
    if not probe_path.exists():
        probe_args = ["--protocol", PROTOCOL, "--inputs", inputs, "--study", "primary-pilot",
                      "--out", primary_pilot]
        result, _ = sampled_command(exe, ["paired-probes", *probe_args], attempts, "probes")
        publish(probe_path, result)
    for study in protocol["studies"]:
        label = study["id"]
        if label not in chosen:
            continue
        directory = out / label
        directory.mkdir(exist_ok=True)
        args = ["--protocol", PROTOCOL, "--inputs", inputs, "--study", label, "--out", directory]
        try:
            if label.startswith("progression-") or label.startswith("calibration-"):
                args += ["--progression-inputs", progression]
            if label == "primary":
                args += ["--admission", admission]
            if label == "attacker-challenge":
                fit = directory / "attacker-fit.json"
                if not fit.exists():
                    sampled_command(exe, ["paired-fit-attacker", *args], attempts, "attacker-fit")
                args += ["--attacker", fit]
            validation, _ = sampled_command(exe, ["paired-validate", *args], attempts, label + "-validate")
            groups = validation["groups"]
            if groups is None:
                raise RuntimeError("sample admission remains open")
            publish(directory / "validation.json", validation)
            summary_path = directory / "analysis.json"
            if summary_path.exists():
                if label == "primary-pilot" and not admission.exists():
                    admit_primary(out, directory, read(summary_path))
                continue
            # Admit bounded batches so an observed resource failure stops at a
            # complete group boundary. A restart validates all committed IDs.
            while len(group_files(directory)) < groups:
                completed = len(group_files(directory))
                disk = disk_gate(out, groups, completed)
                next_stop = min(groups, completed + 256)
                performance, memory = sampled_command(
                    exe, ["paired-resume", *args, "--stop-after", next_stop], attempts,
                    label + "-groups")
                publish(directory / f"performance-{next_stop:05}.json",
                        dict(performance=performance, measurement=memory, disk_admission=disk))
                if performance["committed_groups"] != next_stop:
                    raise RuntimeError("runner committed unexpected group count")
            report, _ = sampled_command(exe, ["paired-analyze", *args], attempts, label + "-analysis")
            publish(summary_path, report)
            if label == "primary-pilot" and not admission.exists():
                admit_primary(out, directory, report)
        except (OSError, RuntimeError, ValueError) as error:
            failures[label] = str(error)
            print(f"{label}: open: {error}", flush=True)
    if failures:
        publish(out / f"open-{time.time_ns()}.json", failures)
        raise RuntimeError(f"{len(failures)} study comparisons remain open")


def verify_pilot(report, directory):
    from paired_statistics import load_group_utilities

    groups = load_group_utilities(directory / "groups", report["study_hash"], 1)
    if len(groups) != 256:
        raise RuntimeError("pilot verifier requires all 256 groups")
    differences = [(sum(group["candidate"]) - sum(group["incumbent"])) / 600
                   for group in groups]
    sample_sd = py_statistics.stdev(differences)
    requested = math.ceil((1.96 * sample_sd / 0.010) ** 2)
    admitted = min(8192, max(1024, requested))
    pilot = report["pilot_admission"]
    v.require_matching(pilot["required_groups"], requested, "independent pilot sample requirement")
    v.require_matching(pilot["admitted_groups"], admitted, "independent pilot admission")
    if not math.isclose(pilot["pilot_group_sd_bb_per_hand"], sample_sd,
                        rel_tol=1e-12, abs_tol=1e-12):
        raise RuntimeError("pilot SD differs from independent Python calculation")
    return dict(status="pass", groups=len(groups), required_groups=requested,
                admitted_groups=admitted)


def verify_results(out):
    protocol = read(PROTOCOL)
    probe_path = out / "primary-probes.json"
    probes = read(probe_path) if probe_path.is_file() else {}
    receipts = read(out / "inputs.json")
    results = {}
    failures = {}
    for study in protocol["studies"]:
        label = study["id"]
        directory = out / label
        analysis_path = directory / "analysis.json"
        if not analysis_path.is_file():
            results[label] = dict(status="open", committed_groups=len(group_files(directory)))
            continue
        report = read(analysis_path)
        if label == "primary-pilot":
            try:
                verification = verify_pilot(report, directory)
                publish(directory / "python-verification.json", verification)
                results[label] = dict(status="pilot", admission=report["pilot_admission"],
                                      independent_verification=verification)
            except (OSError, RuntimeError, ValueError) as error:
                failures[label] = str(error)
                results[label] = dict(status="verification-open")
            continue
        verification_path = directory / "python-verification.json"
        try:
            verifier = ROOT / "scripts/verification/paired_statistics.py"
            output = subprocess.check_output(
                [sys.executable, str(verifier), "--report", str(analysis_path),
                 "--groups", str(directory / "groups")], cwd=ROOT, stderr=subprocess.STDOUT)
            publish(verification_path, json.loads(output))
        except (OSError, subprocess.CalledProcessError, RuntimeError, ValueError) as error:
            failures[label] = str(error)
            results[label] = dict(status="verification-open")
            continue
        statistics = report["statistics"]
        coverage = report["coverage"]
        result = dict(status="complete", statistical_verdict=statistics["superiority"],
                      statistics=statistics, actual_coverage_gate=coverage["actual_gate"],
                      independent_verification=read(verification_path),
                      promoted=False)
        if label == "primary":
            result["shared_corpus_coverage_gate"] = probes.get("combined_matched_gate")
            result["promoted"] = (statistics["superiority"] == "supported_improvement"
                                  and coverage["actual_gate"]
                                  and probes.get("combined_matched_gate", False))
        if label.startswith("compression-"):
            candidate = receipts["policies"][study["candidate"]]["audit"]
            incumbent = receipts["policies"][study["incumbent"]]["audit"]
            result["compression"] = dict(
                statistical_gate=statistics["noninferiority_statistical_gate"],
                resource_benefit_bytes=incumbent["file_bytes"] - candidate["file_bytes"],
                support_review=candidate["streets"],
                experimental=True)
        validation_path = directory / "validation.json"
        if validation_path.is_file():
            result["resource_reservation"] = read(validation_path)
        performance = [read(path) for path in directory.glob("performance-*.json")]
        if performance:
            elapsed = sum(item["performance"]["elapsed_seconds"] for item in performance)
            groups = sum(item["performance"]["new_groups"] for item in performance)
            result["performance"] = dict(
                measured_groups=groups, measured_hands=12 * groups, elapsed_seconds=elapsed,
                hands_per_second=12 * groups / elapsed, groups_per_second=groups / elapsed,
                peak_working_set_bytes=max(item["measurement"]["process_memory"]
                                           ["sampled_peak_working_set_bytes"] for item in performance))
        results[label] = result
    attempts = [read(path) for path in (out / "attempts").glob("*.json")]
    peaks = [entry["process_memory"]["sampled_peak_working_set_bytes"] for entry in attempts
             if "process_memory" in entry]
    group_bytes = sum(path.stat().st_size for study in protocol["studies"]
                      for path in group_files(out / study["id"]))
    summary = dict(
        results=results, verification_failures=failures,
        resources=dict(raw_group_bytes=group_bytes,
                       evidence_bytes=sum(path.stat().st_size for path in out.rglob("*")
                                          if path.is_file()),
                       sampled_peak_working_set_bytes=max(peaks, default=None),
                       attempt_elapsed_seconds=sum(entry.get("elapsed_seconds", 0) for entry in attempts),
                       free_disk_bytes=shutil.disk_usage(out).free))
    destination = out / f"results-{time.time_ns()}.json"
    publish(destination, summary)
    print(destination, flush=True)
    if failures:
        raise RuntimeError(f"{len(failures)} independent statistical checks remain open")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["verify-inputs", "run", "verify-results"])
    parser.add_argument("--exe", type=Path)
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument("--study", action="append")
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    if args.command == "verify-results":
        verify_results(args.out.resolve())
    else:
        if args.exe is None:
            parser.error("--exe required for archive verification and study execution")
        if args.command == "verify-inputs":
            verify_inputs(args.exe.resolve(), args.out.resolve())
        else:
            run_matrix(args.exe.resolve(), args.out.resolve(), args.study)


if __name__ == "__main__":
    main()
