"""Milestone 15 pinned platform, detached-runtime and blueprint interchange receipts."""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import sys

import verify as v


BUILDER = "rust:1.99.1-bookworm@sha256:4715c3ad743951a3cea90e8b432f2a17e0ef5f3f3c3abf75108879e783b396f0"
CURRENT_SHA256 = "56e77d61e72e8d23564d5895bb2e7000392bd0e5a3d6898bdf1fc7c4b6d4d3ac"
NAMED = {"support", "coverage", "detached"}
DOCKER_LIMITS = ("--platform=linux/amd64", "--memory=2g", "--memory-swap=2g")
DOCKER_RESTRICTIONS = (
    "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges", "--network=none",
)


def test_counts(output):
    counts = re.findall(
        r"test result: ok\. (\d+) passed; (\d+) failed; (\d+) ignored;", output
    )
    totals = [sum(int(row[index]) for row in counts) for index in range(3)]
    result = dict(zip(("passed", "failed", "ignored"), totals))
    result["suites"] = len(counts)
    if result["passed"] < 223 or result["failed"] or result["ignored"] != 1:
        raise RuntimeError(f"workspace regression: {result}")
    return result


def native(evidence, environment):
    evidence.run("windows-toolchain", ("rustc", "-Vv"), env=environment)
    evidence.run("windows-fmt", ("cargo", "fmt", "--all", "--", "--check"), env=environment)
    evidence.run("windows-clippy", (
        "cargo", "clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings",
    ), env=environment)
    tree = evidence.run("windows-arena-tree", ("cargo", "tree", "--locked", "-p", "rinnegan-arena"), env=environment)
    require_isolated(tree)
    listing = evidence.run("windows-phase22-list", (
        "cargo", "test", "--release", "--locked", "-p", "rinnegan-arena", "--test", "phase_22", "--", "--list",
    ), env=environment)
    v.check_listing(listing, NAMED)
    for phase in ("20", "21"):
        evidence.run(f"windows-phase{phase}", (
            "cargo", "test", "--release", "--locked", "-p", "rinnegan-trainer", "--test", f"phase_{phase}",
        ), env=environment)
    tests = test_counts(evidence.run("windows-workspace-release", (
        "cargo", "test", "--workspace", "--locked", "--release",
    ), env=environment))
    python = evidence.run("windows-python", (
        sys.executable, "-m", "unittest", "discover", "-s", "scripts/verification", "-p", "test_*.py",
    ), env=environment)
    count = re.search(r"Ran (\d+) tests?", python)
    if count is None or int(count[1]) < 53:
        raise RuntimeError("Python verification baseline missing")
    evidence.run("windows-arena-build", (
        "cargo", "build", "--release", "--locked", "-p", "rinnegan-arena",
    ), env=environment)
    target = Path(environment["CARGO_TARGET_DIR"])
    executable = target / "release" / ("rinnegan-arena.exe" if os.name == "nt" else "rinnegan-arena")
    return executable, {"tests": tests, "python_tests": int(count[1]), "executable_sha256": v.sha256(executable)}


def require_isolated(tree):
    if re.search(r"\brinnegan-(trainer|cli)\b", tree):
        raise RuntimeError("arena has a forbidden trainer/CLI dependency")


def mount(source, target, readonly=False):
    return ("--mount", f"type=bind,source={source},target={target}" + (",readonly" if readonly else ""))


