"""Run the immutable Milestone 18 diagnostic, one arena blueprint at a time."""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

import coverage_efficiency as efficiency
from coverage_qualification import _lock_file
from job_launcher import run_job
from paired_arena import publish, read
import verify as v

ROOT = v.ROOT
PROTOCOL = ROOT / "docs/decisions/public-branch-occupancy-v1.json"
STATS = Path(__file__).with_name("branch_occupancy.py")
MIB = 1 << 20
DRIVER_RESERVE = 64 * MIB
# Budget all three snapshot replays, complete shard staging, an interrupted
# set and both generated corpora, plus a separate 2 GiB allocation for
# SQLite's capped sort database and temporary runs. Reserve conservatively;
# the observed evidence size is measured independently.
SPILL_RESERVE = 10 << 30
BATCHES = ("discovery", "holdout1", "holdout2")


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def check_sha(path, expected):
    require(v.sha256(path) == expected, f"source SHA-256 mismatch: {path}")
    return expected


def output_inventory(paths):
    result = {}
    for path in paths:
        files = sorted(path.rglob("*")) if path.is_dir() else [path]
        require(path.exists(), f"missing stage output: {path}")
        for file in files:
            if file.is_file():
                result[str(file)] = {"bytes": file.stat().st_size, "sha256": v.sha256(file)}
    return result


def build_binding(arena, revision, protocol):
    status = json.loads(subprocess.check_output(
        ["grit", "status", "--json"], cwd=ROOT, text=True))
    require(status["branch"] == "P-18" and status["head"] == revision
            and not status["staged"] and not status["unstaged"],
            "study requires the committed P-18 build revision and clean tracked workspace")
    files = [ROOT / name for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml",
                                      "Dockerfile", ".dockerignore")]
    for directory in ("crates", "configs", "scripts/verification"):
        files.extend(path for path in (ROOT / directory).rglob("*")
                     if path.is_file() and not {"target", ".git", "__pycache__"}
                     .intersection(path.relative_to(ROOT).parts))
    files.append(protocol)
    return {
        "revision": revision,
        "arena": str(arena),
        "arena_sha256": v.sha256(arena),
        "workspace_sha256": v.source_digest(ROOT),
        "protocol_sha256": v.sha256(protocol),
        "workspace_files_sha256": {str(path.relative_to(ROOT)).replace("\\", "/"): v.sha256(path)
                                   for path in sorted(set(files))},
        "rustc": subprocess.check_output(["rustc", "-Vv"], cwd=ROOT, text=True).strip(),
        "cargo": subprocess.check_output(["cargo", "-V"], cwd=ROOT, text=True).strip(),
        "python": sys.version,
    }


def admission(out, resources, reserve=SPILL_RESERVE):
    free = shutil.disk_usage(out).free
    floor = resources["free_disk_floor_bytes"]
    require(free >= floor + reserve,
            f"free disk {free} below floor {floor} plus forecast {reserve}")
    cap = resources["arena_aggregate_bytes"]
    require(cap > DRIVER_RESERVE and cap == 512 * MIB, "arena aggregate limit differs")
    own_peak = v.peak_working_set(os.getpid())
    require(0 < own_peak <= DRIVER_RESERVE, f"study orchestration working set {own_peak} exceeds reserve")
    return {"free_bytes": free, "floor_bytes": floor, "spill_staging_reserve_bytes": reserve,
            "aggregate_cap_bytes": cap, "driver_reserve_bytes": DRIVER_RESERVE,
            "driver_peak_working_set_bytes": own_peak, "job_commit_cap_bytes": cap - DRIVER_RESERVE}


