"""Build an immutable Phase 24 evidence bundle and derive its claims using Rust."""
import argparse
import json
from pathlib import Path
import shutil
import subprocess

from release_qualification import BUDGET, CONTRACT_PATH, ROOT, publish, read, scale_receipts, v


def invoke(executable, *args):
    result = subprocess.run([str(executable), *map(str, args)], check=True,
                            stdout=subprocess.PIPE)
    return json.loads(result.stdout)


def copy(source, destination):
    if destination.exists():
        if source.is_dir():
            v.require_matching(v.inventory(source), v.inventory(destination), str(destination))
        else:
            v.require_matching(v.sha256(source), v.sha256(destination), str(destination))
        return
    destination.parent.mkdir(parents=True, exist_ok=True)
    if source.is_dir():
        shutil.copytree(source, destination)
    else:
        shutil.copyfile(source, destination)


def build(executable, candidate, offline, platform, bundle, verifier=None, previous_attempt=None):
    verifier = verifier or executable
    # The bundle is sealed once. Existing manifests are independently rechecked.
    if (bundle / "release-manifest.json").exists():
        manifest = read(bundle / "release-manifest.json")
        expected = invoke(verifier, "evidence", "digest", "--file", executable)["blake3"]
        v.require_matching(manifest["identity"]["build"], expected, "existing bundle executable")
        qualification = invoke(verifier, "qualify", "--bundle", bundle)
        claims = bundle / "claims.json"
        if not claims.exists():
            publish(claims, qualification)
        else:
            v.require_matching(read(claims)["claims"], qualification["claims"], "stored claims")
        return qualification
    bundle.mkdir(parents=True, exist_ok=True)
    config = candidate / "control/configs/local12-release.toml"
    identity_receipt = invoke(executable, "evidence", "identity", "--config", config)
    spec = identity_receipt["run_spec"]
    identity = {"build": invoke(verifier, "evidence", "digest", "--file", executable)["blake3"],
                "model": spec["artifact"]["digest"], "profile": "local12",
                "schedule": spec["learning_fingerprint"], "run_id": spec["run_id"]}
    candidate_id = "local12-r1-17-" + identity["build"][:16]
    receipts = []

    def data(relative, value):
        path = bundle / relative
        if path.exists():
            v.require_matching(read(path), value, relative)
        else:
            publish(path, value)

    def receipt(name, kind, **paths):
        relative = f"receipts/{name}.json"
        data(relative, dict(schema=1, candidate_id=candidate_id, identity=identity, kind=kind, **paths))
        receipts.append(relative)

    copy(CONTRACT_PATH, bundle / "contract.json")
    copy(executable, bundle / "candidate/rinnegan.exe")
    if verifier != executable:
        copy(verifier, bundle / "verification/rinnegan.exe")
    arena = executable.with_name("rinnegan-arena" + executable.suffix)
    copy(arena, bundle / "candidate/rinnegan-arena.exe")
    copy(candidate / "control/configs", bundle / "candidate/configs")
    copy(candidate / "control/data", bundle / "candidate/data")
    data("candidate/identity.json", identity_receipt)
    copy(candidate / "staging.json", bundle / "staging.json")
    for artifact in sorted(candidate.iterdir()):
        if artifact.is_file() and (artifact.name.endswith(".f32.bin") or artifact.suffix == ".blueprint"):
            copy(artifact, bundle / "candidate" / artifact.name)
    copy(candidate / "protected-predecessor", bundle / "predecessor")
    roles = dict(executable="predecessor/rinnegan.exe",
                 checkpoint_current="predecessor/run/checkpoints/gen-000006/manifest.json",
                 checkpoint_previous="predecessor/run/checkpoints/gen-000005/manifest.json",
                 model="predecessor/run/cards/manifest.json",
                 source="predecessor/source.f32.bin",
                 blueprint="predecessor/reference.blueprint")

    if previous_attempt is not None:
        previous_doctor = read(previous_attempt / "commands/control-doctor.receipt.json")
        previous_executable = Path(previous_doctor["argv"][0])
        v.require_matching(v.sha256(previous_executable), previous_doctor["executable_sha256"],
                           "historical admission executable")
        copy(previous_executable, bundle / "historical/previous-attempt/rinnegan.exe")
        copy(previous_attempt / "commands", bundle / "historical/previous-attempt/commands")
        copy(previous_attempt / "training-summary.json", bundle / "historical/previous-attempt/summary.json")
    command_dir = candidate / "commands"
    if command_dir.exists():
        incomplete = [path.name.removesuffix(".started.json")
                      for path in command_dir.glob("*.started.json")
                      if not path.with_name(path.name.replace(".started.json", ".receipt.json")).exists()]
        for path in sorted(command_dir.iterdir()):
            interrupted = any(path.name.startswith(label + ".") for label in incomplete)
            directory = "training/interrupted-command-evidence" if interrupted else "training/commands"
            copy(path, bundle / directory / path.name)
    for name in ("retry.json", "target-forecast-1000032-10000032.json",
                 "external-target-stop.json", "external-budget-guard.jsonl",
                 "external-budget-guard-result.json", "highest-recovery.json", "measurements.json"):
        if (candidate / name).is_file():
            copy(candidate / name, bundle / "training" / name)
    summary = candidate / "training-summary.json"
    if summary.exists():
        copy(summary, bundle / "training/summary.json")
    else:
        data("training/summary.json", {"status": "pending", "reason": "certified admission remains pending",
                                       "highest_verified_pass": 0})
    admission_path = command_dir / "control-doctor.receipt.json"
    if admission_path.exists():
        admission = read(admission_path)
        v.require_matching(admission["executable_sha256"], v.sha256(executable), "candidate admission build")
        data("training/doctor.json", admission["state"])
        data("training/doctor-command.json", admission["command"])
        receipt("admission", "admission", doctor="training/doctor.json",
                command="training/doctor-command.json")
    # Include any measured control and extension receipts. Successful recovery
    # requires a complete drill record; incomplete drills stay pending.
    control = candidate / "commands/control.receipt.json"
    if control.exists() and read(control)["command"]["exit"] == 0:
        state = read(control)["state"]
        data("training/control-state.json", state)
        data("training/control-command.json", read(control)["command"])
        run = candidate / "control-final-pair"
        if run.exists():
            copy(run, bundle / "candidate/final-pair")
            copy(run.with_name(run.name + ".clone.json"), bundle / "training/control-final-pair.clone.json")
            copy(run / "events.jsonl", bundle / "training/control-events.jsonl")
            receipt("control", "training", state="training/control-state.json",
                    command="training/control-command.json", events="training/control-events.jsonl",
                    telemetry="training/commands/control.telemetry.jsonl")
    # Every successful measured extension has its own immutable raw command,
    # state, telemetry and checkpoint-event slice. Keep the highest verified run.
    live_run = candidate / "control/runs/local12-release-seed17"
    extensions = []
    for path in scale_receipts(candidate / "commands"):
        record = read(path)
        if record["command"]["exit"] == 0 and (record["state"].get("forecast") or {}).get("admitted"):
            extensions.append((record["state"]["last_durable_pass"], path, record))
    if extensions:
        protected_highest = candidate / "highest-verified-pair"
        highest_source = protected_highest if protected_highest.exists() else live_run
        copy(highest_source, bundle / "candidate/highest-verified-run")
        if protected_highest.exists():
            copy(protected_highest.with_name(protected_highest.name + ".clone.json"),
                 bundle / "training/highest-verified-pair.clone.json")
        for name in ("highest-export.f32.bin", "highest-export.blueprint"):
            if (candidate / name).exists():
                copy(candidate / name, bundle / "candidate" / name)
        with (highest_source / "events.jsonl").open(encoding="utf-8") as stream:
            events = [event for line in stream if (event := json.loads(line)).get("event") == "checkpoint"]
        for end, path, record in sorted(extensions):
            label = path.name.removesuffix(".receipt.json")
            start = end - record["state"]["passes_this_invocation"]
            state_path = f"training/{label}-state.json"
            command_path = f"training/{label}-command.json"
            events_path = f"training/{label}-events.jsonl"
            data(state_path, record["state"])
            data(command_path, record["command"])
            sliced = [event for event in events if event.get("event") == "checkpoint"
                      and start < event["next_pass"] <= end]
            output = "\n".join(json.dumps(event, sort_keys=True) for event in sliced) + "\n"
            destination = bundle / events_path
            if destination.exists():
                v.require_matching(destination.read_text(encoding="utf-8"), output, events_path)
            else:
                with destination.open("x", encoding="utf-8", newline="\n") as stream:
                    stream.write(output)
            receipt(label, "training", state=state_path, command=command_path, events=events_path,
                    telemetry=f"training/commands/{label}.telemetry.jsonl")

    for name in ("zero-work", "deterministic-continuation", "corrupt-current",
                 "corrupt-newest", "controlled-shutdown", "both-invalid", "rollback-zero"):
        finish = candidate / f"commands/{name}-finish.receipt.json"
        initial = candidate / f"commands/{name}.receipt.json"
        if not initial.exists():
            continue
        selected = finish if finish.exists() else initial
        record = read(selected)
        if name != "both-invalid" and record["command"]["exit"] != 0:
            continue
        if name in ("deterministic-continuation", "corrupt-newest", "controlled-shutdown") and not finish.exists():
            continue
        if name == "rollback-zero":
            before = "training/predecessor-state.json"
            copy(ROOT / "target/verification/m14-qualification-final/primary-R1-17-1-train.state.json",
                 bundle / before)
            drill = "predecessor"
        else:
            before = "training/control-state.json"
            drill = name.replace("-", "_")
        after = f"training/{name}-state.json"
        command = f"training/{name}-command.json"
        data(after, record["state"])
        data(command, record["command"])
        loss = record["state"].get("recovery", {}).get("lost_pass_range")
        extra = {}
        if name == "controlled-shutdown":
            extra["intermediate"] = f"training/{name}-stopped.json"
            data(extra["intermediate"], read(initial)["state"])
        receipt(name, "recovery", drill=drill, before=before, after=after, command=command,
                expected_lost_passes=loss[1] - loss[0] if loss else 0, **extra)

    if (candidate / "control-export.blueprint").exists() and (candidate / "zero-work-policy.blueprint").exists():
        for name in ("control-export.blueprint", "zero-work-policy.blueprint"):
            copy(candidate / name, bundle / "candidate" / name)
        comparison = read(candidate / "commands/control-export-compare.receipt.json")["state"]
        data("training/policy-equivalence.json", comparison)
        receipt("policy", "policy_equivalence", report="training/policy-equivalence.json",
                reference=roles["blueprint"], candidate="candidate/control-export.blueprint",
                restored="candidate/zero-work-policy.blueprint")

    # Retain exact original group envelopes and independent rerun receipts.
    if (offline / "complete.json").exists():
        primary = ROOT / "target/verification/m16/primary"
        copy(primary / "groups", bundle / "archive/groups")
        copy(primary / "analysis.json", bundle / "archive/analysis.json")
        copy(offline, bundle / "archive/requalification")
        attempt = read(offline / "primary.json")["evidence"]
        receipt("archive", "archived_evaluation", analysis="archive/analysis.json",
                groups="archive/groups",
                python=f"archive/requalification/{attempt}/python-statistics.log",
                replay="archive/requalification/complete.json")
    if platform is not None and (platform / "summary.json").exists():
        copy(platform, bundle / "platform")
        report = read(platform / "summary.json")
        if report.get("status") == "pass":
            receipt("platform", "platform", report="platform/summary.json")

    draft = bundle.parent / (bundle.name + "-draft.json")
    value = dict(candidate_id=candidate_id, identity=identity, contract="contract.json",
                 identity_report="candidate/identity.json", receipts=receipts,
                 predecessor_roles=roles)
    if draft.exists():
        v.require_matching(read(draft), value, "manifest draft")
    else:
        publish(draft, value)
    if sum(path.stat().st_size for path in bundle.rglob("*") if path.is_file()) > BUDGET["evidence_staging_bytes"]:
        raise RuntimeError("bundle staging budget exceeded")
    result = invoke(verifier, "evidence", "seal", "--bundle", bundle, "--draft", draft)
    qualification = invoke(verifier, "qualify", "--bundle", bundle)
    if not (bundle / "claims.json").exists():
        publish(bundle / "claims.json", qualification)
    print(json.dumps(result, indent=2))
    return qualification


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--trainer", type=Path, required=True)
    parser.add_argument("--verifier", type=Path, help="independent verification executable")
    parser.add_argument("--previous-attempt", type=Path, help="historical certified admission attempt")
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--offline", type=Path, required=True)
    parser.add_argument("--platform", type=Path)
    parser.add_argument("--bundle", type=Path, required=True)
    args = parser.parse_args()
    print(json.dumps(build(args.trainer.resolve(), args.candidate.resolve(),
                           args.offline.resolve(), args.platform.resolve() if args.platform else None,
                           args.bundle.resolve(), args.verifier.resolve() if args.verifier else None,
                           args.previous_attempt.resolve() if args.previous_attempt else None), indent=2))


if __name__ == "__main__":
    main()
