"""Read-only admission of the frozen M19 selection against its two exact sources."""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import shutil
import time

from job_launcher import run_job
from paired_arena import publish, read
import verify as v

ROOT = v.ROOT
PROTOCOL = ROOT / "docs/decisions/targeted-branch-v1.json"
DIAGNOSTIC = ROOT / "docs/decisions/m19-parent-diagnostic-v1.json"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def bind(path, expected=None):
    digest = v.sha256(path)
    require(expected is None or digest == expected, f"input digest mismatch: {path}")
    return {"path": str(path), "sha256": digest, "bytes": path.stat().st_size}


def command(out, label, args, cap):
    attempt = out / f"{label}-{time.time_ns()}"
    attempt.mkdir(parents=True)
    log = attempt / "command.json"
    executable = bind(Path(args[0]))
    argv = [os.fspath(arg) for arg in args]
    publish(attempt / "request.json", {"argv": argv, "executable": executable})
    result = run_job(argv, ROOT, dict(os.environ, PYTHONDONTWRITEBYTECODE="1"),
                     log, cap, sample_working_set=True)
    publish(attempt / "measurement.json", result)
    require(result["exit"] == 0 and not result["launch_error"], f"failed {label}: {attempt}")
    if os.name == "nt":
        require(result["job_verified"] and result["job_limit_bytes"] == cap
                and 0 < result["peak_job_memory_bytes"] <= cap,
                f"uncertified Job receipt: {attempt}")
    receipt = {"request": bind(attempt / "request.json"),
               "measurement": bind(attempt / "measurement.json"),
               "output": bind(log), "executable": executable}
    publish(attempt / "receipt.json", receipt)
    return read(log), receipt


def validate_source(report, protocol, expected, paths, checkpoint_namespace):
    identity = protocol["identity"]
    meta = report["metadata"]
    source = meta["source"]
    require(report["schema"] == "targeted-branch-source-trigger-v1"
            and report["scanned_rows"] == source["rows"]
            and source["source_boundary"] == expected["boundary"]
            and source["rows"] == expected.get("rows", source["rows"])
            and source["identity"]["seed"] == identity["seed"]
            and bytes(source["identity"]["artifact"]).hex() == identity["model"]
            and source["identity"]["rules"] == checkpoint_namespace["rules"]
            and source["identity"]["menu"] == checkpoint_namespace["menu"]
            and source["regret_format"]["kind"] == identity["regrets"]
            and source["averaging"] is None
            and meta["variant"] == identity["variant"]
            and meta["buckets"] == identity["buckets"]
            and meta["encoding"] == identity["inference"]
            and meta["street_policy_ids"] == [identity["policy"]] * 4
            and meta["namespace"] == protocol["selection"]["namespace"]
            and meta["seat_order"] == identity["seat_order"], "incompatible trigger source")
    require([entry["path_hex"] for entry in report["paths"]] == paths,
            "audit path selection mismatch")
    counts = dict.fromkeys(("represented_parent_absent_child", "child_already_represented",
                            "earlier_divergence"), 0)
    for entry in report["paths"]:
        depth = len(entry["path_hex"]) // 4
        longest = entry["sequential_longest_prefix"]
        require(entry["depth"] == depth and 0 <= longest <= depth
                and longest == entry["indexed_longest_prefix"]
                and entry["longest_prefix_hex"] == entry["path_hex"][:4 * longest]
                and entry["child_present"] == (longest == depth)
                and len(entry["replay"]) == depth, "inconsistent prefix evidence")
        status = ("child_already_represented" if longest == depth else
                  "represented_parent_absent_child" if longest == depth - 1 else "earlier_divergence")
        require(status == entry["status"], "inconsistent trigger status")
        counts[status] += 1
    require(report["passing"] == counts["represented_parent_absent_child"]
            and report["already_present"] == counts["child_already_represented"]
            and report["earlier_divergence"] == counts["earlier_divergence"]
            and report["admitted"] == (report["passing"] == len(paths)),
            "inconsistent trigger totals")
    return counts