def linux(evidence, revision):
    evidence.run("engine", ("docker", "version"))
    evidence.run("engine-memory", ("docker", "info", "--format", "{{.MemTotal}}"))
    # Use a private copy and the same pinned builder as the Phase 21 gate.
    script = """set -eu
mkdir -p /tmp/m15-source
cp -a /source/Cargo.toml /source/Cargo.lock /source/rust-toolchain.toml /source/crates /source/configs /source/docs /tmp/m15-source/
cd /tmp/m15-source
export PATH=/usr/local/cargo/bin:$PATH
rustc -Vv >/evidence/linux-toolchain.log
cargo -V >>/evidence/linux-toolchain.log
sha256sum Cargo.lock >>/evidence/linux-toolchain.log
if ! cargo fmt --version; then rustup component add rustfmt; fi
if ! cargo clippy --version; then rustup component add clippy; fi
cargo fmt --all -- --check >/evidence/linux-fmt.log 2>&1
cargo clippy --workspace --all-targets --locked -- -D warnings >/evidence/linux-clippy.log 2>&1
cargo tree --locked -p rinnegan-arena >/evidence/linux-arena-tree.log 2>&1
cargo test --release --locked -p rinnegan-arena --test phase_22 -- --list >/evidence/linux-phase22-list.log 2>&1
cargo test --release --locked -p rinnegan-trainer --test phase_20 >/evidence/linux-phase20.log 2>&1
cargo test --release --locked -p rinnegan-trainer --test phase_21 >/evidence/linux-phase21.log 2>&1
cargo test --release --workspace --locked >/evidence/linux-workspace-release.log 2>&1
cargo build --release --locked -p rinnegan-arena >/evidence/linux-build.log 2>&1
cp target/release/rinnegan-arena /evidence/rinnegan-arena-linux
"""
    evidence.run("linux-pinned-builder", (
        "docker", "run", "--rm", *DOCKER_LIMITS, "--cpus=8",
        *mount(v.ROOT, "/source", True), *mount(evidence.path, "/evidence"),
        "--env", "CARGO_BUILD_JOBS=8", "--env", f"RINNEGAN_BUILD_REVISION={revision}",
        "--entrypoint", "/bin/bash", BUILDER, "-lc", script,
    ))
    read = lambda name: (evidence.path / f"linux-{name}.log").read_text(encoding="utf-8")
    require_isolated(read("arena-tree"))
    v.check_listing(read("phase22-list"), NAMED)
    tests = test_counts(read("workspace-release"))
    return {"tests": tests, "executable_sha256": v.sha256(evidence.path / "rinnegan-arena-linux")}


def load_fixture(evidence):
    archives = v.ROOT / "target" / "verification" / "m13-micro-final"
    run = archives / "disabled" / "runs" / "micro-r1-average-seed17"
    archive_policy = archives / "disabled-current.bin"
    if v.sha256(archive_policy) != CURRENT_SHA256:
        raise RuntimeError("archived Phase 20 policy differs from accepted SHA-256")
    receipt = json.loads((archives / "disabled-current.log").read_text())
    train = json.loads((archives / "disabled-train.log").read_text())
    source = evidence.path / "source-policy"
    source.mkdir()
    shutil.copy2(archive_policy, source / "policy.bin")
    fixture = evidence.path / "detached"
    fixture.mkdir()
    shutil.copytree(run / "cards", fixture / "cards")
    shutil.copy2(run / "config" / "rules" / "sixmax-v1.toml", fixture / "rules.toml")
    options = (
        "--buckets", "4,4,4", "--variant", "R1",
        "--variant-fingerprint", train["learning_fingerprint"],
        "--generation", receipt["selected_generation"],
        "--expected-source-digest", receipt["policy_digest"],
    )
    evidence.write_json("archived-source.json", {
        "source_sha256": CURRENT_SHA256, "source_receipt": receipt,
        "learning_fingerprint": train["learning_fingerprint"], "input_inventory": v.inventory(fixture),
    })
    return source, fixture, options


