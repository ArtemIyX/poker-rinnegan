"""Locked native and pinned platform qualification for Milestone 18.5."""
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
import coverage_qualification as coverage
import paired_arena as paired
import resident_recovery as recovery
from persistence_memory_study import parse_command_json
import verify as v

ROOT = v.ROOT
PROTOCOL = ROOT / "docs/decisions/persistence-and-blueprint-memory-v1.json"
FOCUSED = (
    ("persistence", "rinnegan-cli", "persistence_modes"),
    ("compact", "rinnegan-arena", "compact_index"),
    ("phase16", "rinnegan-store", "phase_16"),
    ("phase22", "rinnegan-arena", "phase_22"),
    ("phase24", "rinnegan-cli", "phase_24"),
    ("phase25", "rinnegan-trainer", "phase_25"),
)
SCENARIOS = {
    "save_matrix", "continuous_parity", "graceful_stop", "latest_only_atomic",
    "compressed_resume", "blueprint_only", "compact_index", "verified_cache",
    "occupancy_parity",
}


def gates(output):
    counts = platform.test_counts(output)
    if counts["passed"] < 260 or counts["failed"] or counts["ignored"] != 1:
        raise RuntimeError(f"workspace baseline mismatch: {counts}")
    missing = {name for name in SCENARIOS
               if not re.search(rf"\b{re.escape(name)}\b.*\.\.\. ok", output)}
    if missing:
        raise RuntimeError(f"missing named acceptance scenarios: {sorted(missing)}")
    return counts


def native(evidence, revision):
    target = ROOT / "target/m18-5-platform-build"
    env = dict(os.environ, RINNEGAN_BUILD_REVISION=revision, CARGO_TARGET_DIR=str(target),
               PYTHONDONTWRITEBYTECODE="1")
    commands = [
        ("toolchain", ("rustc", "-Vv")),
        ("fmt", ("cargo", "fmt", "--all", "--", "--check")),
        ("clippy", ("cargo", "clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings")),
    ]
    commands.extend((label, ("cargo", "test", "--release", "--locked", "-p", package, "--test", suite))
                    for label, package, suite in FOCUSED)
    for label, args in commands:
        evidence.run("windows-" + label, args, env=env)
    tree = evidence.run("windows-arena-tree", ("cargo", "tree", "--locked", "-p", "rinnegan-arena"), env=env)
    platform.require_isolated(tree)
    output = evidence.run("windows-workspace-release",
                          ("cargo", "test", "--release", "--workspace", "--locked"), env=env)
    counts = gates(output)
    python = evidence.run("windows-python", (
        sys.executable, "-m", "unittest", "discover", "-v", "-b",
        "-s", "scripts/verification", "-p", "test_*.py"), env=env)
    count = re.search(r"Ran (\d+) tests?", python)
    if count is None or int(count[1]) < 100:
        raise RuntimeError("Python verification baseline missing")
    evidence.run("windows-build", ("cargo", "build", "--release", "--locked",
                                   "-p", "rinnegan-cli", "-p", "rinnegan-arena"), env=env)
    files = {}
    for executable in ("rinnegan", "rinnegan-arena"):
        suffix = ".exe" if os.name == "nt" else ""
        name = executable + suffix
        shutil.copy2(target / "release" / name, evidence.path / name)
        files[executable] = {"name": name, "sha256": v.sha256(evidence.path / name)}
    return {"tests": counts, "python_tests": int(count[1]), "executables": files}


def linux(evidence, revision):
    focused = "\n".join(
        f"cargo test --release --locked -p {package} --test {suite} >/evidence/linux-{label}.log 2>&1"
        for label, package, suite in FOCUSED)
    script = f"""set -eu
mkdir -p /tmp/m18-5-source
cp -a /source/Cargo.toml /source/Cargo.lock /source/rust-toolchain.toml /source/crates /source/configs /source/docs /tmp/m18-5-source/
cd /tmp/m18-5-source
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
cargo build --release --locked -p rinnegan-cli -p rinnegan-arena >/evidence/linux-build.log 2>&1
cp target/release/rinnegan /evidence/rinnegan-linux
cp target/release/rinnegan-arena /evidence/rinnegan-arena-linux
"""
    evidence.run("linux-pinned-builder", ("docker", "run", "--rm", *platform.DOCKER_LIMITS,
        "--cpus=8", *platform.mount(ROOT, "/source", True),
        *platform.mount(evidence.path, "/evidence"), "--env", "CARGO_BUILD_JOBS=8",
        "--env", f"RINNEGAN_BUILD_REVISION={revision}", "--entrypoint", "/bin/bash",
        platform.BUILDER, "-lc", script))
    read = lambda label: (evidence.path / f"linux-{label}.log").read_text(encoding="utf-8")
    platform.require_isolated(read("arena-tree"))
    counts = gates(read("workspace-release"))
    return {"tests": counts, "executables": {
        name: {"name": name + "-linux", "sha256": v.sha256(evidence.path / (name + "-linux"))}
        for name in ("rinnegan", "rinnegan-arena")}}


