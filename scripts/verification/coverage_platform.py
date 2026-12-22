"""Milestone 16.5 native test qualification and pinned supplemental replay parity."""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import re
import sys
import time

import blueprint_platform as platform
import coverage_qualification as qualification
import paired_arena as paired
import paired_platform
import verify as v

RUST_SCENARIOS = {"coverage_replay", "miss_decomposition", "paired_transitions"}
PYTHON_SCENARIOS = {"progression_identity", "guarded_resume", "claim_boundary"}


def require_baseline(tests):
    if tests["passed"] < 243 or tests["failed"] != 0 or tests["ignored"] != 1:
        raise RuntimeError(f"workspace test baseline missing: {tests}")


def python_named_passed(output, name):
    """Recognize verbose unittest results even when a test has a docstring."""
    starts = list(re.finditer(r"^test_(\w+) \([^\r\n]+\)", output, re.MULTILINE))
    matches = []
    for index, start in enumerate(starts):
        if start[1] == name:
            end = starts[index + 1].start() if index + 1 < len(starts) else len(output)
            result = output[start.end():end]
            # Buffered unittest suppresses normal test stdout. A pass has an
            # explicit ok status; skip and expected-failure are not passes.
            matches.append(bool(re.search(r"\.\.\. ok\s*$", result, re.MULTILINE)))
    return bool(matches) and all(matches)


def native(evidence, revision):
    environment = dict(os.environ, RINNEGAN_BUILD_REVISION=revision,
                       CARGO_TARGET_DIR=str(v.ROOT / "target/m16-5-platform-build"))
    for name, args in (
        ("toolchain", ("rustc", "-Vv")),
        ("fmt", ("cargo", "fmt", "--all", "--", "--check")),
        ("clippy", ("cargo", "clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings")),
        ("phase22", ("cargo", "test", "--release", "--locked", "-p", "rinnegan-arena", "--test", "phase_22")),
        ("phase23", ("cargo", "test", "--release", "--locked", "-p", "rinnegan-arena", "--test", "phase_23")),
        ("build", ("cargo", "build", "--release", "--locked", "-p", "rinnegan-arena")),
    ):
        evidence.run("windows-" + name, args, env=environment)
    tree = evidence.run("windows-arena-tree", ("cargo", "tree", "--locked", "-p", "rinnegan-arena"), env=environment)
    platform.require_isolated(tree)
    output = evidence.run("windows-workspace-release",
                          ("cargo", "test", "--release", "--workspace", "--locked"), env=environment)
    tests = platform.test_counts(output)
    require_baseline(tests)
    for name in RUST_SCENARIOS:
        if not re.search(rf"\b{re.escape(name)}\b.*\.\.\. ok", output):
            raise RuntimeError(f"native scenario missing: {name}")
    python = evidence.run("windows-python", (sys.executable, "-m", "unittest", "discover",
        "-v", "-b", "-s", "scripts/verification", "-p", "test_*.py"), env=environment)
    count = re.search(r"Ran (\d+) tests?", python)
    if count is None or int(count[1]) < 56:
        raise RuntimeError("Python verification baseline missing")
    for name in PYTHON_SCENARIOS:
        if not python_named_passed(python, name):
            raise RuntimeError(f"Python scenario did not pass: {name}")
    golden = evidence.path / "golden"
    evidence.run("windows-statistical-golden", ("cargo", "test", "--release", "--locked", "-p",
        "rinnegan-arena", "bootstrap::tests::golden_cross_check"),
        env=dict(environment, RINNEGAN_M16_GOLDEN_DIR=str(golden)))
    evidence.run("python-statistical-cross-check",
                 (sys.executable, "scripts/verification/paired_statistics.py", golden))
    executable = Path(environment["CARGO_TARGET_DIR"]) / "release" / ("rinnegan-arena.exe" if os.name == "nt" else "rinnegan-arena")
    return executable, {"tests": tests, "python_tests": int(count[1]),
                        "executable_sha256": v.sha256(executable), "executable": str(executable)}


def linux(evidence, revision):
    # Reuse the already-qualified pinned builder and workspace checks.
    result = paired_platform.linux(evidence, revision)
    require_baseline(result["tests"])
    output = (evidence.path / "linux-workspace-release.log").read_text(encoding="utf-8")
    for name in RUST_SCENARIOS:
        if not re.search(rf"\b{re.escape(name)}\b.*\.\.\. ok", output):
            raise RuntimeError(f"Linux scenario missing: {name}")
    return result


