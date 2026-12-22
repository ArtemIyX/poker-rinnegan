"""Independently verify M19 platform receipts and protected release references."""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import time

from job_launcher import run_job
from release_qualification import publish, read
from targeted_branch_oracle import audit
import verify as v

ROOT = v.ROOT
PROTOCOL = ROOT / "docs/decisions/targeted-branch-v1.json"
ROLLBACK = ROOT / "target/verification/m18/study-7582556/rollback-before.json"


def protect(out):
    protocol = read(PROTOCOL)
    parent = protocol["parent"]
    release = ROOT / parent["release"]
    bundle = release / "bundle"
    approval = release / "reviewer-decision.json"
    manifest = bundle / "release-manifest.json"
    publication = release / "publication-receipt.json"
    verifier = bundle / "verification/rinnegan.exe"
    predecessor = bundle / "predecessor-inventory.json"
    before = read(ROLLBACK)
    files = {
        manifest: parent["manifest_sha256"],
        approval: parent["approval_sha256"],
        bundle / "contract.json": parent["contract_sha256"],
        release / parent["blueprint"]: parent["blueprint_sha256"],
        publication: before["publication_receipt_sha256"],
        predecessor: before["predecessor_inventory_sha256"],
        verifier: read(publication)["verifier_sha256"],
        ROOT / protocol["selection"]["manifest"]: protocol["selection"]["sha256"],
        ROOT / protocol["selection"]["paths"]: protocol["selection"]["paths_sha256"],
        ROOT / protocol["discovery"]["blueprint"]: protocol["discovery"]["sha256"],
    }
    for generation, digest in parent["generations"].items():
        files[bundle / "candidate/highest-verified-run/checkpoints" /
              f"gen-{int(generation):06d}/manifest.json"] = digest
    for path, digest in files.items():
        v.require_matching(v.sha256(path), digest, str(path))

    measurement = run_job(
        (verifier, "qualify", "--bundle", bundle, "--review", approval),
        ROOT, os.environ.copy(), out / "release.log", 448 << 20,
        deadline=time.monotonic() + 120, sample_working_set=True,
    )
    publish(out / "release-measurement.json", measurement)
    if measurement["exit"] != 0 or not measurement["job_verified"]:
        raise RuntimeError("protected release verification refused")
    actual = read(out / "release.log")
    v.require_matching(actual, before["qualification"], "protected release claims and approval")
    for path, digest in files.items():
        v.require_matching(v.sha256(path), digest, str(path))
    result = {
        "status": "pass", "protocol_sha256": v.sha256(PROTOCOL),
        "protected_inputs": {str(path.relative_to(ROOT)): digest for path, digest in files.items()},
        "qualification_sha256": v.sha256(out / "release.log"),
        "measurement_sha256": v.sha256(out / "release-measurement.json"),
    }
    publish(out / "release-recheck.json", result)
    return result


