"""Milestone 11 native build/test, CPU Docker, and platform parity receipts (Python 3.11+)."""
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
import tomllib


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

ABSTRACTION_SUITES = (
    ("phase_08", {"half_pot", "jam_alias", "cap"}, ("PHASE08_MENU",)),
    ("phase_09", {"class_census", "suit_orbit", "hidden_swap"}, (
        "PHASE09_CLASS_CENSUS", "PHASE09_SUIT_ORBIT", "PHASE09_HIDDEN_SWAP",
    )),
    ("decision_replay", {"decision_replay"}, ("DECISION_REPLAY",)),
)

PHASE10_MARKERS = {
    "no_leak": "PHASE10_NO_LEAK",
    "tie_board": "PHASE10_TIE_BOARD",
    "cache_parity": "PHASE10_CACHE_PARITY",
    "cache_lifetime_parity": "M11_5_CACHE_LIFETIME_PARITY",
}
PHASE11_MARKERS = {
    "tiny_tree": "PHASE11_TINY_TREE",
    "restricted": "PHASE11_RESTRICTED",
    "overflow": "PHASE11_OVERFLOW",
}
PHASE12_MARKERS = {
    "rotation": "PHASE12_ROTATION",
    "read_miss": "PHASE12_READ_MISS",
    "replay_pass": "PHASE12_REPLAY_PASS",
}
PHASE13_MARKERS = {
    "split_run": "PHASE13_SPLIT_RUN",
    "bad_resume": "PHASE13_BAD_RESUME",
    "independent_play": "PHASE13_INDEPENDENT_PLAY",
}
PHASE14_MARKERS = {
    "collision": "PHASE14_COLLISION",
    "worker_remap": "PHASE14_WORKER_REMAP",
    "field_limit": "PHASE14_FIELD_LIMIT",
}
PHASE15_MARKERS = {
    "map_parity": "PHASE15_MAP_PARITY",
    "last_slot": "PHASE15_LAST_SLOT",
    "shard_skew": "PHASE15_SHARD_SKEW",
}
PHASE16_MARKERS = {
    "torn_publish": "PHASE16_TORN_PUBLISH",
    "hostile_length": "PHASE16_HOSTILE_LENGTH",
    "resume_peak": "PHASE16_RESUME_PEAK",
}
PHASE17_MARKERS = {
    "chunk_order": "PHASE17_CHUNK_ORDER",
    "worker_abort": "PHASE17_WORKER_ABORT",
    "epoch_freshness": "PHASE17_EPOCH_FRESHNESS",
    "pool_epoch_isolation": "M11_5_POOL_EPOCH_ISOLATION",
    "cache_budget_parity": "M11_5_CACHE_BUDGET_PARITY",
}
PHASE18_MARKERS = {
    "pilot_receipt": "PHASE18_PILOT_RECEIPT",
    "slope_stop": "PHASE18_SLOPE_STOP",
    "cycle_growth": "PHASE18_CYCLE_GROWTH",
}
PHASE19_MARKERS = {
    name: "PHASE19_" + name.upper() for name in (
        "round_once", "overflow", "drift", "equal_slot_payload_charge",
        "integer_scheduler_and_common_trace", "integer_sampler_boundaries",
        "indexed_integer_policy_and_frozen_lineup",
    )
}
MIXED_PRECISION_MARKERS = {
    name: "MIXED_PRECISION_" + name.upper() for name in (
        "round_balance_once", "absorbed_update", "atomic_refusal", "format_isolation",
        "drift_replay", "restart_parity", "scheduler_parity_384", "f32_sampler_parity",
    )
}
MIXED_PRECISION_CLI_MARKERS = {
    name: "MIXED_PRECISION_" + name.upper() for name in (
        "f32_native_lifecycle", "f32_diagnostic_conversion", "f32_replay_fixture",
    )
}
SIZING_LIMITS = (
    "--max-nodes", "10000", "--max-seconds", "120",
    "--max-memo-bytes", "16777216",
)


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def peak_working_set(pid):
    if os.name == "nt":
        import ctypes
        from ctypes import wintypes

        class Counters(ctypes.Structure):
            _fields_ = [
                ("cb", wintypes.DWORD), ("faults", wintypes.DWORD),
                *[(name, ctypes.c_size_t) for name in (
                    "peak_working_set", "working_set", "peak_paged_pool", "paged_pool",
                    "peak_nonpaged_pool", "nonpaged_pool", "pagefile", "peak_pagefile",
                )],
            ]

        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        psapi = ctypes.WinDLL("psapi", use_last_error=True)
        kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
        kernel.OpenProcess.restype = wintypes.HANDLE
        kernel.CloseHandle.argtypes = [wintypes.HANDLE]
        psapi.GetProcessMemoryInfo.argtypes = [
            wintypes.HANDLE, ctypes.POINTER(Counters), wintypes.DWORD,
        ]
        handle = kernel.OpenProcess(0x0400 | 0x0010, False, pid)
        if not handle:
            return 0
        try:
            counters = Counters()
            counters.cb = ctypes.sizeof(counters)
            if psapi.GetProcessMemoryInfo(handle, ctypes.byref(counters), counters.cb):
                return counters.peak_working_set
            return 0
        finally:
            kernel.CloseHandle(handle)
    try:
        for line in Path(f"/proc/{pid}/status").read_text().splitlines():
            if line.startswith("VmHWM:"):
                return int(line.split()[1]) * 1024
    except (OSError, ValueError):
        pass
    return 0


def run_with_memory_sample(args, cwd, env):
    # The OS reports a high-water mark to date rather than instantaneous RSS.
    # An exit between observations can hide a final increase; retain the sample
    # interval and do not claim this is a hard OS memory cap.
    peak = 0
    interval = 0.1
    with subprocess.Popen(args, cwd=cwd, env=env, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT) as process:
        while True:
            peak = max(peak, peak_working_set(process.pid))
            try:
                output, _ = process.communicate(timeout=interval)
                break
            except subprocess.TimeoutExpired:
                continue
        peak = max(peak, peak_working_set(process.pid))
        result = subprocess.CompletedProcess(args, process.returncode, output)
    return result, {"sampled_peak_working_set_bytes": peak, "sample_interval_seconds": interval}


class Evidence:
    def __init__(self, path):
        self.path = path
        path.mkdir(parents=True, exist_ok=False)

    def run(self, name, args, cwd=ROOT, env=None, expected=0, sample_memory=False):
        args = [str(arg) for arg in args]
        print(f"{name}: {shlex.join(args)}", flush=True)
        started_at = datetime.now(timezone.utc).isoformat()
        started = time.monotonic()
        memory = None
        if sample_memory:
            result, memory = run_with_memory_sample(args, cwd, env)
        else:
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
        if memory is not None:
            record["process_memory"] = memory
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
        "recovery_script_sha256": sha256(Path(__file__).with_name("resident_recovery.py")),
        "frozen_script_sha256": sha256(Path(__file__).with_name("frozen_workers.py")),
        "qualification_script_sha256": sha256(Path(__file__).with_name("local12_qualification.py")),
        "job_launcher_sha256": sha256(Path(__file__).with_name("job_launcher.py")),
        "integer_script_sha256": sha256(Path(__file__).with_name("integer_regrets.py")),
        "mixed_precision_script_sha256": sha256(Path(__file__).with_name("mixed_precision.py")),
        "mixed_precision_oracle_sha256": sha256(Path(__file__).with_name("mixed_precision_oracle.py")),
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


def verify_abstraction(evidence, source, env):
    vectors = {}
    for suite, required, markers in ABSTRACTION_SUITES:
        args = ("cargo", "test", "--locked", "-p", "rinnegan-abstraction", "--test", suite)
        listing = evidence.run(f"{suite}-list", (*args, "--", "--list"), cwd=source, env=env)
        check_listing(listing, required)
        output = evidence.run(suite, (*args, "--", "--nocapture"), cwd=source, env=env)
        for marker in markers:
            value = json_marker(output, marker)
            if not isinstance(value, (dict, list)) or not value:
                raise RuntimeError(f"expected nonempty {marker} abstraction marker")
            json.dumps(value, allow_nan=False)
            vectors[marker] = value
    check_abstraction_vectors(vectors)
    evidence.write_json("abstraction-vectors.json", vectors)
    return vectors


def check_abstraction_vectors(vectors):
    summary = vectors["PHASE08_MENU"]["summary"]
    if [row["menu"] for row in summary] != ["M-small-v1", "M-wide-v1"]:
        raise RuntimeError("expected both menu summaries in canonical order")
    for row, expected_width in zip(summary, (4, 5)):
        if max(street["maximum_width"] for street in row["streets"]) != expected_width:
            raise RuntimeError(f"unexpected observed width for {row['menu']}")
    if not vectors["PHASE08_MENU"]["rows"]:
        raise RuntimeError("empty detailed menu fixture evidence")

    census = vectors["PHASE09_CLASS_CENSUS"]
    rows = census["rows"]
    if len(rows) != 169 or census["physical_pairs"] != 1326 or census["classes"] != 169:
        raise RuntimeError("invalid preflop class census")
    for class_id, row in enumerate(rows):
        rank_row, column = divmod(class_id, 13)
        count = 6 if rank_row == column else 4 if rank_row > column else 12
        if row != {"id": class_id, "row": rank_row, "column": column, "count": count}:
            raise RuntimeError(f"invalid preflop class row {class_id}")

    orbit = vectors["PHASE09_SUIT_ORBIT"]
    if orbit["permutations"] != 24 or not orbit["corpus"] or orbit["reference_matches"] is not True:
        raise RuntimeError("incomplete canonical observation corpus")
    hidden = vectors["PHASE09_HIDDEN_SWAP"]
    if (hidden["preflop_original"] != hidden["preflop_hidden_swap"]
            or hidden["flop_original"] != hidden["flop_hidden_swap"]
            or hidden["wrong_deal_rejected"] is not True):
        raise RuntimeError("invalid hidden-swap receipt")


def check_menu_identity(vectors, *identities):
    menus = vectors["DECISION_REPLAY"]["menus"]
    if [row["menu"] for row in menus] != ["M-small-v1", "M-wide-v1"]:
        raise RuntimeError("expected both demonstration menus in canonical order")
    digests = [row["menu_digest"] for row in menus]
    if len(set(digests)) != 2 or not all(re.fullmatch(r"[0-9a-f]{64}", digest) for digest in digests):
        raise RuntimeError("expected distinct small and wide menu digests")
    if [row["digest"] for row in vectors["PHASE08_MENU"]["summary"]] != digests:
        raise RuntimeError("Phase 08 and demonstration menu digests differ")
    for identity in identities:
        if identity["menu"] != menus[0]["menu"] or identity["menu_digest"] != digests[0]:
            raise RuntimeError("selected profile menu differs from demonstration evidence")


