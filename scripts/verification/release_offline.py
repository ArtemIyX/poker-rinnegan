"""Requalify the frozen Phase 23 archive without training or changing its receipts."""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import sys
import time

import coverage_focal_audit
import coverage_qualification as coverage
import paired_arena as paired
import verify as v

ROOT = v.ROOT
ARCHIVE = ROOT / "target/verification/m16"
ORIGINAL_RESULTS = ARCHIVE / "results-1797927070456027500.json"
CONTRACT = ROOT / "docs/decisions/release-qualification-v1.json"
REFERENCE = "primary-R1-17-1-f32"


def group_chain(directory):
    digest = hashlib.sha256()
    files = paired.group_files(directory)
    for path in files:
        digest.update(path.name.encode("ascii") + b"\0")
        digest.update(bytes.fromhex(v.sha256(path)))
    return {"groups": len(files), "sha256": digest.hexdigest()}


def study_args(study, directory):
    label = study["id"]
    args = ["--protocol", paired.PROTOCOL, "--inputs", ARCHIVE / "inputs.json",
            "--study", label, "--out", directory]
    if label == "primary":
        args += ["--admission", ARCHIVE / "primary-admission.json"]
    if label == "attacker-challenge":
        args += ["--attacker", directory / "attacker-fit.json"]
    return args


def archived_studies(exe, out, original, protocol):
    results = {}
    for study in protocol["studies"]:
        label = study["id"]
        directory = ARCHIVE / label
        archived = original[label]
        chains = group_chain(directory)
        if archived["status"] == "open":
            v.require_matching(chains["groups"], 0, f"{label} open study")
            if (directory / "analysis.json").exists():
                raise RuntimeError(f"open study has analysis: {label}")
            results[label] = {"status": "open", "groups": 0}
            continue

        report_path = directory / "analysis.json"
        report = paired.read(report_path)
        binding = {
            "group_chain": chains,
            "analysis_sha256": v.sha256(report_path),
            "study": label,
            "archived_result": archived,
        }
        receipt = out / f"{label}.json"
        if receipt.exists():
            previous = paired.read(receipt)
            v.require_matching(previous["binding"], binding, f"{label} archive binding")
            v.require_matching(v.inventory(out / previous["evidence"]), previous["inventory"],
                               f"{label} preserved evidence")
            results[label] = previous
            continue

        evidence = v.Evidence(out / f"{label}-{time.time_ns()}")
        audit = json.loads(evidence.run("rust-audit",
            [exe, "paired-audit", *study_args(study, directory)], sample_memory=True))
        v.require_matching(audit, report, f"{label} Rust checksums and statistics")
        if label == "primary-pilot":
            independent = paired.verify_pilot(audit, directory)
        else:
            independent = json.loads(evidence.run("python-statistics", [
                sys.executable, ROOT / "scripts/verification/paired_statistics.py",
                "--report", report_path, "--groups", directory / "groups",
            ]))
            v.require_matching(independent["status"], "pass", f"{label} independent statistics")
        v.require_matching(group_chain(directory), chains, f"{label} unchanged archive groups")
        v.require_matching(v.sha256(report_path), binding["analysis_sha256"], f"{label} unchanged analysis")
        result = {"status": archived["status"], "binding": binding,
                  "rust_checksum_groups": chains["groups"], "python": independent,
                  "evidence": evidence.path.name, "inventory": v.inventory(evidence.path)}
        paired.publish(receipt, result)
        results[label] = result
    v.require_matching(sum(value["status"] == "complete" for value in results.values()),
                       20, "completed archived comparisons")
    v.require_matching(sum(value["status"] == "open" for value in results.values()),
                       10, "open progression studies")
    return results


def detached(exe, out, inputs, protocol):
    receipt = out / "detached.json"
    if receipt.exists():
        result = paired.read(receipt)
        v.require_matching(v.inventory(out / result["evidence"]), result["inventory"],
                           "preserved detached replay")
        return result

    evidence = v.Evidence(out / f"detached-{time.time_ns()}")
    reference = inputs["policies"][REFERENCE]
    source = inputs["sources"]["primary-R1-17-1"]
    fixture = evidence.path / "fixture"
    fixture.mkdir()
    model = ROOT / reference["model"]
    rules = ROOT / inputs["rules"]
    archived = ROOT / reference["path"]
    source_path = ROOT / source["source"]
    for path, digest in ((model, reference["model_sha256"]), (rules, inputs["rules_sha256"]),
                         (archived, reference["sha256"]), (source_path, source["sha256"])):
        v.require_matching(v.sha256(path), digest, str(path))

    shutil.copytree(model.parent, fixture / "cards")
    shutil.copy2(rules, fixture / "rules.toml")
    shutil.copy2(archived, fixture / "archived.blueprint")
    shutil.copy2(source_path, fixture / "source.bin")
    metadata = reference["metadata"]
    blueprint = fixture / "reproduced.blueprint"
    evidence.run("export", [exe, "export", "--source", fixture / "source.bin",
        "--output", blueprint, "--encoding", "f32", "--buckets", *metadata["buckets"],
        "--variant", metadata["variant"], "--variant-fingerprint", metadata["variant_fingerprint"],
        "--generation", metadata["generation"], "--expected-source-digest",
        metadata["source"]["policy_digest"]], cwd=fixture, sample_memory=True)
    v.require_matching(v.sha256(blueprint), reference["sha256"], "reproduced archived blueprint")
    audit = json.loads(evidence.run("audit", [exe, "audit", "--source", fixture / "source.bin",
        "--blueprint", blueprint], cwd=fixture, sample_memory=True))
    v.require_matching(audit["max_absolute_error"], 0.0, "archive export error")
    comparison = json.loads(evidence.run("compare", [exe, "compare-policy",
        "--blueprint", blueprint, "--reference", fixture / "archived.blueprint"],
        cwd=fixture, sample_memory=True))
    v.require_matching(comparison["equivalent"], True, "archived export policy equivalence")
    before = v.inventory(fixture)
    for seed in (17, 29, 43):
        hand = json.loads(evidence.run(f"hand-{seed}", [exe, "detached", "--blueprint",
            blueprint, "--rules", fixture / "rules.toml", "--model", fixture / "cards/manifest.json",
            "--seed", seed], cwd=fixture))
        settlement = hand["settlement"]
        if (len(settlement["final_stacks"]) != 6 or sum(settlement["final_stacks"]) != 60000
                or sum(settlement["utilities"]) != 0 or not hand["decisions"]):
            raise RuntimeError("detached hand conservation or transcript failure")
    v.require_matching(v.inventory(fixture), before, "detached fixture unchanged")
    primary = next(study for study in protocol["studies"] if study["id"] == "primary")
    for group in (0, 1, 8191):
        # Paired replay checks the generated record against the committed checksum envelope.
        evidence.run(f"group-{group}", [exe, "paired-replay", *study_args(primary,
            ARCHIVE / "primary"), "--group", group])
    result = {"status": "pass", "archived_reproduction": comparison,
              "detached_seeds": [17, 29, 43], "replayed_group_ids": [0, 1, 8191],
              "evidence": evidence.path.name, "inventory": v.inventory(evidence.path)}
    paired.publish(receipt, result)
    return result