def audit_platform(platform):
    request = read(platform / "request.json")
    summary = read(platform / "summary.json")
    for key, value in request.items():
        v.require_matching(summary[key], value, f"platform request binding {key}")
    v.require_matching(request["workspace_sha256"], v.source_digest(ROOT), "current compiled workspace")
    v.require_matching(request["lock_sha256"], v.sha256(ROOT / "Cargo.lock"), "locked dependencies")
    v.require_matching(request["protocol_sha256"], v.sha256(PROTOCOL), "frozen protocol")
    labels = {"native": "windows", "linux": "linux", "trigger": "trigger",
              "restricted": "restricted", "interchange": "interchange"}
    receipts = {}
    for path in sorted(platform.glob("*-complete.json")):
        record = read(path)
        evidence = platform / record["evidence"]
        if not evidence.resolve().is_relative_to(platform.resolve()):
            raise RuntimeError("platform receipt escaped study directory")
        v.require_matching(v.inventory(evidence), record["inventory"], "sealed platform stage")
        label = path.name.removesuffix("-complete.json")
        v.require_matching(summary[labels[label]], record["result"], "platform stage result binding")
        receipts[path.name] = v.sha256(path)
        if path.name in ("native-complete.json", "linux-complete.json"):
            prefix = "windows" if path.name.startswith("native") else "linux"
            receipts[f"{prefix}_oracle"] = audit(
                (evidence / f"{prefix}-targeted.log").read_text(encoding="utf-8"))
    if not {"native-complete.json", "linux-complete.json", "restricted-complete.json",
            "interchange-complete.json", "trigger-complete.json"} <= receipts.keys():
        raise RuntimeError("platform stages incomplete")
    v.require_matching(summary["status"], "pass", "platform status")
    sidecar = summary["interchange"]["targeted_checkpoint"]
    name = f"targeted-state-{sidecar['identity']['digest']}.json"
    v.require_matching(request["fixture_inventory"][name], sidecar["sha256"],
                       "interchanged checkpoint reproduces the sealed treatment fixture")
    if "interchange_retry_request_sha256" in summary:
        correction_path = platform / summary["interchange_retry_request"]
        if not correction_path.resolve().is_relative_to(platform.resolve()):
            raise RuntimeError("interchange correction receipt escaped study")
        v.require_matching(v.sha256(correction_path), summary["interchange_retry_request_sha256"],
                           "interchange correction request")
        correction = read(correction_path)
        v.require_matching(correction["original_request_sha256"], v.sha256(platform / "request.json"),
                           "original platform request preserved")
        v.require_matching(correction["compiled_workspace_sha256"], request["workspace_sha256"],
                           "compiled workspace unchanged")
        for label, digest in correction["prior_stage_receipts"].items():
            v.require_matching(v.sha256(platform / (label + "-complete.json")), digest,
                               "reused sealed stage")
        v.require_matching(read(platform / "interchange-complete.json")["retry_request_sha256"],
                           summary["interchange_retry_request_sha256"], "interchange retry receipt")
    receipts["request"] = v.sha256(platform / "request.json")
    receipts["summary"] = v.sha256(platform / "summary.json")
    return receipts