def interchange(evidence, executable, revision, linux_binary):
    """Regenerate the complete corpus and independently replay a frozen policy."""
    exchange = evidence.path / "exchange"
    exchange.mkdir()
    for name in ("windows", "linux", "docker"):
        (exchange / name).mkdir()
    frozen = paired.read(qualification.BASE_INPUTS)
    policy = frozen["policies"]["primary-R1-17-1-f32"]
    inputs = {
        "rules": (frozen["rules"], frozen["rules_sha256"]),
        "blueprint": (policy["path"], policy["sha256"]),
        "model": (policy["model"], policy["model_sha256"]),
    }
    for name, (path, sha) in inputs.items():
        v.require_matching(v.sha256(v.ROOT / path), sha, f"qualified {name}")
    restricted = ("docker", "run", "--rm", *platform.DOCKER_LIMITS,
                  *platform.DOCKER_RESTRICTIONS, "--cpus=2",
                  *platform.mount(v.ROOT, "/source", True),
                  *platform.mount(exchange, "/exchange"), "--workdir", "/source")
    linux = (*restricted, *platform.mount(linux_binary, "/arena", True),
             "--entrypoint", "/arena", platform.BUILDER)
    image = "rinnegan:m16-5-platform"
    evidence.run("docker-pinned-build", ("docker", "build", "--platform=linux/amd64",
        "--tag", image, "--build-arg", f"RINNEGAN_BUILD_REVISION={revision}", v.ROOT))
    identity = evidence.run("docker-runtime-identity", ("docker", "run", "--rm",
        *platform.DOCKER_LIMITS, *platform.DOCKER_RESTRICTIONS, "--cpus=2", "--entrypoint", "/bin/sh",
        image, "-c", 'set -eu; test "$(id -u)" -eq 65532; '
        'limit=/sys/fs/cgroup/memory.max; '
        'if test ! -f "$limit"; then limit=/sys/fs/cgroup/memory/memory.limit_in_bytes; fi; '
        'test "$(cat "$limit")" -eq 2147483648; id -u'))
    v.require_matching(identity.strip(), "65532", "restricted runtime user")
    docker = (*restricted, "--entrypoint", "/usr/local/bin/rinnegan-arena", image)
    receipts = {}
    for name, prefix in (("windows", (executable,)), ("linux", linux), ("docker", docker)):
        native_run = name == "windows"
        location = exchange / name if native_run else Path("/exchange") / name
        # Construct relative POSIX paths for Linux even when orchestrating on Windows.
        target = lambda label: str(location / label) if native_run else f"/exchange/{name}/{label}"
        source = lambda label: v.ROOT / inputs[label][0] if native_run else "/source/" + inputs[label][0]
        evidence.run(name + "-supplemental-corpus", (*prefix, "supplemental-corpus",
            "--rules", source("rules"), "--output", target("corpus.jsonl")))
        report = v.object_receipt(evidence.run(name + "-coverage-diagnostics",
            (*prefix, "coverage-diagnostics", "--blueprint", source("blueprint"),
             "--model", source("model"), "--rules", source("rules"),
             "--corpus", target("corpus.jsonl"), "--format", "supplemental",
             "--output", target("diagnostics.jsonl")), sample_memory=native_run),
            f"{name} coverage diagnostics")
        memory = paired.read(evidence.path / (name + "-coverage-diagnostics.json"))
        if native_run:
            peak = memory["process_memory"]["sampled_peak_working_set_bytes"]
            if not 0 < peak <= qualification.ARENA_LIMIT:
                raise RuntimeError("Windows arena working set outside admission limit")
        receipts[name] = {
            "corpus_sha256": v.sha256(exchange / name / "corpus.jsonl"),
            "classification_sha256": v.sha256(exchange / name / "diagnostics.jsonl"),
            "classification_bytes": (exchange / name / "diagnostics.jsonl").stat().st_size,
            "report": report,
        }
    for field in ("corpus_sha256", "classification_sha256", "classification_bytes"):
        for name in ("linux", "docker"):
            v.require_matching(receipts["windows"][field], receipts[name][field],
                               f"{name} {field} parity")
    for name, (path, sha) in inputs.items():
        v.require_matching(v.sha256(v.ROOT / path), sha, f"preserved {name}")
    return {"policy": "primary-R1-17-1-f32", "inputs": inputs,
            "restricted_docker": True, "platforms": receipts}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--revision", required=True)
    parser.add_argument("--native-only", action="store_true")
    args = parser.parse_args()
    qualification.contract()
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    initial = v.source_digest(v.ROOT)
    protocol_hash = v.sha256(qualification.PROTOCOL)
    request = {"source_revision": args.revision, "workspace_sha256": initial,
               "lock_sha256": v.sha256(v.ROOT / "Cargo.lock"), "protocol_sha256": protocol_hash,
               "verification_scripts": qualification.verification_scripts()}
    summary = {"status": "incomplete", **request}

    def stage(name, execute):
        receipt_path = out / (name + "-complete.json")
        if receipt_path.exists():
            receipt = paired.read(receipt_path)
            evidence_path = out / receipt["evidence"]
            v.require_matching(v.inventory(evidence_path), receipt["inventory"],
                               f"preserved {name} evidence")
            return receipt["result"], evidence_path
        evidence = v.Evidence(out / f"{name}-{time.time_ns()}")
        result = execute(evidence)
        paired.publish(receipt_path, {"result": result, "evidence": evidence.path.name,
                                     "inventory": v.inventory(evidence.path)})
        return result, evidence.path

    with qualification._lock_file(out / "platform.lock"):
        paired.publish(out / "request.json", request)
        try:
            summary["windows"], _ = stage("native", lambda evidence: native(evidence, args.revision)[1])
            exe = Path(summary["windows"]["executable"])
            v.require_matching(v.sha256(exe), summary["windows"]["executable_sha256"],
                               "qualified Windows arena binary")
            if not args.native_only:
                summary["linux"], linux_path = stage("linux", lambda evidence: linux(evidence, args.revision))
                linux_binary = linux_path / "rinnegan-arena-linux"
                v.require_matching(v.sha256(linux_binary), summary["linux"]["executable_sha256"],
                                   "qualified Linux arena binary")
                v.require_matching(summary["windows"]["tests"], summary["linux"]["tests"],
                                   "native test totals")
                summary["interchange"], _ = stage("interchange", lambda evidence: interchange(
                    evidence, exe, args.revision, linux_binary))
            v.require_matching(v.source_digest(v.ROOT), initial, "qualification source digest")
            v.require_matching(v.sha256(qualification.PROTOCOL), protocol_hash, "qualification protocol")
            v.require_matching(qualification.verification_scripts(), request["verification_scripts"],
                               "qualification verification scripts")
            summary["status"] = "native-only" if args.native_only else "ok"
        finally:
            # Attempt summaries are immutable, including partial results.
            paired.publish(out / f"summary-{time.time_ns()}.json", summary)
            if summary["status"] == "ok":
                paired.publish(out / "summary.json", summary)


if __name__ == "__main__":
    main()