def compressed_fixture(destination, level):
    model = ROOT / "target/verification/m13-micro-final/disabled/runs/micro-r1-average-seed17/cards"
    v.setup_micro_fixture(ROOT, destination, model)
    config = (ROOT / "configs/micro-r1-96.toml").read_text(encoding="utf-8")
    config = config.replace("schema = 1", "schema = 2").replace("other_mib = 16", "other_mib = 32")
    config = config.replace("internal_mib = 320", "internal_mib = 336")
    if level is not None:
        config += f'checkpoint_codec = "zstd"\nzstd_level = {level}\n'
    config += 'save_policy = "periodic"\nexport_blueprint = "none"\n'
    (destination / "configs/micro-r1-96.toml").write_text(config, encoding="utf-8")


def checkpoint_exchange(evidence, win, lin):
    """Produce both codec levels natively and resume each on its peer."""
    exchange = evidence.path / "exchange"
    exchange.mkdir()
    run = "runs/micro-r1-96-seed17"

    def windows(label, *args):
        return evidence.run(label, (win, *args), cwd=exchange, sample_memory=True)

    def linux_run(label, *args):
        return evidence.run(label, ("docker", "run", "--rm", *platform.DOCKER_LIMITS,
            *platform.DOCKER_RESTRICTIONS, "--cpus=2",
            *platform.mount(lin, "/trainer", True), *platform.mount(exchange, "/exchange"),
            "--workdir", "/exchange", "--entrypoint", "/trainer", platform.BUILDER, *args))

    def boundary(output, expected):
        receipt = parse_command_json(output)
        v.training_receipt(json.dumps(receipt), expected)
        if receipt["last_committed_pass"] != expected or receipt["last_durable_pass"] != expected:
            raise RuntimeError("checkpoint was not durably committed")
        return recovery.semantic_boundary(receipt)

    results = {}
    for level in (None, 1, 3):
        codec = "raw" if level is None else f"zstd{level}"
        original = {}
        for label, runner in (("windows", windows), ("linux", linux_run)):
            arm = f"{codec}-{label}"
            compressed_fixture(exchange / arm, level)
            output = runner(arm + "-train96", "resident", "--checkpoint", "--config",
                            f"{arm}/configs/micro-r1-96.toml", "--until-pass", "96")
            original[label] = boundary(output, 96)
            shutil.copytree(exchange / arm / run, exchange / f"from-{arm}")
        v.require_matching(original["windows"], original["linux"], f"{codec} control")
        final = {}
        for label, peer, runner in (("windows", "linux", windows), ("linux", "windows", linux_run)):
            peer_run = f"from-{codec}-{peer}"
            zero = runner(f"{codec}-{label}-restore-peer", "resume", "--run", peer_run,
                          "--additional-epochs", "0")
            v.require_matching(boundary(zero, 96), original[peer], f"{codec} peer restore")
            continued = runner(f"{codec}-{label}-continue-peer", "resume", "--run", peer_run,
                               "--additional-epochs", "1")
            policy = f"{codec}-{label}.f32.bin"
            runner(f"{codec}-{label}-export", "export", "--run", peer_run,
                   "--policy", "current-v1", "--encoding", "f32", "--output", policy)
            final[label] = {"boundary": boundary(continued, 192), "policy_sha256": v.sha256(exchange / policy)}
        v.require_matching(final["windows"], final["linux"], f"{codec} continued peers")
        if codec != "raw":
            v.require_matching(final["windows"], results["raw"]["windows"], f"{codec} raw continuation")
        results[codec] = final
    return {"bidirectional": True, "results": results}