def audit(out, auditor):
    protocol = read(PROTOCOL)
    parent = protocol["parent"]
    selection = protocol["selection"]
    release = ROOT / parent["release"]
    bundle = release / "bundle"
    manifests = {generation: bundle / "candidate/highest-verified-run/checkpoints" /
                 f"gen-{int(generation):06d}/manifest.json"
                 for generation in parent["generations"]}
    release_manifest = bundle / "release-manifest.json"
    approval = release / "reviewer-decision.json"
    publication = release / "publication-receipt.json"
    contract = bundle / "contract.json"
    verifier = bundle / "verification/rinnegan.exe"
    rules = bundle / "candidate/configs/rules/sixmax-v1.toml"
    discovery_path = ROOT / protocol["discovery"]["blueprint"]
    parent_path = release / parent["blueprint"]
    selection_manifest = ROOT / selection["manifest"]
    selection_paths = ROOT / selection["paths"]
    predecessor = bundle / "predecessor-inventory.json"
    ancestor = read(manifests["80"])
    receipt = read(publication)
    require(receipt["status"] == "published-local"
            and receipt["manifest_sha256"] == parent["manifest_sha256"]
            and receipt["reviewer_decision_sha256"] == parent["approval_sha256"],
            "invalid release publication")
    require(ancestor["generation"] == 80 and ancestor["next_pass"] == parent["boundary"]
            and ancestor["parent"]["generation"] == 79
            and ancestor["logical_digest"] == parent["logical_digest"]
            and ancestor["trainer"]["learning_fingerprint"] == parent["schedule"]
            and ancestor["trainer"]["state"]["epoch_passes"] == parent["epoch_passes"]
            and read(manifests["79"])["generation"] == 79,
            "generation-80 recovery identity mismatch")
    require(read(contract)["epoch_passes"] == parent["epoch_passes"], "contract schedule mismatch")
    paths = read(selection_paths)
    approved_selection = read(selection_manifest)
    require(paths == approved_selection["candidate"] == approved_selection["audit_branches"]
            and len(paths) == len(set(paths)) == selection["count"]
            and approved_selection["namespace"] == selection["namespace"],
            "selection differs from approved paths")

    def inventory():
        return {
            "protocol": bind(PROTOCOL), "auditor": bind(auditor),
            "selection": bind(selection_manifest, selection["sha256"]),
            "paths": bind(selection_paths, selection["paths_sha256"]),
            "manifest": bind(release_manifest, parent["manifest_sha256"]),
            "approval": bind(approval, parent["approval_sha256"]),
            "publication": bind(publication), "predecessor": bind(predecessor),
            "contract": bind(contract, parent["contract_sha256"]),
            "verifier": bind(verifier, receipt["verifier_sha256"]),
            "parent_trainer_executable": bind(bundle / "candidate/rinnegan.exe"),
            "parent_arena_executable": bind(bundle / "candidate/rinnegan-arena.exe"),
            "rules": bind(rules),
            "generation_79": bind(manifests["79"], parent["generations"]["79"]),
            "generation_80": bind(manifests["80"], parent["generations"]["80"]),
            "discovery_blueprint": bind(discovery_path, protocol["discovery"]["sha256"]),
            "actual_parent_blueprint": bind(parent_path, parent["blueprint_sha256"]),
            "model_manifest": bind(bundle / "candidate/highest-verified-run/cards/manifest.json"),
        }

    out.mkdir(parents=True, exist_ok=True)
    require(shutil.disk_usage(out).free >= protocol["resources"]["free_disk_floor_bytes"],
            "trigger evidence free disk floor")
    cap = protocol["resources"]["job_commit_bytes"]
    before = inventory()
    publication_report, qualification = command(
        out, "trigger-release", [verifier, "qualify", "--bundle", bundle, "--review", approval], cap)
    require(publication_report["reviewer_approved"] and publication_report["publication_eligible"]
            and not publication_report["blockers"]
            and publication_report["candidate_id"] == receipt["candidate_id"],
            "published release failed independent verification")

    reports = {}
    measurements = {}
    counts = {}
    for label, path, expected in (("discovery", discovery_path, protocol["discovery"]),
                                  ("parent", parent_path, parent)):
        report, measurement = command(out, f"trigger-{label}",
                                      [auditor, "--blueprint", path, "--rules", rules,
                                       "--selection", selection_paths], cap)
        counts[label] = validate_source(report, protocol, expected, paths, ancestor["namespace"])
        reports[label] = report
        measurements[label] = measurement
    require(reports["discovery"]["selection_digest"] == reports["parent"]["selection_digest"],
            "source selection digest differs")
    require(reports["parent"]["metadata"]["generation"] == "80",
            "source is not the generation-80 blueprint")
    require([entry["replay"] for entry in reports["discovery"]["paths"]] ==
            [entry["replay"] for entry in reports["parent"]["paths"]],
            "source-independent legal path replay mismatch")
    after = inventory()
    require(before == after, "protected trigger inputs changed")
    admitted = reports["discovery"]["admitted"] and reports["parent"]["admitted"]
    final = {"schema": "targeted-branch-trigger-v1", "admitted": admitted,
             "selection_sha256": selection["sha256"], "identity": before,
             "selection_digest": reports["parent"]["selection_digest"],
             "parent_logical_digest": ancestor["logical_digest"],
             "generation_manifests": parent["generations"],
             "counts": counts, "discovery": reports["discovery"], "parent": reports["parent"],
             "measurements": measurements, "qualification": qualification,
             "training_gains": None, "coverage_gains": None,
             "verdict": "admitted" if admitted else "trigger-only deferral",
             "follow_up_registration": None if admitted else bind(DIAGNOSTIC)}
    publish(out / "trigger-receipt.json", final)
    print(f"Trigger {final['verdict']}: {counts}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path,
                        default=ROOT / "target/verification/m19/study-30c34dd")
    parser.add_argument("--auditor", type=Path, default=ROOT / "target/release" /
                        ("targeted-trigger-audit.exe" if os.name == "nt" else "targeted-trigger-audit"))
    args = parser.parse_args()
    audit(args.out.resolve(), args.auditor.resolve())


if __name__ == "__main__":
    main()
