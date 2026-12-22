"""Locked native, pinned Linux and restricted Docker occupancy qualification."""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import re
import shutil
import sys
import time

import blueprint_platform as platform
from branch_occupancy_study import ROOT, PROTOCOL, require, check_sha, output_inventory
from coverage_qualification import _lock_file
from job_launcher import run_job
from paired_arena import publish, read
import verify as v

SCENARIOS = {"model_change", "io_floor", "no_trigger"}


def test_gate(tests, output):
    require(tests["passed"] >= 253 and tests["failed"] == 0 and tests["ignored"] == 1,
            f"Phase 24 regression baseline missing: {tests}")
    for name in SCENARIOS:
        require(re.search(rf"\b{re.escape(name)}\b.*\.\.\. ok", output),
                f"Phase 25 scenario did not pass: {name}")


def native(evidence, revision):
    target = ROOT / "target/m18-platform-build"
    env = dict(os.environ, RINNEGAN_BUILD_REVISION=revision, CARGO_TARGET_DIR=str(target),
               PYTHONDONTWRITEBYTECODE="1")
    for label, args in (
        ("toolchain", ("rustc", "-Vv")),
        ("fmt", ("cargo", "fmt", "--all", "--", "--check")),
        ("clippy", ("cargo", "clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings")),
        ("phase24", ("cargo", "test", "--release", "--locked", "-p", "rinnegan-cli", "--test", "phase_24")),
        ("phase23", ("cargo", "test", "--release", "--locked", "-p", "rinnegan-arena", "--test", "phase_23")),
    ):
        evidence.run("windows-" + label, args, env=env)
    tree = evidence.run("windows-arena-tree", ("cargo", "tree", "--locked", "-p", "rinnegan-arena"),
                        env=env)
    platform.require_isolated(tree)
    listing = evidence.run("windows-phase25-list", ("cargo", "test", "--locked", "-p", "rinnegan-trainer",
                                                     "--test", "phase_25", "--", "--list"), env=env)
    v.check_listing(listing, SCENARIOS)
    scenarios = evidence.run("windows-phase25", ("cargo", "test", "--release", "--locked", "-p",
                                                "rinnegan-trainer", "--test", "phase_25", "--", "--nocapture"),
                             env=env)
    for name in SCENARIOS:
        require(re.search(rf"\b{re.escape(name)}\b.*\.\.\. ok", scenarios), f"missing {name}")
    output = evidence.run("windows-workspace-release", ("cargo", "test", "--release", "--workspace",
                                                       "--locked"), env=env)
    tests = platform.test_counts(output)
    test_gate(tests, output)
    python = evidence.run("windows-python", (sys.executable, "-m", "unittest", "discover", "-v", "-b",
                                            "-s", "scripts/verification", "-p", "test_*.py"), env=env)
    count = re.search(r"Ran (\d+) tests?", python)
    require(count and int(count[1]) >= 86, "Phase 24 Python baseline missing")
    evidence.run("windows-build", ("cargo", "build", "--release", "--locked", "-p", "rinnegan-arena"), env=env)
    destination = evidence.path / "rinnegan-arena.exe"
    shutil.copy2(target / "release" / destination.name, destination)
    return {"tests": tests, "python_tests": int(count[1]), "executable_sha256": v.sha256(destination)}


def linux(evidence, revision):
    script = """set -eu
mkdir -p /tmp/m18-source
cp -a /source/Cargo.toml /source/Cargo.lock /source/rust-toolchain.toml /source/crates /source/configs /source/docs /tmp/m18-source/
cd /tmp/m18-source
export PATH=/usr/local/cargo/bin:$PATH
rustc -Vv >/evidence/linux-toolchain.log
cargo -V >>/evidence/linux-toolchain.log
sha256sum Cargo.lock >>/evidence/linux-toolchain.log
if ! cargo fmt --version; then rustup component add rustfmt; fi
if ! cargo clippy --version; then rustup component add clippy; fi
cargo fmt --all -- --check >/evidence/linux-fmt.log 2>&1
cargo clippy --workspace --all-targets --locked -- -D warnings >/evidence/linux-clippy.log 2>&1
cargo tree --locked -p rinnegan-arena >/evidence/linux-arena-tree.log 2>&1
cargo test --locked -p rinnegan-trainer --test phase_25 -- --list >/evidence/linux-phase25-list.log 2>&1
cargo test --release --locked -p rinnegan-trainer --test phase_25 -- --nocapture >/evidence/linux-phase25.log 2>&1
cargo test --release --locked -p rinnegan-cli --test phase_24 >/evidence/linux-phase24.log 2>&1
cargo test --release --locked -p rinnegan-arena --test phase_23 >/evidence/linux-phase23.log 2>&1
cargo test --release --workspace --locked >/evidence/linux-workspace-release.log 2>&1
cargo build --release --locked -p rinnegan-arena >/evidence/linux-build.log 2>&1
cp target/release/rinnegan-arena /evidence/rinnegan-arena-linux
"""
    evidence.run("linux-pinned-builder", ("docker", "run", "--rm", *platform.DOCKER_LIMITS,
                 "--cpus=8", *platform.mount(ROOT, "/source", True),
                 *platform.mount(evidence.path, "/evidence"), "--env", "CARGO_BUILD_JOBS=8",
                 "--env", f"RINNEGAN_BUILD_REVISION={revision}", "--entrypoint", "/bin/bash",
                 platform.BUILDER, "-lc", script))
    log = lambda name: (evidence.path / f"linux-{name}.log").read_text(encoding="utf-8")
    platform.require_isolated(log("arena-tree"))
    v.check_listing(log("phase25-list"), SCENARIOS)
    output = log("workspace-release")
    tests = platform.test_counts(output)
    test_gate(tests, output)
    return {"tests": tests, "executable_sha256": v.sha256(evidence.path / "rinnegan-arena-linux")}