class Driver:
    def __init__(self, out, arena, revision, protocol=PROTOCOL):
        self.out = out
        self.arena = arena
        self.protocol = protocol
        self.settings = read(protocol)
        self.binding = build_binding(arena, revision, protocol)
        self.resources = self.settings["resources"]
        self.commands = out / "commands"
        self.commands.mkdir(exist_ok=True)
        publish(out / "study-manifest.json", self.binding)

    def verify_build(self):
        require(v.sha256(self.arena) == self.binding["arena_sha256"]
                and v.sha256(self.protocol) == self.binding["protocol_sha256"],
                "study executable or protocol changed")
        for relative, expected in self.binding["workspace_files_sha256"].items():
            check_sha(ROOT / relative, expected)

    def command(self, label, args, outputs=(), *, resume=False, inputs=()):
        """Bind complete outputs; retain interrupted attempts for inspection."""
        argv = [str(arg) for arg in args]
        outputs = list(outputs)
        inputs = list(inputs)
        require(v.sha256(self.arena) == self.binding["arena_sha256"]
                and v.sha256(self.protocol) == self.binding["protocol_sha256"],
                "study executable or protocol changed before command")
        request = {"argv": argv, "build": self.binding["workspace_sha256"],
                   "protocol_sha256": self.binding["protocol_sha256"],
                   "inputs": output_inventory(inputs)}
        complete = self.commands / f"{label}-complete.json"
        if complete.exists():
            receipt = read(complete)
            require(receipt["request"] == request, f"changed resume inputs: {label}")
            require(receipt["outputs"] == output_inventory(outputs), f"changed stage outputs: {label}")
            check_sha(self.out / receipt["log"], receipt["log_sha256"])
            data = {"reused": True, "receipt": receipt}
            publish(self.commands / f"{label}-resume-{time.time_ns()}.json", data)
            return self.out / receipt["log"], receipt
        # The request is immutable even if a command exited partway. Diagnostics
        # alone may keep its completed atomic shard files for exact-input resume.
        publish(self.commands / f"{label}-request.json", request)
        attempt = self.commands / f"{label}-{time.time_ns()}"
        attempt.mkdir()
        if not resume:
            for index, path in enumerate(outputs):
                if path.exists():
                    path.rename(attempt / f"retained-partial-{index}")
        gate = admission(self.out, self.resources)
        publish(attempt / "admission.json", gate)
        publish(attempt / "request.json", request)
        log = attempt / "command.log"
        print(label + ": " + " ".join(argv), flush=True)
        measurement = run_job(argv, ROOT, dict(os.environ, PYTHONDONTWRITEBYTECODE="1",
                              TEMP=str(attempt), TMP=str(attempt), TMPDIR=str(attempt)),
                              log, gate["job_commit_cap_bytes"], sample_working_set=True)
        publish(attempt / "measurement.json", measurement)
        require(measurement["exit"] == 0 and not measurement["launch_error"],
                f"{label} exited unsuccessfully; retained {attempt}")
        require(os.name == "nt" and measurement["job_verified"]
                and measurement["job_limit_bytes"] == gate["job_commit_cap_bytes"]
                and 0 < measurement["peak_job_memory_bytes"] <= gate["job_commit_cap_bytes"]
                and 0 < measurement["sampled_peak_job_working_set_bytes"],
                f"{label}: uncertified memory measurements")
        gate_after = admission(self.out, self.resources)
        require(measurement["sampled_peak_job_working_set_bytes"]
                + gate_after["driver_peak_working_set_bytes"] <= gate["aggregate_cap_bytes"],
                f"{label}: aggregate sampled working set exceeded limit")
        require(measurement["application_read_bytes"] is not None
                and measurement["application_write_bytes"] is not None,
                f"{label}: missing I/O measurement")
        receipt = {"request": request, "measurement": measurement,
                   "log": str(log.relative_to(self.out)), "log_sha256": v.sha256(log),
                   "outputs": output_inventory(outputs), "post_admission": gate_after}
        publish(complete, receipt)
        return log, receipt

    def arena_command(self, label, args, outputs=(), **kwargs):
        return self.command(label, [self.arena, *args], outputs, **kwargs)

    def statistics(self, label, args, outputs=(), **kwargs):
        return self.command(label, [sys.executable, STATS, *args], outputs, **kwargs)


