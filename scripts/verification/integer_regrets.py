"""Restartable Milestone 12 qualification driver.

All training and analysis commands use the existing resource-admitted launcher.
Successful observations are immutable; refusals retain their individual receipts.
"""
from __future__ import annotations

import argparse
from datetime import datetime, timezone
from fractions import Fraction
import hashlib
from itertools import combinations, groupby, zip_longest
import json
import math
from pathlib import Path
import random
import re
import shutil
import sqlite3
import statistics
import struct
import tempfile
import time
import tomllib

import verify as v
from local12_qualification import Qualification, copy_run, fixture, promote, GIB, MIB
from resident_recovery import checkpoint_inventory
from scalability import exact_boundary, initial_host_refusal, KNOWN_START_DIGESTS, STARTS, WORKERS, WARMUP, TIMED, SUSTAINED

SCALES = (1, 4, 16, 64)
STRESS_SCALE = 256
CALIBRATION = 17
HELD_OUT = (29, 43, 71)
HORIZONS = (100_032, 1_000_032, 10_000_032)
BLOCKS = 20_000
BOOTSTRAP_REPLICATES = 10_000
EVALUATION_SEEDS = {seed: 19_200_000 + seed for seed in HELD_OUT}
PROBE_SEEDS = {seed: 19_100_000 + seed for seed in (CALIBRATION, *HELD_OUT)}
BOOTSTRAP_SEED = 19_300_000
TRACE_BYTES = 64 * MIB
CHOICE_TRACE_BYTES = 64 * MIB
ADMISSION_ATTEMPTS = 10
ADMISSION_BACKOFF_SECONDS = 60
GOLDEN = {
    STARTS[0]: "4cc58d96d7de6c5db345eddf1e9697484dd1486508b8de177155907e242e9af5",
    STARTS[1]: "f93602bb11d8dc5d08df56bea61ed8d30d7734aa137642a2d50c05f68d9125c9",
}


F32 = "f32"


def format_token(identity):
    return F32 if identity["format"] == F32 else identity["scale"]


def key(stage, scale, seed, schedule, horizon, source, **dimensions):
    return dict(stage=stage, format=F32 if scale == F32 else "i32" if scale else "f64",
                scale=None if scale == F32 else scale,
                seed=seed, schedule=schedule, horizon=horizon, source=source, **dimensions)


def identifier(identity):
    return identity["stage"] + "-" + hashlib.sha256(
        v.canonical_json(identity).encode("utf-8")).hexdigest()[:20]


def write_json(path, value):
    temporary = path.with_suffix(path.suffix + ".tmp")
    temporary.write_text(json.dumps(value, indent=2, allow_nan=False) + "\n", encoding="utf-8")
    temporary.replace(path)


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


def manifest_digest(run):
    pointer = checkpoint_inventory(run)["pointer"]
    if pointer is None:
        raise RuntimeError(f"checkpoint lacks CURRENT: {run}")
    lines = pointer.splitlines()
    if len(lines) != 3 or not re.fullmatch(r"[a-f0-9]{64}", lines[2]):
        raise RuntimeError(f"malformed CURRENT: {run}")
    return lines[2]


def arm_config(destination, model, geometry, scale, seed, schedule, *, source=None):
    geometry = dict(geometry)
    layout = geometry.pop("action_layout")
    geometry.pop("certified", None)
    config, _ = fixture(destination, model, epoch=schedule, layout=layout,
                        geometry=geometry, certified=True)
    storage = F32 if scale == F32 else 'i32-s' + str(scale) if scale else 'f64'
    label = f"{storage}-seed{seed}-epoch{schedule}"
    content = config.read_text(encoding="utf-8")
    content = re.sub(r'(?m)^run_id = "[^"]+"$', f'run_id = "{label}"', content)
    content = re.sub(r"(?m)^seed = \d+$", f"seed = {seed}", content)
    if scale:
        numeric = ('regret = "f32"' if scale == F32 else
                   f'regret = "i32"\nunits_per_chip = {scale}\nrounding = "ties-even"\nquantizer = "epoch-sum-v1"')
        if source:
            numeric += f'\ndiagnostic_source = "{source}"'
        content = content.replace('regret = "f64"', numeric)
    elif source:
        raise ValueError("diagnostic fork must have narrowed storage format")
    config.write_text(content, encoding="utf-8")
    return config, destination / "runs" / label


def watched_paths(arguments, cwd):
    """Describe immutable inputs and absent destinations before any dispatch."""
    args = list(map(str, arguments))
    def path(flag):
        return (Path(cwd) / args[args.index(flag) + 1]).resolve() if flag in args else None

    runs = [value for flag in ("--run", "--source", "--reference", "--candidate") if (value := path(flag))]
    config = path("--config")
    if args[0] in ("resident", "regret-convert"):
        content = tomllib.loads(config.read_text(encoding="utf-8"))
        runs.append((config.parent / content["storage"]["run_root"] / content["run_id"]).resolve())
    files = [value for flag in ("--config", "--opponent-config", "--focal", "--opponent",
                                "--probes", "--output", "--probe-output", "--visit-output")
             if (value := path(flag))]
    return runs, files


def guarded_state(runs, files):
    def metadata(path):
        if not path.exists():
            return None
        details = path.stat()
        return details.st_size, details.st_mtime_ns

    return {
        "runs": {str(run): {"exists": run.exists(), "checkpoint": checkpoint_inventory(run)} for run in runs},
        "files": {str(path): metadata(path) for path in files},
    }