def shard_digests(path, strata):
    return {f"{stratum}.jsonl": v.sha256(path / f"{stratum}.jsonl") for stratum in strata}


def replay(evidence, revision, win, lin):
    settings = read(PROTOCOL)
    sources = settings["sources"]
    archive = ROOT / sources["archive"]
    legacy = read(ROOT / sources["inputs"])
    previous = legacy["records"][0]
    snapshot = sources["snapshots"][0]
    require(snapshot["passes"] == previous["passes"] == 100032, "fixture identity changed")
    blueprint = archive / "r1-100032.blueprint"
    model = Path(previous["model"])
    reference = archive / "r1-100032-queries.jsonl"
    rules = ROOT / "configs/rules/sixmax-v1.toml"
    check_sha(blueprint, snapshot["blueprint_sha256"])
    check_sha(reference, read(archive / "r1-100032-coverage.json")["classification_sha256"])
    # Use the qualified 100K descriptive policy and original discovery hands.
    # This never generates or inspects validation deals during qualification.
    identity = {str(path): v.sha256(path) for path in (blueprint, model, reference, rules, PROTOCOL)}
    exchange = evidence.path / "exchange"
    exchange.mkdir()
    image = "rinnegan:m18-" + revision[:12]
    evidence.run("docker-pinned-build", ("docker", "build", "--platform=linux/amd64", "--tag", image,
                "--build-arg", f"RINNEGAN_BUILD_REVISION={revision}", ROOT))
    limits = ("--platform=linux/amd64", "--memory=512m", "--memory-swap=512m", "--cpus=2")
    restricted = ("docker", "run", "--rm", *limits, *platform.DOCKER_RESTRICTIONS,
                  "--user=65532:65532", *platform.mount(ROOT, "/source", True),
                  *platform.mount(exchange, "/exchange"))
    evidence.run("docker-runtime-identity", ("docker", "run", "--rm", *limits,
                *platform.DOCKER_RESTRICTIONS, "--entrypoint", "/bin/sh", image, "-c",
                'set -eu; test "$(id -u)" -eq 65532; '
                'limit=/sys/fs/cgroup/memory.max; '
                'if test ! -f "$limit"; then limit=/sys/fs/cgroup/memory/memory.limit_in_bytes; fi; '
                'test "$(cat "$limit")" -eq 536870912; id -u'))
    commands = {
        "windows": (win,),
        "linux": (*restricted, *platform.mount(lin, "/arena", True), "--entrypoint", "/arena", platform.BUILDER),
        "docker": (*restricted, "--entrypoint", "/usr/local/bin/rinnegan-arena", image),
    }
    result = {}
    strata = settings["corpus"]["strata"]
    protocol_hash = v.sha256(PROTOCOL)
    for name, prefix in commands.items():
        local = exchange / name
        local.mkdir()
        windows = name == "windows"
        location = local if windows else Path("/exchange") / name
        source = lambda path: path if windows else "/source/" + path.relative_to(ROOT).as_posix()
        target = lambda label: location / label if windows else location.as_posix() + "/" + label
        def execute(label, arguments):
            argv = (*prefix, *arguments)
            if windows:
                log = evidence.path / f"{name}-{label}.log"
                receipt = run_job(argv, ROOT, None, log, 512 << 20, sample_working_set=True)
                evidence.write_json(f"{name}-{label}.json", receipt)
                require(receipt["exit"] == 0 and receipt["job_verified"]
                        and receipt["peak_job_memory_bytes"] <= 512 << 20
                        and 0 < receipt["sampled_peak_job_working_set_bytes"] <= 512 << 20,
                        "native fixture failed or exceeded memory cap")
            else:
                evidence.run(f"{name}-{label}", argv)
        execute("corpus", ("occupancy-corpus", "--rules", source(rules),
                          "--batch", "discovery", "--output", target("corpus.jsonl")))
        check_sha(local / "corpus.jsonl", sources["corpus_sha256"])
        args = ("occupancy-diagnostics", "--blueprint", source(blueprint), "--rules", source(rules),
                "--model", source(model), "--batch", "discovery", "--corpus", target("corpus.jsonl"),
                "--protocol-sha256", protocol_hash, "--reference", source(reference))
        execute("replay", (*args, "--output", target("receipts")))
        shards = shard_digests(local / "receipts", strata)
        summary = read(local / "receipts/summary.json")
        result[name] = {"corpus_sha256": v.sha256(local / "corpus.jsonl"), "shards": shards,
                        "counts": summary["total"]["counts"], "corpus_digest": summary["corpus_digest"]}
        if windows:
            interrupted = local / "interrupted"
            interrupted.mkdir()
            # Simulate termination after one complete nonfirst shard. The
            # fresh directory contains no completion summary, and all missing
            # shards must be rebuilt from the same immutable corpus.
            completed = strata[-1] + ".jsonl"
            shutil.copyfile(local / "receipts" / completed, interrupted / completed)
            sidecar = strata[-1] + ".complete.json"
            shutil.copyfile(local / "receipts" / sidecar, interrupted / sidecar)
            execute("resume", (*args, "--output", target("interrupted")))
            require(shard_digests(interrupted, strata) == shards,
                    "interrupted/reordered replay changed canonical shard bytes")
            require(read(interrupted / "summary.json")["total"]["counts"] == result[name]["counts"],
                    "interrupted/reordered replay changed aggregates")
    require(result["windows"] == result["linux"] == result["docker"],
            "cross-platform occupancy shard or aggregate divergence")
    for path, digest in identity.items():
        check_sha(Path(path), digest)
    return {"restricted_docker": True, "cap_bytes": 512 << 20,
            "cpus": 2, "resume_parity": True, "platforms": result, "source_hashes": identity}