def qualify(exe, out):
    out.mkdir(parents=True, exist_ok=True)
    coverage.contract()
    inputs = paired.read(ARCHIVE / "inputs.json")
    original = paired.read(ORIGINAL_RESULTS)["results"]
    protocol = paired.read(paired.PROTOCOL)
    for name, digest in inputs["archive_receipts"].items():
        v.require_matching(v.sha256(paired.QUALIFICATION / name), digest, name)
    v.require_matching(v.sha256(paired.PROTOCOL), inputs["protocol_sha256"], "frozen protocol")
    v.require_matching(v.sha256(ROOT / inputs["corpus"]), inputs["corpus_sha256"], "frozen corpus")
    v.require_matching(v.sha256(ROOT / inputs["rules"]), inputs["rules_sha256"], "frozen rules")
    for label, item in inputs["policies"].items():
        v.require_matching(v.sha256(ROOT / item["path"]), item["sha256"], label)
        v.require_matching(v.sha256(ROOT / item["model"]), item["model_sha256"], label + " model")
    arena_sha256 = v.sha256(exe)
    request = {
        "schema": "release-offline-request-v1", "contract_sha256": v.sha256(CONTRACT),
        "arena_sha256": arena_sha256, "phase23_inputs_sha256": v.sha256(ARCHIVE / "inputs.json"),
        "script_sha256": {name: v.sha256(ROOT / "scripts/verification" / name) for name in (
            "release_offline.py", "paired_statistics.py", "coverage_focal_audit.py",
            "coverage_qualification.py", "paired_arena.py", "verify.py")},
        "phase23_results_sha256": v.sha256(ORIGINAL_RESULTS),
        "phase23_admission_sha256": v.sha256(ARCHIVE / "primary-admission.json"),
        "phase23_protocol_sha256": v.sha256(paired.PROTOCOL),
    }
    paired.publish(out / "request.json", request)
    with coverage._lock_file(out / "offline.lock"):
        archived_executable = out / exe.name
        if not archived_executable.exists():
            shutil.copy2(exe, archived_executable)
        v.require_matching(v.sha256(archived_executable), arena_sha256, "preserved arena executable")
        exe = archived_executable
        results = archived_studies(exe, out, original, protocol)
        replay = detached(exe, out, inputs, protocol)
        focal = coverage_focal_audit.verify_primary(ARCHIVE, out / "focal-audit.json")
        gates = coverage.verify_claim_boundary(out)
        primary = paired.read(ARCHIVE / "primary/analysis.json")
        stats = primary["statistics"]
        v.require_matching(stats["groups"], 8192, "frozen primary sample")
        v.require_matching(stats["paired_net_chips"], -89828, "frozen primary paired chips")
        v.require_matching(stats["superiority"], "inconclusive", "frozen primary verdict")
        v.require_matching(gates["promoted"], False, "frozen promotion")
        v.require_matching(v.sha256(exe), arena_sha256, "arena executable unchanged")
        for name, digest in request["script_sha256"].items():
            v.require_matching(v.sha256(ROOT / "scripts/verification" / name), digest, name)
        complete = {
            "schema": "release-offline-v1", "status": "pass", "archived_only": True,
            "request": request, "completed_comparisons": 20, "open_progression_studies": 10,
            "primary": {"statistics": stats, "actual_coverage_gate": focal["coverage"]["actual_gate"],
                        "coverage": focal["coverage"]["actual_by_arm_street"], "promotion": gates},
            "rust_checksum_groups": sum(result.get("rust_checksum_groups", 0) for result in results.values()),
            "detached": {"groups": replay["replayed_group_ids"], "hands": replay["detached_seeds"]},
            "studies": {key: {"status": result["status"], "promoted": original[key].get("promoted")}
                        for key, result in results.items()},
            "receipts": {path.name: v.sha256(path) for path in sorted(out.glob("*.json"))
                         if path.name != "complete.json"},
        }
        paired.publish(out / "complete.json", complete)
    print(json.dumps({"status": "pass", "completed_comparisons": 20,
                      "open_progression_studies": 10, "paired_net_chips": -89828}))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arena", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    qualify(args.arena.resolve(), args.out.resolve())


if __name__ == "__main__":
    main()
