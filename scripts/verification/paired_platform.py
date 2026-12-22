"""Phase 23 native qualification and cross-platform group replay."""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import re
import sys

import blueprint_platform as platform
import verify as v

NAMED = {"identical_pair", "unit_conversion", "inconclusive"}
PROTOCOL = "docs/decisions/paired-arena-v1.json"
INPUTS = "target/verification/m16/inputs.json"


def native(evidence, revision):
    environment = dict(os.environ, RINNEGAN_BUILD_REVISION=revision,
                       CARGO_TARGET_DIR=str(v.ROOT / "target/m16-platform-build"))
    for name, args in (
        ("toolchain", ("rustc", "-Vv")),
        ("fmt", ("cargo", "fmt", "--all", "--", "--check")),
        ("clippy", ("cargo", "clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings")),
        ("phase23-list", ("cargo", "test", "--release", "--locked", "-p", "rinnegan-arena", "--test", "phase_23", "--", "--list")),
        ("phase23", ("cargo", "test", "--release", "--locked", "-p", "rinnegan-arena", "--test", "phase_23", "--", "--nocapture")),
        ("phase22", ("cargo", "test", "--release", "--locked", "-p", "rinnegan-arena", "--test", "phase_22")),
        ("build", ("cargo", "build", "--release", "--locked", "-p", "rinnegan-arena")),
    ):
        result = evidence.run("windows-" + name, args, env=environment)
        if name == "phase23-list":
            v.check_listing(result, NAMED)
    tree = evidence.run("windows-arena-tree", ("cargo", "tree", "--locked", "-p", "rinnegan-arena"), env=environment)
    platform.require_isolated(tree)
    tests = platform.test_counts(evidence.run("windows-workspace-release",
        ("cargo", "test", "--release", "--workspace", "--locked"), env=environment))
    if tests["passed"] < 233:
        raise RuntimeError("Phase 23 workspace test count below Phase 22 plus named scenarios")
    python = evidence.run("windows-python", (sys.executable, "-m", "unittest", "discover",
        "-s", "scripts/verification", "-p", "test_*.py"), env=environment)
    count = re.search(r"Ran (\d+) tests?", python)
    if count is None or int(count[1]) < 56:
        raise RuntimeError("Python verification baseline missing")
    golden = evidence.path / "golden"
    evidence.run("windows-statistical-golden", ("cargo", "test", "--release", "--locked", "-p",
        "rinnegan-arena", "bootstrap::tests::golden_cross_check"),
        env=dict(environment, RINNEGAN_M16_GOLDEN_DIR=str(golden)))
    evidence.run("python-statistical-cross-check",
        (sys.executable, "scripts/verification/paired_statistics.py", golden))
    executable = Path(environment["CARGO_TARGET_DIR"]) / "release" / ("rinnegan-arena.exe" if os.name == "nt" else "rinnegan-arena")
    return executable, {"tests": tests, "python_tests": int(count[1]), "executable_sha256": v.sha256(executable)}


def linux(evidence, revision):
    script = """set -eu
mkdir -p /tmp/m16-source
cp -a /source/Cargo.toml /source/Cargo.lock /source/rust-toolchain.toml /source/crates /source/configs /source/docs /tmp/m16-source/
cd /tmp/m16-source
export PATH=/usr/local/cargo/bin:$PATH
rustc -Vv >/evidence/linux-toolchain.log
cargo -V >>/evidence/linux-toolchain.log
sha256sum Cargo.lock >>/evidence/linux-toolchain.log
if ! cargo fmt --version; then rustup component add rustfmt; fi
if ! cargo clippy --version; then rustup component add clippy; fi
cargo fmt --all -- --check >/evidence/linux-fmt.log 2>&1
cargo clippy --workspace --all-targets --locked -- -D warnings >/evidence/linux-clippy.log 2>&1
cargo tree --locked -p rinnegan-arena >/evidence/linux-arena-tree.log 2>&1
cargo test --release --locked -p rinnegan-arena --test phase_23 -- --list >/evidence/linux-phase23-list.log 2>&1
cargo test --release --locked -p rinnegan-arena --test phase_23 -- --nocapture >/evidence/linux-phase23.log 2>&1
cargo test --release --locked -p rinnegan-arena --test phase_22 >/evidence/linux-phase22.log 2>&1
cargo test --release --workspace --locked >/evidence/linux-workspace-release.log 2>&1
cargo build --release --locked -p rinnegan-arena >/evidence/linux-build.log 2>&1
cp target/release/rinnegan-arena /evidence/rinnegan-arena-linux
"""
    evidence.run("linux-pinned-builder", ("docker", "run", "--rm", *platform.DOCKER_LIMITS,
        "--cpus=8", *platform.mount(v.ROOT, "/source", True),
        *platform.mount(evidence.path, "/evidence"), "--env", "CARGO_BUILD_JOBS=8",
        "--env", f"RINNEGAN_BUILD_REVISION={revision}", "--entrypoint", "/bin/bash",
        platform.BUILDER, "-lc", script))
    read = lambda name: (evidence.path / f"linux-{name}.log").read_text(encoding="utf-8")
    platform.require_isolated(read("arena-tree"))
    v.check_listing(read("phase23-list"), NAMED)
    return {"tests": platform.test_counts(read("workspace-release")),
            "executable_sha256": v.sha256(evidence.path / "rinnegan-arena-linux")}


