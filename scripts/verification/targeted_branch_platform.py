"""Milestone 19 locked native and pinned Linux acceptance receipts."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

import blueprint_platform as platform
from coverage_qualification import _lock_file
from persistence_memory_study import parse_command_json
from release_qualification import publish, read
import verify as v

ROOT = v.ROOT
FOCUSED = (
    ("targeted", "rinnegan-trainer", "targeted_branch"),
    ("phase25", "rinnegan-trainer", "phase_25"),
    ("phase24", "rinnegan-cli", "phase_24"),
    ("phase23", "rinnegan-arena", "phase_23"),
    ("runtime", "rinnegan-arena", "runtime_inference"),
)
SCENARIOS = {
    "trigger_binding", "proposal_support", "weighted_oracle", "r1_noop",
    "sibling_isolation", "fork_resume", "atomic_refusal", "equal_work",
    "coverage_verdict",
}


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def gates(output):
    counts = platform.test_counts(output)
    require(counts["passed"] >= 291 and counts["ignored"] == 1,
            f"Milestone 18.6 workspace baseline missing: {counts}")
    missing = sorted(name for name in SCENARIOS
                     if not re.search(rf"\b{re.escape(name)}\b.*\.\.\. ok", output))
    require(not missing, f"missing Milestone 19 acceptance scenarios: {missing}")
    return counts


def native(evidence, revision):
    target = ROOT / "target/m19-platform-build"
    env = dict(os.environ, RINNEGAN_BUILD_REVISION=revision, CARGO_TARGET_DIR=str(target),
               PYTHONDONTWRITEBYTECODE="1")
    for label, args in (
        ("toolchain", ("rustc", "-Vv")),
        ("fmt", ("cargo", "fmt", "--all", "--", "--check")),
        ("clippy", ("cargo", "clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings")),
    ):
        evidence.run("windows-" + label, args, env=env)
    tree = evidence.run("windows-arena-tree", ("cargo", "tree", "--locked", "-p", "rinnegan-arena"), env=env)
    platform.require_isolated(tree)
    for label, package, suite in FOCUSED:
        evidence.run("windows-" + label, (
            "cargo", "test", "--release", "--locked", "-p", package, "--test", suite,
            "--", "--nocapture",
        ), env=env)
    counts = gates(evidence.run("windows-workspace-release", (
        "cargo", "test", "--release", "--workspace", "--locked",
    ), env=env))
    py_output = evidence.run("windows-python", (
        sys.executable, "-m", "unittest", "discover", "-v", "-b",
        "-s", "scripts/verification", "-p", "test_*.py",
    ), env=env)
    py_count = re.search(r"Ran (\d+) tests?", py_output)
    require(py_count is not None and int(py_count[1]) >= 117, "Python baseline missing")
    evidence.run("windows-build", (
        "cargo", "build", "--release", "--locked", "-p", "rinnegan-cli", "-p", "rinnegan-arena",
    ), env=env)
    executables = {}
    for name in ("rinnegan", "rinnegan-arena", "targeted-trigger-audit"):
        destination = evidence.path / (name + ".exe")
        shutil.copy2(target / "release" / destination.name, destination)
        executables[name] = v.sha256(destination)
    return {"tests": counts, "python_tests": int(py_count[1]), "executables": executables}


def linux(evidence, revision):
    focused = "\n".join(
        f"cargo test --release --locked -p {package} --test {suite} -- --nocapture >/evidence/linux-{label}.log 2>&1"
        for label, package, suite in FOCUSED
    )
    shell = f"""set -eu