def compact_exchange(evidence, win, lin, blueprint_path):
    """Compare exact streamed rows from each index in restricted runtime."""
    fixture = blueprint_path / "blueprints"
    results = {}
    for encoding in ("f32", "u8"):
        blueprint = fixture / f"windows-{encoding}.bin"
        for layout in ("legacy", "shared-checksum", "relative32", "relative16"):
            cache = "0" if layout == "legacy" else "4"
            options = ("--index-layout", layout, "--block-rows", "64", "--cache-mib", cache, "--queries", "16")
            command = ("compact-index-benchmark", "--blueprint")
            label = f"{encoding}-{layout}"
            native = v.object_receipt(evidence.run("windows-" + label, (
                win, *command, blueprint, *options)), "Windows compact benchmark")
            linux = v.object_receipt(evidence.run("linux-" + label, (
                "docker", "run", "--rm", *platform.DOCKER_LIMITS, *platform.DOCKER_RESTRICTIONS,
                "--cpus=2", *platform.mount(lin, "/arena", True),
                *platform.mount(fixture, "/blueprints", True), "--entrypoint", "/arena",
                platform.BUILDER, *command, f"/blueprints/{blueprint.name}", *options)), "Linux compact benchmark")
            docker = v.object_receipt(evidence.run("docker-" + label, (
                "docker", "run", "--rm", "--platform=linux/amd64", "--memory=512m", "--memory-swap=512m",
                *platform.DOCKER_RESTRICTIONS, "--cpus=2", *platform.mount(fixture, "/blueprints", True),
                "--entrypoint", "/usr/local/bin/rinnegan-arena", "rinnegan:m18-5-platform",
                *command, f"/blueprints/{blueprint.name}", *options)), "restricted compact benchmark")
            same = {key: native[key] for key in ("rows", "row_stream_digest")}
            for report in (linux, docker):
                v.require_matching(same, {key: report[key] for key in same}, label)
            if layout != "legacy":
                v.require_matching(same, results[f"{encoding}-legacy"], label)
            results[label] = same
    return results


def qualify(out, revision):
    status = json.loads(subprocess.check_output(["grit", "status", "--json"], cwd=ROOT, text=True))
    if status["head"] != revision or status["staged"] or status["unstaged"]:
        raise RuntimeError("platform verification requires the bound committed revision")
    out.mkdir(parents=True, exist_ok=True)
    identity = {"revision": revision, "workspace_sha256": v.source_digest(ROOT),
                "lock_sha256": v.sha256(ROOT / "Cargo.lock"), "protocol_sha256": v.sha256(PROTOCOL),
                "pinned_linux": platform.BUILDER,
                "driver_sha256": v.sha256(Path(__file__))}
    request = out / "request.json"
    summary = {"status": "incomplete", **identity}

    def verify_identity():
        v.require_matching(v.source_digest(ROOT), identity["workspace_sha256"], "workspace unchanged")
        v.require_matching(v.sha256(Path(__file__)), identity["driver_sha256"], "platform driver unchanged")
        v.require_matching(v.sha256(PROTOCOL), identity["protocol_sha256"], "protocol unchanged")

    def stage(label, execute):
        verify_identity()
        receipt_path = out / (label + "-complete.json")
        if receipt_path.exists():
            receipt = paired.read(receipt_path)
            path = out / receipt["evidence"]
            v.require_matching(v.inventory(path), receipt["inventory"], "sealed " + label)
            return receipt["result"], path
        evidence = v.Evidence(out / f"{label}-{time.time_ns()}")
        result = execute(evidence)
        verify_identity()
        paired.publish(receipt_path, {"result": result, "evidence": evidence.path.name,
                                     "inventory": v.inventory(evidence.path)})
        return result, evidence.path

    with coverage._lock_file(out / "platform.lock"):
        if request.exists():
            v.require_matching(paired.read(request), identity, "platform request unchanged")
        else:
            paired.publish(request, identity)
        try:
            summary["windows"], win_path = stage("native", lambda evidence: native(evidence, revision))
            summary["linux"], linux_path = stage("linux", lambda evidence: linux(evidence, revision))
            v.require_matching(summary["windows"]["tests"], summary["linux"]["tests"], "platform test totals")
            win = win_path / summary["windows"]["executables"]["rinnegan"]["name"]
            win_arena = win_path / summary["windows"]["executables"]["rinnegan-arena"]["name"]
            summary["checkpoint_interchange"], _ = stage("checkpoint", lambda evidence:
                checkpoint_exchange(evidence, win, linux_path / "rinnegan-linux"))

            def blueprint_exchange(evidence):
                shutil.copy2(linux_path / "rinnegan-arena-linux", evidence.path / "rinnegan-arena-linux")
                return platform.interchange(evidence, win_arena, revision, "rinnegan:m18-5-platform")

            summary["blueprint_interchange"], blueprint_path = stage("blueprint", blueprint_exchange)
            summary["compact_interchange"], _ = stage("compact", lambda evidence:
                compact_exchange(evidence, win_arena, linux_path / "rinnegan-arena-linux", blueprint_path))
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