def audit_micro(pilot, manifest_path):
    pilot = pilot.resolve()
    manifest = read(manifest_path)
    binding = read(pilot / "binding.json")
    v.require_matching(binding["fixture"], True, "fixture-only binding")
    v.require_matching(binding["manifest_sha256"], v.sha256(manifest_path), "micro fixture manifest")
    v.require_matching(binding["parent_inventory"], v.inventory(Path(manifest["parent_run"])), "micro parent preserved")
    for name in ("trainer", "arena"):
        v.require_matching(binding[name + "_sha256"], v.sha256(Path(manifest[name])), name + " fixture executable")
    seal = read(pilot / "pilot.json")
    v.require_matching(seal["binding_sha256"], v.sha256(pilot / "binding.json"), "micro binding receipt")
    for path, digest in binding["file_hashes"].items():
        v.require_matching(v.sha256(Path(path)), digest, "bound fixture input")
    v.require_matching(seal["equal_work"], True, "matched micro work")
    results = {}
    deal_receipts = {}
    for arm in ("control", "treatment"):
        folder = pilot / arm
        result = read(folder / "arm.json")
        v.require_matching(seal[arm + "_sha256"], v.sha256(folder / "arm.json"), arm + " final receipt")
        v.require_matching(result["status"], "ok", arm + " completed")
        resources = result["resources"]
        measured_copy = resources["commands"][0]["directory"] == "copy-parent"
        copy_path = folder / ("copy-parent/command.log" if measured_copy else "parent-copy.json")
        copy = read(copy_path)
        v.require_matching(copy["inventory"], binding["parent_inventory"], arm + " copied parent identity")
        v.require_matching(v.inventory(folder / "parent-copy"), copy["inventory"], arm + " copied parent preserved")
        copy_bytes = sum(path.stat().st_size for path in (folder / "parent-copy").rglob("*") if path.is_file())
        v.require_matching(copy_bytes, copy["bytes"], arm + " copy extent")
        written = 0 if measured_copy else copy_bytes + copy_path.stat().st_size
        cpu = 0.0 if measured_copy else copy["cpu_seconds"]
        peak = 0
        names = []
        for record in resources["commands"]:
            label = record["directory"]
            names.append(label)
            path = folder / label
            measurement_file = path / "measurement.json"
            request_file = path / "request.json"
            log = path / "command.log"
            v.require_matching(v.sha256(measurement_file), record["sha256"], label + " measurement hash")
            receipt = read(measurement_file)
            request = read(request_file)
            measured = receipt["measurement"]
            v.require_matching(receipt["request_sha256"], v.sha256(request_file), label + " request hash")
            v.require_matching(receipt["log_sha256"], v.sha256(log), label + " log hash")
            v.require_matching(measured["argv"], request["argv"], label + " command argv")
            v.require_matching(measured["cwd"], request["cwd"], label + " command cwd")
            v.require_matching(measured["exit"], 0, label + " successful command")
            v.require_matching(measured["job_verified"], True, label + " Windows Job")
            v.require_matching(measured["job_limit_bytes"], 48 << 30, label + " Job commit cap")
            v.require_matching(request["prior_write_bytes"], written, label + " prior writes")
            if label == "copy-parent" and measured["application_write_bytes"] < copy_bytes:
                raise RuntimeError("parent copy writes omitted from Job receipt")
            written += max(measured["application_write_bytes"], log.stat().st_size)
            v.require_matching(receipt["cumulative_write_bytes"], written, label + " cumulative writes")
            written += request_file.stat().st_size + measurement_file.stat().st_size
            cpu += measured["job_user_cpu_seconds"] + measured["job_kernel_cpu_seconds"]
            peak = max(peak, measured["peak_job_memory_bytes"])
        expected_names = ["fork", "train", "restore", "source", "blueprint", "audit", "direct-parity"]
        if measured_copy:
            expected_names.insert(0, "copy-parent")
        v.require_matching(names, expected_names, "persistent arm command order")
        v.require_matching(written, resources["application_write_bytes"], arm + " cumulative writes")
        v.require_matching(cpu, resources["cpu_seconds"], arm + " CPU seconds")
        v.require_matching(peak, resources["peak_job_memory_bytes"], arm + " peak Job commit")
        if written > 2 << 30 or resources["elapsed_seconds"] > 120:
            raise RuntimeError("micro fixture exceeded arm accounting envelope")
        v.require_matching(v.sha256(folder / "source.f32.bin"), result["source_sha256"], arm + " f32 export")
        v.require_matching(v.sha256(Path(result["blueprint"])), result["blueprint_sha256"], arm + " blueprint")
        run = Path(manifest[arm]["run"])
        checkpoint = read(run / "checkpoints" / result["state"]["selected_generation"] / "manifest.json")
        blob = checkpoint["trainer"]["targeted_blob"]
        payload = run / f"targeted-state-{blob['digest']}.json"
        v.require_matching(payload.stat().st_size, blob["bytes"], arm + " targeted payload extent")
        state = read(payload)
        v.require_matching(state["identity"]["activation_pass"], manifest["activation_pass"], arm + " activation")
        deal_receipts[arm] = state["deal_digests"]
        v.require_matching(len(deal_receipts[arm]), result["state"]["next_pass"] - manifest["activation_pass"],
                           arm + " observed absolute pass coverage")
        if any(len(digest) != 64 or any(c not in "0123456789abcdef" for c in digest)
               for digest in deal_receipts[arm]):
            raise RuntimeError("malformed observed chance digest")
        results[arm] = {"work": result["work"], "elapsed_seconds": resources["elapsed_seconds"],
                        "cpu_seconds": cpu, "peak_job_memory_bytes": peak, "application_write_bytes": written,
                        "checkpoint_sidecar_sha256": v.sha256(payload)}
    common = min(len(deals) for deals in deal_receipts.values())
    if common == 0:
        raise RuntimeError("empty common chance stream")
    v.require_matching(deal_receipts["control"][:common], deal_receipts["treatment"][:common],
                       "observed common-pass chance deals")
    control, treatment = results["control"]["work"], results["treatment"]["work"]
    if control <= 0 or 100 * abs(control - treatment) > control:
        raise RuntimeError("independent evaluated-action work mismatch")
    return {"fixture_only": True, "arms": results, "common_pass_deals": common,
            "relative_work_mismatch": abs(control - treatment) / control,
            "pilot_sha256": v.sha256(pilot / "pilot.json")}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--platform", type=Path)
    parser.add_argument("--pilot", type=Path)
    parser.add_argument("--pilot-manifest", type=Path)
    args = parser.parse_args()
    if bool(args.pilot) != bool(args.pilot_manifest):
        parser.error("--pilot and --pilot-manifest are required together")
    args.out.mkdir(parents=True, exist_ok=False)
    protect(args.out)
    if args.platform:
        publish(args.out / "platform-audit.json", audit_platform(args.platform.resolve()))
    if args.pilot:
        publish(args.out / "micro-audit.json", audit_micro(args.pilot, args.pilot_manifest))


if __name__ == "__main__":
    main()