def probe_abstraction(evidence, source, env, name, relative_path, original_code,
                      mutated_code, suite, test_name, diagnostic, package="rinnegan-abstraction"):
    path = source / relative_path
    original = path.read_bytes()
    needle = original_code.encode("utf-8")
    if original.count(needle) != 1:
        raise RuntimeError(f"expected exactly one {name} mutation target")
    args = (
        "cargo", "test", "--locked", "-p", package,
        "--test", suite, "--", "--exact", test_name, "--nocapture",
    )
    try:
        path.write_bytes(original.replace(needle, mutated_code.encode("utf-8")))
        output = evidence.run(f"{name}-failure", args, cwd=source, env=env, expected=101)
        if f"{test_name} ... FAILED" not in output or diagnostic not in output:
            raise RuntimeError(f"{name} oracle failed for an unexpected reason")
    finally:
        path.write_bytes(original)
    restored = evidence.run(f"{name}-restored", args, cwd=source, env=env)
    if f"{test_name} ... ok" not in restored:
        raise RuntimeError(f"restored {name} gate did not execute")


def manifest_identity(manifest):
    if manifest["status"] != "ok" or manifest["fingerprint_schema"] != 3:
        raise RuntimeError("expected admitted fingerprint schema 3 manifest")
    menu = manifest["menu"]
    menu_digest = manifest["menu_digest"]
    if menu != "M-small-v1" or not isinstance(menu_digest, str) or not re.fullmatch(r"[0-9a-f]{64}", menu_digest):
        raise RuntimeError("expected M-small-v1 with a 32-byte menu digest")
    chance = manifest["chance"]
    required = {
        "generator", "seed_derivation", "card_encoding", "shuffle",
        "bounded_sampler", "deal_order",
    }
    if set(chance) != required or not all(isinstance(value, str) and value for value in chance.values()):
        raise RuntimeError("invalid chance identity in manifest")
    return {key: manifest[key] for key in (
        "fingerprint_schema", "chance", "menu", "menu_digest",
        "experiment_fingerprint", "rules_fingerprint", "input_digest",
    )}


def verify_milestone_phase(evidence, source, env, suite, package, markers, receipt_name=None):
    name = receipt_name or suite
    args = ("cargo", "test", "--locked", "-p", package, "--test", suite)
    listing = evidence.run(f"{name}-list", (*args, "--", "--list"), cwd=source, env=env)
    check_listing(listing, set(markers), exact=True)
    output = evidence.run(
        name, ("cargo", "test", "--release", *args[2:], "--", "--nocapture"),
        cwd=source, env=env,
    )
    vectors = {}
    for test, marker in markers.items():
        value = json_marker(output, marker)
        if not isinstance(value, dict) or not value:
            raise RuntimeError(f"expected nonempty {marker} receipt")
        json.dumps(value, allow_nan=False)
        vectors[test] = value
    evidence.write_json(f"{name}-vectors.json", vectors)
    return vectors, output


def canonical_json(value):
    return json.dumps(value, sort_keys=True, allow_nan=False, separators=(",", ":"))


def require_matching(left, right, description):
    if canonical_json(left) != canonical_json(right):
        raise RuntimeError(f"deterministic evidence differs: {description}")


def artifact_component_bytes(directory):
    files = sorted(path for path in directory.rglob("*") if path.is_file())
    if not (directory / "manifest.json").is_file() or len(files) < 2:
        raise RuntimeError("expected an artifact manifest with component files")
    return {path.relative_to(directory).as_posix(): sha256(path) for path in files}


def object_receipt(output, description):
    receipt = json.loads(output)
    if not isinstance(receipt, dict) or not receipt:
        raise RuntimeError(f"expected nonempty JSON receipt: {description}")
    canonical_json(receipt)
    return receipt


def card_command(evidence, source, executable, profile, manifest, mode, label, expected=0):
    output = evidence.run(label, (
        executable, "cards", mode, "--config", source / "configs" / f"{profile}.toml",
        "--output", manifest,
    ), cwd=source, expected=expected, sample_memory=True)
    if profile == "local12" and expected == 0:
        process_memory = json.loads((evidence.path / f"{label}.json").read_text())["process_memory"]
        if not 0 < process_memory["sampled_peak_working_set_bytes"] <= 2**31:
            raise RuntimeError("local12 card process memory observation missing or above 2 GiB")
    return output


def verified_card_receipt(output, profile, mode):
    receipt = object_receipt(output, f"cards {mode}")
    if receipt["status"] != "verified" or receipt["mode"] != mode or receipt["profile"] != profile:
        raise RuntimeError(f"invalid artifact lifecycle status: {profile} {mode}")
    identity = receipt["artifact_identity"]
    if not isinstance(identity, str) or not re.fullmatch(r"[0-9a-f]{64}", identity):
        raise RuntimeError("expected a 32-byte verified artifact identity")
    sample_count, buckets = (32, 4) if profile == "micro" else (2000, 12)
    assignments = receipt["assignments"]
    if len(assignments) != 3:
        raise RuntimeError("expected assignment replay for all three postflop streets")
    if len(receipt["manifest"]["streets"]) != 3 or not receipt["scenario_checks"]:
        raise RuntimeError("missing model metadata or scenario evidence")
    for row in assignments:
        ids = row["bucket_ids"]
        if row["sample_count"] != sample_count or len(ids) != sample_count:
            raise RuntimeError(f"wrong held-out sample count for {profile}")
        if any(type(bucket) is not int or not 0 <= bucket < buckets for bucket in ids):
            raise RuntimeError(f"illegal held-out bucket assignment for {profile}")
    memory = receipt["memory"]
    qualification = receipt["qualification"]
    budget = (8 * 2**20) if profile == "micro" else (2 * 2**30)
    if memory["card_budget_bytes"] != budget or not qualification["card_stage_admitted"]:
        raise RuntimeError(f"incorrect card-stage qualification: {profile}")
    if memory["model_bytes"] + memory["feature_scratch_bytes"] + memory["cache_budget_bytes"] > budget:
        raise RuntimeError(f"card reservation exceeded: {profile}")
    if not qualification["full_profile_admitted"] and not qualification["full_profile_error"]:
        raise RuntimeError("full-profile refusal lacks its diagnostic")
    streets = receipt["timings"]["streets"]
    if len(streets) != 3:
        raise RuntimeError("missing street latency evidence")
    for street in streets:
        modes = {row["mode"]: row for row in street["cache_modes"]}
        if set(modes) != {"off", "cold", "warm", "forced_eviction"}:
            raise RuntimeError("missing assignment cache modes")
        for mode, row in modes.items():
            latency = row["latency"]
            if latency["samples"] <= 0 or latency["samples"] != row["hits"] + row["misses"]:
                raise RuntimeError(f"invalid cache timing sample count: {mode}")
            if not 0 <= latency["p50_nanos"] <= latency["p95_nanos"] <= latency["p99_nanos"]:
                raise RuntimeError(f"invalid cache latency distribution: {mode}")
            if row["peak_cache_bytes"] > memory["cache_budget_bytes"]:
                raise RuntimeError(f"cache exceeds reservation: {mode}")
        if modes["warm"]["misses"] or not modes["warm"]["hits"] or not modes["forced_eviction"]["evictions"]:
            raise RuntimeError("cache diagnostics failed to exercise warm hits and eviction")
    # Identity and held-out comparisons exclude host-specific paths, memory and latency.
    return identity, {key: receipt[key] for key in ("manifest", "assignments", "scenario_checks")}


def verify_card_artifacts(evidence, source, executable, local12):
    root = evidence.path / "card-artifacts"
    root.mkdir()
    reports = {}
    profiles = ("micro", "local12") if local12 else ("micro",)
    for profile in profiles:
        attempts = []
        for attempt in (1, 2):
            directory = root / profile / f"build-{attempt}"
            directory.mkdir(parents=True)
            manifest = directory / "manifest.json"
            label = f"{profile}-cards-{attempt}"
            build_output = card_command(
                evidence, source, executable, profile, manifest, "build", f"{label}-build",
            )
            build = verified_card_receipt(build_output, profile, "build")
            verify_output = card_command(
                evidence, source, executable, profile, manifest, "verify", f"{label}-verify",
            )
            identity, report = verified_card_receipt(verify_output, profile, "verify")
            for mode, output in (("build", build_output), ("verify", verify_output)):
                measurement = json.loads(output)
                evidence.write_json(f"{label}-{mode}-measurements.json", {
                    key: measurement[key] for key in ("memory", "timings", "qualification")
                })
            attempts.append({
                "files": artifact_component_bytes(directory),
                "artifact_identity": identity,
                "report": report,
            })
            require_matching(build, (identity, report), f"{label} build/reload")
        require_matching(attempts[0], attempts[1], f"{profile} isolated rebuild and reload")
        reports[profile] = attempts
    evidence.write_json("card-artifact-vectors.json", reports)
    probe_center_corruption(evidence, source, executable, root / "micro" / "build-1")


def probe_center_corruption(evidence, source, executable, original_directory):
    # Work in a distinct copy. Change a center component without touching its manifest.
    probe = evidence.path / "card-artifacts" / "center-corruption-probe"
    shutil.copytree(original_directory, probe)
    before = artifact_component_bytes(probe)
    manifest = probe / "manifest.json"
    manifest_data = json.loads(manifest.read_text(encoding="utf-8"))
    component = Path(manifest_data["streets"][0]["component"])
    if component.is_absolute() or len(component.parts) != 1:
        raise RuntimeError("unexpected fitted center component path")
    center = probe / component
    original = center.read_bytes()
    changed = json.loads(original)
    first = changed["centers_bits"][0][0]
    if type(first) is not int or first < 0 or first >= 2 ** 64:
        raise RuntimeError("expected fitted center encoded as u64 bits")
    changed["centers_bits"][0][0] = first ^ 1
    try:
        center.write_text(canonical_json(changed), encoding="utf-8")
        if sha256(manifest) != before["manifest.json"]:
            raise RuntimeError("mutation unexpectedly changed the artifact manifest")
        output = card_command(
            evidence, source, executable, "micro", manifest, "verify",
            "fitted-center-corruption-failure", expected=2,
        )
        if "ARTIFACT" not in output or ("hash" not in output.lower() and "digest" not in output.lower()):
            raise RuntimeError("tampered fitted center was rejected for an unexpected reason")
    finally:
        center.write_bytes(original)
    restored = verified_card_receipt(card_command(
        evidence, source, executable, "micro", manifest, "verify",
        "fitted-center-corruption-restored",
    ), "micro", "verify")
    baseline = json.loads((evidence.path / "card-artifact-vectors.json").read_text(encoding="utf-8"))
    require_matching(restored, (
        baseline["micro"][0]["artifact_identity"], baseline["micro"][0]["report"],
    ), "restored fitted center verification")
    require_matching(before, artifact_component_bytes(probe), "restored fitted center bytes")