def verified_sources(driver, stage):
    settings = driver.settings
    sources = settings["sources"]
    archive = ROOT / sources["archive"]
    records = efficiency.inventory()
    previous = read(ROOT / sources["inputs"])
    require(records == previous["records"], "archived source inventory changed")
    identity = settings["identity"]
    result = []
    for expected, record in zip(sources["snapshots"], records, strict=True):
        passes = expected["passes"]
        require(record["passes"] == passes and record["epoch"] == expected["epoch"]
                and record["header"]["rows"] == expected["rows"]
                and record["header"]["seed"] == identity["seed"]
                and record["buckets"] == identity["buckets"]
                and record["header"]["fingerprints"][-1] == identity["model"],
                f"archived source identity differs: {passes}")
        source = Path(record["source"])
        blueprint = archive / f"r1-{passes}.blueprint"
        reference = archive / f"r1-{passes}-queries.jsonl"
        export = archive / f"r1-{passes}-export.json"
        coverage = archive / f"r1-{passes}-coverage.json"
        exported = read(export)
        coverage_receipt = read(coverage)
        require(record["sha256"] == expected["policy_sha256"]
                and exported["blueprint_sha256"] == expected["blueprint_sha256"],
                f"archived export receipt differs: {passes}")
        check_sha(source, expected["policy_sha256"])
        check_sha(blueprint, expected["blueprint_sha256"])
        check_sha(reference, coverage_receipt["classification_sha256"])
        if expected["role"] == "primary":
            check_sha(reference, sources["primary_queries_sha256"])
        require(exported["audit"]["rows"] == expected["rows"]
                and exported["audit"]["max_absolute_error"] == 0
                and exported["audit"]["source_digest"] == record["header"]["source_digest"],
                "archived independent audit identity")
        metadata = exported["export"]["metadata"]
        require(metadata["variant"] == identity["variant"]
                and metadata["encoding"] == identity["inference"]
                and metadata["namespace"] == identity["namespace"]
                and metadata["seat_order"] == identity["seat_order"]
                and metadata["buckets"] == identity["buckets"]
                and metadata["street_policy_ids"] == [identity["policy"]] * 4
                and metadata["source"]["regret_format"]["kind"] == identity["training"]
                and metadata["source"]["source_boundary"] == passes
                and metadata["source"]["policy_digest"] == record["header"]["source_digest"],
                "archived blueprint metadata")
        result.append({**record, "blueprint": str(blueprint),
                       "blueprint_sha256": expected["blueprint_sha256"],
                       "reference": str(reference),
                       "reference_sha256": coverage_receipt["classification_sha256"],
                       "export_receipt": str(export), "export_receipt_sha256": v.sha256(export),
                       "coverage_receipt": str(coverage), "coverage_receipt_sha256": v.sha256(coverage),
                       "model_components": output_inventory([Path(record["model"]).parent])})
    corpus = ROOT / sources["corpus"]
    check_sha(corpus, sources["corpus_sha256"])
    receipt = {"corpus": str(corpus), "corpus_sha256": sources["corpus_sha256"],
               "legacy_inputs_sha256": v.sha256(ROOT / sources["inputs"]), "records": result}
    publish(driver.out / f"sources-{stage}.json", receipt)
    if stage != "before":
        require(receipt == read(driver.out / "sources-before.json"), "archived inputs changed during study")
    return result


def verify_release(driver, stage):
    release = driver.settings["release"]
    path = ROOT / release["root"]
    bundle = path / "bundle"
    manifest = bundle / "release-manifest.json"
    reviewer = path / "reviewer-decision.json"
    verifier = bundle / "verification/rinnegan.exe"
    publish_receipt = path / "publication-receipt.json"
    receipt = read(publish_receipt)
    check_sha(manifest, release["manifest_sha256"])
    check_sha(reviewer, release["approval_sha256"])
    check_sha(bundle / "contract.json", release["contract_sha256"])
    check_sha(verifier, receipt["verifier_sha256"])
    require(receipt["status"] == "published-local"
            and receipt["candidate_id"] == release["id"]
            and receipt["manifest_blake3"] == release["manifest_blake3"]
            and receipt["manifest_sha256"] == release["manifest_sha256"]
            and receipt["reviewer_decision_sha256"] == release["approval_sha256"],
            "published release identity mismatch")
    # The bundled independent verifier rehashes the manifest inventory, all
    # typed receipts, checkpoint and predecessor files and detached approval.
    # This command reads the published bundle only.
    log, _ = driver.command(f"release-{stage}-{time.time_ns()}",
                            [verifier, "qualify", "--bundle", bundle, "--review", reviewer],
                            inputs=[manifest, reviewer, verifier])
    qualification = read(log)
    require(qualification["reviewer_approved"] and qualification["publication_eligible"]
            and not qualification["blockers"] and qualification["candidate_id"] == release["id"],
            "released package failed read-only verification")
    previous = read(bundle / "predecessor-inventory.json")
    manifests = [bundle / f"candidate/highest-verified-run/checkpoints/gen-{generation:06d}/manifest.json"
                 for generation in release["generations"]]
    require(read(manifests[-1])["next_pass"] == release["qualified_passes"],
            "release highest checkpoint identity mismatch")
    rollback = {"manifest_sha256": v.sha256(manifest), "approval_sha256": v.sha256(reviewer),
                "publication_receipt_sha256": v.sha256(publish_receipt),
                "predecessor_inventory_sha256": v.sha256(bundle / "predecessor-inventory.json"),
                "predecessor_inventory_entries": len(previous),
                "highest_pair_manifests": {str(p.relative_to(bundle)): v.sha256(p) for p in manifests},
                "qualification": qualification}
    publish(driver.out / f"rollback-{stage}.json", rollback)
    if stage != "before":
        require(rollback == read(driver.out / "rollback-before.json"), "release rollback references changed")
    return rollback