mkdir -p /tmp/m19-source
cp -a /source/Cargo.toml /source/Cargo.lock /source/rust-toolchain.toml /source/crates /source/configs /source/docs /tmp/m19-source/
cd /tmp/m19-source
export PATH=/usr/local/cargo/bin:$PATH
rustc -Vv >/evidence/linux-toolchain.log
cargo -V >>/evidence/linux-toolchain.log
sha256sum Cargo.lock >>/evidence/linux-toolchain.log
if ! cargo fmt --version; then rustup component add rustfmt; fi
if ! cargo clippy --version; then rustup component add clippy; fi
cargo fmt --all -- --check >/evidence/linux-fmt.log 2>&1
cargo clippy --workspace --all-targets --locked -- -D warnings >/evidence/linux-clippy.log 2>&1
cargo tree --locked -p rinnegan-arena >/evidence/linux-arena-tree.log 2>&1
{focused}
cargo test --release --workspace --locked >/evidence/linux-workspace-release.log 2>&1
cargo build --release --locked -p rinnegan-cli -p rinnegan-arena >/evidence/linux-build.log 2>&1
cp target/release/rinnegan /evidence/rinnegan-linux
cp target/release/rinnegan-arena /evidence/rinnegan-arena-linux
cargo test --release --locked -p rinnegan-trainer --test targeted_branch --no-run --message-format=json >/evidence/linux-test-artifacts.jsonl
"""
    evidence.run("linux-pinned-builder", (
        "docker", "run", "--rm", *platform.DOCKER_LIMITS, "--cpus=8",
        *platform.mount(ROOT, "/source", True), *platform.mount(evidence.path, "/evidence"),
        "--env", "CARGO_BUILD_JOBS=8", "--env", f"RINNEGAN_BUILD_REVISION={revision}",
        platform.BUILDER, "/bin/bash", "-lc",
        shell + r"""test_path=$(sed -n 's/.*"executable":"\([^"]*\/targeted_branch-[^"]*\)".*/\1/p' /evidence/linux-test-artifacts.jsonl)