def exact_count(value):
    if not isinstance(value, str) or not re.fullmatch(r"0|[1-9][0-9]*", value):
        raise RuntimeError(f"expected decimal u128 count: {value!r}")
    result = int(value)
    if result >= 2**128:
        raise RuntimeError("sizing count exceeds u128")
    return result


def checked_sizing_report(report, profile):
    if report["profile"] != profile or report["version"] != "public-history-suffix-v1":
        raise RuntimeError("unexpected sizing profile or convention")
    if [row["menu"] for row in report["menus"]] != ["M-small-v1", "M-wide-v1"]:
        raise RuntimeError("missing ordered real-menu sizing reports")
    buckets = [169, *([4 if profile == "micro" else 12] * 3)]
    for menu in report["menus"]:
        traversal = menu["traversal"]
        capacity = menu["capacity"]
        complete = traversal["status"] == "complete"
        if complete:
            if traversal["reason"] is not None or exact_count(traversal["frontier"]) != 0:
                raise RuntimeError("completed sizing has an unfinished frontier")
        elif traversal["status"] != "incomplete" or not traversal["reason"]:
            raise RuntimeError("unfinished sizing lacks completion status and reason")
        if capacity["scope"] != ("full_materialization_estimate" if complete else "partial_lower_bound"):
            raise RuntimeError("capacity scope does not match traversal completion")
        if capacity["sparse_occupancy"] is not None or capacity["sparse_resident_bytes"] is not None:
            raise RuntimeError("sparse occupancy requires a training pilot")
        if traversal["memo_bytes"] > traversal["limits"]["max_memo_bytes"]:
            raise RuntimeError("sizing memo exceeds reservation")
        counts = traversal["counts"]["streets"]
        worksheet = capacity["streets"]
        if len(counts) != 4 or len(worksheet) != 4:
            raise RuntimeError("missing street capacity counters")
        rows = slots = 0
        for counter, street, bucket in zip(counts, worksheet, buckets):
            row_count = exact_count(counter["betting"]["decisions"]) * bucket
            slot_count = exact_count(counter["betting"]["action_slots"]) * bucket
            if street["buckets"] != bucket or exact_count(street["dense_rows"]) != row_count or exact_count(street["dense_action_slots"]) != slot_count:
                raise RuntimeError("street capacity arithmetic mismatch")
            if exact_count(street["payload_i32_bytes"]) != 4 * slot_count or exact_count(street["payload_f64_bytes"]) != 8 * slot_count:
                raise RuntimeError("street regret payload arithmetic mismatch")
            rows += row_count
            slots += slot_count
        if exact_count(capacity["dense_rows"]) != rows or exact_count(capacity["dense_action_slots"]) != slots:
            raise RuntimeError("total capacity arithmetic mismatch")
        if exact_count(capacity["payload_i32_bytes"]) != slots * 4 or exact_count(capacity["payload_f64_bytes"]) != slots * 8:
            raise RuntimeError("total regret payload arithmetic mismatch")
    expected = "complete" if all(row["traversal"]["status"] == "complete" for row in report["menus"]) else "incomplete"
    if report["status"] != expected:
        raise RuntimeError("overall sizing status does not match menu statuses")
    return report


def compare_sizing_reports(windows, linux):
    if "micro" not in windows or "micro" not in linux or "local12" not in (windows.keys() | linux.keys()):
        raise RuntimeError("missing native sizing profiles")
    for reports in (windows, linux):
        for profile, report in reports.items():
            checked_sizing_report(report, profile)
    comparisons = {}
    for profile in sorted(windows.keys() & linux.keys()):
        left = windows[profile]
        right = linux[profile]
        require_matching({k: v for k, v in left.items() if k not in ("menus", "status")},
                         {k: v for k, v in right.items() if k not in ("menus", "status")},
                         f"{profile} sizing contract and restricted baseline")
        for a, b in zip(left["menus"], right["menus"]):
            first = a["traversal"]
            second = b["traversal"]
            key = f"{profile}/{a['menu']}"
            require_matching(a["menu_digest"], b["menu_digest"], f"{key} menu digest")
            if first["reason"] == "time_budget" or second["reason"] == "time_budget":
                comparisons[key] = {"status": "incomplete_time_limited", "windows": first, "linux": second}
            else:
                require_matching({k: v for k, v in first.items() if k not in ("elapsed_ms", "memo_bytes")},
                                 {k: v for k, v in second.items() if k not in ("elapsed_ms", "memo_bytes")},
                                 f"{key} deterministic counts")
                require_matching(a["capacity"], b["capacity"], f"{key} capacity")
                comparisons[key] = {"status": "matching_" + first["status"], "counts": first["counts"]}
    return comparisons


def verify_sizing(evidence, source, executable, local12):
    reports = {}
    profiles = ("micro", "local12") if local12 else ("micro",)
    for profile in profiles:
        output = evidence.run(f"{profile}-size", (
            executable, "size", "--config", source / "configs" / f"{profile}.toml",
            *SIZING_LIMITS,
        ), cwd=source)
        reports[profile] = checked_sizing_report(object_receipt(output, f"{profile} size"), profile)
    evidence.write_json("sizing-reports.json", reports)


def inventory(directory):
    return {
        path.relative_to(directory).as_posix(): sha256(path)
        for path in sorted(directory.rglob("*")) if path.is_file()
    }


def setup_micro_fixture(source, destination, model_directory):
    (destination / "configs" / "rules").mkdir(parents=True)
    shutil.copy2(source / "configs" / "micro-r0.toml", destination / "configs" / "micro-r0.toml")
    shutil.copy2(source / "configs" / "rules" / "sixmax-v1.toml",
                 destination / "configs" / "rules" / "sixmax-v1.toml")
    shutil.copytree(model_directory, destination / "data" / "cards" / "micro")
    return destination / "configs" / "micro-r0.toml"