def interchange(evidence, executable, revision, image="rinnegan:m16-platform"):
    exchange = evidence.path / "interchange"
    exchange.mkdir()
    for name in ("windows", "linux", "docker"):
        (exchange / name).mkdir()
    fixture = "primary-pilot"
    common = ("--protocol", PROTOCOL, "--inputs", INPUTS, "--study", fixture)
    restricted = ("docker", "run", "--rm", *platform.DOCKER_LIMITS,
                  *platform.DOCKER_RESTRICTIONS, "--cpus=2",
                  *platform.mount(v.ROOT, "/source", True),
                  *platform.mount(exchange, "/exchange"), "--workdir", "/source")
    linux_binary = evidence.path / "rinnegan-arena-linux"
    linux = (*restricted, *platform.mount(linux_binary, "/arena", True),
             "--entrypoint", "/arena", platform.BUILDER)
    evidence.run("docker-pinned-build", ("docker", "build", "--platform=linux/amd64",
        "--tag", image, "--build-arg", f"RINNEGAN_BUILD_REVISION={revision}", v.ROOT))
    identity = evidence.run("docker-runtime-identity", ("docker", "run", "--rm",
        *platform.DOCKER_LIMITS, *platform.DOCKER_RESTRICTIONS, "--entrypoint", "/bin/sh",
        image, "-c", 'set -eu; test "$(id -u)" -eq 65532; '
        'limit=/sys/fs/cgroup/memory.max; '
        'if test ! -f "$limit"; then limit=/sys/fs/cgroup/memory/memory.limit_in_bytes; fi; '
        'test "$(cat "$limit")" -eq 2147483648; id -u'))
    v.require_matching(identity.strip(), "65532", "restricted runtime user")
    docker = (*restricted, "--entrypoint", "/usr/local/bin/rinnegan-arena", image)
    evidence.run("windows-fixture", (executable, "paired-execute", *common,
        "--out", exchange / "windows", "--stop-after", 2), sample_memory=True)
    evidence.run("linux-fixture", (*linux, "paired-execute", *common,
        "--out", "/exchange/linux", "--stop-after", 2))
    evidence.run("docker-fixture", (*docker, "paired-execute", *common,
        "--out", "/exchange/docker", "--stop-after", 2))
    manifests = {name: v.inventory(exchange / name / "groups")
                 for name in ("windows", "linux", "docker")}
    if len(manifests["windows"]) != 2:
        raise RuntimeError("expected exactly two complete fixture groups")
    v.require_matching(manifests["windows"], manifests["linux"], "Windows/Linux group bytes")
    v.require_matching(manifests["windows"], manifests["docker"], "Windows/Docker group bytes")
    official = v.ROOT / "target/verification/m16/primary-pilot/groups"
    for name, digest in manifests["windows"].items():
        v.require_matching(v.sha256(official / name), digest, f"qualified executable pilot group {name}")
    for group in (0, 1):
        win = v.object_receipt(evidence.run(f"windows-replay-linux-{group}",
            (executable, "paired-replay", *common, "--out", exchange / "linux",
             "--group", group)), "Windows replay")
        lin = v.object_receipt(evidence.run(f"linux-replay-windows-{group}",
            (*linux, "paired-replay", *common, "--out", "/exchange/windows",
             "--group", group)), "Linux replay")
        con = v.object_receipt(evidence.run(f"docker-replay-windows-{group}",
            (*docker, "paired-replay", *common, "--out", "/exchange/windows",
             "--group", group)), "Docker replay")
        v.require_matching(win, lin, f"crossed group {group}")
        v.require_matching(win, con, f"restricted group {group}")
    return {"groups": 2, "hands_per_platform": 24, "bidirectional": True,
            "restricted_docker": True, "official_pilot_bytes_match": True,
            "group_sha256": manifests["windows"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--revision", required=True)
    parser.add_argument("--native-only", action="store_true")
    args = parser.parse_args()
    evidence = v.Evidence(args.out.resolve())
    initial = v.source_digest(v.ROOT)
    summary = {"status": "incomplete", "source_revision": args.revision,
               "workspace_sha256": initial, "lock_sha256": v.sha256(v.ROOT / "Cargo.lock")}
    try:
        exe, summary["windows"] = native(evidence, args.revision)
        if not args.native_only:
            summary["linux"] = linux(evidence, args.revision)
            v.require_matching(summary["windows"]["tests"], summary["linux"]["tests"], "native test totals")
            summary["interchange"] = interchange(evidence, exe, args.revision)
        v.require_matching(v.source_digest(v.ROOT), initial, "qualification source digest")
        summary["status"] = "native-only" if args.native_only else "ok"
    finally:
        evidence.write_json("summary.json", summary)


if __name__ == "__main__":
    main()