def baseline_gate(driver, path, archived):
    summary = read(path / "summary.json")
    legacy = read(Path(archived["coverage_receipt"]))["report"]
    counts = summary["total"]["counts"]
    # The archived report fixes all category counts and the entire per-query
    # reference stream separately. Do not construct a new expected baseline.
    require(counts == legacy["total"]["counts"]
            and summary["by_street_seat"] == legacy["by_street_seat"],
            "discovery classification counts changed")
    require(summary["corpus_digest"] == driver.settings["sources"]["corpus_digest"],
            "discovery corpus digest changed")
    if archived["passes"] == 10042368:
        expected = driver.settings["baseline_counts"]
        actual = {"eligible": counts["attempts"], "exact": counts["exact"],
                  "missing_edge": counts["missing_edge"], "missing_decision": counts["missing_decision"],
                  "unseen_bucket": counts["unseen_bucket"]}
        for key, value in actual.items():
            require(expected[key] == value, f"primary baseline {key}: {value} != {expected[key]}")
        by_street = [sum(seat["counts"]["attempts"] for seat in street)
                     for street in summary["by_street_seat"]]
        exact = [sum(seat["counts"]["exact"] for seat in street)
                 for street in summary["by_street_seat"]]
        require(by_street == expected["by_street"], "primary street counts differ")
        require(round(100 * counts["exact"] / counts["attempts"], 2) == expected["exact_percent"]
                and round(100 * exact[2] / by_street[2], 2) == expected["turn_exact_percent"]
                and round(100 * exact[3] / by_street[3], 2) == expected["river_exact_percent"],
                "primary rounded coverage rates differ")
    return summary


def diagnose(driver, record, batch, corpus):
    passes = record["passes"]
    out = driver.out / f"r1-{passes}" / batch
    out.parent.mkdir(exist_ok=True)
    rules = ROOT / "configs/rules/sixmax-v1.toml"
    args = ["occupancy-diagnostics", "--blueprint", record["blueprint"], "--rules", rules,
            "--model", record["model"], "--batch", batch, "--corpus", corpus,
            "--protocol-sha256", driver.binding["protocol_sha256"], "--output", out]
    inputs = [Path(record["blueprint"]), Path(record["model"]).parent, corpus, rules]
    legacy = read(Path(record["coverage_receipt"]))["report"]
    forecast = {"reader_index_bytes": legacy["index_bytes"], "model_bytes": legacy["model_bytes"],
                "query_scratch_bytes": legacy["query_scratch_bytes"],
                "analysis_reserved_bytes": legacy["analysis_reserved_bytes"],
                "max_audit_sample_bytes": 16 * MIB}
    require(sum(forecast.values()) + DRIVER_RESERVE <= driver.resources["arena_aggregate_bytes"],
            "archived reader and diagnostic reservation forecast exceeds limit")
    publish(driver.out / f"r1-{passes}" / f"{batch}-forecast.json",
            {**forecast, "driver_reserve_bytes": DRIVER_RESERVE,
             "spill_staging_reserve_bytes": SPILL_RESERVE})
    if batch == "discovery":
        args += ["--reference", record["reference"]]
        inputs.append(Path(record["reference"]))
    driver.arena_command(f"r1-{passes}-{batch}", args, [out], resume=True, inputs=inputs)
    summary = read(out / "summary.json")
    index = summary["index_bytes"]
    planned = (index + summary["model_bytes"] + summary["query_scratch_bytes"]
               + summary["analysis_reserved_bytes"] + summary["audit_sample_bytes"])
    require(planned <= driver.resources["arena_aggregate_bytes"],
            "arena retained-byte census exceeded limit")
    if batch == "discovery":
        baseline_gate(driver, out, record)
    return out