def training_receipt(output, boundary):
    receipt = object_receipt(output, "micro training/resume")
    if receipt["status"] != "ok" or receipt["next_pass"] != boundary:
        raise RuntimeError(f"unexpected committed boundary: {boundary}")
    expected_seats = [boundary // 6 + int(seat < boundary % 6) for seat in range(6)]
    if receipt["seat_passes"] != expected_seats:
        raise RuntimeError("incorrect round-robin seat passes")
    if not re.fullmatch(r"[0-9a-f]{64}", receipt["logical_digest"]):
        raise RuntimeError("invalid logical state digest")
    if not receipt["next_deal"] or not receipt["counters"]:
        raise RuntimeError("missing deterministic run state")
    fields = ("next_pass", "seat_passes", "logical_digest", "next_deal", "counters")
    return {key: receipt[key] for key in fields}


def read_pass_reports(run, boundary):
    reports = []
    for pass_id in range(boundary):
        path = run / "diagnostics" / f"pass-{pass_id:06}.json"
        data = json.loads(path.read_text(encoding="utf-8"))
        if data["next_pass"] != pass_id + 1 or not re.fullmatch(r"[0-9a-f]{64}", data["logical_digest"]):
            raise RuntimeError(f"invalid pass evidence: {pass_id}")
        canonical_json(data)
        reports.append(data)
    if len(list((run / "diagnostics").glob("pass-*.json"))) != boundary:
        raise RuntimeError("extra or missing pass diagnostics")
    return reports


def compare_pass_reports(left, right, description):
    if len(left) != len(right):
        raise RuntimeError(f"pass evidence length mismatch: {description}")
    for pass_id, (a, b) in enumerate(zip(left, right)):
        require_matching(a, b, f"{description}, first differing pass {pass_id}")


def check_independent_play(play, require_exact=False):
    if play["source_boundary"] != 120 or len(play["final_stacks"]) != 6 or len(play["utilities"]) != 6:
        raise RuntimeError("incorrect independent play boundary or seat count")
    if sum(play["final_stacks"]) != 60_000 or sum(play["utilities"]) != 0:
        raise RuntimeError("independent play violates chip conservation")
    if [stack - 10_000 for stack in play["final_stacks"]] != play["utilities"]:
        raise RuntimeError("independent play utilities do not match stacks")
    if not play["actions"] or play["action_count"] != len(play["actions"]):
        raise RuntimeError("missing independent play action trace")
    for action in play["actions"]:
        ordinal = action["ordinal"]
        if not 0 <= ordinal < len(action["actions"]) or action["chosen"] != action["actions"][ordinal]:
            raise RuntimeError("independent play choice does not match exact action ordinal")
    if require_exact and not any(
        action["category"] == "Exact" and len(set(action["probabilities"])) > 1
        for action in play["actions"]
    ):
        raise RuntimeError("independent play did not exercise a learned nonuniform exact row")
    if len(play["coverage"]) != 4:
        raise RuntimeError("missing independent play street coverage")
    for street in play["coverage"]:
        denominator = street["exact"] + street["unseen_history"] + street["unseen_bucket"]
        expected_rate = street["exact"] / denominator if denominator else None
        if street["rate"] != expected_rate:
            raise RuntimeError("incorrect independent play coverage denominator")
    return play


def verify_micro_round_trip(evidence, source, executable, env):
    root = evidence.path / "serial-micro"
    root.mkdir()
    model_directory = evidence.path / "card-artifacts" / "micro" / "build-1"
    card_reports = json.loads((evidence.path / "card-artifact-vectors.json").read_text(encoding="utf-8"))
    accepted = "4b389f854d201be83b17490def1ca99010519d45d4dd075fcccd9a5a64e80d04"
    if card_reports["micro"][0]["artifact_identity"] != accepted:
        raise RuntimeError("serial training requires the accepted Milestone 6 micro artifact")
    a_config = setup_micro_fixture(source, root / "uninterrupted", model_directory)
    b_config = setup_micro_fixture(source, root / "restarted", model_directory)
    a_run = root / "uninterrupted" / "runs" / "micro-r0-seed17"
    b_run = root / "restarted" / "runs" / "micro-r0-seed17"
    a = training_receipt(evidence.run("micro-train-120", (
        executable, "train", "--config", a_config,
    ), cwd=a_config.parent.parent, sample_memory=True), 120)
    environment_bytes = tomllib.loads(a_config.read_text(encoding="utf-8"))["memory"]["environment_mib"] * 2**20
    working_set = json.loads((evidence.path / "micro-train-120.json").read_text(encoding="utf-8"))["process_memory"]
    if not 0 < working_set["sampled_peak_working_set_bytes"] <= environment_bytes:
        raise RuntimeError("serial training process memory observation missing or exceeds fixture environment")
    a_passes = read_pass_reports(a_run, 120)
    verify_milestone_phase(
        evidence, source, env, "phase_13", "rinnegan-trainer", PHASE13_MARKERS,
    )
    b1 = training_receipt(evidence.run("micro-train-48", (
        executable, "train", "--config", b_config, "--until-pass", "48",
    ), cwd=b_config.parent.parent, sample_memory=True), 48)
    b1_passes = read_pass_reports(b_run, 48)
    compare_pass_reports(a_passes[:48], b1_passes, "initial 48 passes")
    require_matching(b1, {key: a_passes[47][key] for key in b1}, "committed boundary 48")
    before = inventory(b_run)
    restored = training_receipt(evidence.run("micro-resume-zero", (
        executable, "resume", "--run", b_run, "--additional-epochs", "0",
    ), cwd=b_config.parent.parent, sample_memory=True), 48)
    require_matching(b1, restored, "zero-work restore")
    require_matching(before, inventory(b_run), "zero-work generation and file inventory")
    # Keep the actual boundary-48 generation, config and model before further work.
    shutil.copytree(b_run, root / "boundary-48")
    probe = root / "checkpoint-corruption-probe"
    shutil.copytree(b_run, probe)
    checkpoint = probe / "checkpoints" / "gen-000048.bin"
    with checkpoint.open("r+b") as stream:
        # The final payload field is the last binary64 regret; toggle its
        # low mantissa bit before the 32-byte checksum so it stays finite.
        offset = checkpoint.stat().st_size - 32 - 8
        stream.seek(offset)
        original_byte = stream.read(1)
        if len(original_byte) != 1:
            raise RuntimeError("empty checkpoint corruption fixture")
        stream.seek(offset)
        stream.write(bytes([original_byte[0] ^ 1]))
    damaged = inventory(probe)
    failure = evidence.run("micro-checkpoint-corruption-failure", (
        executable, "resume", "--run", probe, "--additional-epochs", "1",
    ), cwd=probe, expected=2)
    if "CHECKPOINT" not in failure or not any(word in failure.lower() for word in ("checksum", "digest", "hash")):
        raise RuntimeError("bad checkpoint rejected for an unexpected reason")
    require_matching(damaged, inventory(probe), "failed restore leaves every file unchanged")
    with checkpoint.open("r+b") as stream:
        stream.seek(offset)
        stream.write(original_byte)
    recovered = training_receipt(evidence.run("micro-checkpoint-corruption-restored", (
        executable, "resume", "--run", probe, "--additional-epochs", "0",
    ), cwd=probe), 48)
    require_matching(b1, recovered, "restored checkpoint state")
    require_matching(before, inventory(probe), "restored checkpoint file inventory")
    b = training_receipt(evidence.run("micro-resume-72", (
        executable, "resume", "--run", b_run, "--additional-epochs", "72",
    ), cwd=b_config.parent.parent, sample_memory=True), 120)
    b_passes = read_pass_reports(b_run, 120)
    compare_pass_reports(a_passes, b_passes, "uninterrupted/restarted")
    require_matching(a, b, "committed boundary 120 and next deal")
    a_trace = inventory(a_run / "traces")
    if len(a_trace) != 6:
        raise RuntimeError("expected six initial pass trace files")
    require_matching(a_trace, inventory(b_run / "traces"), "initial six public traces")
    a_checkpoint = a_run / "checkpoints" / "gen-000120.bin"
    b_checkpoint = b_run / "checkpoints" / "gen-000120.bin"
    require_matching(sha256(a_checkpoint), sha256(b_checkpoint), "final checkpoint bytes")
    policies = []
    exports = []
    for label, run in (("uninterrupted", a_run), ("restarted", b_run)):
        policy = run / "policy.f32.bin"
        report = object_receipt(evidence.run(f"micro-export-{label}", (
            executable, "export", "--run", run, "--policy", "current-v1",
            "--encoding", "f32", "--output", policy,
        ), cwd=run, sample_memory=True), "current policy export")
        if report["next_pass"] != 120 or report["rows"] != sum(report["rows_by_street"]):
            raise RuntimeError("export boundary or row count mismatch")
        if not re.fullmatch(r"[0-9a-f]{64}", report["policy_digest"]):
            raise RuntimeError("invalid policy digest")
        exports.append({key: report[key] for key in ("next_pass", "rows", "rows_by_street",
                                                      "policy_digest", "file_checksum")})
        policies.append(policy)
    policy_hash = sha256(policies[0])
    require_matching(policy_hash, sha256(policies[1]), "current policy bytes")
    require_matching(exports[0], exports[1], "current policy export metadata")
    exported_inventory = inventory(a_run)
    evidence.run("micro-export-idempotent", (
        executable, "export", "--run", a_run, "--policy", "current-v1",
        "--encoding", "f32", "--output", policies[0],
    ), cwd=a_run)
    require_matching(exported_inventory, inventory(a_run), "identical export leaves checkpoint and policy bytes unchanged")
    collision = evidence.run("micro-export-checkpoint-refusal", (
        executable, "export", "--run", a_run, "--policy", "current-v1",
        "--encoding", "f32", "--output", a_checkpoint,
    ), cwd=a_run, expected=2)
    if "POLICY" not in collision:
        raise RuntimeError("export overwrite refused for an unexpected reason")
    require_matching(exported_inventory, inventory(a_run), "failed export preserves checkpoint and model bytes")
    # Archive training state under distinct paths, so the original run paths
    # are absent while the reader starts from its independent inputs.
    archive = root / "training-evidence"
    archive.mkdir()
    for run, label in ((a_run, "uninterrupted"), (b_run, "restarted")):
        target = archive / label
        if not run.resolve().is_relative_to(root.resolve()) or not target.resolve().is_relative_to(root.resolve()):
            raise RuntimeError("archive path escapes disposable fixture")
        run.rename(target)
    if a_run.exists() or b_run.exists():
        raise RuntimeError("training run remained accessible in its original fixture")
    reader = root / "isolated-reader"
    reader_config = setup_micro_fixture(source, reader, model_directory)
    reader_policy = reader / "policy.f32.bin"
    shutil.copy2(archive / "uninterrupted" / "policy.f32.bin", reader_policy)
    reader_before = inventory(reader)
    play = check_independent_play(object_receipt(evidence.run("micro-independent-play", (
        executable, "play", "--config", reader_config, "--policy", reader_policy,
        "--seed", "29", "--deal-index", "0",
    ), cwd=reader, sample_memory=True), "independent micro play"))
    exact_play = check_independent_play(object_receipt(evidence.run("micro-independent-exact-play", (
        executable, "play", "--config", reader_config, "--policy", reader_policy,
        "--seed", "29", "--deal-index", "1",
    ), cwd=reader, sample_memory=True), "independent learned-row play"), require_exact=True)
    require_matching(reader_before, inventory(reader), "independent reader input inventory")
    require_matching(play["policy_digest"], exports[0]["policy_digest"], "independent reader policy identity")
    require_matching(exact_play["policy_digest"], exports[0]["policy_digest"], "independent exact policy identity")
    resolved = []
    for label in ("micro-train-120", "micro-train-48", "micro-resume-zero", "micro-resume-72"):
        raw = object_receipt((evidence.path / f"{label}.log").read_text(encoding="utf-8"), label)
        resolved.append(raw["resolved"])
    for other in resolved[1:]:
        require_matching(resolved[0], other, "resolved serial experiment across invocations")
    evidence.write_json("micro-round-trip.json", {
        "artifact_identity": accepted,
        "resolved": resolved[0],
        "boundary_48": b1,
        "boundary_120": a,
        "checkpoint_sha256": sha256(archive / "uninterrupted" / "checkpoints" / "gen-000120.bin"),
        "policy_sha256": policy_hash,
        "policy_export": exports[0],
        "trace_sha256": a_trace,
        "pass_reports": a_passes,
        "zero_work_inventory": before,
        "reader_input_inventory": reader_before,
        "independent_play": play,
        "exact_inference_play": exact_play,
    })


def compare_micro_round_trip(windows, linux):
    left, right = [
        json.loads((directory / "micro-round-trip.json").read_text(encoding="utf-8"))
        for directory in (windows, linux)
    ]
    compare_pass_reports(left["pass_reports"], right["pass_reports"], "Windows/Linux serial execution")
    fields = (
        "artifact_identity", "resolved", "boundary_48", "boundary_120", "checkpoint_sha256",
        "policy_sha256", "policy_export", "trace_sha256", "independent_play", "exact_inference_play",
    )
    for field in fields:
        require_matching(left[field], right[field], f"Windows/Linux serial {field}")
    for directory, receipt in ((windows, left), (linux, right)):
        check_independent_play(receipt["independent_play"])
        check_independent_play(receipt["exact_inference_play"], require_exact=True)
        root = directory / "serial-micro"
        for label in ("uninterrupted", "restarted"):
            run = root / "training-evidence" / label
            require_matching(sha256(run / "checkpoints" / "gen-000120.bin"),
                             receipt["checkpoint_sha256"], f"{label} archived checkpoint bytes")
            require_matching(sha256(run / "policy.f32.bin"),
                             receipt["policy_sha256"], f"{label} archived policy bytes")
            require_matching(inventory(run / "traces"), receipt["trace_sha256"], f"{label} archived traces")
            compare_pass_reports(read_pass_reports(run, 120), receipt["pass_reports"], f"{label} archived passes")
        require_matching(inventory(root / "boundary-48"), receipt["zero_work_inventory"], "archived boundary 48")
        require_matching(inventory(root / "checkpoint-corruption-probe"), receipt["zero_work_inventory"], "archived restored checkpoint")
        require_matching(inventory(root / "isolated-reader"), receipt["reader_input_inventory"], "archived reader inputs")
    return {field: left[field] for field in fields}


def resident_receipt(output, reference, measure_only, imported=False):
    receipt = object_receipt(output, "bounded resident store")
    boundary = reference["boundary_120"]
    if receipt["status"] != "ok" or receipt["backend"] != "resident-v1" or receipt["measure_only"] != measure_only:
        raise RuntimeError("resident run did not complete with the requested backend")
    if receipt["checkpoint_published"]:
        raise RuntimeError("resident experiment must not publish a checkpoint")
    if receipt["passes_this_invocation"] != (72 if imported else 120):
        raise RuntimeError("incorrect resident execution boundary")
    require_matching(receipt["last_durable_pass"], 48 if imported else None, "resident durable input boundary")
    require_matching(receipt["imported_logical_digest"],
                     reference["boundary_48"]["logical_digest"] if imported else None,
                     "resident imported logical identity")
    if not re.fullmatch(r"[0-9a-f]{64}", receipt["native_state_digest"]):
        raise RuntimeError("invalid native store digest")
    for field in ("next_pass", "seat_passes", "counters", "next_deal"):
        require_matching(receipt[field], boundary[field], f"resident/reference {field}")
    if receipt["rows"] != 277 or receipt["slots"] != 705:
        raise RuntimeError("resident row or initialized span count differs from accepted micro reference")
    if measure_only:
        if any(receipt[field] is not None for field in ("logical_digest", "policy_digest", "policy_checksum")):
            raise RuntimeError("standalone measurement used a reference expansion")
        if receipt["external_memory"]["comparison_reference_map_bytes"] != 0:
            raise RuntimeError("standalone measurement allocated an expanded comparison map")
    else:
        require_matching(receipt["logical_digest"], boundary["logical_digest"], "expanded resident logical digest")
        require_matching(receipt["policy_digest"], reference["policy_export"]["policy_digest"], "resident policy bits")
        require_matching(receipt["policy_checksum"], reference["policy_export"]["file_checksum"], "resident policy file checksum")
    store = receipt["store"]
    require_matching(store["physical_digest"], receipt["native_state_digest"], "native store identity")
    if store["next_pass"] != 120 or store["generation"] != 120 or store["rows"] != 277 or store["payload_slots"] != 705:
        raise RuntimeError("resident store metadata disagrees with trainer boundary")
    if sum(store["occupancy"]) != store["rows"] or any(
        count * 10 > store["slots_per_shard"] * 8 for count in store["occupancy"]
    ):
        raise RuntimeError("resident shard occupancy exceeds capacity")
    warnings = [i for i, count in enumerate(store["occupancy"]) if count * 10 >= store["slots_per_shard"] * 7]
    require_matching(store["warn_shards"], warnings, "resident shard occupancy warnings")
    histogram = store["probe_histogram"]
    if len(histogram) != 17 or sum(histogram) != store["hits"] + store["misses"]:
        raise RuntimeError("resident probe histogram does not cover all recorded probes")
    if store["max_probe"] > store["slots_per_shard"] or store["probes"] < sum(
        length * count for length, count in enumerate(histogram)
    ):
        raise RuntimeError("resident probe distribution violates fixed shard bounds")
    categories = {"payload", "index", "history", "average", "cards", "workers", "merge", "other"}
    reserved = store["reserved"]
    if set(reserved) != categories or sum(reserved.values()) != 64 * 2**20:
        raise RuntimeError("resident reservation ledger differs from micro")
    for costs in (store["allocated"], store["live"], receipt["peak_category_charge"]):
        if set(costs) != categories or any(not 0 <= costs[key] <= reserved[key] for key in categories):
            raise RuntimeError("resident category accounting exceeds reservation")
    if store["live"]["payload"] != 705 * 8 or store["live"]["average"] != 0:
        raise RuntimeError("resident active payload accounting mismatch")
    if imported and receipt["external_memory"]["restore_overlap_charge"] <= 0:
        raise RuntimeError("resident restore peak lacks transient overlap accounting")
    return receipt


def verify_resident_store(evidence, source, executable, env):
    args = ("cargo", "test", "--release", "--locked", "-p", "rinnegan-trainer", "--test", "resident_parity")
    evidence.run("resident-parity-list", (*args, "--", "--list"), cwd=source, env=env)
    output = evidence.run("resident-parity", (*args, "--", "--nocapture"), cwd=source, env=env)
    parity = json_marker(output, "RESIDENT_PARITY")
    if not isinstance(parity, dict) or not parity:
        raise RuntimeError("missing independent resident parity evidence")
    canonical_json(parity)

    reference = json.loads((evidence.path / "micro-round-trip.json").read_text(encoding="utf-8"))
    require_matching(parity["pass_digests"], [row["logical_digest"] for row in reference["pass_reports"]],
                     "every resident commit against the serial CLI oracle")
    require_matching(parity["trace_digests"], [row["report"]["trace_digest"] for row in reference["pass_reports"]],
                     "every resident pass trace against the serial CLI oracle")
    require_matching(parity["policy_digest"], reference["policy_export"]["policy_digest"], "resident parity policy digest")
    require_matching(parity["next_deal"], reference["boundary_120"]["next_deal"], "resident parity next deal")
    checkpoint = evidence.path / "serial-micro" / "boundary-48" / "checkpoints" / "gen-000048.bin"
    require_matching(sha256(checkpoint), "9b09fd28bbda055c919f14b91eebc11f92b7d8e83111ffe13c2dab6c432b4cb7",
                     "accepted Milestone 7 boundary-48 checkpoint")
    require_matching(reference["boundary_48"]["logical_digest"],
                     "d026a960dc47c553cdcc791bacfbb381195a24f2d29248cbac1ea03d45f510a4",
                     "accepted Milestone 7 boundary-48 digest")
    require_matching(reference["boundary_120"]["logical_digest"],
                     "9393318721663fac9772592d187b8c41c23ec028e191a56f53614ac19e987645",
                     "accepted Milestone 7 boundary-120 digest")
    require_matching(reference["checkpoint_sha256"], "7ef290ebd3433c09ff5bdf0eaecc420afee7b771a639ac3fbdccff2ecac07170",
                     "accepted Milestone 7 final checkpoint")
    require_matching(reference["policy_sha256"], "35a1a23dc361c399bc69f85ad998cc874add3b6f9896c78b6b472cae62af6f4d",
                     "accepted Milestone 7 policy bytes")
    fixture = evidence.path / "resident-fixture"
    model = evidence.path / "card-artifacts" / "micro" / "build-1"
    config = setup_micro_fixture(source, fixture, model)
    before = inventory(fixture)
    checkpoint_before = sha256(checkpoint)
    environment_bytes = tomllib.loads(config.read_text(encoding="utf-8"))["memory"]["environment_mib"] * 2**20
    results = {}
    for label, flags, measure_only in (
        ("resident-uninterrupted", (), False),
        ("resident-import-48", ("--import-checkpoint", checkpoint), False),
        ("resident-measure-120", ("--measure-only",), True),
        ("resident-measure-import", ("--import-checkpoint", checkpoint, "--measure-only"), True),
    ):
        result = evidence.run(label, (
            executable, "resident", "--config", config, *flags,
        ), cwd=fixture, sample_memory=True)
        results[label] = resident_receipt(result, reference, measure_only, imported="import" in label)
        measurement = json.loads((evidence.path / f"{label}.json").read_text(encoding="utf-8"))["process_memory"]
        if not 0 < measurement["sampled_peak_working_set_bytes"] <= environment_bytes:
            raise RuntimeError(f"{label} process memory observation missing or exceeds fixture environment")

    for normal, measured in (("resident-uninterrupted", "resident-measure-120"),
                             ("resident-import-48", "resident-measure-import")):
        for field in ("native_state_digest", "trace_digest", "next_deal", "counters"):
            require_matching(results[normal][field], results[measured][field], f"{normal} measurement parity")
    empty = object_receipt(evidence.run("resident-capacity-baseline", (
        executable, "resident", "--config", config, "--payload-slots", "1",
        "--until-pass", "0", "--measure-only",
    ), cwd=fixture), "resident capacity baseline")
    if empty["next_pass"] != 0 or empty["rows"] != 0 or empty["slots"] != 0:
        raise RuntimeError("resident refusal baseline is not empty")
    failure = evidence.run("resident-capacity-refusal", (
        executable, "resident", "--config", config, "--payload-slots", "1",
    ), cwd=fixture, expected=3, sample_memory=True)
    if not failure.startswith("CAPACITY: "):
        raise RuntimeError("expected classified resident capacity refusal")
    rejection = object_receipt(failure.removeprefix("CAPACITY: "), "resident capacity refusal")
    if (rejection["code"] != "CAPACITY" or rejection["component"] != "payload"
            or rejection["attempted_pass"] != 0 or rejection["last_committed_pass"] != 0
            or rejection["last_durable_pass"] is not None or rejection["checkpoint_published"]
            or rejection["available"] != 1 or rejection["required"] <= rejection["available"]):
        raise RuntimeError("unclassified or inconsistent failed resident commit")
    require_matching(rejection["last_state_digest"], empty["native_state_digest"],
                     "resident capacity refusal leaves native state unchanged")
    require_matching(rejection["last_rows"], empty["rows"], "resident refusal leaves row count unchanged")
    require_matching(rejection["last_payload_slots"], empty["slots"], "resident refusal leaves payload cursor unchanged")
    require_matching(rejection["last_prefix_count"], empty["store"]["prefix_count"],
                     "resident refusal leaves prefix cursor unchanged")
    require_matching(before, inventory(fixture), "resident operations preserve fixture input bytes")
    require_matching(checkpoint_before, sha256(checkpoint), "resident import preserves reference checkpoint")
    pressure_fixture = evidence.path / "resident-worker-pressure"
    pressure_config = setup_micro_fixture(source, pressure_fixture, model)
    input_text = pressure_config.read_text(encoding="utf-8")
    if input_text.count("workers_mib = 8") != 1 or input_text.count("other_mib = 8") != 1:
        raise RuntimeError("unexpected worker pressure fixture layout")
    # Keep the 64 MiB reservation total while forcing traversal scratch below
    # the fixed depth allowance. No training schedule or artifact is changed.
    pressure_config.write_text(input_text.replace("workers_mib = 8", "workers_mib = 1")
                               .replace("other_mib = 8", "other_mib = 15"), encoding="utf-8")
    pressure_before = inventory(pressure_fixture)
    worker_output = evidence.run("resident-worker-scratch-refusal", (
        executable, "resident", "--config", pressure_config, "--measure-only",
    ), cwd=pressure_fixture, expected=3)
    if not worker_output.startswith("CAPACITY: "):
        raise RuntimeError("expected classified worker scratch refusal")
    worker_rejection = object_receipt(worker_output.removeprefix("CAPACITY: "), "resident worker scratch refusal")
    if (worker_rejection["code"] != "CAPACITY" or worker_rejection["component"] != "scratch bytes"
            or worker_rejection["last_committed_pass"] != 0
            or worker_rejection["attempted_pass"] != 0 or worker_rejection["checkpoint_published"]
            or worker_rejection["available"] != 2**20
            or worker_rejection["required"] <= worker_rejection["available"]):
        raise RuntimeError("worker scratch refusal lacks exact capacity quantities")
    require_matching(pressure_before, inventory(pressure_fixture), "worker refusal preserves fixture")
    evidence.write_json("resident-store.json", {
        "parity": parity,
        "reference_checkpoint_sha256": checkpoint_before,
        "fixture_inventory": before,
        "resident_runs": results,
        "capacity_failure": rejection,
        "worker_capacity_failure": worker_rejection,
        "worker_pressure_inventory": pressure_before,
    })


def compare_resident_store(windows, linux):
    left, right = [
        json.loads((directory / "resident-store.json").read_text(encoding="utf-8"))
        for directory in (windows, linux)
    ]
    require_matching(left["parity"], right["parity"], "Windows/Linux live independent resident parity")
    require_matching(left["reference_checkpoint_sha256"], right["reference_checkpoint_sha256"],
                     "Windows/Linux accepted reference checkpoint")
    for directory, receipt in ((windows, left), (linux, right)):
        require_matching(inventory(directory / "resident-fixture"), receipt["fixture_inventory"],
                         "archived resident fixture")
        checkpoint = directory / "serial-micro" / "boundary-48" / "checkpoints" / "gen-000048.bin"
        require_matching(sha256(checkpoint), receipt["reference_checkpoint_sha256"],
                         "archived resident import source")
    fields = ("status", "next_pass", "seat_passes", "counters", "rows", "slots", "next_deal",
              "logical_digest", "policy_digest", "policy_checksum", "native_state_digest", "trace_digest",
              "imported_logical_digest", "experiment_fingerprint", "resolved")
    require_matching(left["capacity_failure"], right["capacity_failure"], "Windows/Linux capacity refusal")
    require_matching(left["worker_capacity_failure"], right["worker_capacity_failure"], "Windows/Linux worker scratch refusal")
    for directory, receipt in ((windows, left), (linux, right)):
        require_matching(inventory(directory / "resident-worker-pressure"),
                         receipt["worker_pressure_inventory"], "archived worker pressure fixture")
    compared = {}
    for label, first in left["resident_runs"].items():
        second = right["resident_runs"][label]
        compared[label] = {field: first[field] for field in fields}
        require_matching(compared[label], {field: second[field] for field in fields}, f"Windows/Linux {label}")
        metrics = ("generation", "next_pass", "rows", "payload_slots", "prefix_count",
                   "occupancy", "slots_per_shard", "warn_shards", "probes", "collisions", "hits", "misses",
                   "max_probe", "probe_histogram")
        for field in metrics:
            require_matching(first["store"][field], second["store"][field], f"{label} {field}")
    if set(left["resident_runs"]) != set(right["resident_runs"]):
        raise RuntimeError("missing standalone resident runs")
    return {"parity": left["parity"], "runs": compared}


def native(evidence, local12=False, restricted_reference=None):
    if restricted_reference is not None:
        output = evidence.run("restricted-design-reference", ("node", restricted_reference.resolve()))
        for expected in (
            "pairs: 119287532", "pairs: 151554500", "50 22.22 GiB", "50 28.23 GiB",
        ):
            if expected not in output:
                raise RuntimeError(f"restricted design reference mismatch: {expected}")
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
        abstraction_vectors = verify_abstraction(evidence, source, env)
        _, phase10_output = verify_milestone_phase(
            evidence, source, env, "phase_10", "rinnegan-abstraction", PHASE10_MARKERS,
        )
        evidence.write_json("phase_10-timings.json", json_marker(phase10_output, "PHASE10_CACHE_TIMINGS"))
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
        archived_executable = evidence.path / "native-executable" / executable.name
        archived_executable.parent.mkdir()
        shutil.copy2(executable, archived_executable)
        evidence.write_json("native-executable.json", {
            "filename": archived_executable.name, "sha256": sha256(archived_executable),
            "target": target,
        })
        manifest = evidence.run("micro-manifest", (
            executable, "doctor", "--config", source / "configs" / "micro.toml"
        ), cwd=source)
        identity = manifest_identity(json.loads(manifest))
        profile_identities = [
            manifest_identity(json_marker(results["phase_01"], fixture))
            for fixture in ("resolved_local12", "resolved_micro")
        ]
        check_menu_identity(abstraction_vectors, identity, *profile_identities)
        evidence.write_json("manifest-identity.json", identity)

        verify_card_artifacts(evidence, source, executable, local12)
        verify_milestone_phase(
            evidence, source, env, "phase_11", "rinnegan-cli", PHASE11_MARKERS,
        )
        verify_sizing(evidence, source, executable, local12)
        verify_milestone_phase(
            evidence, source, env, "phase_12", "rinnegan-trainer", PHASE12_MARKERS,
        )
        verify_micro_round_trip(evidence, source, executable, env)
        verify_milestone_phase(
            evidence, source, env, "phase_14", "rinnegan-store", PHASE14_MARKERS,
        )
        verify_milestone_phase(
            evidence, source, env, "phase_15", "rinnegan-store", PHASE15_MARKERS,
        )
        verify_resident_store(evidence, source, executable, env)
        verify_milestone_phase(
            evidence, source, env, "phase_16", "rinnegan-store", PHASE16_MARKERS,
        )
        recovery_args = ("cargo", "test", "--locked", "-p", "rinnegan-trainer", "--test", "resident_recovery")
        evidence.run("resident-recovery-list", (*recovery_args, "--", "--list"), cwd=source, env=env)
        evidence.run("resident-recovery-test", ("cargo", "test", "--release", *recovery_args[2:], "--", "--nocapture"),
                     cwd=source, env=env)
        from resident_recovery import run_recovery
        reference = json.loads((evidence.path / "micro-round-trip.json").read_text(encoding="utf-8"))
        run_recovery(evidence, source, executable, evidence.path / "card-artifacts" / "micro" / "build-1", reference)
        verify_milestone_phase(
            evidence, source, env, "phase_17", "rinnegan-trainer", PHASE17_MARKERS,
        )
        from frozen_workers import run_frozen
        run_frozen(evidence, source, executable, evidence.path / "card-artifacts" / "micro" / "build-1")
        verify_milestone_phase(evidence, source, env, "phase_19", "rinnegan-trainer", PHASE19_MARKERS)
        verify_milestone_phase(evidence, source, env, "phase_19", "rinnegan-cli",
                               {"integer_native_lifecycle": "PHASE19_INTEGER_NATIVE_LIFECYCLE"},
                               receipt_name="phase_19-cli")
        integer = run_frozen(Evidence(evidence.path / "integer-acceptance"), source, executable,
                             evidence.path / "card-artifacts" / "micro" / "build-1", scale=16)
        floating = object_receipt((evidence.path / "r1-control.log").read_text(encoding="utf-8"), "f64 control")
        require_matching(integer["allocated_payload_bytes"] * 2, floating["store"]["allocated"]["payload"],
                         "native equal-slot integer payload charge")
        verify_milestone_phase(evidence, source, env, "mixed_precision", "rinnegan-trainer", MIXED_PRECISION_MARKERS)
        verify_milestone_phase(evidence, source, env, "mixed_precision", "rinnegan-cli", MIXED_PRECISION_CLI_MARKERS,
                               receipt_name="mixed_precision-cli")
        mixed = run_frozen(Evidence(evidence.path / "mixed-precision-acceptance"), source, executable,
                           evidence.path / "card-artifacts" / "micro" / "build-1", scale="f32")
        require_matching(mixed["allocated_payload_bytes"] * 2, floating["store"]["allocated"]["payload"],
                         "native equal-slot binary32 payload charge")
        verify_milestone_phase(
            evidence, source, env, "phase_18", "rinnegan-cli", PHASE18_MARKERS,
        )
        evidence.run("local12-layout-release", (
            "cargo", "test", "--release", "--locked", "-p", "rinnegan-store",
            "--test", "local12_layout", "--", "--nocapture",
        ), cwd=source, env=env)
        evidence.run("workspace-tests", TEST_COMMAND, cwd=source, env=env)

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
        probe_abstraction(
            evidence, source, env, "rounding-truncation", "crates/abstraction/src/fractions.rs",
            ".checked_add(self.denominator)", ".checked_add(0)",
            "decision_replay", "decision_replay", "demonstration ordered menu (including half-up rounding)",
        )
        probe_abstraction(
            evidence, source, env, "reveal-order-sorted", "crates/abstraction/src/canonical.rs",
            "candidate[11] = rename(river, permutation);",
            "candidate[11] = rename(river, permutation); "
            "if candidate[9] > candidate[11] { candidate.swap(9, 11); }",
            "phase_09", "suit_orbit", "turn/river reveal order must remain distinct",
        )
        probe_abstraction(
            evidence, source, env, "shared-suffix-undercount", "crates/cli/src/counts.rs",
            "parent.counts.append_child(cached)?;", "let _ = cached;",
            "phase_11", "tiny_tree", "memoized suffix counts match brute force", "rinnegan-cli",
        )
        if sha256(source / "Cargo.lock") != source_lock or sha256(ROOT / "Cargo.lock") != source_lock:
            raise RuntimeError("Cargo.lock changed during verification")
        if source_digest(source) != original_source or source_digest(ROOT) != original_source:
            raise RuntimeError("workspace changed during verification")


def docker(evidence):
    write_source_receipt(evidence)
    original_source = source_digest(ROOT)
    evidence.run("docker-version", ("docker", "version"))
    image = "rinnegan:milestone-11"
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
        'grep -q HOST_LIMIT local12-writable-stderr.log; test ! -e probe/runs; '
        'mkdir -p phase16; cp -R /app/configs phase16/configs; cd phase16; '
        'rinnegan cards build --config configs/micro-r0.toml > cards-build.json; '
        'rinnegan cards verify --config configs/micro-r0.toml > cards-verify.json; '
        'rinnegan resident --config configs/micro-r0.toml --checkpoint --until-pass 48 > save-48.json; '
        'rinnegan resume --run runs/micro-r0-seed17 --additional-epochs 0 > zero-48.json; '
        'rinnegan resume --run runs/micro-r0-seed17 --additional-epochs 48 > save-96.json; '
        'rinnegan resume --run runs/micro-r0-seed17 --additional-epochs 0 > zero-96.json; '
        'rinnegan resume --run runs/micro-r0-seed17 --additional-epochs 24 > save-120.json; '
        'rinnegan export --run runs/micro-r0-seed17 --output policy.f32.bin > export.json; '
        'export RINNEGAN_EQUITY_KERNEL=portable; '
        'rinnegan cards verify --config configs/micro-r1-96.toml > r1-cards-verify.json; '
        'rinnegan resident --config configs/micro-r1-96.toml --checkpoint --until-pass 96 > r1-save-96.json; '
        'rinnegan resume --run runs/micro-r1-96-seed17 --additional-epochs 0 > r1-zero-96.json; '
        'rinnegan resume --run runs/micro-r1-96-seed17 --additional-epochs 1 --workers 32 > r1-save-192.json; '
        'rinnegan resume --run runs/micro-r1-96-seed17 --additional-epochs 0 > r1-zero-192.json; '
        'rinnegan resume --run runs/micro-r1-96-seed17 --additional-epochs 1 > r1-save-288.json; '
        'rinnegan export --run runs/micro-r1-96-seed17 --output r1-policy.f32.bin > r1-export.json; '
        'unset RINNEGAN_EQUITY_KERNEL; '
        'if rinnegan resident --config configs/local12-pilot.toml --checkpoint --until-pass 96 '
        '> local12-pilot-refusal-out.log 2> local12-pilot-refusal-err.log; '
        'then status=0; else status=$?; fi; '
        'printf "%s\\n" "$status" > local12-pilot-refusal-exit.txt; test "$status" -eq 3; '
        'grep -q HOST_LIMIT local12-pilot-refusal-err.log; test ! -e runs/local12-pilot-seed17; '
        'cd /output; mkdir phase19; cp -R /app/configs phase19/configs; '
        'cp -R phase16/data phase19/data; cd phase19; '
        'sed \'s/^regret = "f64"$/regret = "i32"\\nunits_per_chip = 16\\nrounding = "ties-even"\\nquantizer = "epoch-sum-v1"/\' '
        'configs/micro-r1-96.toml > configs/micro-i32-96.toml; '
        'rinnegan resident --config configs/micro-i32-96.toml --checkpoint --until-pass 96 > r1-save-96.json; '
        'rinnegan resume --run runs/micro-r1-96-seed17 --additional-epochs 0 > r1-zero-96.json; '
        'rinnegan resume --run runs/micro-r1-96-seed17 --additional-epochs 1 --workers 32 > r1-save-192.json; '
        'rinnegan resume --run runs/micro-r1-96-seed17 --additional-epochs 0 > r1-zero-192.json; '
        'rinnegan resume --run runs/micro-r1-96-seed17 --additional-epochs 1 > r1-save-288.json; '
        'rinnegan export --run runs/micro-r1-96-seed17 --output r1-policy.f32.bin > r1-export.json; '
        'cd /output; mkdir mixed32; cp -R /app/configs mixed32/configs; '
        'export RINNEGAN_EQUITY_KERNEL=portable; '
        'cp -R phase16/data mixed32/data; cd mixed32; '
        'sed \'s/^regret = "f64"$/regret = "f32"/\' configs/micro-r1-96.toml > configs/micro-f32-96.toml; '
        'rinnegan resident --config configs/micro-f32-96.toml --checkpoint --until-pass 96 > r1-save-96.json; '
        'rinnegan resume --run runs/micro-r1-96-seed17 --additional-epochs 0 > r1-zero-96.json; '
        'rinnegan resume --run runs/micro-r1-96-seed17 --additional-epochs 1 --workers 32 > r1-save-192.json; '
        'rinnegan resume --run runs/micro-r1-96-seed17 --additional-epochs 0 > r1-zero-192.json; '
        'rinnegan resume --run runs/micro-r1-96-seed17 --additional-epochs 1 > r1-save-288.json; '
        'rinnegan export --run runs/micro-r1-96-seed17 --output r1-policy.f32.bin > r1-export.json'
    )
    evidence.run("docker-run", (
        "docker", "run", "--rm", "--platform=linux/amd64", "--memory=2g", "--memory-swap=2g",
        "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges", "--network=none",
        "--mount", f"type=bind,source={mounted},target=/output",
        "--entrypoint", "/bin/sh", image, "-c", script,
    ))
    if (mounted / "version-readonly.json").read_bytes() != (mounted / "version-output.json").read_bytes():
        raise RuntimeError("Docker CLI version changed across working directories")
    manifest = json.loads((mounted / "micro-manifest.json").read_text(encoding="utf-8"))
    evidence.write_json("manifest-identity.json", manifest_identity(manifest))
    from resident_recovery import boundary, semantic_boundary, POLICY_SHA256
    outcomes = {}
    for label, expected in (("save-48", 48), ("zero-48", 48), ("save-96", 96),
                            ("zero-96", 96), ("save-120", 120)):
        outcomes[label] = semantic_boundary(boundary(
            (mounted / "phase16" / f"{label}.json").read_text(encoding="utf-8"), expected,
        ))
    require_matching(outcomes["save-48"], outcomes["zero-48"], "Docker cold restore 48")
    require_matching(outcomes["save-96"], outcomes["zero-96"], "Docker cold restore 96")
    require_matching(sha256(mounted / "phase16" / "policy.f32.bin"), POLICY_SHA256, "Docker policy bytes")
    evidence.write_json("resident-docker.json", outcomes)
    from frozen_workers import boundary as frozen_boundary
    frozen = {}
    for expected in (96, 192, 288):
        phase = mounted / "phase16"
        saved = semantic_boundary(frozen_boundary((phase / f"r1-save-{expected}.json").read_text(encoding="utf-8"), expected))
        if expected != 288:
            restored = semantic_boundary(frozen_boundary((phase / f"r1-zero-{expected}.json").read_text(encoding="utf-8"), expected))
            require_matching(saved, restored, "Docker R1 zero-work restore")
        frozen[str(expected)] = saved
    evidence.write_json("frozen-docker.json", {
        "boundaries": frozen, "policy_sha256": sha256(phase / "r1-policy.f32.bin"),
    })
    integer = {}
    for expected in (96, 192, 288):
        phase = mounted / "phase19"
        saved = frozen_boundary((phase / f"r1-save-{expected}.json").read_text(encoding="utf-8"), expected)
        require_matching(saved["regret_format"]["units_per_chip"], 16, "Docker integer regret scale")
        if expected != 288:
            restored = frozen_boundary((phase / f"r1-zero-{expected}.json").read_text(encoding="utf-8"), expected)
            require_matching(semantic_boundary(saved), semantic_boundary(restored), "Docker integer zero-work restore")
        integer[str(expected)] = semantic_boundary(saved)
    evidence.write_json("integer-docker.json", {
        "boundaries": integer, "policy_sha256": sha256(phase / "r1-policy.f32.bin"),
    })
    mixed = {}
    for expected in (96, 192, 288):
        phase = mounted / "mixed32"
        saved = frozen_boundary((phase / f"r1-save-{expected}.json").read_text(encoding="utf-8"), expected)
        require_matching(saved["regret_format"]["storage"], "f32", "Docker binary32 regret storage")
        if expected != 288:
            restored = frozen_boundary((phase / f"r1-zero-{expected}.json").read_text(encoding="utf-8"), expected)
            require_matching(semantic_boundary(saved), semantic_boundary(restored), "Docker binary32 zero-work restore")
        mixed[str(expected)] = semantic_boundary(saved)
    evidence.write_json("mixed-precision-docker.json", {
        "boundaries": mixed, "policy_sha256": sha256(phase / "r1-policy.f32.bin"),
    })
    if source_digest(ROOT) != original_source:
        raise RuntimeError("workspace changed during Docker verification")


