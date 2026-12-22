"""Pinned native and Linux runtime-inference verification and interchange."""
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
from release_qualification import publish, read
from runtime_inference import PROTOCOL, ROOT, extent, require
import verify as v

FOCUSED = (
    ("runtime", "rinnegan-arena", "runtime_inference"),
    ("compact", "rinnegan-arena", "compact_index"),
    ("phase22", "rinnegan-arena", "phase_22"),
    ("phase23", "rinnegan-arena", "phase_23"),
    ("phase25", "rinnegan-trainer", "phase_25"),
)


def gates(output):
    counts = platform.test_counts(output)
    require(counts["passed"] >= 277, f"workspace baseline regression: {counts}")
    missing = [name for name in read(PROTOCOL)["acceptance"]
               if not re.search(rf"\b{re.escape(name)}\b.*\.\.\. ok", output)]
    require(not missing, f"missing runtime scenarios: {missing}")
    return counts


def native(evidence, revision):
    target = ROOT / "target/m18-6-platform-build"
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
            "cargo", "test", "--release", "--locked", "-p", package, "--test", suite, "--", "--nocapture"), env=env)
    counts = gates(evidence.run("windows-workspace-release",
                  ("cargo", "test", "--release", "--workspace", "--locked"), env=env))
    py_output = evidence.run("windows-python", (
        sys.executable, "-m", "unittest", "discover", "-v", "-b",
        "-s", "scripts/verification", "-p", "test_*.py"), env=env)
    py_count = re.search(r"Ran (\d+) tests?", py_output)
    require(py_count is not None and int(py_count[1]) >= 110, "Python baseline missing")
    evidence.run("windows-arena-build", ("cargo", "build", "--release", "--locked", "-p", "rinnegan-arena"), env=env)
    path = evidence.path / "rinnegan-arena.exe"
    shutil.copy2(target / "release" / path.name, path)
    return {"tests": counts, "python_tests": int(py_count[1]), "executable_sha256": v.sha256(path)}


def linux(evidence, revision):
    focused = "\n".join(f"cargo test --release --locked -p {package} --test {suite} -- --nocapture >/evidence/linux-{label}.log 2>&1"
                        for label, package, suite in FOCUSED)
    shell = f"""set -eu
mkdir -p /tmp/m18-6-source
cp -a /source/Cargo.toml /source/Cargo.lock /source/rust-toolchain.toml /source/crates /source/configs /source/docs /tmp/m18-6-source/
cd /tmp/m18-6-source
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
cargo test --release --locked --workspace >/evidence/linux-workspace-release.log 2>&1
cargo build --release --locked -p rinnegan-arena >/evidence/linux-build.log 2>&1
cp target/release/rinnegan-arena /evidence/rinnegan-arena-linux
"""
    evidence.run("linux-pinned-builder", ("docker", "run", "--rm", *platform.DOCKER_LIMITS,
        "--cpus=8", *platform.mount(ROOT, "/source", True),
        *platform.mount(evidence.path, "/evidence"), "--env", "CARGO_BUILD_JOBS=8",
        "--env", f"RINNEGAN_BUILD_REVISION={revision}", "--entrypoint", "/bin/bash",
        platform.BUILDER, "-lc", shell))
    platform.require_isolated((evidence.path / "linux-arena-tree.log").read_text())
    counts = gates((evidence.path / "linux-workspace-release.log").read_text())
    return {"tests": counts, "executable_sha256": v.sha256(evidence.path / "rinnegan-arena-linux")}