def interchange(evidence, executable, revision, image):
    source, fixture, options = load_fixture(evidence)
    blueprints = evidence.path / "blueprints"
    blueprints.mkdir()
    linux_binary = evidence.path / "rinnegan-arena-linux"
    initial = v.inventory(fixture)

    def native_linux(*arguments, with_source=False, output=False):
        mounts = (
            *mount(linux_binary, "/arena", True),
            *mount(fixture, "/fixture", True),
            *mount(blueprints, "/blueprints", not output),
        )
        if with_source:
            mounts += mount(source, "/policy", True)
        return ("docker", "run", "--rm", *DOCKER_LIMITS, *DOCKER_RESTRICTIONS,
                *mounts, "--entrypoint", "/arena", BUILDER, *arguments)

    def container(*arguments):
        return ("docker", "run", "--rm", *DOCKER_LIMITS, *DOCKER_RESTRICTIONS,
                *mount(fixture, "/fixture", True), *mount(blueprints, "/blueprints", True),
                "--entrypoint", "/usr/local/bin/rinnegan-arena", image, *arguments)

    evidence.run("docker-pinned-build", (
        "docker", "build", "--platform=linux/amd64", "--tag", image,
        "--build-arg", f"RINNEGAN_BUILD_REVISION={revision}", v.ROOT,
    ))
    identity = evidence.run("docker-runtime-identity", (
        "docker", "run", "--rm", *DOCKER_LIMITS, *DOCKER_RESTRICTIONS,
        "--entrypoint", "/bin/sh", image, "-c",
        'set -eu; test "$(id -u)" -eq 65532; '
        'limit=/sys/fs/cgroup/memory.max; '
        'if test ! -f "$limit"; then limit=/sys/fs/cgroup/memory/memory.limit_in_bytes; fi; '
        'test "$(cat "$limit")" -eq 2147483648; id -u',
    ))
    if identity.strip() != "65532":
        raise RuntimeError("runtime user is not the fixed nonroot account")
    # Freeze the platform-specific micro replay sample before either export.
    corpus = blueprints / "windows-corpus.json"
    evidence.run("windows-corpus", (
        executable, "corpus", "--rules", fixture / "rules.toml",
        "--output", corpus, "--seed", 1722, "--hands", 8,
    ), cwd=fixture)
    evidence.run("linux-corpus", native_linux(
        "corpus", "--rules", "/fixture/rules.toml",
        "--output", "/blueprints/linux-corpus.json", "--seed", "1722", "--hands", "8",
        output=True,
    ), cwd=fixture)
    corpus_sha = v.sha256(corpus)
    if v.sha256(blueprints / "linux-corpus.json") != corpus_sha:
        raise RuntimeError("platform replay corpus differs")
    queries = json.loads(corpus.read_text(encoding="utf-8"))
    query_names = []
    for street in ("preflop", "flop", "turn", "river"):
        query = next((q for q in queries if str(q["street"]).lower() == street), None)
        if query is None:
            raise RuntimeError(f"platform corpus lacks {street}")
        name = f"query-{street}.json"
        (blueprints / name).write_text(json.dumps(query), encoding="utf-8")
        query_names.append(name)

    result = {"corpus_sha256": corpus_sha, "corpus_queries": len(queries)}
    for encoding in ("f32", "u8"):
        windows_name, linux_name = f"windows-{encoding}.bin", f"linux-{encoding}.bin"
        evidence.run(f"windows-export-{encoding}", (
            executable, "export", "--source", source / "policy.bin",
            "--output", blueprints / windows_name, "--encoding", encoding,
            *options, "--buffer-bytes", "4096",
        ), cwd=fixture, sample_memory=True)
        evidence.run(f"linux-export-{encoding}", native_linux(
            "export", "--source", "/policy/policy.bin", "--output", f"/blueprints/{linux_name}",
            "--encoding", encoding, *options, "--buffer-bytes", "65536",
            with_source=True, output=True,
        ), cwd=fixture)
        win_hash = v.sha256(blueprints / windows_name)
        linux_hash = v.sha256(blueprints / linux_name)
        if win_hash != linux_hash:
            raise RuntimeError(f"Windows/Linux export bytes differ for {encoding}")
        evidence.run(f"windows-audit-linux-{encoding}", (
            executable, "audit", "--source", source / "policy.bin", "--blueprint", blueprints / linux_name,
        ), cwd=fixture, sample_memory=True)
        evidence.run(f"linux-audit-windows-{encoding}", native_linux(
            "audit", "--source", "/policy/policy.bin", "--blueprint", f"/blueprints/{windows_name}",
            with_source=True,
        ), cwd=fixture)
        common_win = ("--blueprint", blueprints / linux_name, "--rules", fixture / "rules.toml",
                      "--model", fixture / "cards" / "manifest.json")
        common_lin = ("--blueprint", f"/blueprints/{windows_name}",
                      "--rules", "/fixture/rules.toml", "--model", "/fixture/cards/manifest.json")
        windows_coverage = v.object_receipt(evidence.run(f"windows-coverage-{encoding}", (
            executable, "coverage", *common_win, "--corpus", corpus,
        ), cwd=fixture), "Windows coverage")
        linux_coverage = v.object_receipt(evidence.run(f"linux-coverage-{encoding}", native_linux(
            "coverage", *common_lin, "--corpus", "/blueprints/windows-corpus.json",
        ), cwd=fixture), "Linux coverage")
        v.require_matching(windows_coverage, linux_coverage, f"{encoding} coverage")
        counts = windows_coverage["total"]
        if counts["attempts"] != len(queries) or counts["invalid"] or counts["off_tree"]:
            raise RuntimeError("generated legal platform corpus failed lookup")
        for query in query_names:
            windows_query = v.object_receipt(evidence.run(f"windows-{encoding}-{query}", (
                executable, "lookup", *common_win, "--query", blueprints / query,
            ), cwd=fixture), "Windows lookup")
            linux_query = v.object_receipt(evidence.run(f"linux-{encoding}-{query}", native_linux(
                "lookup", *common_lin, "--query", f"/blueprints/{query}",
            ), cwd=fixture), "Linux lookup")
            v.require_matching(windows_query, linux_query, f"{encoding} {query}")
        for seed in (29, 43):
            windows_play = v.object_receipt(evidence.run(f"windows-play-linux-{encoding}-{seed}", (
                executable, "detached", "--blueprint", blueprints / linux_name,
                "--rules", fixture / "rules.toml", "--model", fixture / "cards" / "manifest.json", "--seed", seed,
            ), cwd=fixture), "Windows detached")
            linux_play = v.object_receipt(evidence.run(f"linux-play-windows-{encoding}-{seed}", native_linux(
                "detached", "--blueprint", f"/blueprints/{windows_name}",
                "--rules", "/fixture/rules.toml", "--model", "/fixture/cards/manifest.json", "--seed", seed,
            ), cwd=fixture), "Linux detached")
            docker_play = v.object_receipt(evidence.run(f"docker-play-windows-{encoding}-{seed}", container(
                "detached", "--blueprint", f"/blueprints/{windows_name}",
                "--rules", "/fixture/rules.toml", "--model", "/fixture/cards/manifest.json", "--seed", seed,
            ), cwd=fixture), "Docker detached")
            settlement = windows_play["settlement"]
            if (len(settlement["final_stacks"]) != 6 or sum(settlement["final_stacks"]) != 60000
                    or sum(settlement["utilities"]) != 0 or not windows_play["decisions"]):
                raise RuntimeError("detached hand conservation or transcript failure")
            v.require_matching(windows_play, linux_play, f"{encoding} seed {seed} Windows/Linux detached")
            v.require_matching(windows_play, docker_play, f"{encoding} seed {seed} Windows/Docker detached")
        result[encoding] = {
            "sha256": win_hash, "bytes": (blueprints / windows_name).stat().st_size,
            "bidirectional_audits": True, "detached_seeds": [29, 43], "cpu_docker": True,
            "cross_platform_coverage": True, "fixed_query_matches": len(query_names),
        }
    if v.inventory(fixture) != initial or v.sha256(source / "policy.bin") != CURRENT_SHA256:
        raise RuntimeError("detached inference or export modified immutable inputs")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--revision", required=True, help="candidate source revision")
    args = parser.parse_args()
    evidence = v.Evidence(args.out.resolve())
    initial_source = v.source_digest(v.ROOT)
    initial_lock = v.sha256(v.ROOT / "Cargo.lock")
    stages = {"source_revision": args.revision, "workspace_sha256": initial_source,
              "lock_sha256": initial_lock, "status": "incomplete"}
    # Qualification can simultaneously read an existing release executable.
    # A private build target avoids attempting to replace it on Windows.
    environment = dict(os.environ, RINNEGAN_BUILD_REVISION=args.revision,
                       CARGO_TARGET_DIR=str(v.ROOT / "target" / "m15-platform-build"))
    try:
        exe, stages["windows"] = native(evidence, environment)
        evidence.write_json("summary.json", stages)
        stages["linux"] = linux(evidence, args.revision)
        if stages["windows"]["tests"] != stages["linux"]["tests"]:
            raise RuntimeError("native test counts differ")
        evidence.write_json("summary.json", stages)
        stages["interchange"] = interchange(evidence, exe, args.revision, "rinnegan:m15-platform")
        if v.source_digest(v.ROOT) != initial_source or v.sha256(v.ROOT / "Cargo.lock") != initial_lock:
            raise RuntimeError("source changed during platform qualification")
        stages["status"] = "ok"
    finally:
        evidence.write_json("summary.json", stages)


if __name__ == "__main__":
    main()
