"""Milestone 17 bounded platform qualification of the integrated candidate."""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import re
import shutil
import sys
import time

import blueprint_platform as platform
import coverage_platform
import coverage_qualification as coverage
import paired_arena as paired
import paired_platform
import resident_recovery as recovery
import verify as v

ROOT = v.ROOT
SCENARIOS = {"missing_evidence", "recovery_drill", "claim_boundary"}


def test_gate(tests, output):
    if tests["passed"] < 246 or tests["failed"] != 0 or tests["ignored"] != 1:
        raise RuntimeError(f"workspace baseline missing: {tests}")
    for name in SCENARIOS:
        if not re.search(rf"\b{re.escape(name)}\b.*\.\.\. ok", output):
            raise RuntimeError(f"Phase 24 scenario did not pass: {name}")


def native(evidence, revision):
    target = ROOT / "target/m17-platform-build"
    env = dict(os.environ, RINNEGAN_BUILD_REVISION=revision, CARGO_TARGET_DIR=str(target))
    for name, args in (
        ("toolchain", ("rustc", "-Vv")),
        ("fmt", ("cargo", "fmt", "--all", "--", "--check")),
        ("clippy", ("cargo", "clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings")),
        ("phase16", ("cargo", "test", "--release", "--locked", "-p", "rinnegan-store", "--test", "phase_16")),
        ("phase22", ("cargo", "test", "--release", "--locked", "-p", "rinnegan-arena", "--test", "phase_22")),
        ("phase23", ("cargo", "test", "--release", "--locked", "-p", "rinnegan-arena", "--test", "phase_23")),
        ("phase24", ("cargo", "test", "--release", "--locked", "-p", "rinnegan-cli", "--test", "phase_24")),
        ("build", ("cargo", "build", "--release", "--locked", "-p", "rinnegan-cli", "-p", "rinnegan-arena")),
    ):
        evidence.run("windows-" + name, args, env=env)
    tree = evidence.run("windows-arena-tree", ("cargo", "tree", "--locked", "-p", "rinnegan-arena"), env=env)
    platform.require_isolated(tree)
    output = evidence.run("windows-workspace-release",
                          ("cargo", "test", "--release", "--workspace", "--locked"), env=env)
    tests = platform.test_counts(output)
    test_gate(tests, output)
    python = evidence.run("windows-python", (sys.executable, "-m", "unittest", "discover",
        "-v", "-b", "-s", "scripts/verification", "-p", "test_*.py"), env=env)
    count = re.search(r"Ran (\d+) tests?", python)
    if count is None or int(count[1]) < 76:
        raise RuntimeError("Python verification baseline missing")
    for name in coverage_platform.PYTHON_SCENARIOS:
        if not coverage_platform.python_named_passed(python, name):
            raise RuntimeError(f"Python scenario did not pass: {name}")
    golden = evidence.path / "golden"
    evidence.run("windows-statistical-golden", ("cargo", "test", "--release", "--locked", "-p",
        "rinnegan-arena", "bootstrap::tests::golden_cross_check"),
        env=dict(env, RINNEGAN_M16_GOLDEN_DIR=str(golden)))
    evidence.run("python-statistical-cross-check",
                 (sys.executable, "scripts/verification/paired_statistics.py", golden))
    suffix = ".exe" if os.name == "nt" else ""
    files = {}
    for executable in ("rinnegan", "rinnegan-arena"):
        source = target / "release" / (executable + suffix)
        destination = evidence.path / source.name
        shutil.copy2(source, destination)
        files[executable] = {"name": source.name, "sha256": v.sha256(destination)}
    return {"tests": tests, "python_tests": int(count[1]), "executables": files}