def study(driver):
    records = verified_sources(driver, "before")
    verify_release(driver, "before")
    try:
        # Reproduce all standalone export audits without exporting or training.
        for record in records:
            label = str(record["passes"])
            log, _ = driver.arena_command(f"audit-{label}", ["audit", "--source", record["source"],
                                                            "--blueprint", record["blueprint"]],
                                          inputs=[Path(record["source"]), Path(record["blueprint"])])
            audit = read(log)
            exported = read(Path(record["export_receipt"]))["audit"]
            require(audit["digest"] == exported["digest"] and audit["source_digest"] == exported["source_digest"]
                    and audit["rows"] == exported["rows"] and audit["max_absolute_error"] == 0,
                    "standalone policy audit disagrees")
        primary = next(row for row in records if row["passes"] == 10042368)
        corpus_root = driver.out / "corpora"
        corpus_root.mkdir(exist_ok=True)
        discovery = corpus_root / "discovery.jsonl"
        rules = ROOT / "configs/rules/sixmax-v1.toml"
        driver.arena_command("corpus-discovery", ["occupancy-corpus", "--rules", rules,
                             "--batch", "discovery", "--output", discovery], [discovery], inputs=[rules])
        check_sha(discovery, driver.settings["sources"]["corpus_sha256"])
        primary_discovery = diagnose(driver, primary, "discovery", discovery)
        selection = driver.out / "selection.json"
        branches = driver.out / "selected-branches.json"
        driver.statistics("freeze-selection", ["freeze", "--protocol", driver.protocol,
                          "--discovery", primary_discovery, "--output", selection,
                          "--audit-branches", branches], [selection, branches], inputs=[primary_discovery])
        # Every selected primary branch receives a sequential scan before any
        # held-out corpus is generated or classified.
        audit_output = driver.out / "selected-branch-audit.json"
        driver.arena_command("selected-branch-audit", ["occupancy-audit", "--blueprint", primary["blueprint"],
                             "--receipts", primary_discovery, "--branches", branches, "--output", audit_output],
                             [audit_output], inputs=[Path(primary["blueprint"]), primary_discovery, branches, selection])
        corpora = {"discovery": discovery}
        for batch in BATCHES[1:]:
            corpus = corpus_root / f"{batch}.jsonl"
            driver.arena_command(f"corpus-{batch}", ["occupancy-corpus", "--rules", rules,
                                 "--batch", batch, "--output", corpus], [corpus], inputs=[rules, selection])
            corpora[batch] = corpus
        primary_batches = [diagnose(driver, primary, batch, corpora[batch]) for batch in BATCHES[1:]]
        for record in records:
            if record["passes"] != primary["passes"]:
                for batch in BATCHES:
                    diagnose(driver, record, batch, corpora[batch])
        driver.verify_build()
    finally:
        # Release verifications run even on a baseline, input or resource
        # refusal, and do not write into the released package.
        try:
            verified_sources(driver, "after")
        finally:
            verify_release(driver, "after")
    checks = driver.out / "checks.json"
    publish(checks, {"attribution": True, "independent": True, "resources": True,
                     "rollback": True, "matched_control": True,
                     # Cross-platform fixture parity, independent review and
                     # follow-up cost/reversal approval are separately gated.
                     "reproducibility": False, "cost": False, "reversal": False})
    report = driver.out / "report.json"
    common = ["--protocol", driver.protocol, "--discovery", primary_discovery,
              "--selection", selection, "--validation", *primary_batches, "--checks", checks]
    inputs = [primary_discovery, selection, *primary_batches, checks]
    driver.statistics("score", ["score", *common, "--output", report], [report], inputs=inputs)
    driver.statistics("verify-score", ["verify", *common, "--report", report], inputs=[*inputs, report])
    decision_evidence = driver.out / "decision-evidence.json"
    publish(decision_evidence, read(report)["decision_evidence"])
    decision_log, _ = driver.arena_command("decision", ["occupancy-decision", "--evidence", decision_evidence],
                                           inputs=[decision_evidence])
    driver.verify_build()
    publish(driver.out / "complete.json", {"status": "measured_pending_final_acceptance",
            "protocol_sha256": driver.binding["protocol_sha256"], "report_sha256": v.sha256(report),
            "decision": read(decision_log), "rollback_sha256": v.sha256(driver.out / "rollback-after.json")})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arena", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--revision", required=True, help="full committed source revision")
    args = parser.parse_args()
    require(os.name == "nt", "study driver requires a verified Windows Job Object")
    out = args.out.resolve()
    require(out.parent == (ROOT / "target/verification/m18").resolve(),
            "study output must be a fresh direct child of target/verification/m18")
    out.mkdir(parents=True, exist_ok=True)
    with _lock_file(out / "study.lock"):
        driver = Driver(out, args.arena.resolve(), args.revision)
        try:
            study(driver)
        except Exception as error:
            publish(out / f"failure-{time.time_ns()}.json",
                    {"type": type(error).__name__, "message": str(error),
                     "protocol_sha256": driver.binding["protocol_sha256"]})
            raise


if __name__ == "__main__":
    main()
