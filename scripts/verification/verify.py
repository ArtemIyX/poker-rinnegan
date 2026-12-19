"""Milestone 4 native build/test, CPU Docker, and platform parity receipts (Python 3.11+)."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shlex
import shutil
import stat
import subprocess
import tempfile
import time


ROOT = Path(__file__).resolve().parents[2]
TEST_COMMAND = ("cargo", "test", "--workspace", "--locked")
FAILURE_TEST = "ci_deliberate_failure_probe"
FAILURE_ASSERTION = (
    '\n#[test]\nfn ci_deliberate_failure_probe() {\n'
    '    assert!(false, "CI deliberate failure probe");\n}\n'
)
CFR_FLOAT_TOLERANCE = 1e-10
CFR_PROBABILITY_TOLERANCE = 1e-12
CFR_PROBABILITY_FIELDS = {
    "policy", "probability", "probabilities", "mass", "trace_mass",
    "total_mass", "opponent_reach", "chance_reach", "own_reach",
}
CFR_ITERATIONS = 100_000
CFR_PHASES = (
    ("phase_06", {"kuhn_deals", "regret_vector", "kuhn_value"}, "PHASE06_CFR"),
    ("phase_07", {"frozen_expectation", "zero_reach", "double_weight"}, "PHASE07_CFR"),
)
CFR_EVIDENCE_FILES = (
    "phase06-iterations.jsonl", "phase07-traces.json", "phase07-r0.json",
)
DOUBLE_WEIGHT_ORIGINAL = "let conditional_advantage = action_value - node_value;"
DOUBLE_WEIGHT_MUTATION = (
    "let conditional_advantage = opponent_reach * (action_value - node_value);"
)


def sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


class Evidence:
    def __init__(self, path):
        self.path = path
        path.mkdir(parents=True, exist_ok=False)

    def run(self, name, args, cwd=ROOT, env=None, expected=0):
        args = [str(arg) for arg in args]
        print(f"{name}: {shlex.join(args)}", flush=True)
        started_at = datetime.now(timezone.utc).isoformat()
        started = time.monotonic()
        result = subprocess.run(
            args, cwd=cwd, env=env, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, check=False,
        )
        elapsed_seconds = time.monotonic() - started
        output = result.stdout.decode("utf-8", errors="replace")
        (self.path / f"{name}.log").write_bytes(result.stdout)
        record = {
            "argv": args,
            "cwd": str(cwd),
            "started_at_utc": started_at,
            "elapsed_seconds": elapsed_seconds,
            "exit": result.returncode,
            "expected_exit": expected,
        }
        (self.path / f"{name}.json").write_text(
            json.dumps(record, indent=2) + "\n", encoding="utf-8"
        )
        if result.returncode != expected:
            print(output[-8000:])
            raise RuntimeError(f"{name}: expected exit {expected}, got {result.returncode}")
        return output

    def write_json(self, name, value):
        (self.path / name).write_text(
            json.dumps(value, indent=2) + "\n", encoding="utf-8"
        )


def source_digest(root):
    paths = [root / name for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml")]
    for directory in ("crates", "configs"):
        paths.extend(
            path for path in (root / directory).rglob("*")
            if path.is_file()
            and not {"target", ".git", "__pycache__"}.intersection(path.relative_to(root).parts)
        )
    digest = hashlib.sha256()
    for path in sorted(paths, key=lambda path: path.relative_to(root).as_posix()):
        name = path.relative_to(root).as_posix().encode("utf-8")
        contents = path.read_bytes()
        digest.update(len(name).to_bytes(8, "little"))
        digest.update(name)
        digest.update(len(contents).to_bytes(8, "little"))
        digest.update(contents)
    return digest.hexdigest()


def write_source_receipt(evidence):
    evidence.write_json("source.json", {
        "source_revision": os.environ.get("RINNEGAN_BUILD_REVISION"),
        "lockfile_sha256": sha256(ROOT / "Cargo.lock"),
        "workspace_sha256": source_digest(ROOT),
        "verification_script_sha256": sha256(Path(__file__)),
    })


def copy_workspace(destination):
    for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
        shutil.copy2(ROOT / name, destination / name)
    for name in ("crates", "configs"):
        shutil.copytree(
            ROOT / name, destination / name,
            ignore=shutil.ignore_patterns("target", ".git", "__pycache__"),
        )


def check_listing(output, required, exact=False):
    names = set(re.findall(r"^([^\r\n]+): test\s*$", output, re.MULTILINE))
    if not names or not required.issubset(names):
        raise RuntimeError(f"acceptance tests missing: {sorted(required - names)}")
    if exact and names != required:
        raise RuntimeError(f"unexpected acceptance tests: {sorted(names - required)}")


def json_marker(output, label):
    # Rust's test harness may prefix uncaptured output with a test name.
    matches = list(re.finditer(re.escape(label + "="), output))
    if len(matches) != 1:
        raise RuntimeError(f"expected exactly one {label} evidence marker")
    value, _ = json.JSONDecoder().raw_decode(output[matches[0].end():])
    return value


def compare_cfr_values(windows, linux, path="cfr", field=None):
    """Match discrete identities exactly and compare probability and chip values separately."""
    if type(windows) is not type(linux):
        raise RuntimeError(f"cross-platform CFR type mismatch: {path}")
    if isinstance(windows, float):
        if not (math.isfinite(windows) and math.isfinite(linux)):
            raise RuntimeError(f"nonfinite CFR evidence: {path}")
        absolute = CFR_FLOAT_TOLERANCE
        relative = 0.0
        if field in CFR_PROBABILITY_FIELDS:
            absolute = CFR_PROBABILITY_TOLERANCE
            if not all(0 <= value <= 1 + absolute for value in (windows, linux)):
                raise RuntimeError(f"out-of-range CFR probability: {path}")
            if (windows == 0) != (linux == 0):
                raise RuntimeError(f"cross-platform CFR probability support mismatch: {path}")
        elif field == "denominator":
            # Average-policy denominators accumulate up to 100,000 own-reach terms.
            # Compare normalized differences while preserving zero-reach identity.
            relative = CFR_PROBABILITY_TOLERANCE
            if windows < 0 or linux < 0 or (windows == 0) != (linux == 0):
                raise RuntimeError(f"invalid or mismatched CFR average denominator: {path}")
        if not math.isclose(windows, linux, rel_tol=relative, abs_tol=absolute):
            raise RuntimeError(f"cross-platform CFR value mismatch: {path}: {windows} vs {linux}")
    elif isinstance(windows, dict):
        if windows.keys() != linux.keys():
            raise RuntimeError(f"cross-platform CFR key mismatch: {path}")
        for key in windows:
            compare_cfr_values(windows[key], linux[key], f"{path}.{key}", field=key)
    elif isinstance(windows, list):
        if len(windows) != len(linux):
            raise RuntimeError(f"cross-platform CFR row count mismatch: {path}")
        for index, (left, right) in enumerate(zip(windows, linux)):
            compare_cfr_values(left, right, f"{path}[{index}]", field=field)
    elif windows != linux:
        raise RuntimeError(f"cross-platform CFR identity mismatch: {path}: {windows!r} vs {linux!r}")


def check_iteration_trace(path):
    with path.open(encoding="utf-8") as records:
        count = 0
        for line in records:
            count += 1
            record = json.loads(line)
            digest = record.get("digest")
            if (
                type(record.get("iteration")) is not int
                or record["iteration"] != count
                or not isinstance(digest, str)
                or not re.fullmatch(r"[0-9a-f]{64}", digest)
            ):
                raise RuntimeError(f"invalid CFR iteration evidence at line {count}")
    if count != CFR_ITERATIONS:
        raise RuntimeError(f"expected {CFR_ITERATIONS} iteration records, got {count}")


def cfr_receipt(directory):
    check_iteration_trace(directory / CFR_EVIDENCE_FILES[0])
    for filename in CFR_EVIDENCE_FILES[1:]:
        data = json.loads((directory / filename).read_text(encoding="utf-8"))
        if not isinstance(data, (list, dict)) or not data:
            raise RuntimeError(f"empty or invalid CFR evidence: {filename}")
        compare_cfr_values(data, data, filename)
    return {name: sha256(directory / name) for name in CFR_EVIDENCE_FILES}


def verify_cfr(evidence, source, env):
    cfr_env = env.copy()
    cfr_env["CFR_EVIDENCE_DIR"] = str(evidence.path)
    vectors = {}
    for phase, required, marker in CFR_PHASES:
        args = ("cargo", "test", "--locked", "-p", "rinnegan-cfr", "--test", phase)
        listing = evidence.run(f"{phase}-list", (*args, "--", "--list"), cwd=source, env=env)
        check_listing(listing, required, exact=True)
        output = evidence.run(
            phase, ("cargo", "test", "--release", *args[2:], "--", "--nocapture"),
            cwd=source, env=cfr_env,
        )
        vectors[phase] = json_marker(output, marker)
        if not isinstance(vectors[phase], dict) or not vectors[phase]:
            raise RuntimeError(f"expected nonempty {phase} CFR marker")
        compare_cfr_values(vectors[phase], vectors[phase], phase)
        if phase == "phase_06":
            check_iteration_trace(evidence.path / CFR_EVIDENCE_FILES[0])
    evidence.write_json("cfr-vectors.json", vectors)
    evidence.write_json("cfr-evidence-sha256.json", cfr_receipt(evidence.path))


def probe_double_weight(evidence, source, env):
    estimator = source / "crates" / "cfr" / "src" / "sample.rs"
    original = estimator.read_bytes()
    needle = DOUBLE_WEIGHT_ORIGINAL.encode("utf-8")
    if original.count(needle) != 1:
        raise RuntimeError("expected exactly one external-sampling mutation target")
    args = (
        "cargo", "test", "--release", "--locked", "-p", "rinnegan-cfr",
        "--test", "phase_07", "--", "--exact", "double_weight", "--nocapture",
    )
    try:
        estimator.write_bytes(original.replace(needle, DOUBLE_WEIGHT_MUTATION.encode("utf-8")))
        output = evidence.run("double-weight-failure", args, cwd=source, env=env, expected=101)
        if "double_weight ... FAILED" not in output or "external sampling weighs reach twice" not in output:
            raise RuntimeError("double-weight oracle failed for an unexpected reason")
    finally:
        estimator.write_bytes(original)
    restored = evidence.run("double-weight-restored", args, cwd=source, env=env)
    if "double_weight ... ok" not in restored:
        raise RuntimeError("restored double-weight gate did not execute")


def manifest_identity(output):
    manifest = json.loads(output)
    if manifest["status"] != "ok" or manifest["fingerprint_schema"] != 2:
        raise RuntimeError("expected admitted fingerprint schema 2 manifest")
    chance = manifest["chance"]
    required = {
        "generator", "seed_derivation", "card_encoding", "shuffle",
        "bounded_sampler", "deal_order",
    }
    if set(chance) != required or not all(isinstance(value, str) and value for value in chance.values()):
        raise RuntimeError("invalid chance identity in manifest")
    return {key: manifest[key] for key in (
        "fingerprint_schema", "chance", "experiment_fingerprint", "rules_fingerprint", "input_digest",
    )}


def native(evidence):
    source_lock = sha256(ROOT / "Cargo.lock")
    write_source_receipt(evidence)
    original_source = source_digest(ROOT)
    for name, args in (
        ("rustc", ("rustc", "-Vv")),
        ("cargo", ("cargo", "-V")),
    ):
        result = evidence.run(name, args)
        if name == "rustc":
            host = re.search(r"^host: (\S+)", result, re.MULTILINE)
            if not host:
                raise RuntimeError("rustc did not report a host target")
            target = host.group(1)

    with tempfile.TemporaryDirectory(prefix="rinnegan-verify-") as work:
        work = Path(work)
        source = work / "source"
        source.mkdir()
        copy_workspace(source)
        if source_digest(source) != original_source:
            raise RuntimeError("copied workspace differs from verification source")
        env = os.environ.copy()
        env.pop("CFR_EVIDENCE_DIR", None)
        env["CARGO_TARGET_DIR"] = str(work / "tests")
        for name, args in (
            ("format", ("cargo", "fmt", "--all", "--", "--check")),
            ("clippy", ("cargo", "clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings")),
        ):
            evidence.run(name, args, cwd=source, env=env)
        phases = (
            ("phase_00", "rinnegan-cli", {"build_receipt", "bad_command", "clean_build"}),
            ("phase_01", "rinnegan-cli", {"budget_sum", "bad_budget", "semantic_hash"}),
            ("walk", "rinnegan-game", {
                "walk", "replay_rejects_tampered_events_and_states",
                "rules_require_exact_sixmax_contract",
            }),
            ("phase_02", "rinnegan-cards", {"card_domain", "ordered_deal", "stream_isolation"}),
            ("phase_03", "rinnegan-cards", {"wheel", "double_trips", "category_counts"}),
            ("card_observation", "rinnegan-game", {
                "reveal_prefix_is_owned_and_contains_only_visible_cards",
                "hidden_cards_cannot_change_visible_observation",
                "preflop_adapter_checks_actor_and_rejects_terminal",
                "bound_postflop_observation_excludes_hidden_cards",
                "unbound_postflop_fixture_cannot_authorize_cards",
            }),
            ("seeded_showdown", "rinnegan-game", {"seeded_showdown"}),
            ("phase_04", "rinnegan-game", {"limp_option", "cumulative_reopen", "invalid_raise"}),
            ("phase_05", "rinnegan-game", {"walk", "side_pot", "odd_chip"}),
            ("replay_v2", "rinnegan-game", {
                "complete_trace_rejects_corruption",
                "terminal_fold_requires_explicit_atomic_award",
            }),
            ("complete_hand", "rinnegan-game", {
                "seeded_complete_hand", "all_in_runout",
                "seeded_legal_traces", "immutable_branch_replay",
            }),
        )
        results = {}
        for name, package, required in phases:
            args = ("cargo", "test", "--locked", "-p", package, "--test", name)
            listing = evidence.run(f"{name}-list", (*args, "--", "--list"), cwd=source, env=env)
            check_listing(listing, required, exact=name in {"phase_02", "phase_03", "phase_04", "phase_05"})
            results[name] = evidence.run(name, (*args, "--", "--nocapture"), cwd=source, env=env)
        evidence.write_json("chance-vectors.json", {
            "ordered_deal": json_marker(results["phase_02"], "PHASE02_ORDERED"),
            "stream_vectors": json_marker(results["phase_02"], "PHASE02_STREAMS"),
            "category_census": json_marker(results["phase_03"], "PHASE03_CENSUS"),
            "visibility": json_marker(results["card_observation"], "PHASE02_VISIBILITY"),
            "seeded_showdown": json_marker(results["seeded_showdown"], "SEEDED_SHOWDOWN"),
            "resolved_local12": json_marker(results["phase_01"], "resolved_local12"),
            "resolved_micro": json_marker(results["phase_01"], "resolved_micro"),
        })
        walk = results["walk"]
        if walk.count("WALK_TRACE_BEGIN") != 1 or walk.count("WALK_TRACE_END") != 1:
            raise RuntimeError("expected exactly one historical walk trace")
        walk_trace = json.loads(walk.split("WALK_TRACE_BEGIN", 1)[1].split("WALK_TRACE_END", 1)[0].strip())
        evidence.write_json("game-vectors.json", {
            "legacy_walk": walk_trace,
            "limp_option": json_marker(results["phase_04"], "PHASE04_LIMP"),
            "cumulative_reopen": json_marker(results["phase_04"], "PHASE04_REOPEN"),
            "invalid_raise": json_marker(results["phase_04"], "PHASE04_RAISE"),
            "walk_settlement": json_marker(results["phase_05"], "PHASE05_WALK"),
            "side_pot": json_marker(results["phase_05"], "PHASE05_SIDE_POT"),
            "odd_chip": json_marker(results["phase_05"], "PHASE05_ODD_CHIP"),
            "bound_visibility": json_marker(results["card_observation"], "PHASE04_BOUND_VISIBILITY"),
            "complete_hand_trace": json_marker(results["complete_hand"], "COMPLETE_HAND_TRACE"),
            "complete_hand_observations": json_marker(results["complete_hand"], "COMPLETE_HAND_OBSERVATIONS"),
            "all_in_runout": json_marker(results["complete_hand"], "ALL_IN_RUNOUT"),
            "seeded_legal_traces": json_marker(results["complete_hand"], "SEEDED_LEGAL_TRACES"),
            "immutable_branch_replay": json_marker(results["complete_hand"], "IMMUTABLE_BRANCH_REPLAY"),
        })
        verify_cfr(evidence, source, env)
        evidence.run("workspace-tests", TEST_COMMAND, cwd=source, env=env)
        evidence.run("dependency-tree", (
            "cargo", "tree", "--locked", "-p", "rinnegan-cli",
            "--target", target, "--edges", "normal,build,dev"
        ), cwd=source, env=env)

        metadata = evidence.run("dependency-metadata", (
            "cargo", "metadata", "--locked", "--format-version", "1",
            "--filter-platform", target
        ), cwd=source, env=env)
        metadata_json = json.loads(next(
            line for line in metadata.splitlines() if line.startswith("{")
        ))
        evidence.write_json("dependency-licenses.json", sorted(
            [{"package": package["name"], "version": package["version"], "license": package["license"]}
             for package in metadata_json["packages"] if package["source"]],
            key=lambda package: (package["package"], package["version"])
        ))

        builds = []
        for attempt in (1, 2):
            release_env = env.copy()
            release_env["CARGO_TARGET_DIR"] = str(work / f"clean-release-{attempt}")
            before = sha256(source / "Cargo.lock")
            evidence.run(f"release-{attempt}", (
                "cargo", "build", "--release", "--locked", "-p", "rinnegan-cli"
            ), cwd=source, env=release_env)
            after = sha256(source / "Cargo.lock")
            if before != source_lock or after != source_lock:
                raise RuntimeError("Cargo.lock changed during release build")
            executable = Path(release_env["CARGO_TARGET_DIR"]) / "release" / (
                "rinnegan.exe" if os.name == "nt" else "rinnegan"
            )
            version = evidence.run(f"release-{attempt}-version", (executable, "doctor", "--version"), cwd=source)
            builds.append({"lock_before": before, "lock_after": after, "version": version.strip()})
        if builds[0]["version"] != builds[1]["version"]:
            raise RuntimeError("release builds reported different identities")
        evidence.write_json("clean-build.json", {"target": target, "builds": builds})
        manifest = evidence.run("micro-manifest", (
            executable, "doctor", "--config", source / "configs" / "micro.toml"
        ), cwd=source)
        evidence.write_json("manifest-identity.json", manifest_identity(manifest))

        test_source = source / "crates" / "cli" / "tests" / "phase_00.rs"
        original = test_source.read_bytes()
        try:
            test_source.write_bytes(original + FAILURE_ASSERTION.encode("utf-8"))
            failed = evidence.run(
                "deliberate-failure", TEST_COMMAND, cwd=source, env=env, expected=101
            )
            if f"{FAILURE_TEST} ... FAILED" not in failed or "CI deliberate failure probe" not in failed:
                raise RuntimeError("test gate failed for an unexpected reason")
        finally:
            test_source.write_bytes(original)
        restored = evidence.run("restored-passing", TEST_COMMAND, cwd=source, env=env)
        if FAILURE_TEST in restored:
            raise RuntimeError("deliberate test remained in the restored suite")
        probe_double_weight(evidence, source, env)
        if sha256(source / "Cargo.lock") != source_lock or sha256(ROOT / "Cargo.lock") != source_lock:
            raise RuntimeError("Cargo.lock changed during verification")
        if source_digest(source) != original_source or source_digest(ROOT) != original_source:
            raise RuntimeError("workspace changed during verification")


def docker(evidence):
    write_source_receipt(evidence)
    original_source = source_digest(ROOT)
    evidence.run("docker-version", ("docker", "version"))
    image = "rinnegan:milestone-04"
    args = ["docker", "build", "--platform=linux/amd64", "--tag", image]
    revision = os.environ.get("RINNEGAN_BUILD_REVISION")
    if revision:
        args += ["--build-arg", f"RINNEGAN_BUILD_REVISION={revision}"]
    evidence.run("docker-build", (*args, ROOT))
    evidence.run("docker-image", ("docker", "image", "inspect", image))
    mounted = evidence.path / "mounted-output"
    mounted.mkdir()
    if os.name == "posix":
        mounted.chmod(stat.S_IRWXU | stat.S_IRWXG | stat.S_IRWXO)
    script = (
        'set -eu; test "$(id -u)" -ne 0; test ! -w .; '
        'id > /output/user.txt; pwd > /output/cwd.txt; '
        'rinnegan doctor --version > /output/version-readonly.json; '
        'cd /output; rinnegan doctor --version > version-output.json; '
        'cmp version-readonly.json version-output.json; '
        'rinnegan doctor --config /app/configs/micro.toml > micro-manifest.json; '
        'if rinnegan doctor --config /app/configs/local12.toml > local12-stdout.log 2> local12-stderr.log; '
        'then status=0; else status=$?; fi; '
        'printf "%s\\n" "$status" > local12-exit.txt; test "$status" -eq 3; '
        'grep -q HOST_LIMIT local12-stderr.log; test ! -e /app/runs; '
        'mkdir -p probe; cp -R /app/configs probe/configs; '
        'if rinnegan doctor --config probe/configs/local12.toml > local12-writable-stdout.log '
        '2> local12-writable-stderr.log; then status=0; else status=$?; fi; '
        'printf "%s\\n" "$status" > local12-writable-exit.txt; test "$status" -eq 3; '
        'grep -q HOST_LIMIT local12-writable-stderr.log; test ! -e probe/runs'
    )
    evidence.run("docker-run", (
        "docker", "run", "--rm", "--platform=linux/amd64", "--memory=2g", "--memory-swap=2g",
        "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges",
        "--mount", f"type=bind,source={mounted},target=/output",
        "--entrypoint", "/bin/sh", image, "-c", script,
    ))
    if (mounted / "version-readonly.json").read_bytes() != (mounted / "version-output.json").read_bytes():
        raise RuntimeError("Docker CLI version changed across working directories")
    evidence.write_json("manifest-identity.json", manifest_identity(
        (mounted / "micro-manifest.json").read_text(encoding="utf-8")
    ))
    if source_digest(ROOT) != original_source:
        raise RuntimeError("workspace changed during Docker verification")


def compare(evidence, windows, linux, container):
    def read(directory, filename):
        return json.loads((directory / filename).read_text(encoding="utf-8"))

    receipts = (windows, linux, container)
    for directory, mode in zip(receipts, ("native", "native", "docker")):
        if read(directory, "completed.json") != {"mode": mode, "passed": True}:
            raise RuntimeError(f"incomplete {mode} verification: {directory}")

    sources = [read(directory, "source.json") for directory in receipts]
    for key in ("workspace_sha256", "lockfile_sha256", "verification_script_sha256"):
        if any(source[key] != sources[0][key] for source in sources):
            raise RuntimeError(f"platform receipt mismatch in {key}")

    expected_targets = ("x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu")
    for directory, expected in zip((windows, linux), expected_targets):
        if read(directory, "clean-build.json")["target"] != expected:
            raise RuntimeError(f"expected target {expected} in {directory}")

    native_vectors = read(windows, "chance-vectors.json")
    linux_vectors = read(linux, "chance-vectors.json")
    for key, value in native_vectors.items():
        if key not in linux_vectors or value != linux_vectors[key]:
            raise RuntimeError(f"cross-platform chance evidence mismatch: {key}")
    if native_vectors.keys() != linux_vectors.keys():
        raise RuntimeError("cross-platform chance evidence keys mismatch")

    game_vectors = read(windows, "game-vectors.json")
    linux_game_vectors = read(linux, "game-vectors.json")
    for key, value in game_vectors.items():
        if key not in linux_game_vectors or value != linux_game_vectors[key]:
            raise RuntimeError(f"cross-platform game evidence mismatch: {key}")
    if game_vectors.keys() != linux_game_vectors.keys():
        raise RuntimeError("cross-platform game evidence keys mismatch")

    native_cfr = read(windows, "cfr-vectors.json")
    linux_cfr = read(linux, "cfr-vectors.json")
    compare_cfr_values(native_cfr, linux_cfr)
    for directory in (windows, linux):
        if read(directory, "cfr-evidence-sha256.json") != cfr_receipt(directory):
            raise RuntimeError(f"CFR evidence changed after verification: {directory}")
    for filename in CFR_EVIDENCE_FILES[1:]:
        compare_cfr_values(read(windows, filename), read(linux, filename), filename)

    identity = read(windows, "manifest-identity.json")
    for directory in (linux, container):
        if read(directory, "manifest-identity.json") != identity:
            raise RuntimeError(f"micro manifest identity mismatch: {directory}")

    evidence.write_json("platform-parity.json", {
        "sources": sources,
        "manifest_identity": identity,
        "chance_vectors": native_vectors,
        "game_vectors": game_vectors,
        "cfr_vectors": native_cfr,
        "cfr_float_absolute_tolerance": CFR_FLOAT_TOLERANCE,
        "cfr_probability_absolute_tolerance": CFR_PROBABILITY_TOLERANCE,
        "cfr_average_denominator_relative_tolerance": CFR_PROBABILITY_TOLERANCE,
        "cfr_evidence_sha256": {
            "windows": read(windows, "cfr-evidence-sha256.json"),
            "linux": read(linux, "cfr-evidence-sha256.json"),
        },
        "native_targets": list(expected_targets),
        "passed": True,
    })


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("native", "docker", "compare"))
    parser.add_argument("--out", type=Path, required=True, help="new directory for receipts")
    parser.add_argument("--windows", type=Path, help="completed Windows native receipt")
    parser.add_argument("--linux", type=Path, help="completed Linux native receipt")
    parser.add_argument("--docker", type=Path, help="completed Docker receipt")
    args = parser.parse_args()
    if args.mode == "compare" and not all((args.windows, args.linux, args.docker)):
        parser.error("compare requires --windows, --linux and --docker")
    evidence = Evidence(args.out.resolve())
    if args.mode == "compare":
        compare(evidence, args.windows, args.linux, args.docker)
    else:
        (native if args.mode == "native" else docker)(evidence)
    evidence.write_json("completed.json", {"mode": args.mode, "passed": True})


if __name__ == "__main__":
    main()