def linux(evidence, revision):
    script = """set -eu
mkdir -p /tmp/m17-source
cp -a /source/Cargo.toml /source/Cargo.lock /source/rust-toolchain.toml /source/crates /source/configs /source/docs /tmp/m17-source/
cd /tmp/m17-source
export PATH=/usr/local/cargo/bin:$PATH
rustc -Vv >/evidence/linux-toolchain.log
cargo -V >>/evidence/linux-toolchain.log
sha256sum Cargo.lock >>/evidence/linux-toolchain.log
if ! cargo fmt --version; then rustup component add rustfmt; fi
if ! cargo clippy --version; then rustup component add clippy; fi
cargo fmt --all -- --check >/evidence/linux-fmt.log 2>&1
cargo clippy --workspace --all-targets --locked -- -D warnings >/evidence/linux-clippy.log 2>&1
cargo tree --locked -p rinnegan-arena >/evidence/linux-arena-tree.log 2>&1
cargo test --release --locked -p rinnegan-store --test phase_16 >/evidence/linux-phase16.log 2>&1
cargo test --release --locked -p rinnegan-arena --test phase_22 >/evidence/linux-phase22.log 2>&1
cargo test --release --locked -p rinnegan-arena --test phase_23 >/evidence/linux-phase23.log 2>&1
cargo test --release --locked -p rinnegan-cli --test phase_24 >/evidence/linux-phase24.log 2>&1
cargo test --release --locked --workspace >/evidence/linux-workspace-release.log 2>&1
cargo build --release --locked -p rinnegan-cli -p rinnegan-arena >/evidence/linux-build.log 2>&1
cp target/release/rinnegan /evidence/rinnegan-linux
cp target/release/rinnegan-arena /evidence/rinnegan-arena-linux
"""
    evidence.run("linux-pinned-builder", ("docker", "run", "--rm", *platform.DOCKER_LIMITS,
        "--cpus=8", *platform.mount(ROOT, "/source", True),
        *platform.mount(evidence.path, "/evidence"), "--env", "CARGO_BUILD_JOBS=8",
        "--env", f"RINNEGAN_BUILD_REVISION={revision}", "--entrypoint", "/bin/bash",
        platform.BUILDER, "-lc", script))
    read = lambda name: (evidence.path / f"linux-{name}.log").read_text(encoding="utf-8")
    platform.require_isolated(read("arena-tree"))
    tests = platform.test_counts(read("workspace-release"))
    test_gate(tests, read("workspace-release"))
    return {"tests": tests, "executables": {
        name: {"name": name + "-linux", "sha256": v.sha256(evidence.path / (name + "-linux"))}
        for name in ("rinnegan", "rinnegan-arena")}}


def checkpoint_interchange(evidence, win, lin):
    """Two fresh micro controls and both directions of native generation restore."""
    exchange = evidence.path / "exchange"
    exchange.mkdir()
    model = ROOT / "target/verification/m13-micro-final/disabled/runs/micro-r1-average-seed17/cards"
    for label in ("windows", "linux"):
        recovery.fixture(ROOT, exchange / label, model)
    run = Path("runs") / recovery.RUN_ID

    def windows(label, *args):
        return evidence.run(label, (win, *args), cwd=exchange, sample_memory=True)

    def linux_run(label, *args):
        return evidence.run(label, ("docker", "run", "--rm", *platform.DOCKER_LIMITS,
            *platform.DOCKER_RESTRICTIONS, "--cpus=2",
            *platform.mount(lin, "/trainer", True), *platform.mount(exchange, "/exchange"),
            "--workdir", "/exchange", "--entrypoint", "/trainer", platform.BUILDER,
            *args))

    original = {}
    for label, runner in (("windows", windows), ("linux", linux_run)):
        boundary = recovery.boundary(runner(label + "-train-48", "resident", "--config",
            f"{label}/configs/micro-r0.toml", "--checkpoint", "--until-pass", "48"), 48)
        original[label] = recovery.semantic_boundary(boundary)
        shutil.copytree(exchange / label / run, exchange / ("from-" + label))
    v.require_matching(original["windows"], original["linux"], "native 48-pass controls")
    final = {}
    for host, peer, runner in (("windows", "linux", windows), ("linux", "windows", linux_run)):
        peer_run = "from-" + peer
        zero = recovery.boundary(runner(host + "-zero-peer", "resume", "--run", peer_run,
            "--additional-epochs", "0"), 48)
        v.require_matching(recovery.semantic_boundary(zero), original[peer], "peer restore")
        continued = recovery.boundary(runner(host + "-continue-peer", "resume", "--run", peer_run,
            "--additional-epochs", "72"), 120)
        runner(host + "-export-peer", "export", "--run", peer_run, "--policy", "current-v1",
               "--encoding", "f32", "--output", "./" + host + ".f32.bin")
        policy_sha = v.sha256(exchange / (host + ".f32.bin"))
        v.require_matching(policy_sha, recovery.POLICY_SHA256, "peer continuation policy")
        final[host] = {"peer": peer, "boundary": recovery.semantic_boundary(continued), "policy_sha256": policy_sha}
    v.require_matching(final["windows"]["boundary"], final["linux"]["boundary"], "continued boundaries")
    return {"status": "pass", "profile": "micro", "durable_boundary": 48,
            "continuation_boundary": 120, "bidirectional": True, "results": final}