def compare(evidence, windows, linux, container, windows_peer, linux_peer, shared_conversion):
    def read(directory, filename):
        return json.loads((directory / filename).read_text(encoding="utf-8"))

    receipts = (windows, linux, container)
    for directory, mode in zip(receipts, ("native", "native", "docker")):
        if read(directory, "completed.json") != {"mode": mode, "passed": True}:
            raise RuntimeError(f"incomplete {mode} verification: {directory}")

    sources = [read(directory, "source.json") for directory in receipts]
    for key in ("source_revision", "workspace_sha256", "lockfile_sha256", "verification_script_sha256", "recovery_script_sha256", "frozen_script_sha256", "qualification_script_sha256", "job_launcher_sha256", "integer_script_sha256",
                "mixed_precision_script_sha256", "mixed_precision_oracle_sha256"):
        if any(source[key] != sources[0][key] for source in sources):
            raise RuntimeError(f"platform receipt mismatch in {key}")

    expected_targets = ("x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu")
    for directory, expected in zip((windows, linux), expected_targets):
        if read(directory, "clean-build.json")["target"] != expected:
            raise RuntimeError(f"expected target {expected} in {directory}")
        binary = read(directory, "native-executable.json")
        filename = "rinnegan.exe" if expected.endswith("msvc") else "rinnegan"
        if binary["filename"] != filename or binary["target"] != expected or (
            binary["sha256"] != sha256(directory / "native-executable" / filename)
        ):
            raise RuntimeError(f"archived native executable differs: {directory}")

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

    abstraction_vectors = read(windows, "abstraction-vectors.json")
    linux_abstraction = read(linux, "abstraction-vectors.json")
    expected_markers = {marker for _, _, markers in ABSTRACTION_SUITES for marker in markers}
    if set(abstraction_vectors) != expected_markers or set(linux_abstraction) != expected_markers:
        raise RuntimeError("cross-platform abstraction evidence keys mismatch")
    for marker in sorted(expected_markers):
        # Canonical JSON also distinguishes integer and floating-point representations.
        left = json.dumps(abstraction_vectors[marker], sort_keys=True, allow_nan=False)
        right = json.dumps(linux_abstraction[marker], sort_keys=True, allow_nan=False)
        if left != right:
            raise RuntimeError(f"cross-platform abstraction evidence mismatch: {marker}")

    check_abstraction_vectors(abstraction_vectors)
    milestone_vectors = {}
    for suite, markers in (
        ("phase_10", PHASE10_MARKERS), ("phase_11", PHASE11_MARKERS),
        ("phase_12", PHASE12_MARKERS), ("phase_13", PHASE13_MARKERS),
        ("phase_14", PHASE14_MARKERS), ("phase_15", PHASE15_MARKERS), ("phase_16", PHASE16_MARKERS),
        ("phase_17", PHASE17_MARKERS), ("phase_18", PHASE18_MARKERS), ("phase_19", PHASE19_MARKERS),
        ("mixed_precision", MIXED_PRECISION_MARKERS),
    ):
        filename = f"{suite}-vectors.json"
        left = read(windows, filename)
        right = read(linux, filename)
        if set(left) != set(markers) or set(right) != set(markers):
            raise RuntimeError(f"incomplete {suite} markers")
        require_matching(left, right, f"{suite} tests")
        milestone_vectors[suite] = left

    card_reports = {}
    for directory in (windows, linux):
        report = read(directory, "card-artifact-vectors.json")
        if "micro" not in report or set(report) - {"micro", "local12"}:
            raise RuntimeError(f"missing or unexpected card profiles: {directory}")
        for profile, attempts in report.items():
            if len(attempts) != 2:
                raise RuntimeError(f"expected two {profile} artifact builds: {directory}")
            for attempt, record in enumerate(attempts, start=1):
                artifact_dir = directory / "card-artifacts" / profile / f"build-{attempt}"
                require_matching(record["files"], artifact_component_bytes(artifact_dir), str(artifact_dir))
            require_matching(attempts[0], attempts[1], f"{directory} {profile} rebuild")
        card_reports[str(directory)] = report
    require_matching(
        card_reports[str(windows)]["micro"], card_reports[str(linux)]["micro"],
        "micro artifact bytes and held-out verification across native platforms",
    )
    if not any("local12" in report for report in card_reports.values()):
        raise RuntimeError("full local12 artifact evidence missing from both native receipts")
    sizing = compare_sizing_reports(read(windows, "sizing-reports.json"), read(linux, "sizing-reports.json"))
    identity = read(windows, "manifest-identity.json")
    check_menu_identity(abstraction_vectors, identity)
    for directory in (linux, container):
        if read(directory, "manifest-identity.json") != identity:
            raise RuntimeError(f"micro manifest identity mismatch: {directory}")

    from resident_recovery import compare as compare_recovery
    recovery_comparison = compare_recovery(windows, linux)
    docker_recovery = read(container, "resident-docker.json")
    for boundary in (48, 96, 120):
        require_matching(docker_recovery[f"save-{boundary}"], recovery_comparison["boundaries"][str(boundary)],
                         f"Docker/native recovery boundary {boundary}")
    frozen_left, frozen_right = [read(directory, "frozen-workers.json") for directory in (windows, linux)]
    for field in ("boundaries", "epochs", "policy_sha256", "independent_play"):
        require_matching(frozen_left[field], frozen_right[field], f"R1 native {field}")
    frozen_docker = read(container, "frozen-docker.json")
    for field in ("boundaries", "policy_sha256"):
        require_matching(frozen_left[field], frozen_docker[field], f"R1 Docker {field}")
    frozen_peer = {}
    for label, path in (("windows", windows_peer), ("linux", linux_peer)):
        result = read(path, "frozen-interchange.json")
        expected = {"boundary": frozen_left["boundaries"]["288"], "policy_sha256": frozen_left["policy_sha256"]}
        require_matching(result, {"96": expected, "192": expected}, f"{label} R1 peer continuation")
        frozen_peer[label] = result
    integer_cli = read(windows, "phase_19-cli-vectors.json")["integer_native_lifecycle"]
    linux_cli = read(linux, "phase_19-cli-vectors.json")["integer_native_lifecycle"]
    # The local conversion fixtures use locally published source manifests.
    # Their diagnostic identities bind those manifests, including build provenance.
    require_matching({key: value for key, value in integer_cli.items() if key != "converted_digest"},
                     {key: value for key, value in linux_cli.items() if key != "converted_digest"},
                     "integer native lifecycle fixtures")
    for value in (integer_cli["converted_digest"], linux_cli["converted_digest"]):
        if not re.fullmatch(r"[a-f0-9]{64}", value):
            raise RuntimeError("invalid local diagnostic conversion digest")
    source_manifest_digest = (windows / "frozen-workers" / "boundary-96" / "checkpoints" / "CURRENT").read_text(
        encoding="utf-8").splitlines()[2]
    conversion_receipts = {}
    for platform_name in ("windows", "linux"):
        conversion = read(shared_conversion, f"{platform_name}.json")
        restored = read(shared_conversion, f"{platform_name}-zero.json")
        require_matching(conversion["status"], "ok", "shared-source conversion status")
        require_matching(restored["status"], "ok", "shared-source restore status")
        require_matching(conversion["diagnostic_conversion"]["source_manifest_digest"],
                         source_manifest_digest, "shared immutable source manifest")
        require_matching(conversion["last_durable_pass"], 96, "shared conversion boundary")
        require_matching(restored["last_durable_pass"], 96, "shared conversion restore boundary")
        require_matching(conversion["logical_digest"], restored["logical_digest"], "shared conversion restore digest")
        conversion_receipts[platform_name] = {
            "logical_digest": restored["logical_digest"],
            "native_state_digest": restored["native_state_digest"],
            "source": source_manifest_digest,
            "initial_drift": conversion["diagnostic_conversion"]["conversion_drift"],
        }
    require_matching(conversion_receipts["windows"], conversion_receipts["linux"], "shared-source conversion parity")
    integer_cli = {"windows": integer_cli, "linux": linux_cli, "shared_conversion": conversion_receipts}
    integer_left, integer_right = [read(directory / "integer-acceptance", "frozen-workers.json")
                                   for directory in (windows, linux)]
    for field in ("boundaries", "epochs", "policy_sha256", "independent_play", "integer_scale"):
        require_matching(integer_left[field], integer_right[field], f"integer native {field}")
    integer_docker = read(container, "integer-docker.json")
    for field in ("boundaries", "policy_sha256"):
        require_matching(integer_left[field], integer_docker[field], f"integer Docker {field}")
    integer_peer = {}
    for label, path in (("windows", windows_peer), ("linux", linux_peer)):
        result = read(path / "integer-acceptance", "frozen-interchange.json")
        expected = {"boundary": integer_left["boundaries"]["288"], "policy_sha256": integer_left["policy_sha256"]}
        require_matching(result, {"96": expected, "192": expected}, f"{label} integer peer continuation")
        integer_peer[label] = result
    mixed_cli = read(windows, "mixed_precision-cli-vectors.json")
    mixed_linux_cli = read(linux, "mixed_precision-cli-vectors.json")
    for test in MIXED_PRECISION_CLI_MARKERS:
        left, right = mixed_cli[test], mixed_linux_cli[test]
        if test == "f32_diagnostic_conversion":
            # Local source manifest identities include build provenance.
            excluded = {"source_digest", "converted", "continued"}
            require_matching({key: value for key, value in left.items() if key not in excluded},
                             {key: value for key, value in right.items() if key not in excluded},
                             "binary32 local initial conversion fixtures")
        else:
            require_matching(left, right, f"binary32 native {test}")
    mixed_conversions = {}
    for platform_name in ("windows", "linux"):
        conversion = read(shared_conversion, f"{platform_name}-f32.json")
        restored = read(shared_conversion, f"{platform_name}-f32-zero.json")
        require_matching(conversion["status"], "ok", "shared binary32 conversion status")
        require_matching(restored["status"], "ok", "shared binary32 restore status")
        require_matching(conversion["diagnostic_conversion"]["source_manifest_digest"],
                         source_manifest_digest, "shared binary32 immutable source manifest")
        require_matching(restored["regret_format"]["storage"], "f32", "shared binary32 restore format")
        require_matching(conversion["last_durable_pass"], 96, "shared binary32 conversion boundary")
        require_matching(restored["last_durable_pass"], 96, "shared binary32 restore boundary")
        require_matching(conversion["logical_digest"], restored["logical_digest"], "shared binary32 digest")
        mixed_conversions[platform_name] = {
            "logical_digest": restored["logical_digest"], "native_state_digest": restored["native_state_digest"],
            "source": source_manifest_digest, "initial_drift": conversion["diagnostic_conversion"]["conversion_drift"],
        }
    require_matching(mixed_conversions["windows"], mixed_conversions["linux"], "shared-source binary32 parity")
    mixed_left, mixed_right = [read(directory / "mixed-precision-acceptance", "frozen-workers.json")
                               for directory in (windows, linux)]
    for field in ("boundaries", "epochs", "policy_sha256", "independent_play", "regret_storage",
                  "raw_regret_segment_sha256"):
        require_matching(mixed_left[field], mixed_right[field], f"binary32 native {field}")
    mixed_docker = read(container, "mixed-precision-docker.json")
    for field in ("boundaries", "policy_sha256"):
        require_matching(mixed_left[field], mixed_docker[field], f"binary32 Docker {field}")
    mixed_peer = {}
    for label, path in (("windows", windows_peer), ("linux", linux_peer)):
        result = read(path / "mixed-precision-acceptance", "frozen-interchange.json")
        expected = {"boundary": mixed_left["boundaries"]["288"], "policy_sha256": mixed_left["policy_sha256"]}
        require_matching(result, {"96": expected, "192": expected}, f"{label} binary32 peer continuation")
        mixed_peer[label] = result
    interchange_receipts = {}
    for label, host, peer, interchange_path in (
        ("windows", windows, linux, windows_peer), ("linux", linux, windows, linux_peer),
    ):
        result = read(interchange_path, "interchange.json")
        host_recovery = read(host, "resident-recovery.json")
        peer_recovery = read(peer, "resident-recovery.json")
        require_matching(read(interchange_path, "completed.json"),
                         {"mode": "resident-recovery", "passed": True}, f"{label} interchange completion")
        expected = {
            "platform": host_recovery["platform"], "peer_platform": peer_recovery["platform"],
            "peer_archive": peer_recovery["archive_48"], "executable_sha256": read(host, "native-executable.json")["sha256"],
            "boundary": recovery_comparison["boundaries"]["120"], "policy_sha256": recovery_comparison["policy_sha256"],
            "passed": True,
        }
        require_matching(result, expected, f"{label} native cross-read")
        interchange_receipts[label] = result
    evidence.write_json("platform-parity.json", {
        "sources": sources,
        "manifest_identity": identity,
        "chance_vectors": native_vectors,
        "game_vectors": game_vectors,
        "cfr_vectors": native_cfr,
        "abstraction_vectors": abstraction_vectors,
        "milestone_06_vectors": {key: milestone_vectors[key] for key in ("phase_10", "phase_11")},
        "milestone_07_vectors": {key: milestone_vectors[key] for key in ("phase_12", "phase_13")},
        "milestone_08_vectors": {key: milestone_vectors[key] for key in ("phase_14", "phase_15")},
        "resident_store": compare_resident_store(windows, linux),
        "milestone_09_vectors": milestone_vectors["phase_16"],
        "resident_recovery": recovery_comparison,
        "resident_docker": docker_recovery,
        "resident_interchange": interchange_receipts,
        "milestone_10_vectors": milestone_vectors["phase_17"],
        "milestone_11_vectors": milestone_vectors["phase_18"],
        "frozen_workers": frozen_left,
        "frozen_docker": frozen_docker,
        "frozen_interchange": frozen_peer,
        "milestone_12_vectors": milestone_vectors["phase_19"],
        "integer_cli_vectors": integer_cli,
        "integer_workers": integer_left,
        "integer_docker": integer_docker,
        "integer_interchange": integer_peer,
        "mixed_precision_vectors": milestone_vectors["mixed_precision"],
        "mixed_precision_cli_vectors": {"windows": mixed_cli, "linux": mixed_linux_cli,
                                        "shared_conversion": mixed_conversions},
        "mixed_precision_workers": mixed_left,
        "mixed_precision_docker": mixed_docker,
        "mixed_precision_interchange": mixed_peer,
        "micro_round_trip": compare_micro_round_trip(windows, linux),
        "card_artifact_reports": card_reports,
        "sizing_comparison": sizing,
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
    parser.add_argument("--windows-peer", type=Path, help="Windows reading Linux native checkpoint receipt")
    parser.add_argument("--linux-peer", type=Path, help="Linux reading Windows native checkpoint receipt")
    parser.add_argument("--shared-conversion", type=Path, help="both platforms converting the same verified Windows R1 source")
    parser.add_argument("--local12", action="store_true", help="run full local12 artifacts on a card-stage-qualified native host")
    parser.add_argument("--revision", help="committed source revision to embed in each build")
    parser.add_argument("--restricted-reference", type=Path, help="optional independent blueprint-sizing.mjs path")
    args = parser.parse_args()
    if args.revision:
        os.environ["RINNEGAN_BUILD_REVISION"] = args.revision
    if (args.local12 or args.restricted_reference) and args.mode != "native":
        parser.error("--local12 and --restricted-reference require native mode")
    if args.mode == "compare" and not all((args.windows, args.linux, args.docker,
                                          args.windows_peer, args.linux_peer, args.shared_conversion)):
        parser.error("compare requires both native, Docker, cross-read and shared conversion receipts")
    evidence = Evidence(args.out.resolve())
    if args.mode == "compare":
        compare(evidence, args.windows, args.linux, args.docker, args.windows_peer, args.linux_peer, args.shared_conversion)
    elif args.mode == "native":
        native(evidence, args.local12, args.restricted_reference)
    else:
        docker(evidence)
    evidence.write_json("completed.json", {"mode": args.mode, "passed": True})


if __name__ == "__main__":
    main()