def qualify(out, revision):
    out.mkdir(parents=True, exist_ok=True)
    identity = {"schema": "branch-occupancy-platform-v1", "revision": revision,
                "workspace_sha256": v.source_digest(ROOT), "protocol_sha256": v.sha256(PROTOCOL),
                "pinned_linux": platform.BUILDER,
                "dockerfile_sha256": v.sha256(ROOT / "Dockerfile"),
                "driver_sha256": v.sha256(Path(__file__))}
    def stage(label, action):
        receipt_path = out / (label + "-complete.json")
        if receipt_path.exists():
            receipt = read(receipt_path)
            path = out / receipt["path"]
            require(output_inventory([path]) == receipt["files"], f"changed platform stage: {label}")
            return receipt["value"], path
        evidence = v.Evidence(out / f"{label}-{time.time_ns()}")
        value = action(evidence)
        publish(receipt_path, {"path": evidence.path.name, "value": value,
                               "files": output_inventory([evidence.path])})
        return value, evidence.path
    with _lock_file(out / "platform.lock"):
        publish(out / "request.json", identity)
        summary = {"status": "incomplete", **identity}
        try:
            summary["windows"], win = stage("native", lambda evidence: native(evidence, revision))
            summary["linux"], lin = stage("linux", lambda evidence: linux(evidence, revision))
            require(summary["windows"]["tests"] == summary["linux"]["tests"], "platform Rust totals differ")
            summary["replay"], _ = stage("replay", lambda evidence: replay(
                evidence, revision, win / "rinnegan-arena.exe", lin / "rinnegan-arena-linux"))
            require(v.source_digest(ROOT) == identity["workspace_sha256"]
                    and v.sha256(PROTOCOL) == identity["protocol_sha256"],
                    "workspace or protocol changed during platform qualification")
            summary["status"] = "pass"
        finally:
            publish(out / f"summary-{time.time_ns()}.json", summary)
        publish(out / "summary.json", summary)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--revision", required=True)
    args = parser.parse_args()
    require(os.name == "nt", "native qualification must run from Windows")
    qualify(args.out.resolve(), args.revision)


if __name__ == "__main__":
    main()