test -n "$test_path"
cp "$test_path" /evidence/targeted-branch-linux
""",
    ))
    platform.require_isolated((evidence.path / "linux-arena-tree.log").read_text())
    counts = gates((evidence.path / "linux-workspace-release.log").read_text())
    return {"tests": counts, "executables": {
        name: v.sha256(evidence.path / (name + "-linux"))
        for name in ("rinnegan", "rinnegan-arena")
    }}


def trigger(evidence, win_path):
    destination = evidence.path / "audit"
    evidence.run("trigger", (
        sys.executable, "-B", ROOT / "scripts/verification/targeted_trigger.py",
        "--out", destination, "--auditor", win_path / "targeted-trigger-audit.exe",
    ))
    receipt = read(destination / "trigger-receipt.json")
    require(receipt["admitted"] is False, "actual parent unexpectedly admitted; require protocol review")
    v.require_matching(receipt["counts"], {
        "discovery": {"represented_parent_absent_child": 32, "child_already_represented": 0, "earlier_divergence": 0},
        "parent": {"represented_parent_absent_child": 5, "child_already_represented": 2, "earlier_divergence": 25},
    }, "actual parent admission reconciliation")
    return {"counts": receipt["counts"], "receipt_sha256": v.sha256(destination / "trigger-receipt.json")}


def restricted(evidence, linux_path):
    output = evidence.run("linux-restricted-targeted", (
        "docker", "run", "--rm", "--platform=linux/amd64", "--memory=512m",
        "--memory-swap=512m", "--cpus=2", *platform.DOCKER_RESTRICTIONS,
        "--tmpfs", "/tmp:rw,size=256m",
        *platform.mount(ROOT, "/tmp/m19-source", True),
        *platform.mount(linux_path / "targeted-branch-linux", "/targeted-test", True),
        "--workdir", "/tmp/m19-source/crates/trainer",
        "--entrypoint", "/targeted-test", platform.BUILDER, "--nocapture", "--test-threads=2",
    ))
    require(re.search(r"test result: ok\. \d+ passed; 0 failed", output),
            "restricted targeted fixture did not pass")
    return {"test_executable_sha256": v.sha256(linux_path / "targeted-branch-linux")}


def interchange(evidence, win_path, linux_path, fixture_run, selection, fixture_manifest):
    """Fork the same verified parent on both platforms, then exchange artifacts."""
    origin = v.inventory(fixture_run)
    require(origin, "missing treatment checkpoint fixture")
    fixture = read(fixture_manifest)
    require(Path(fixture["treatment"]["run"]).resolve() == fixture_run, "sealed fixture treatment")
    require(Path(fixture["selection"]).resolve() == selection, "sealed fixture selection")
    parent = Path(fixture["parent_run"])
    parent_inventory = v.inventory(parent)
    copied_parent = evidence.path / "parent"
    shutil.copytree(parent, copied_parent)
    v.require_matching(v.inventory(copied_parent), parent_inventory, "copied parent")
    model = Path(fixture["model"])
    shutil.copytree(model.parent, evidence.path / "model")
    v.require_matching(v.inventory(model.parent), v.inventory(evidence.path / "model"), "copied model")
    shutil.copy2(selection, evidence.path / "selection.json")
    fork = evidence.path / "fork.json"
    shutil.copy2(fixture["treatment"]["fork"], fork)
    config_source = Path(fixture["treatment"]["config"])
    text = config_source.read_text(encoding="utf-8")
    config_paths = {}
    runs = {}
    for system in ("windows", "linux"):
        config_dir = evidence.path / system / "configs"
        shutil.copytree(config_source.parent, config_dir)
        config = config_dir / config_source.name
        artifact = (evidence.path / "model" / model.name).as_posix() if system == "windows" else "/exchange/model/" + model.name
        replacement, count = re.subn(r'^artifact = "[^"]+"$', f'artifact = "{artifact}"', text, flags=re.MULTILINE)
        require(count == 1, "fixture model configuration not uniquely bound")
        config.write_text(replacement, encoding="utf-8")
        config_paths[system] = config
        runs[system] = evidence.path / system / "runs" / Path(fixture["treatment"]["run"]).name

    def exchange(label, system, executable, *args):
        def translate(arg):
            if isinstance(arg, Path):
                return "/exchange/" + arg.relative_to(evidence.path).as_posix()
            return str(arg)

        if system == "windows":
            command = (win_path / (executable + ".exe"), *args)
        else:
            command = (
                "docker", "run", "--rm", *platform.DOCKER_LIMITS,
                "--cpus=2", *platform.DOCKER_RESTRICTIONS,
                "--tmpfs", "/tmp:rw,size=256m",
                *platform.mount(evidence.path, "/exchange"),
                *platform.mount(linux_path / (executable + "-linux"), "/bin/rinnegan-m19", True),
                "--workdir", "/exchange", "--entrypoint", "/bin/rinnegan-m19",
                platform.BUILDER, *(translate(arg) for arg in args),
            )
        return parse_command_json(evidence.run(label, command, cwd=evidence.path))

    semantic_fields = ("next_pass", "logical_digest", "rows", "slots", "counters",
                       "seat_passes", "learning_fingerprint", "targeted_work")

    def semantic(state):
        return {key: state[key] for key in semantic_fields}

    states = {}
    for system in ("windows", "linux"):
        activated = exchange(f"{system}-fork", system, "rinnegan",
                             "resident", "--config", config_paths[system], "--checkpoint",
                             "--import-run", copied_parent, "--targeted-fork", fork,
                             "--until-pass", str(fixture["activation_pass"]))
        v.require_matching(activated["next_pass"], fixture["activation_pass"], "initial fork boundary")
        v.require_matching(activated["logical_digest"], read(fork)["parent_logical_digest"], "initial fork logical digest")
        states[system] = exchange(f"{system}-continue", system, "rinnegan",
                                  "resume", "--run", runs[system], "--additional-epochs", str(fixture["epochs"]))
    v.require_matching(semantic(states["windows"]), semantic(states["linux"]), "cross-platform continuation")
    blobs = {}
    for system, state in states.items():
        run = runs[system]
        manifest = read(run / "checkpoints" / state["selected_generation"] / "manifest.json")
        blob = manifest["trainer"]["targeted_blob"]
        payload = run / f"targeted-state-{blob['digest']}.json"
        v.require_matching(payload.stat().st_size, blob["bytes"], "targeted sidecar size")
        blobs[system] = {"identity": blob, "sha256": v.sha256(payload)}
    v.require_matching(blobs["windows"], blobs["linux"], "targeted checkpoint sidecar bytes")

    for system, other in (("windows", "linux"), ("linux", "windows")):
        run = runs[other]
        before = v.inventory(run)
        restored = exchange(system + "-cross-restore", system, "rinnegan",
                            "resume", "--run", run, "--additional-epochs", "0")
        v.require_matching(semantic(restored), semantic(states[other]), system + " cross-restore")
        v.require_matching(v.inventory(run), before, "zero-work restore inventory")
        source = evidence.path / f"{system}.f32.bin"
        exported = exchange(system + "-cross-export", system, "rinnegan",
                            "export", "--run", run, "--policy", "current-v1", "--encoding", "f32",
                            "--output", source)
        v.require_matching(exported["next_pass"], restored["next_pass"], "cross-export boundary")
        exchange(system + "-blueprint", system, "rinnegan-arena",
                 "export", "--source", source, "--encoding", "f32", "--buckets", "4,4,4",
                 "--variant", "R1", "--variant-fingerprint", restored["learning_fingerprint"],
                 "--generation", str(exported["recovery"]["identity"]["generation"]),
                 "--expected-source-digest", exported["policy_digest"],
                 "--output", evidence.path / f"{system}.blueprint")
    result = {"continuation": semantic(states["windows"]), "targeted_checkpoint": blobs["windows"]}
    for suffix in ("f32.bin", "blueprint"):
        first = v.sha256(evidence.path / f"windows.{suffix}")
        v.require_matching(first, v.sha256(evidence.path / f"linux.{suffix}"), suffix)
        result[suffix + "_sha256"] = first

    rules = runs["windows"] / "config/rules/sixmax-v1.toml"
    model = evidence.path / "model/manifest.json"
    protocol = v.sha256(ROOT / "docs/decisions/targeted-branch-v1.json")
    for batch in (1, 2):
        for system in ("windows", "linux"):
            exchange(f"{system}-corpus-{batch}", system, "rinnegan-arena",
                     "targeted-corpus", "--rules", rules, "--batch", str(batch),
                     "--output", evidence.path / f"{system}-corpus-{batch}.jsonl")
        for system, other in (("windows", "linux"), ("linux", "windows")):
            exchange(f"{system}-cross-diagnostics-{batch}", system, "rinnegan-arena",
                     "targeted-diagnostics", "--rules", rules, "--model", model,
                     "--blueprint", evidence.path / f"{other}.blueprint",
                     "--batch", str(batch), "--corpus", evidence.path / f"{other}-corpus-{batch}.jsonl",
                     "--selection", evidence.path / "selection.json", "--protocol-sha256", protocol,
                     "--output", evidence.path / f"{system}-diagnostics-{batch}.jsonl")
        for kind in ("corpus", "diagnostics"):
            digest = v.sha256(evidence.path / f"windows-{kind}-{batch}.jsonl")
            v.require_matching(digest, v.sha256(evidence.path / f"linux-{kind}-{batch}.jsonl"), kind)
            result[f"{kind}_{batch}_sha256"] = digest
    v.require_matching(v.inventory(fixture_run), origin, "sealed treatment fixture preserved")
    v.require_matching(v.inventory(parent), parent_inventory, "original parent preserved")
    v.require_matching(v.inventory(copied_parent), parent_inventory, "copied parent preserved")
    return result


def qualify(out, revision, fixture_run, selection, fixture_manifest):
    status = json.loads(subprocess.check_output(["grit", "status", "--json"], cwd=ROOT, text=True))
    require(status["head"] == revision and not status["staged"] and not status["unstaged"],
            "platform verification requires committed candidate")
    require(not any(path.startswith(("crates/", "configs/", "docs/decisions/", "scripts/verification/"))
                    and "__pycache__" not in path for path in status["untracked"]),
            "untracked compiled or verification inputs")
    out.mkdir(parents=True, exist_ok=True)
    identity = {
        "revision": revision, "workspace_sha256": v.source_digest(ROOT),
        "lock_sha256": v.sha256(ROOT / "Cargo.lock"), "pinned_linux": platform.BUILDER,
        "driver_sha256": v.sha256(Path(__file__)),
        "protocol_sha256": v.sha256(ROOT / "docs/decisions/targeted-branch-v1.json"),
        "fixture_inventory": v.inventory(fixture_run),
        "fixture_selection_sha256": v.sha256(selection),
        "fixture_manifest_sha256": v.sha256(fixture_manifest),
    }
    started = time.monotonic()
    initial_free = shutil.disk_usage(out).free
    request = out / "request.json"

    def stage(label, runner):
        require(v.source_digest(ROOT) == identity["workspace_sha256"], "source changed")
        receipt = out / (label + "-complete.json")
        if receipt.exists():
            sealed = read(receipt)
            path = out / sealed["evidence"]
            v.require_matching(v.inventory(path), sealed["inventory"], "sealed " + label)
            return sealed["result"], path
        evidence = v.Evidence(out / f"{label}-{time.time_ns()}")
        result = runner(evidence)
        require(v.source_digest(ROOT) == identity["workspace_sha256"], "source changed")
        publish(receipt, {
            "result": result, "evidence": evidence.path.name, "inventory": v.inventory(evidence.path),
        })
        return result, evidence.path

    with _lock_file(out / "platform.lock"):
        if request.exists():
            v.require_matching(read(request), identity, "platform request unchanged")
        else:
            publish(request, identity)
        summary = {"status": "incomplete", **identity}
        try:
            summary["windows"], win_path = stage("native", lambda evidence: native(evidence, revision))
            summary["trigger"], _ = stage("trigger", lambda evidence: trigger(evidence, win_path))
            summary["linux"], linux_path = stage("linux", lambda evidence: linux(evidence, revision))
            v.require_matching(summary["windows"]["tests"], summary["linux"]["tests"], "platform test totals")
            summary["restricted"], _ = stage("restricted", lambda evidence: restricted(evidence, linux_path))
            summary["interchange"], _ = stage("interchange", lambda evidence:
                interchange(evidence, win_path, linux_path, fixture_run, selection, fixture_manifest))
            summary["status"] = "pass"
        finally:
            summary["verification_resources"] = {
                "attempt_elapsed_seconds": time.monotonic() - started,
                "initial_free_bytes": initial_free, "final_free_bytes": shutil.disk_usage(out).free,
            }
            publish(out / f"summary-{time.time_ns()}.json", summary)
            if summary["status"] == "pass" and not (out / "summary.json").exists():
                publish(out / "summary.json", summary)


def retry_interchange(out, revision, fixture_run, selection, fixture_manifest):
    """Reuse exact sealed build/test stages after a verification-driver correction."""
    request = read(out / "request.json")
    v.require_matching(request["revision"], revision, "original measured binary revision")
    v.require_matching(request["workspace_sha256"], v.source_digest(ROOT), "unchanged compiled workspace")
    v.require_matching(request["fixture_inventory"], v.inventory(fixture_run), "unchanged treatment fixture")
    v.require_matching(request["fixture_selection_sha256"], v.sha256(selection), "unchanged fixture selection")
    require(not (out / "summary.json").exists(), "platform qualification already complete")
    started = time.monotonic()
    initial_free = shutil.disk_usage(out).free
    summary = {"status": "incomplete", **request}
    stage_paths = {}
    prior_receipts = {}
    with _lock_file(out / "platform.lock"):
        for label in ("native", "trigger", "linux", "restricted"):
            receipt = out / (label + "-complete.json")
            sealed = read(receipt)
            evidence = out / sealed["evidence"]
            v.require_matching(v.inventory(evidence), sealed["inventory"], "sealed previous " + label)
            stage_paths[label] = evidence
            prior_receipts[label] = v.sha256(receipt)
            summary["windows" if label == "native" else label] = sealed["result"]
        v.require_matching(summary["windows"]["tests"], summary["linux"]["tests"], "platform test totals")
        correction = {
            "original_request_sha256": v.sha256(out / "request.json"),
            "compiled_workspace_sha256": v.source_digest(ROOT),
            "corrected_driver_sha256": v.sha256(Path(__file__)),
            "fixture_manifest_sha256": v.sha256(fixture_manifest),
            "prior_stage_receipts": prior_receipts,
        }
        correction_path = out / f"interchange-retry-request-{correction['corrected_driver_sha256'][:12]}.json"
        if correction_path.exists():
            v.require_matching(read(correction_path), correction, "unchanged interchange retry request")
        else:
            publish(correction_path, correction)
        summary["interchange_retry_request"] = correction_path.name
        summary["interchange_retry_request_sha256"] = v.sha256(correction_path)
        try:
            evidence = v.Evidence(out / f"interchange-retry-{time.time_ns()}")
            summary["interchange"] = interchange(
                evidence, stage_paths["native"], stage_paths["linux"],
                fixture_run, selection, fixture_manifest,
            )
            v.require_matching(request["workspace_sha256"], v.source_digest(ROOT), "compiled workspace unchanged")
            publish(out / "interchange-complete.json", {
                "result": summary["interchange"], "evidence": evidence.path.name,
                "inventory": v.inventory(evidence.path),
                "retry_request_sha256": v.sha256(correction_path),
            })
            summary["status"] = "pass"
        finally:
            summary["verification_resources"] = {
                "attempt_elapsed_seconds": time.monotonic() - started,
                "initial_free_bytes": initial_free, "final_free_bytes": shutil.disk_usage(out).free,
                "scope": "interchange retry; previous platform attempts retained",
            }
            publish(out / f"summary-{time.time_ns()}.json", summary)
            if summary["status"] == "pass":
                publish(out / "summary.json", summary)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--revision", required=True)
    parser.add_argument("--fixture-run", type=Path, required=True)
    parser.add_argument("--selection", type=Path, required=True)
    parser.add_argument("--fixture-manifest", type=Path, required=True)
    parser.add_argument("--resume-interchange", action="store_true")
    args = parser.parse_args()
    operation = retry_interchange if args.resume_interchange else qualify
    operation(args.out.resolve(), args.revision, args.fixture_run.resolve(),
              args.selection.resolve(), args.fixture_manifest.resolve())


if __name__ == "__main__":
    main()