def runtime_exchange(evidence, win, lin, fixtures):
    results = {}
    memory_cap = ("--platform=linux/amd64", "--memory=512m", "--memory-swap=512m")
    for encoding in ("f32", "u8"):
        reference = None
        for backend in ("file", "resident"):
            for workers in (1, 4):
                opts = ("--queries", "100", "--index-layout", "relative16", "--block-rows", "8",
                        "--cache-mib", "0", "--cache-strategy", "worker-local", "--runtime-backend",
                        backend, "--workers", str(workers), "--runtime-memory-bytes", str(448 << 20))
                label = f"{encoding}-{backend}-{workers}"
                native = v.object_receipt(evidence.run("windows-" + label, (
                    win, "compact-index-benchmark", "--blueprint", fixtures / f"linux-{encoding}.bin", *opts)),
                    "Windows runtime replay")
                restricted = v.object_receipt(evidence.run("linux-restricted-" + label, (
                    "docker", "run", "--rm", *memory_cap, *platform.DOCKER_RESTRICTIONS, "--cpus=2",
                    *platform.mount(lin, "/arena", True), *platform.mount(fixtures, "/blueprints", True),
                    "--entrypoint", "/arena", platform.BUILDER, "compact-index-benchmark",
                    "--blueprint", f"/blueprints/windows-{encoding}.bin", *opts)),
                    "restricted pinned Linux runtime replay")
                exact = {key: native[key] for key in ("rows", "blueprint_digest", "row_stream_digest")}
                v.require_matching(exact, {key: restricted[key] for key in exact}, label)
                if reference is None:
                    reference = exact
                else:
                    v.require_matching(reference, exact, label)
                results[label] = exact
    return results


def qualify(out, revision):
    status = json.loads(subprocess.check_output(["grit", "status", "--json"], cwd=ROOT, text=True))
    require(status["head"] == revision and not status["staged"] and not status["unstaged"],
            "platform verification requires committed candidate")
    out.mkdir(parents=True, exist_ok=True)
    started = time.monotonic()
    initial_free = shutil.disk_usage(out).free
    identity = {"revision": revision, "workspace_sha256": v.source_digest(ROOT),
                "lock_sha256": v.sha256(ROOT / "Cargo.lock"), "protocol_sha256": v.sha256(PROTOCOL),
                "pinned_linux": platform.BUILDER, "driver_sha256": v.sha256(Path(__file__))}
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
        publish(receipt, {"result": result, "evidence": evidence.path.name, "inventory": v.inventory(evidence.path)})
        return result, evidence.path

    with _lock_file(out / "platform.lock"):
        if request.exists():
            v.require_matching(read(request), identity, "platform request unchanged")
        else:
            publish(request, identity)
        summary = {"status": "incomplete", **identity}
        try:
            summary["windows"], win_path = stage("native", lambda evidence: native(evidence, revision))
            summary["linux"], linux_path = stage("linux", lambda evidence: linux(evidence, revision))
            v.require_matching(summary["windows"]["tests"], summary["linux"]["tests"], "platform test totals")
            win, lin = win_path / "rinnegan-arena.exe", linux_path / "rinnegan-arena-linux"

            def interchange(evidence):
                shutil.copy2(lin, evidence.path / "rinnegan-arena-linux")
                return platform.interchange(evidence, win, revision, "rinnegan:m18-6-platform")

            summary["blueprint_interchange"], fixtures = stage("blueprint", interchange)
            summary["restricted_runtime"], _ = stage("runtime", lambda evidence:
                runtime_exchange(evidence, win, lin, fixtures / "blueprints"))
            summary["status"] = "pass"
        finally:
            summary["verification_resources"] = {
                "attempt_elapsed_seconds": time.monotonic() - started,
                "retained_evidence_bytes": extent(out), "initial_free_bytes": initial_free,
                "final_free_bytes": shutil.disk_usage(out).free,
                "measurement_scope": "platform build and verification, separate from runtime timing study",
            }
            publish(out / f"summary-{time.time_ns()}.json", summary)
            if summary["status"] == "pass" and not (out / "summary.json").exists():
                publish(out / "summary.json", summary)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--revision", required=True)
    args = parser.parse_args()
    qualify(args.out.resolve(), args.revision)


if __name__ == "__main__":
    main()