def qualify(out, revision):
    out.mkdir(parents=True, exist_ok=True)
    initial = v.source_digest(ROOT)
    request = {"schema": "release-platform-v1", "revision": revision, "workspace_sha256": initial,
               "lock_sha256": v.sha256(ROOT / "Cargo.lock"),
               "contract_sha256": v.sha256(ROOT / "docs/decisions/release-qualification-v1.json"),
               "pinned_linux": platform.BUILDER,
               "dockerfile_sha256": v.sha256(ROOT / "Dockerfile"),
               "dockerignore_sha256": v.sha256(ROOT / ".dockerignore"),
               "script_sha256": {name: v.sha256(ROOT / "scripts/verification" / name) for name in (
                   "release_platform.py", "blueprint_platform.py", "paired_platform.py",
                   "resident_recovery.py", "coverage_platform.py", "paired_statistics.py", "verify.py")}}
    summary = {"status": "incomplete", **request}

    def verify_identity():
        v.require_matching(v.source_digest(ROOT), initial, "integrated workspace identity")
        v.require_matching(v.sha256(ROOT / "Dockerfile"), request["dockerfile_sha256"], "Dockerfile")
        v.require_matching(v.sha256(ROOT / ".dockerignore"), request["dockerignore_sha256"], ".dockerignore")
        v.require_matching(v.sha256(ROOT / "docs/decisions/release-qualification-v1.json"),
                           request["contract_sha256"], "release contract")
        for name, digest in request["script_sha256"].items():
            v.require_matching(v.sha256(ROOT / "scripts/verification" / name), digest, name)

    def stage(name, execute):
        verify_identity()
        receipt_path = out / (name + "-complete.json")
        if receipt_path.exists():
            receipt = paired.read(receipt_path)
            evidence_path = out / receipt["evidence"]
            v.require_matching(v.inventory(evidence_path), receipt["inventory"], "preserved " + name)
            return receipt["result"], evidence_path
        evidence = v.Evidence(out / f"{name}-{time.time_ns()}")
        result = execute(evidence)
        verify_identity()
        paired.publish(receipt_path, {"result": result, "evidence": evidence.path.name,
                                     "inventory": v.inventory(evidence.path)})
        return result, evidence.path

    with coverage._lock_file(out / "platform.lock"):
        paired.publish(out / "request.json", request)
        try:
            summary["windows"], windows_path = stage("native", lambda evidence: native(evidence, revision))
            summary["linux"], linux_path = stage("linux", lambda evidence: linux(evidence, revision))
            v.require_matching(summary["windows"]["tests"], summary["linux"]["tests"], "platform test totals")
            win = windows_path / summary["windows"]["executables"]["rinnegan"]["name"]
            win_arena = windows_path / summary["windows"]["executables"]["rinnegan-arena"]["name"]
            lin = linux_path / "rinnegan-linux"
            lin_arena = linux_path / "rinnegan-arena-linux"
            summary["checkpoint_interchange"], _ = stage("checkpoint", lambda evidence:
                checkpoint_interchange(evidence, win, lin))

            def blueprint_exchange(evidence):
                shutil.copy2(lin_arena, evidence.path / "rinnegan-arena-linux")
                return platform.interchange(evidence, win_arena, revision, "rinnegan:m17-platform")

            def group_exchange(evidence):
                shutil.copy2(lin_arena, evidence.path / "rinnegan-arena-linux")
                return paired_platform.interchange(evidence, win_arena, revision, "rinnegan:m17-platform")

            summary["blueprint_interchange"], _ = stage("blueprint", blueprint_exchange)
            summary["group_interchange"], _ = stage("groups", group_exchange)
            verify_identity()
            summary["status"] = "pass"
        finally:
            paired.publish(out / f"summary-{time.time_ns()}.json", summary)
            if summary["status"] == "pass":
                paired.publish(out / "summary.json", summary)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--revision", required=True)
    args = parser.parse_args()
    qualify(args.out.resolve(), args.revision)


if __name__ == "__main__":
    main()