class IntegerQualification(Qualification):
    def dispatch(self, label, arguments, cwd):
        try:
            return super().command(label, arguments, cwd)
        except RuntimeError:
            command_path = self.path / f"{label}.command.json"
            state_path = self.path / f"{label}.state.json"
            if command_path.is_file() and state_path.is_file():
                receipt, state = read_json(command_path), read_json(state_path)
                if receipt["exit"] == 5 and refusal_status(state) == "numeric_refusal":
                    return state, receipt
            raise

    def command(self, label, arguments, cwd, *, start=0):
        runs, files = watched_paths(arguments, cwd)
        before = guarded_state(runs, files)
        for attempt in range(ADMISSION_ATTEMPTS):
            attempt_label = label if attempt == 0 else f"{label}-admission-{attempt}"
            value, command = self.dispatch(attempt_label, arguments, cwd)
            command["receipt_label"] = attempt_label
            refusal = value
            if command["exit"] is None and value.get("code") == "HOST_LIMIT":
                # Launcher refusal guarantees the command never executed.
                refusal = dict(value, last_committed_pass=0, last_durable_pass=None)
            if (command["exit"] not in (None, 3)
                    or not initial_host_refusal({"status": "failed", "start": start, "refusal": refusal})
                    or attempt == ADMISSION_ATTEMPTS - 1):
                return value, command
            v.require_matching(guarded_state(runs, files), before, "unchanged refused integer command")
            print("Waiting for certified host headroom before retrying the same immutable inputs", flush=True)
            time.sleep(ADMISSION_BACKOFF_SECONDS)
            v.require_matching(guarded_state(runs, files), before, "unchanged integer retry inputs")
        raise AssertionError("bounded admission retry exhausted without receipt")

    def resume(self, label, run, start, target, epoch, workers=None, cadence=None,
               *, trace=False, choice_trace=False, warmup=0):
        if target < start or (target - start) % epoch:
            raise RuntimeError("unaligned integer continuation")
        arguments = ["resume", "--run", run, "--additional-epochs", (target - start) // epoch]
        if target > start:
            if workers is not None:
                arguments.extend(("--workers", workers))
            if cadence is not None:
                arguments.extend(("--checkpoint-every-epochs", cadence))
            arguments.extend(("--worker-variant", "w2"))
            if trace:
                arguments.extend(("--numeric-trace-bytes", TRACE_BYTES))
            if choice_trace:
                arguments.extend(("--choice-trace-bytes", CHOICE_TRACE_BYTES))
            if warmup:
                arguments.extend(("--warmup-epochs", warmup, "--warmup-digest"))
        before = v.inventory(run) if target == start else None
        value, receipt = self.command(label, arguments, run, start=start)
        result = self.boundary(value, receipt, target, epoch)
        if before is not None and result["status"] == "ok":
            v.require_matching(before, v.inventory(run), "immutable zero-work inventory")
            v.require_matching(value["checkpoint_published"], False, "zero-work publication flag")
        return result

    def start(self, label, config, trace=False, choice_trace=False):
        arguments = ["resident", "--config", config, "--checkpoint", "--until-pass", 96]
        if trace:
            arguments.extend(("--numeric-trace-bytes", TRACE_BYTES))
        if choice_trace:
            arguments.extend(("--choice-trace-bytes", CHOICE_TRACE_BYTES))
        return self.boundary(*self.command(label, arguments, config.parent.parent), 96, 96)


def refusal_status(state):
    if state.get("code") == "NUMERIC" and ("integer_regret" in state or "f32_regret" in state):
        return "numeric_refusal"
    return "refused"


def check_state(result):
    if result["status"] == "ok":
        return result["state"]
    return None


def completed_conversion(history, identity):
    """Reuse a completed conversion even when its separate read-only restore refused."""
    for previous in reversed(history):
        directory = Path(previous["receipt_directory"])
        label = previous["label"]
        labels = [label] + [f"{label}-admission-{index}" for index in range(1, ADMISSION_ATTEMPTS)]
        for attempt_label in reversed(labels):
            command_path = directory / f"{attempt_label}.command.json"
            state_path = directory / f"{attempt_label}.state.json"
            if not command_path.is_file() or not state_path.is_file():
                continue
            command, state = read_json(command_path), read_json(state_path)
            if command["exit"] != 0 or state.get("status") != "ok":
                continue
            v.require_matching(command["argv"][1], "regret-convert", "conversion command")
            provenance = state["diagnostic_conversion"]
            v.require_matching(provenance["source_manifest_digest"], identity["source"], "conversion source")
            v.require_matching(provenance["source_next_pass"], identity["horizon"], "conversion boundary")
            run = Path(state["run"]).resolve()
            if not run.is_relative_to(directory.resolve()):
                raise RuntimeError("retained conversion escaped its evidence directory")
            snapshot = tomllib.loads((run / "config/micro-r0.toml").read_text(encoding="utf-8"))
            training = snapshot["training"]
            v.require_matching(training["regret"], identity["format"], "retained conversion format")
            if identity["format"] == "i32":
                v.require_matching(training["units_per_chip"], identity["scale"], "retained conversion scale")
            v.require_matching(training["diagnostic_source"], identity["source"], "retained conversion identity")
            v.require_matching(manifest_digest(run), state["checkpoint"]["identity"]["manifest_digest"],
                               "retained conversion manifest pointer")
            if previous.get("checkpoint_inventory"):
                v.require_matching(checkpoint_inventory(run), previous["checkpoint_inventory"],
                                   "retained conversion checkpoint inventory")
            return run, state, dict(command, receipt_label=attempt_label)
    return None


def dyadic(bits):
    value = struct.unpack("<d", struct.pack("<Q", bits))[0]
    if not math.isfinite(value):
        raise RuntimeError("nonfinite common trace aggregate")
    return Fraction.from_float(value)


def common_delta_replay(trace_files, scale, database, durable_pass=9600):
    """Disk-backed exact-rational oracle, with one row per semantic action."""
    connection = sqlite3.connect(database)
    try:
        connection.execute("CREATE TABLE state (key TEXT PRIMARY KEY, exact_n TEXT, exact_d TEXT, units INTEGER, visits INTEGER, error REAL)")
        count = zero_count = integral_count = max_multiplicity = max_increment = 0
        lost_mass = Fraction()
        max_error = Fraction()
        previous_epoch = (0, -96)
        previous_digest = None
        for trace_file in trace_files:
            if shutil.disk_usage(database.parent).free < 50 * GIB:
                raise RuntimeError("common trace replay reached disk floor")
            if trace_file.stat().st_size > TRACE_BYTES * 8:
                raise RuntimeError("numeric trace exceeded bounded decoder extent")
            envelope = read_json(trace_file)
            records = envelope["records"]
            epoch = (envelope["generation"], envelope["first_pass"])
            if envelope["next_pass"] > durable_pass:
                continue
            if envelope["next_pass"] != epoch[1] + 96 or not isinstance(records, list):
                raise RuntimeError("invalid committed trace boundary")
            digest = hashlib.sha256(v.canonical_json(envelope).encode()).hexdigest()
            if epoch == previous_epoch:
                v.require_matching(digest, previous_digest, "duplicate committed epoch trace")
                continue
            if epoch != (previous_epoch[0] + 1, previous_epoch[1] + 96):
                raise RuntimeError("incomplete or out-of-order common-delta trace")
            previous_epoch, previous_digest = epoch, digest
            seen = set()
            for row in records:
                if (row["generation"], row["next_pass"]) != epoch or row["pass_count"] != 96:
                    raise RuntimeError("mixed trace epoch")
                if len(row["actions"]) != len(row["aggregate_bits"]):
                    raise RuntimeError("trace action and delta widths differ")
                max_multiplicity = max(max_multiplicity, row["multiplicity"])
                for action, bits in zip(row["actions"], row["aggregate_bits"]):
                    semantic = v.canonical_json([row["key"], action])
                    if semantic in seen:
                        raise RuntimeError("duplicate reduced action in one epoch")
                    seen.add(semantic)
                    existing = connection.execute(
                        "SELECT exact_n, exact_d, units, visits FROM state WHERE key=?", (semantic,)
                    ).fetchone()
                    prior_exact = Fraction(int(existing[0]), int(existing[1])) if existing else Fraction()
                    prior_units = existing[2] if existing else 0
                    visits = (existing[3] if existing else 0) + 1
                    delta = dyadic(bits)
                    increment = round(delta * scale)
                    updated = prior_units + increment
                    if not -(1 << 31) <= updated < (1 << 31):
                        return dict(status="numeric_refusal", scale=scale, epoch=epoch, key=row["key"],
                                    action=action, prior_units=prior_units, aggregate_bits=bits,
                                    increment=increment, attempted_units=updated)
                    exact = prior_exact + delta
                    error = Fraction(updated, scale) - exact
                    assert abs(error) <= Fraction(visits, 2 * scale)
                    if delta.denominator == 1:
                        integral_count += 1
                        assert Fraction(increment, scale) == delta
                    count += 1
                    if delta and increment == 0:
                        zero_count += 1
                        lost_mass += abs(delta)
                    max_error = max(max_error, abs(error))
                    max_increment = max(max_increment, abs(increment))
                    connection.execute("INSERT OR REPLACE INTO state VALUES (?, ?, ?, ?, ?, ?)",
                                       (semantic, str(exact.numerator), str(exact.denominator),
                                        updated, visits, float(error)))
            connection.commit()
        if previous_epoch != (durable_pass // 96, durable_pass - 96):
            raise RuntimeError(f"incomplete calibration trace at durable pass {durable_pass}: {previous_epoch}")
        n, bias, mean_square, min_units, max_units = connection.execute(
            "SELECT count(*), avg(error), avg(error * error), min(units), max(units) FROM state"
        ).fetchone()
        quantiles = {}
        for percentile in (50, 95, 99, 100):
            offset = max(0, math.ceil(n * percentile / 100) - 1)
            quantiles[str(percentile)] = connection.execute(
                "SELECT abs(error) FROM state ORDER BY abs(error) LIMIT 1 OFFSET ?", (offset,)
            ).fetchone()[0]
        return dict(status="ok", scale=scale, actions=n, updates=count, integral_updates=integral_count,
                    rounded_nonzero_to_zero=zero_count, lost_update_mass_chips=float(lost_mass),
                    max_intermediate_error_chips=float(max_error), final_bias_chips=bias,
                    final_rms_chips=math.sqrt(mean_square), final_absolute_error_quantiles=quantiles,
                    min_units=min_units, max_units=max_units, max_multiplicity=max_multiplicity,
                    max_increment=max_increment, exact_bound_verified=True)
    finally:
        connection.close()


def mature_delta_bounds(trace_files, scale, start):
    """Exact rounded-increment envelope for one accepted 384-pass common epoch."""
    expected = (start // 384 + 1, start, start + 384)
    trace = None
    trace_digest = None
    for path in trace_files:
        if path.stat().st_size > TRACE_BYTES * 8:
            raise RuntimeError("mature trace exceeded bounded decoder extent")
        envelope = read_json(path)
        if envelope["first_pass"] != start:
            continue
        actual = (envelope["generation"], envelope["first_pass"], envelope["next_pass"])
        v.require_matching(actual, expected, "mature common trace boundary")
        digest = hashlib.sha256(v.canonical_json(envelope).encode()).hexdigest()
        if trace_digest is not None:
            v.require_matching(digest, trace_digest, "duplicated mature common epoch")
            continue
        trace, trace_digest = envelope["records"], digest
    if not isinstance(trace, list) or not trace:
        raise RuntimeError("missing mature common epoch trace")
    streets = [dict(street=index, minimum_increment=0, maximum_increment=0,
                    max_multiplicity=0, actions=0) for index in range(4)]
    for row in trace:
        v.require_matching((row["generation"], row["next_pass"], row["pass_count"]),
                           (expected[0], start, 384), "mature aggregate epoch")
        if not 0 <= row["key"]["street"] <= 3 or len(row["actions"]) != len(row["aggregate_bits"]):
            raise RuntimeError("invalid mature aggregate key or width")
        if row["multiplicity"] <= 0:
            raise RuntimeError("empty mature aggregate contribution list")
        stats = streets[row["key"]["street"]]
        stats["max_multiplicity"] = max(stats["max_multiplicity"], row["multiplicity"])
        for bits in row["aggregate_bits"]:
            increment = round(dyadic(bits) * scale)
            stats["minimum_increment"] = min(stats["minimum_increment"], increment)
            stats["maximum_increment"] = max(stats["maximum_increment"], increment)
            stats["actions"] += 1
    return {"streets": streets, "scale": scale, "first_pass": start, "next_pass": start + 384,
            "trace_payload_sha256": trace_digest}


def signed_headroom(bounds, extrema):
    """Conservative street-wise combination, including zero prior for new rows."""
    if len(bounds) != 4 or len(extrema) != 4:
        raise RuntimeError("missing per-street mature range data")
    result = []
    for stats, prior in zip(bounds, extrema):
        minimum = min(0, prior["min_units"] if prior["min_units"] is not None else 0)
        maximum = max(0, prior["max_units"] if prior["max_units"] is not None else 0)
        lower = minimum + stats["minimum_increment"]
        upper = maximum + stats["maximum_increment"]
        result.append(dict(stats, prior_minimum_units=minimum, prior_maximum_units=maximum,
                           conservative_minimum_units=lower, conservative_maximum_units=upper,
                           negative_headroom=lower + (1 << 31),
                           positive_headroom=(1 << 31) - 1 - upper,
                           admitted=-(1 << 31) <= lower and upper < (1 << 31)))
    return result


def policy_gate(metrics):
    probe = metrics.get("probe") or {}
    if not metrics.get("reference_visit_weights_available") or not metrics.get("fixed_probe_corpus_available"):
        return {"status": "unmeasured", "streets": {}, "admitted": False}
    groups = [row for row in probe.get("groups", []) if row["action_width"] is None
              and row["visit_frequency_group"] is None]
    outcomes = {}
    for row in groups:
        name = str(row["street"])
        if name in outcomes:
            raise RuntimeError("duplicate whole-street probe group")
        matched_tv = row.get("matched_weighted_tv") or {}
        matched, visits = matched_tv.get("unique_rows", 0), matched_tv.get("visits", 0)
        mean, p99 = matched_tv.get("mean"), matched_tv.get("p99")
        if bool(row["adequately_sampled"]) != (matched >= 1000 and visits >= 10000):
            raise RuntimeError("probe adequate-sampling receipt differs from frozen gate")
        if matched is None or visits is None:
            status = "unmeasured"
        elif matched < 1000 or visits < 10000:
            status = "sparse"
        elif mean is None or p99 is None or not all(math.isfinite(x) and 0 <= x <= 1 for x in (mean, p99)):
            status = "unmeasured"
        else:
            status = "pass" if mean <= 0.005 and p99 <= 0.05 else "fail"
        outcomes[name] = status
    for street in range(4):
        outcomes.setdefault(str(street), "sparse")
    values = set(outcomes.values())
    status = "fail" if "fail" in values else "pass" if values == {"pass"} and len(outcomes) == 4 else "open"
    return {"status": status, "streets": outcomes,
            "admitted": "pass" in values and not values.intersection({"fail", "unmeasured"})}


def paired_interval(differences, *, replicates=BOOTSTRAP_REPLICATES, seed=BOOTSTRAP_SEED):
    """Resample training seeds, then complete duplicate blocks within each seed."""
    groups = [tuple(values) for _, values in sorted(differences.items())]
    if not groups or any(not group or not all(map(math.isfinite, group)) for group in groups):
        raise ValueError("missing or nonfinite paired utility blocks")
    if len({len(group) for group in groups}) != 1:
        raise ValueError("training seeds must use equal independent block counts")
    rng = random.Random(seed)
    means = []
    for _ in range(replicates):
        resampled = rng.choices(groups, k=len(groups))
        means.append(statistics.mean(sum(rng.choices(group, k=len(group))) / len(group)
                                     for group in resampled))
    means.sort()
    return dict(mean_mbb=statistics.mean(map(statistics.mean, groups)),
                lower_95_mbb=means[math.floor(0.025 * (replicates - 1))],
                upper_95_mbb=means[math.ceil(0.975 * (replicates - 1))],
                independent_training_seeds=len(groups), blocks_per_seed=len(groups[0]),
                bootstrap_replicates=replicates, bootstrap_seed=seed)


class Experiment:
    def __init__(self, path, executable, baseline, model, sources, *, qualification_format="i32", extra_inputs=None):
        self.path = path
        self.executable = executable
        self.baseline = baseline
        self.model = model
        self.sources = sources
        self.path.mkdir(parents=True, exist_ok=True)
        self.inputs = {
            "baseline_sha256": v.sha256(baseline), "candidate_sha256": v.sha256(executable),
            "model": v.artifact_component_bytes(model),
            "sources": {str(start): v.inventory(source) for start, source in sources.items()},
            "source_paths": {str(start): str(source) for start, source in sources.items()},
            "calibration_seed": CALIBRATION, "held_out_training_seeds": list(HELD_OUT),
            "scales": list(SCALES), "stress_scale": STRESS_SCALE, "horizons": list(HORIZONS),
            "evaluation_seeds": {str(k): val for k, val in EVALUATION_SEEDS.items()},
            "probe_seeds": {str(k): val for k, val in PROBE_SEEDS.items()},
            "probe_blocks": BLOCKS,
            "blocks": BLOCKS, "rotations": 6, "bootstrap_seed": BOOTSTRAP_SEED,
            "bootstrap_replicates": BOOTSTRAP_REPLICATES,
            "gates": {"mean_tv": 0.005, "p99_tv": 0.05, "matched_rows": 1000,
                      "reference_visits": 10000, "lower_95_mbb": -5},
        }
        if qualification_format == F32:
            self.inputs.pop("scales")
            self.inputs.pop("stress_scale")
            self.inputs.update(format=F32, **(extra_inputs or {}))
        inputs_path = path / ("mixed-precision-inputs.json" if qualification_format == F32 else "integer-inputs.json")
        if inputs_path.exists():
            v.require_matching(read_json(inputs_path), self.inputs, "frozen qualification inputs")
        else:
            write_json(inputs_path, self.inputs)
        self.journal = path / "experiments.json"
        self.observations = read_json(self.journal) if self.journal.exists() else {}
        for attempt in range(1, 1_000_000):
            attempt_path = path / f"attempt-{attempt:04d}"
            if not attempt_path.exists():
                break
        self.q = IntegerQualification(attempt_path, executable, model)
        self.geometry = tomllib.loads((sources[STARTS[0]] / "config/micro-r0.toml").read_text(
            encoding="utf-8"))["resident_geometry"]

    def verify_sources(self):
        for start, source in self.sources.items():
            v.require_matching(v.inventory(source), self.inputs["sources"][str(start)],
                               f"immutable f64 checkpoint {start}")
        v.require_matching(v.artifact_component_bytes(self.model), self.inputs["model"], "immutable card model")

    def execute(self, identity, operation):
        label = identifier(identity)
        history = self.observations.setdefault(label, [])
        for previous in reversed(history):
            v.require_matching(previous["identity"], identity, "experiment key")
            if previous["status"] in ("ok", "numeric_refusal"):
                if previous.get("run"):
                    v.require_matching(checkpoint_inventory(Path(previous["run"])), previous["checkpoint_inventory"],
                                       "retained checkpoint")
                for artifact in ("policy", "blocks", "probes", "visits", "replay", "oracle"):
                    if previous.get(artifact):
                        v.require_matching(v.sha256(Path(previous[artifact])), previous[f"{artifact}_sha256"],
                                           f"retained {artifact}")
                return previous
        label += f"-try{len(history) + 1}"
        record = {"identity": identity, "label": label, "receipt_directory": str(self.q.path),
                  "started_at_utc": datetime.now(timezone.utc).isoformat()}
        try:
            record.update(operation(label))
            if record.get("run"):
                record["checkpoint_inventory"] = checkpoint_inventory(Path(record["run"]))
        except (RuntimeError, OSError, ValueError, KeyError) as error:
            record.update(status="incomplete", error=str(error))
        history.append(record)
        write_json(self.journal, self.observations)
        print(label, record["status"], flush=True)
        return record

    def train(self, scale, seed, horizon, previous=None, *, trace=False, geometry=None, stage=None):
        geometry = geometry or self.geometry
        prior_source = manifest_digest(Path(previous["run"])) if previous else "empty"
        identity = key(stage or ("trace" if trace else "train"), scale, seed, 96, horizon, prior_source,
                       geometry=geometry)

        def operation(label):
            destination = self.q.path / label
            if previous:
                destination.mkdir()
                run = destination / "run"
                copy_run(Path(previous["run"]), run)
                start = previous["identity"]["horizon"]
                v.require_matching(checkpoint_inventory(run), previous["checkpoint_inventory"], "copied boundary")
            else:
                config, run = arm_config(destination, self.model, geometry, scale, seed, 96)
                initial = self.q.start(label + "-initial", config, trace=trace)
                if check_state(initial) is None:
                    return dict(status=refusal_status(initial["state"]), result=initial)
                start = 96
            if trace:
                result = self.q.resume(label + "-train", run, start, horizon, 96, workers=16, trace=True)
            else:
                result = promote(self.q, label + "-train", run, start, horizon, 96)
            if previous:
                v.require_matching(checkpoint_inventory(Path(previous["run"])), previous["checkpoint_inventory"],
                                   "immutable preceding horizon")
            if check_state(result) is None:
                return dict(status=refusal_status(result["state"]), result=result)
            record = dict(status="ok", run=str(run), state=result["state"], command=result["command"])
            if trace:
                record["trace_inventory"] = v.inventory(run / "numeric-trace")
                if not record["trace_inventory"]:
                    raise RuntimeError("common trace files are missing")
            return record

        return self.execute(identity, operation)

    def convert(self, scale, start):
        source = self.sources[start]
        digest = manifest_digest(source)
        identity = key("prescreen", scale, CALIBRATION, 384, start, digest)

        def operation(label):
            retained = completed_conversion(self.observations[identifier(identity)], identity)
            if retained is None:
                geometry = tomllib.loads((source / "config/micro-r0.toml").read_text(
                    encoding="utf-8"))["resident_geometry"]
                config, run = arm_config(self.q.path / label, self.model, geometry, scale,
                                         CALIBRATION, 384, source=digest)
                state, command = self.q.command(label, ("regret-convert", "--source", source,
                                                        "--config", config), config.parent.parent)
                self.verify_sources()
                if command["exit"] != 0:
                    return dict(status=refusal_status(state), state=state, command=command)
            else:
                run, state, command = retained
            zero = self.q.resume(label + "-zero", run, start, start, 384)
            if check_state(zero) is None:
                return dict(status="refused", run=str(run), conversion=state,
                            conversion_command=command, state=zero["state"], command=zero["command"])
            v.require_matching(state["logical_digest"], zero["state"]["logical_digest"],
                               "independently restored diagnostic conversion digest")
            return dict(status="ok", run=str(run), conversion=state, state=zero["state"], command=command,
                        reused_conversion=retained is not None, verification_command=zero["command"])

        return self.execute(identity, operation)

    def mature_trace(self, start):
        source = self.sources[start]
        identity = key("mature-common-trace", 0, CALIBRATION, 384, start + 384, manifest_digest(source))

        def operation(label):
            destination = self.q.path / label
            destination.mkdir()
            run = destination / "run"
            copy_run(source, run)
            v.require_matching(checkpoint_inventory(run), checkpoint_inventory(source),
                               "immutable mature trace source copy")
            result = self.q.resume(label, run, start, start + 384, 384, workers=16, trace=True)
            self.verify_sources()
            if check_state(result) is None:
                return dict(status=refusal_status(result["state"]), result=result)
            inventory = v.inventory(run / "numeric-trace")
            if not inventory:
                raise RuntimeError("mature common-delta trace files missing")
            return dict(status="ok", run=str(run), state=result["state"], command=result["command"],
                        trace_inventory=inventory)

        return self.execute(identity, operation)

    def mature_prescreen(self, scale, start, trace, conversion):
        directory = Path(trace["run"]) / "numeric-trace"
        v.require_matching(v.inventory(directory), trace["trace_inventory"], "immutable mature trace inventory")
        conversion_digest = (manifest_digest(Path(conversion["run"])) if conversion["status"] == "ok" else
                             conversion["status"])
        identity = key("mature-aggregate-prescreen", scale, CALIBRATION, 384, start,
                       manifest_digest(self.sources[start]), conversion=conversion_digest,
                       trace_sha256=hashlib.sha256(v.canonical_json(trace["trace_inventory"]).encode()).hexdigest())

        def operation(label):
            bounds = mature_delta_bounds(sorted(directory.glob("pass-*.json")), scale, start)
            if conversion["status"] != "ok":
                return dict(status="ok", aggregate_bounds=bounds, admitted=False,
                            headroom_status="unmeasured", conversion_status=conversion["status"])
            extrema = conversion["conversion"]["diagnostic_conversion"]["conversion_drift"]["streets"]
            streets = signed_headroom(bounds["streets"], extrema)
            admitted = all(row["admitted"] for row in streets)
            return dict(status="ok", aggregate_bounds=bounds, streets=streets, admitted=admitted)

        return self.execute(identity, operation)

    def golden(self, start, baseline=False):
        source = self.sources[start]
        executable = self.baseline if baseline else self.executable
        target = start + (WARMUP + TIMED) * 384
        identity = key("golden", 0, CALIBRATION, 384, target, manifest_digest(source),
                       executable=v.sha256(executable))

        def operation(label):
            with tempfile.TemporaryDirectory(prefix=label, dir=self.q.path) as work:
                run = Path(work) / "run"
                copy_run(source, run)
                old = self.q.executable
                self.q.executable = executable
                try:
                    zero = self.q.resume(label + "-zero", run, start, start, 384)
                    if check_state(zero) is None:
                        return dict(status=refusal_status(zero["state"]), result=zero)
                    v.require_matching(zero["state"]["logical_digest"], KNOWN_START_DIGESTS[start],
                                       "accepted archived state")
                    result = self.q.resume(label + "-train", run, start, target, 384, workers=16, warmup=WARMUP)
                    if check_state(result) is None:
                        return dict(status=refusal_status(result["state"]), result=result)
                    export = self.q.export(label + "-policy", run, target)
                    if export["status"] != "ok":
                        return dict(status="refused", result=export)
                    v.require_matching(export["sha256"], GOLDEN[start], "immutable f64 policy golden")
                    return dict(status="ok", state=result["state"], export=export)
                finally:
                    self.q.executable = old
                    self.verify_sources()

        return self.execute(identity, operation)

    def drift(self, reference, candidate, probe):
        scale = format_token(candidate["identity"])
        seed, horizon = (candidate["identity"][name] for name in ("seed", "horizon"))
        stage = "drift" if scale else "seed-variation"
        identity = key(stage, scale, seed, 96, horizon, manifest_digest(Path(reference["run"])),
                       candidate=manifest_digest(Path(candidate["run"])), probes=probe["probes_sha256"])

        def operation(label):
            output = self.q.path / f"{label}.json"
            state, command = self.q.command(label, ("regret-drift", "--reference", reference["run"],
                                                    "--candidate", candidate["run"], "--output", output,
                                                    "--probes", probe["probes"]), self.path)
            for record in (reference, candidate):
                v.require_matching(checkpoint_inventory(Path(record["run"])), record["checkpoint_inventory"],
                                   "immutable compared checkpoint")
            if command["exit"] != 0:
                return dict(status=refusal_status(state), state=state, command=command)
            metrics = read_json(output) if output.is_file() else state
            return dict(status="ok", metrics=metrics, gate=policy_gate(metrics), command=command)

        return self.execute(identity, operation)

    def export(self, arm):
        identity = dict(arm["identity"], stage="policy-export", source=manifest_digest(Path(arm["run"])))

        def operation(label):
            path = self.q.path / f"{label}.f32.bin"
            state, command = self.q.command(label, ("export", "--run", arm["run"], "--output", path),
                                            Path(arm["run"]))
            v.require_matching(checkpoint_inventory(Path(arm["run"])), arm["checkpoint_inventory"],
                               "immutable exported checkpoint")
            if command["exit"] != 0:
                return dict(status=refusal_status(state), state=state, command=command)
            v.require_matching(state["next_pass"], identity["horizon"], "export boundary")
            return dict(status="ok", policy=str(path), policy_sha256=v.sha256(path), state=state, command=command)

        return self.execute(identity, operation)

    def frozen_policy(self):
        source = self.sources[STARTS[1]]
        identity = key("frozen-policy", 0, CALIBRATION, 384, STARTS[1], manifest_digest(source))

        def operation(label):
            with tempfile.TemporaryDirectory(prefix=label, dir=self.q.path) as work:
                run = Path(work) / "run"
                copy_run(source, run)
                result = self.q.export(label, run, STARTS[1])
                self.verify_sources()
            if result["status"] != "ok":
                return dict(status="refused", result=result)
            return dict(status="ok", policy=str(self.q.path / f"{label}.f32.bin"),
                        policy_sha256=result["sha256"], state=result["state"])

        return self.execute(identity, operation)

    def probes(self, reference, frozen, policy):
        seed, horizon = (reference["identity"][name] for name in ("seed", "horizon"))
        identity = key("reference-probes", 0, seed, 96, horizon, policy["policy_sha256"],
                       opponent=frozen["policy_sha256"], probe_seed=PROBE_SEEDS[seed], blocks=BLOCKS)

        def operation(label):
            blocks = self.q.path / f"{label}.blocks.jsonl"
            probes = self.q.path / f"{label}.probes.json"
            state, command = self.q.command(label, ("policy-evaluate", "--config",
                Path(reference["run"]) / "config/micro-r0.toml", "--opponent-config",
                self.sources[STARTS[1]] / "config/micro-r0.toml", "--focal", policy["policy"],
                "--opponent", frozen["policy"], "--seed", PROBE_SEEDS[seed], "--blocks", BLOCKS,
                "--output", blocks, "--probe-output", probes), self.path)
            if command["exit"] != 0:
                return dict(status=refusal_status(state), state=state, command=command)
            return dict(status="ok", probes=str(probes), probes_sha256=v.sha256(probes),
                        blocks=str(blocks), blocks_sha256=v.sha256(blocks), state=state, command=command)

        return self.execute(identity, operation)

    def evaluate(self, arm, frozen, policy, *, calibration=False):
        scale = format_token(arm["identity"])
        seed, horizon = (arm["identity"][name] for name in ("seed", "horizon"))
        if calibration and seed != CALIBRATION:
            raise RuntimeError("calibration sampling requires training seed 17")
        evaluation_seed = PROBE_SEEDS[seed] if calibration else EVALUATION_SEEDS[seed]
        stage = "calibration-arm" if calibration else "utility-arm"
        identity = key(stage, scale, seed, 96, horizon, policy["policy_sha256"],
                       opponent=frozen["policy_sha256"], evaluation_seed=evaluation_seed, blocks=BLOCKS,
                       visit_trace=True)

        def operation(label):
            output = self.q.path / f"{label}.blocks.jsonl"
            visits = self.q.path / f"{label}.visits.jsonl"
            state, command = self.q.command(label, ("policy-evaluate", "--config",
                Path(arm["run"]) / "config/micro-r0.toml", "--opponent-config",
                self.sources[STARTS[1]] / "config/micro-r0.toml", "--focal", policy["policy"],
                "--opponent", frozen["policy"], "--seed", evaluation_seed, "--blocks", BLOCKS,
                "--output", output, "--visit-output", visits), self.path)
            if command["exit"] != 0:
                return dict(status=refusal_status(state), state=state, command=command)
            if not output.is_file() or not visits.is_file():
                raise RuntimeError("evaluation did not retain paired duplicate blocks and visit trace")
            return dict(status="ok", blocks=str(output), blocks_sha256=v.sha256(output),
                        visits=str(visits), visits_sha256=v.sha256(visits), state=state, command=command)

        return self.execute(identity, operation)

    def calibration_pair(self, reference, candidate, scale, horizon):
        identity = key("calibration-sampling", scale, CALIBRATION, 96, horizon, reference["visits_sha256"],
                       candidate_visits=candidate["visits_sha256"], reference_blocks=reference["blocks_sha256"],
                       candidate_blocks=candidate["blocks_sha256"], evaluation_seed=PROBE_SEEDS[CALIBRATION],
                       blocks=BLOCKS, analysis_version="matched-prefix-v1")

        def operation(label):
            differences = paired_differences(reference, candidate)
            sensitivity = matched_prefix_sensitivity(reference, candidate)
            paired = dict(status="ok", calibration_only=True, mean_mbb_descriptive=statistics.mean(differences),
                          first_divergent_action=sensitivity["first_divergent_action"],
                          matched_prefix_sensitivity=sensitivity,
                          reference_coverage=aggregate_coverage(reference),
                          candidate_coverage=aggregate_coverage(candidate))
            return paired

        observation = self.execute(identity, operation)
        label = "f32" if scale == F32 else f"s{scale}"
        write_json(self.path / f"calibration-{label}-sampling.json", observation)
        return observation

    def recompute_calibration_sampling(self):
        """Derive sensitivity from retained arms only; dispatch no native commands."""
        arms = {}
        for history in self.observations.values():
            for record in history:
                identity = record["identity"]
                if (record["status"] == "ok" and identity["stage"] == "calibration-arm"
                        and identity["seed"] == CALIBRATION and identity["horizon"] == HORIZONS[0]):
                    scale = format_token(identity)
                    if scale in arms:
                        v.require_matching(arms[scale]["identity"], identity, "unique retained calibration policy")
                        v.require_matching(arms[scale]["visits_sha256"], record["visits_sha256"],
                                           "unique retained calibration visit trace")
                    arms[scale] = record
        if 0 not in arms:
            raise RuntimeError("retained f64 calibration arm missing")
        reference = arms[0]
        if len(arms) == 1:
            raise RuntimeError("retained integer calibration arms missing")
        for scale, arm in sorted(arms.items(), key=lambda item: str(item[0])):
            if scale == 0:
                continue
            for field in ("seed", "schedule", "horizon", "opponent", "evaluation_seed", "blocks"):
                v.require_matching(arm["identity"][field], reference["identity"][field],
                                   f"retained calibration pairing {field}")
            observation = self.calibration_pair(reference, arm, scale, HORIZONS[0])
            if observation["status"] != "ok":
                raise RuntimeError(f"calibration sensitivity refused at scale {scale}: {observation}")

    def equal_byte_memory(self, reference, scale, *, equal_slot=None):
        geometry = dict(self.geometry)
        geometry["payload_slots"] *= 2
        expanded = self.train(scale, CALIBRATION, HORIZONS[0], geometry=geometry, stage="equal-byte-memory")
        format_name = F32 if scale == F32 else "i32"
        report = dict(expanded, resource_only=True, f64_geometry=self.geometry,
                      **{f"expanded_{format_name}_geometry": geometry})
        if expanded["status"] == "ok":
            expected = reference["state"]["store"]["allocated"]["payload"]
            actual = expanded["state"]["store"]["allocated"]["payload"]
            report.update(equal_byte_payload_verified=actual == expected,
                          f64_payload_bytes=expected,
                          f64_allocated=reference["state"]["store"]["allocated"],
                          f64_peak_category_charge=reference["state"]["peak_category_charge"],
                          forecast=expanded["state"].get("forecast"),
                          **{f"expanded_{format_name}_payload_bytes": actual,
                             f"expanded_{format_name}_allocated": expanded["state"]["store"]["allocated"],
                             f"expanded_{format_name}_peak_category_charge": expanded["state"]["peak_category_charge"]})
            if equal_slot and equal_slot["status"] == "ok":
                v.require_matching(exact_boundary(expanded["state"]), exact_boundary(equal_slot["state"]),
                                   "same-format learning state at equal byte geometry")
                report["same_format_equal_slot_parity"] = True
        label = F32 if scale == F32 else f"s{scale}"
        write_json(self.path / f"memory-{label}-equal-byte.json", report)
        return report

    def performance(self, scale, start, source, workers, mode, repetition):
        epochs = SUSTAINED if mode == "sustained" else WARMUP + TIMED
        target = start + epochs * 384
        identity = key("performance", scale, CALIBRATION, 384, target, manifest_digest(source),
                       start=start, workers=workers, mode=mode, repetition=repetition)

        def operation(label):
            with tempfile.TemporaryDirectory(prefix=label, dir=self.q.path) as work:
                run = Path(work) / "run"
                copy_run(source, run)
                warmup = None
                if mode == "restart":
                    warmup = self.q.resume(label + "-warmup", run, start, start + WARMUP * 384,
                                           384, workers=workers)
                    if check_state(warmup) is None:
                        return dict(status=refusal_status(warmup["state"]), result=warmup)
                    begin = start + WARMUP * 384
                else:
                    begin = start
                result = self.q.resume(label + "-timed", run, begin, target, 384, workers=workers,
                                       cadence=250, warmup=WARMUP if mode == "same" else 0)
                if check_state(result) is None:
                    return dict(status=refusal_status(result["state"]), result=result)
                state, command = result["state"], result["command"]
                seconds = float(command["elapsed_seconds"])
                if mode == "same":
                    seconds = int(state["timings"]["timed"]["active_epoch_nanos"]) / 1e9
                if seconds <= 0:
                    raise RuntimeError("invalid timed performance interval")
                timed_passes = (SUSTAINED if mode == "sustained" else TIMED) * 384
                policy = Path(work) / "policy.f32.bin"
                exported, export_command = self.q.command(label + "-export", ("export", "--run", run,
                                                                               "--output", policy), run)
                if export_command["exit"] != 0:
                    return dict(status=refusal_status(exported), state=exported, command=export_command)
                return dict(status="ok", rate=timed_passes / seconds, state=state, command=command,
                            warmup=warmup, endpoint=exact_boundary(state),
                            policy_sha256=v.sha256(policy), export=exported, export_command=export_command)
        before = v.inventory(source)
        try:
            return self.execute(identity, operation)
        finally:
            v.require_matching(v.inventory(source), before, "immutable performance input")
            self.verify_sources()

    def common_trace(self, trace, scale):
        directory = Path(trace["run"]) / "numeric-trace"
        v.require_matching(v.inventory(directory), trace["trace_inventory"], "durable trace inventory")
        identity = key("common-replay", scale, CALIBRATION, 96, 9600,
                       manifest_digest(Path(trace["run"])), trace_sha256=hashlib.sha256(
                           v.canonical_json(trace["trace_inventory"]).encode()).hexdigest())

        def operation(label):
            files = sorted(directory.glob("pass-*.json"))
            result = common_delta_replay(files, scale, self.q.path / f"{label}.sqlite", trace["state"]["next_pass"])
            return {"status": result["status"], "arithmetic": result}

        return self.execute(identity, operation)

    def summarize(self):
        records = [record for history in self.observations.values() for record in history]
        summary = {"formats": {}, "performance": {}, "unmeasured_gates": [
            "independent cross-platform and malformed-checkpoint acceptance", "fixed-policy sampler parity",
            "complete reference-visit-weighted probe scorecard", "headroom review and final acceptance"]}
        for scale in (*SCALES, STRESS_SCALE):
            selected = [r for r in records if r["identity"]["scale"] == scale]
            gates = {str(horizon): read_json(path) for horizon in HORIZONS
                     if (path := self.path / f"gate-s{scale}-{horizon}.json").is_file()}
            numeric = [r for r in selected if r["status"] == "numeric_refusal"]
            refused = [r for r in selected if r["status"] in ("refused", "incomplete")]
            rejected = bool(numeric) or any(r.get("gate", {}).get("status") == "fail" for r in selected)
            rejected |= any(
                gate["utility"]["lower_95_mbb"] <= -5
                or any(policy["status"] == "fail" for policy in gate["policy"])
                for gate in gates.values()
            )
            status = "rejected" if rejected else "bounded experiments" if any(
                r["identity"]["stage"] == "train" and r["status"] == "ok" for r in selected) else "unmeasured"
            summary["formats"][str(scale)] = dict(status=status, numeric_refusals=len(numeric),
                                                   incomplete_or_resource_refusals=len(refused), horizon_gates=gates)
        references = {}
        cells = {}
        for row in records:
            if row["identity"]["stage"] != "performance" or row["status"] != "ok":
                continue
            config = row["identity"]
            parity = (config["scale"], config["start"], "sustained" if config["mode"] == "sustained" else "short")
            exact = (row["endpoint"], row["policy_sha256"])
            v.require_matching(exact, references.setdefault(parity, exact), "same-format benchmark parity")
            cell = (config["start"], config["workers"], config["mode"])
            cells.setdefault(cell, {}).setdefault(config["scale"], []).append(row["rate"])
        for cell, formats in cells.items():
            baseline = formats.get(0, [])
            result = {}
            for scale, rates in formats.items():
                result[str(scale)] = dict(count=len(rates), median=statistics.median(rates),
                                          range=[min(rates), max(rates)])
                if scale and len(baseline) == len(rates) == 3:
                    slowdown = 1 - statistics.median(rates) / statistics.median(baseline)
                    result[str(scale)].update(relative_slowdown=slowdown,
                                               investigate=slowdown > 0.05)
            summary["performance"][str(cell)] = result
        write_json(self.path / "summary.json", summary)

    def run(self, phase):
        if phase == "sampling-analysis":
            self.recompute_calibration_sampling()
            return
        controls = [self.golden(start, baseline) for start in STARTS for baseline in (True, False)]
        if any(control["status"] != "ok" for control in controls) or phase == "baseline":
            return
        trace = self.train(0, CALIBRATION, 9600, trace=True)
        if trace["status"] != "ok":
            return
        candidates = []
        forks = {}
        mature_traces = {start: self.mature_trace(start) for start in STARTS}
        for scale in (*SCALES, STRESS_SCALE):
            replay = self.common_trace(trace, scale)
            conversions = [self.convert(scale, start) for start in STARTS]
            prescreens = [self.mature_prescreen(scale, start, mature_traces[start], conversion)
                          for start, conversion in zip(STARTS, conversions)
                          if mature_traces[start]["status"] == "ok"]
            if (scale in SCALES and replay["status"] == "ok"
                    and all(c["status"] == "ok" for c in conversions)
                    and len(prescreens) == len(STARTS)
                    and all(p["status"] == "ok" and p["admitted"] for p in prescreens)):
                candidates.append(scale)
                forks[scale] = {start: Path(c["run"]) for start, c in zip(STARTS, conversions)}
        if phase == "calibration":
            return
        reference = self.train(0, CALIBRATION, HORIZONS[0])
        calibration_reference = reference
        equal_byte = None
        if phase == "all" and candidates and reference["status"] == "ok":
            equal_byte = self.equal_byte_memory(reference, min(candidates))
        frozen = self.frozen_policy()
        survivors = []
        calibration_arms = {}
        if reference["status"] != "ok" or frozen["status"] != "ok":
            return
        reference_policy = self.export(reference)
        if reference_policy["status"] != "ok":
            return
        probe = self.probes(reference, frozen, reference_policy)
        if probe["status"] != "ok":
            return
        reference_eval = self.evaluate(reference, frozen, reference_policy, calibration=True)
        for scale in candidates:
            arm = self.train(scale, CALIBRATION, HORIZONS[0])
            calibration_arms[scale] = arm
            if arm["status"] == "ok":
                ref_bytes = reference["state"]["store"]["allocated"]["payload"]
                int_bytes = arm["state"]["store"]["allocated"]["payload"]
                memory = {"format": "i32", "scale": scale, "equal_slot_f64_bytes": ref_bytes,
                          "equal_slot_i32_bytes": int_bytes, "status": "ok" if int_bytes * 2 == ref_bytes else "fail"}
                write_json(self.path / f"memory-s{scale}-equal-slot.json", memory)
                comparison = self.drift(reference, arm, probe)
                if memory["status"] == "ok" and comparison["status"] == "ok" and comparison["gate"].get("admitted"):
                    survivors.append(scale)
                policy = self.export(arm)
                if policy["status"] == "ok":
                    evaluation = self.evaluate(arm, frozen, policy, calibration=True)
                    if reference_eval["status"] == "ok" and evaluation["status"] == "ok":
                        self.calibration_pair(reference_eval, evaluation, scale, HORIZONS[0])
        if equal_byte and equal_byte["status"] == "ok":
            self.equal_byte_memory(reference, min(candidates), equal_slot=calibration_arms.get(min(candidates)))
        if phase == "pilot" or not survivors:
            return
        previous = {}
        for horizon in HORIZONS:
            next_survivors = []
            current = {(0, seed): self.train(0, seed, horizon, previous.get((0, seed))) for seed in HELD_OUT}
            for reference_seed, candidate_seed in combinations(HELD_OUT, 2):
                left, right = current[(0, reference_seed)], current[(0, candidate_seed)]
                if left["status"] != "ok" or right["status"] != "ok":
                    continue
                policy = self.export(left)
                if policy["status"] != "ok":
                    continue
                probe = self.probes(left, frozen, policy)
                if probe["status"] == "ok":
                    self.drift(left, right, probe)
            for scale in survivors:
                differences = {}
                first_divergence = {}
                metrics = []
                for seed in HELD_OUT:
                    reference = current[(0, seed)]
                    arm = self.train(scale, seed, horizon, previous.get((scale, seed)))
                    if reference["status"] != "ok" or arm["status"] != "ok":
                        continue
                    current[(scale, seed)] = arm
                    policies = [self.export(record) for record in (reference, arm)]
                    if any(policy["status"] != "ok" for policy in policies):
                        continue
                    probe = self.probes(reference, frozen, policies[0])
                    if probe["status"] != "ok":
                        continue
                    comparison = self.drift(reference, arm, probe)
                    if comparison["status"] != "ok":
                        continue
                    metrics.append(comparison["gate"])
                    evaluations = [self.evaluate(record, frozen, policy)
                                   for record, policy in zip((reference, arm), policies)]
                    if all(evaluation["status"] == "ok" for evaluation in evaluations):
                        differences[seed] = paired_differences(*evaluations)
                        first_divergence[str(seed)] = first_divergent_action(*evaluations)
                        paired = {"seed": seed, "scale": scale, "horizon": horizon, "blocks": len(differences[seed]),
                                  "mean_mbb": statistics.mean(differences[seed]),
                                  "first_divergent_action": first_divergence[str(seed)],
                                  "blocks_sha256": [arm["blocks_sha256"] for arm in evaluations],
                                  "visits_sha256": [arm["visits_sha256"] for arm in evaluations]}
                        write_json(self.path / f"paired-s{scale}-seed{seed}-{horizon}.json", paired)
                if len(differences) == len(HELD_OUT):
                    interval = paired_interval(differences)
                    admitted = interval["lower_95_mbb"] > -5 and len(metrics) == len(HELD_OUT) and all(m.get("admitted") for m in metrics)
                    summary = {"scale": scale, "horizon": horizon, "policy": metrics, "utility": interval,
                               "first_divergent_action": first_divergence, "admitted": admitted,
                               "status": "ok" if admitted and all(m["status"] == "pass" for m in metrics) else "open"}
                    write_json(self.path / f"gate-s{scale}-{horizon}.json", summary)
                    if admitted:
                        next_survivors.append(scale)
            previous = current
            survivors = next_survivors
            if not survivors:
                break
        if not survivors or phase != "all":
            return
        scale = min(survivors)
        self.equal_byte_memory(calibration_reference, scale, equal_slot=calibration_arms.get(scale))
        for repetition in range(1, 4):
            formats = (0, scale) if repetition % 2 else (scale, 0)
            for start in STARTS:
                for workers in WORKERS:
                    for mode in ("restart", "same", "sustained") if start == STARTS[0] else ("restart", "same"):
                        for selected in formats:
                            source = self.sources[start] if not selected else forks[selected][start]
                            self.performance(selected, start, source, workers, mode, repetition)


def first_divergent_action(reference, candidate):
    paths = [Path(arm["visits"]) for arm in (reference, candidate)]
    for path, arm in zip(paths, (reference, candidate)):
        v.require_matching(v.sha256(path), arm["visits_sha256"], "immutable paired visit trace")
    fields = ("block", "focal_seat", "actor", "street", "ordinal", "action")
    with paths[0].open(encoding="utf-8") as left, paths[1].open(encoding="utf-8") as right:
        for index, (a, b) in enumerate(zip_longest(left, right)):
            if a is None or b is None:
                raise RuntimeError("visit trace ended before paired identical trajectory")
            record_a, record_b = json.loads(a), json.loads(b)
            if any(record_a[field] != record_b[field] for field in fields):
                return {"visit_index": index, "reference": record_a, "candidate": record_b}
    return None


def matched_prefix_sensitivity(reference, candidate):
    """Match only the common trajectory prefix within each identical physical rotation."""
    seats = ("BTN", "SB", "BB", "UTG", "HJ", "CO")
    streets = ("preflop", "flop", "turn", "river")
    paths = [Path(arm["visits"]) for arm in (reference, candidate)]
    for path, arm in zip(paths, (reference, candidate)):
        v.require_matching(v.sha256(path), arm["visits_sha256"], "immutable matched-prefix visit trace")

    def rotations(stream):
        records = ((index, json.loads(line)) for index, line in enumerate(stream))
        return groupby(records, lambda item: (item[1]["block"], item[1]["focal_seat"]))

    def counts():
        return {"matched_draws": 0, "different_ordinals": 0}

    def add(stats, different):
        stats["matched_draws"] += 1
        stats["different_ordinals"] += int(different)

    def finish(stats):
        count = stats["matched_draws"]
        stats["fraction"] = stats["different_ordinals"] / count if count else None
        return stats

    overall = counts()
    focal = counts()
    opponents = counts()
    by_street = {street: counts() for street in streets}
    focal_by_street = {street: counts() for street in streets}
    opponent_by_street = {street: counts() for street in streets}
    first_divergence = None
    hands = divergent_hands = 0
    with paths[0].open(encoding="utf-8") as left, paths[1].open(encoding="utf-8") as right:
        for index, (a, b) in enumerate(zip_longest(rotations(left), rotations(right))):
            if a is None or b is None:
                raise RuntimeError("incomplete matched-prefix rotation trace")
            expected = (index // 6, seats[index % 6])
            v.require_matching(a[0], expected, "reference duplicate rotation order")
            v.require_matching(b[0], expected, "candidate duplicate rotation order")
            hands += 1
            for visit_a, visit_b in zip_longest(a[1], b[1]):
                if visit_a is None or visit_b is None:
                    raise RuntimeError("paired rotation ended before its identical common trajectory")
                offset_a, row_a = visit_a
                offset_b, row_b = visit_b
                lookup_a, lookup_b = row_a["lookup"], row_b["lookup"]
                for field in ("actor", "street", "actor_draw"):
                    v.require_matching(row_a[field], row_b[field], f"common trajectory {field}")
                forced_a = lookup_a["category"] == "Forced"
                forced_b = lookup_b["category"] == "Forced"
                v.require_matching(forced_a, forced_b, "common trajectory forced decision")
                differing_ordinal = row_a["ordinal"] != row_b["ordinal"]
                differing_action = row_a["action"] != row_b["action"]
                v.require_matching(differing_ordinal, differing_action, "common trajectory ordered action")
                street = row_a["street"]
                if street not in by_street:
                    raise RuntimeError("unknown street in matched-prefix trace")
                if not forced_a:
                    if lookup_a["key"] is None or lookup_b["key"] is None:
                        raise RuntimeError("nonforced draw lacks semantic key")
                    v.require_matching(lookup_a["key"], lookup_b["key"], "common trajectory semantic key")
                    v.require_matching(lookup_a["actions"], lookup_b["actions"], "common trajectory action layout")
                    if type(row_a["actor_draw"]) is not int or row_a["actor_draw"] <= 0:
                        raise RuntimeError("nonforced draw lacks positive actor draw count")
                    add(overall, differing_ordinal)
                    add(by_street[street], differing_ordinal)
                    if row_a["actor"] == row_a["focal_seat"]:
                        add(focal, differing_ordinal)
                        add(focal_by_street[street], differing_ordinal)
                    else:
                        add(opponents, differing_ordinal)
                        add(opponent_by_street[street], differing_ordinal)
                if differing_action:
                    if forced_a:
                        raise RuntimeError("forced action differs on common trajectory")
                    divergent_hands += 1
                    if first_divergence is None:
                        v.require_matching(offset_a, offset_b, "first global divergent visit offset")
                        first_divergence = {"visit_index": offset_a, "reference": row_a, "candidate": row_b}
                    # Advancing the two group iterators drains each remainder
                    # independently. No post-divergence draw is paired.
                    break
    if hands != BLOCKS * 6:
        raise RuntimeError("matched-prefix trace lacks complete duplicate-deal rotations")
    return dict(metric="matched-prefix draw sensitivity", nonforced_only=True,
                hands_compared=hands, hands_diverged=divergent_hands, hands_identical=hands - divergent_hands,
                overall=finish(overall), by_street={street: finish(stats) for street, stats in by_street.items()},
                focal=finish(focal), focal_by_street={street: finish(stats) for street, stats in focal_by_street.items()},
                frozen_opponents=finish(opponents),
                frozen_opponents_by_street={street: finish(stats) for street, stats in opponent_by_street.items()},
                first_divergent_action=first_divergence)


def aggregate_coverage(arm):
    path = Path(arm["blocks"])
    v.require_matching(v.sha256(path), arm["blocks_sha256"], "immutable coverage blocks")
    categories = ("exact", "unseen_history", "unseen_bucket", "forced")
    roles = ("focal_coverage", "opponent_coverage")
    coverage = {role: [{name: 0 for name in categories} for _ in range(4)] for role in roles}
    count = 0
    with path.open(encoding="utf-8") as stream:
        for index, line in enumerate(stream):
            block = json.loads(line)
            if block["block"] != index:
                raise RuntimeError("invalid coverage block order")
            count += 1
            for role in roles:
                if len(block[role]) != 4:
                    raise RuntimeError("invalid coverage street count")
                for target, row in zip(coverage[role], block[role]):
                    for name in categories:
                        value = row[name]
                        if type(value) is not int or value < 0:
                            raise RuntimeError("invalid coverage count")
                        target[name] += value
    if count != BLOCKS:
        raise RuntimeError("incomplete coverage blocks")
    for rows in coverage.values():
        for row in rows:
            nonforced = row["exact"] + row["unseen_history"] + row["unseen_bucket"]
            row["exact_rate"] = row["exact"] / nonforced if nonforced else None
    return coverage


def paired_differences(reference, candidate):
    blocks = []
    for arm in (reference, candidate):
        path = Path(arm["blocks"])
        v.require_matching(v.sha256(path), arm["blocks_sha256"], "immutable utility blocks")
        totals = []
        with path.open(encoding="utf-8") as stream:
            for index, line in enumerate(stream):
                record = json.loads(line)
                utilities = record["focal_utilities"]
                if record["block"] != index or len(utilities) != 6:
                    raise RuntimeError("unbalanced duplicate-deal block")
                if any(type(value) is not int for value in utilities):
                    raise RuntimeError("nonintegral terminal chips")
                if not record["deck_digest"] or not all(-10_000 <= value <= 50_000 for value in utilities):
                    raise RuntimeError("invalid physical deck or terminal utility")
                totals.append((record["deck_digest"], sum(utilities)))
        if len(totals) != BLOCKS:
            raise RuntimeError("missing duplicate blocks")
        blocks.append(totals)
    result = []
    for (deck_a, a), (deck_b, b) in zip(*blocks):
        v.require_matching(deck_a, deck_b, "paired duplicate physical deck")
        result.append((b - a) * 1000 / (100 * 6))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True, help="restartable evidence directory")
    parser.add_argument("--baseline", type=Path, required=True, help="pinned 3e67fdc executable")
    parser.add_argument("--executable", type=Path, required=True)
    parser.add_argument("--one-million", type=Path, required=True)
    parser.add_argument("--ten-million", type=Path, required=True)
    parser.add_argument("--model-directory", type=Path, required=True)
    parser.add_argument("--phase", choices=("all", "baseline", "calibration", "pilot", "held-out", "sampling-analysis"), default="all")
    args = parser.parse_args()
    run = Experiment(args.out.resolve(), args.executable.resolve(), args.baseline.resolve(),
                     args.model_directory.resolve(), {STARTS[0]: args.one_million.resolve(),
                                                       STARTS[1]: args.ten_million.resolve()})
    try:
        run.run(args.phase)
    finally:
        run.verify_sources()
        run.summarize()


if __name__ == "__main__":
    main()
