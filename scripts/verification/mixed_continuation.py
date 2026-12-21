"""Milestone 12.5 C2 diagnostics, separate from timed performance qualification."""
from __future__ import annotations

import argparse
from fractions import Fraction
import hashlib
from pathlib import Path

from integer_regrets import (
    CALIBRATION, F32 as F32_TAG, MIB, STARTS, Experiment, IntegerQualification,
    check_state, copy_run, key, manifest_digest, read_json, refusal_status, write_json, v,
)
from mixed_precision import archived_trace, clear_worker_experiments
from mixed_precision_oracle import F32 as IEEE32, F64 as IEEE64, add64, adjacent32, decode, next32, round_ieee, trace_rows
from resident_recovery import checkpoint_inventory
from scalability import exact_boundary

PINNED_RUNTIME = "540ae5bc78d75de385bc2ee78665ea2864cb1bc5"
HOT_ROWS = 10
STRESS_STEPS = 1024


def digest_json(value):
    return hashlib.sha256(v.canonical_json(value).encode()).hexdigest()


def unique_success(records, predicate, label):
    selected = [record for record in records if record["status"] == "ok" and predicate(record["identity"])]
    if len(selected) != 1:
        raise RuntimeError(f"expected exactly one accepted {label} receipt")
    return selected[0]


def top_reference_rows(directory, *, count=HOT_ROWS, durable=9600):
    """Rank semantic rows by aggregate contribution visits, then canonical key."""
    rows = {}
    for _, semantic, row in trace_rows(directory, durable=durable):
        if semantic not in rows:
            rows[semantic] = dict(key=row["key"], actions=row["actions"], reference_contribution_visits=0)
        current = rows[semantic]
        v.require_matching(current["actions"], row["actions"], "consistent hot-row action layout")
        current["reference_contribution_visits"] += row["multiplicity"]
    return sorted(rows.values(), key=lambda row: (-row["reference_contribution_visits"],
                                                   v.canonical_json(row["key"])))[:count]


def final_replay_bits(path, expected_sha, rows):
    v.require_matching(v.sha256(path), expected_sha, "immutable native replay")
    selected = {v.canonical_json(row["key"]): {v.canonical_json(action): None for action in row["actions"]}
                for row in rows}
    import json
    with path.open(encoding="utf-8") as stream:
        for line in stream:
            record = json.loads(line)
            semantic = v.canonical_json(record["key"])
            if semantic in selected:
                action = v.canonical_json(record["action"])
                if action not in selected[semantic]:
                    raise RuntimeError("native replay changed hot-row action layout")
                selected[semantic][action] = record["next_bits"]
    if any(value is None for actions in selected.values() for value in actions.values()):
        raise RuntimeError("native replay lacks selected hot-row final values")
    return selected


def stress_deltas(old_bits, sequence, steps):
    """Dyadic deterministic increments derived from actual resident binary32 magnitude."""
    old = decode(old_bits, IEEE32)
    toward = -1 if old > 0 else 1
    gap = abs(decode(adjacent32(old_bits, toward), IEEE32) - old)
    tiny = Fraction(toward, 4) * gap
    if sequence == "repeated_tiny_toward_zero":
        return [round_ieee(tiny, IEEE64)] * steps
    if sequence == "alternating_tiny":
        return [round_ieee(tiny if index % 2 == 0 else -tiny, IEEE64) for index in range(steps)]
    if sequence == "cancellation_and_toward_zero":
        # First use an exact dyadic cancellation to expose the residual,
        # followed by movement toward the opposite sign.
        if steps < 2:
            raise ValueError("cancellation stress requires at least two steps")
        residual = tiny
        return [round_ieee(-old + residual, IEEE64)] + [round_ieee(-residual / 2, IEEE64)] * (steps - 1)
    if sequence == "movement_toward_zero":
        return [round_ieee(-old / steps, IEEE64)] * steps
    raise ValueError(f"unsupported synthetic sequence {sequence}")


def stress_action(old64_bits, old32_bits, action, sequence, *, steps=STRESS_STEPS):
    initial64, initial32 = decode(old64_bits, IEEE64), decode(old32_bits, IEEE32)
    deltas = stress_deltas(old32_bits, sequence, steps)
    reference, candidate = old64_bits, old32_bits
    exact = initial32
    absorbed = underflow = reference_addition_losses = candidate_addition_losses = 0
    absorbed_mass = underflow_mass = reference_lost_add_mass = candidate_lost_add_mass = Fraction()
    local_rounding_error = Fraction()
    worst = None
    worst_magnitude = Fraction(-1)
    maximum_exact_error = Fraction()
    for index, delta_bits in enumerate(deltas):
        delta = decode(delta_bits, IEEE64)
        prior64, prior32 = decode(reference, IEEE64), decode(candidate, IEEE32)
        next64 = add64(reference, IEEE64, delta_bits)
        candidate_bits, next_bits = next32(candidate, delta_bits)
        sum_value = decode(candidate_bits, IEEE64)
        actual, expected = decode(next_bits, IEEE32), decode(next64, IEEE64)
        exact += delta
        if delta and expected == prior64:
            reference_addition_losses += 1
            reference_lost_add_mass += abs(delta)
        if delta and sum_value == prior32:
            candidate_addition_losses += 1
            candidate_lost_add_mass += abs(delta)
        if sum_value and not actual:
            underflow += 1
            underflow_mass += abs(sum_value)
        elif sum_value != prior32 and actual == prior32:
            absorbed += 1
            absorbed_mass += abs(sum_value - prior32)
        local_rounding_error += actual - sum_value
        magnitude = abs(actual - expected)
        maximum_exact_error = max(maximum_exact_error, abs(actual - exact))
        if magnitude > worst_magnitude:
            worst_magnitude = magnitude
            worst = dict(update=index, reference_prior_bits=reference, f32_prior_bits=candidate,
                         delta_bits=delta_bits, f64_candidate_bits=candidate_bits,
                         f32_next_bits=next_bits, reference_next_bits=next64,
                         signed_error_vs_reference=float(actual - expected))
        reference, candidate = next64, next_bits
    final64, final32 = decode(reference, IEEE64), decode(candidate, IEEE32)
    # Preserve complete deterministic delta sequence via first occurrence/count;
    # alternating order or first cancellation is documented by the sequence.
    raw_delta_bits = list(dict.fromkeys(deltas))
    return dict(action=action, sequence=sequence, updates=steps, initial_f64_bits=old64_bits,
                initial_f32_bits=old32_bits, final_f64_bits=reference, final_f32_bits=candidate,
                raw_delta_bits=raw_delta_bits, initial_error_chips=float(initial32-initial64),
                final_error_vs_reference_chips=float(final32-final64),
                final_error_vs_exact_f32_start_chips=float(final32-exact),
                maximum_error_vs_reference_chips=float(worst_magnitude),
                maximum_error_vs_exact_f32_start_chips=float(maximum_exact_error),
                absorbed_updates=absorbed, absorbed_absolute_mass_chips=float(absorbed_mass),
                underflow_updates=underflow, underflow_absolute_mass_chips=float(underflow_mass),
                reference_f64_addition_losses=reference_addition_losses,
                reference_f64_addition_lost_mass_chips=float(reference_lost_add_mass),
                widened_f32_addition_losses=candidate_addition_losses,
                widened_f32_addition_lost_mass_chips=float(candidate_lost_add_mass),
                signed_narrowing_error_chips=float(local_rounding_error),
                initial_reference_positive=initial64>0, initial_f32_positive=initial32>0,
                final_reference_positive=final64>0, final_f32_positive=final32>0,
                worst_update=worst)


def stress_hot_rows(rows, f64, f32, *, steps=STRESS_STEPS):
    results = []
    sequences = ("repeated_tiny_toward_zero", "alternating_tiny",
                 "cancellation_and_toward_zero", "movement_toward_zero")
    for row in rows:
        semantic = v.canonical_json(row["key"])
        for sequence in sequences:
            actions = []
            for action in row["actions"]:
                action_key = v.canonical_json(action)
                actions.append(stress_action(f64[semantic][action_key], f32[semantic][action_key], action,
                                             sequence, steps=steps))
            results.append(dict(key=row["key"], reference_contribution_visits=row["reference_contribution_visits"],
                sequence=sequence, actions=actions,
                initial_reference_uniform=not any(a["initial_reference_positive"] for a in actions),
                initial_f32_uniform=not any(a["initial_f32_positive"] for a in actions),
                final_reference_uniform=not any(a["final_reference_positive"] for a in actions),
                final_f32_uniform=not any(a["final_f32_positive"] for a in actions),
                final_positive_support_lost=sum(a["final_reference_positive"] and not a["final_f32_positive"] for a in actions),
                final_positive_support_gained=sum(a["final_f32_positive"] and not a["final_reference_positive"] for a in actions)))
    return dict(status="ok", synthetic_only=True, ranked_rows=len(rows), updates_per_action=steps,
                ordering="descending reference contribution visits, ascending canonical semantic key",
                inference="Synthetic sequences describe numerical sensitivity, not future training quality.",
                sequences=results)


class DiagnosticContinuation(Experiment):
    def __init__(self, path, executable, model, evidence, integer_evidence):
        self.path, self.executable, self.model = path, executable, model
        self.path.mkdir(parents=True, exist_ok=True)
        frozen = read_json(evidence / "mixed-precision-inputs.json")
        v.require_matching(frozen["candidate_revision"], PINNED_RUNTIME, "frozen mixed runtime")
        v.require_matching(v.sha256(executable), frozen["candidate_sha256"], "frozen candidate binary")
        v.require_matching(v.artifact_component_bytes(model), frozen["model"], "frozen card model")
        self.sources = {start: Path(frozen["source_paths"][str(start)]) for start in STARTS}
        for start, source in self.sources.items():
            v.require_matching(v.inventory(source), frozen["sources"][str(start)], "immutable original f64 source")
        records = [row for history in read_json(evidence / "experiments.json").values() for row in history]
        self.conversions = {}
        self.initial_drift = {}
        self.immutable = {}
        for start, source in self.sources.items():
            conversion = unique_success(records, lambda identity: identity["stage"] == "prescreen"
                and identity["format"] == "f32" and identity["horizon"] == start, f"f32 conversion {start}")
            converted = Path(conversion["run"])
            v.require_matching(checkpoint_inventory(converted), conversion["checkpoint_inventory"],
                               "retained diagnostic conversion checkpoint")
            v.require_matching(conversion["conversion"]["diagnostic_conversion"]["source_manifest_digest"],
                               manifest_digest(source), "diagnostic conversion lineage")
            initial = unique_success(records, lambda identity: identity["stage"] == "initial-conversion-drift"
                and identity["horizon"] == start and identity["source"] == manifest_digest(source)
                and identity["candidate"] == manifest_digest(converted), f"initial drift {start}")
            self.conversions[start] = converted
            self.initial_drift[start] = initial
            self.immutable[str(source)] = frozen["sources"][str(start)]
            self.immutable[str(converted)] = v.inventory(converted)
        self.trace_directory, self.trace_inventory = archived_trace(integer_evidence)
        self.replays = {fmt: unique_success(records, lambda identity: identity["stage"] == "native-replay"
                                             and identity["format"] == fmt, f"{fmt} common replay")
                        for fmt in ("f64", "f32")}
        self.inputs = dict(runtime=PINNED_RUNTIME, binary_sha256=frozen["candidate_sha256"], model=frozen["model"],
                           sources=self.immutable, initial_drift={str(start): digest_json(row)
                                                                 for start, row in self.initial_drift.items()},
                           trace_inventory=self.trace_inventory,
                           native_replay_hashes={fmt: row["replay_sha256"] for fmt, row in self.replays.items()},
                           protocol=dict(epoch_passes=384, workers=16, aggregate_cache_bytes=16*MIB,
                                         hot_rows=HOT_ROWS, stress_steps=STRESS_STEPS))
        inputs_path = path / "continuation-inputs.json"
        if inputs_path.exists():
            v.require_matching(read_json(inputs_path), self.inputs, "frozen C2 diagnostic inputs")
        else:
            write_json(inputs_path, self.inputs)
        self.journal = path / "experiments.json"
        self.observations = read_json(self.journal) if self.journal.exists() else {}
        for index in range(1, 1_000_000):
            attempt = path / f"attempt-{index:04d}"
            if not attempt.exists():
                break
        self.q = IntegerQualification(attempt, executable, model)
        clear_worker_experiments(self.q.env)

    def verify_sources(self):
        for source, inventory in self.immutable.items():
            v.require_matching(v.inventory(Path(source)), inventory, "unchanged C2 diagnostic source")
        v.require_matching(v.inventory(self.trace_directory), self.trace_inventory, "unchanged common trace")
        v.require_matching(v.artifact_component_bytes(self.model), self.inputs["model"], "unchanged model")

    def runtime(self):
        identity = key("runtime-check", 0, CALIBRATION, 0, 0, self.inputs["binary_sha256"])
        def operation(label):
            state, command = self.q.command(label, ("doctor", "--version"), self.path)
            if command["exit"] != 0:
                return dict(status=refusal_status(state), state=state, command=command)
            v.require_matching(state["revision"], PINNED_RUNTIME, "C2 pinned native runtime")
            return dict(status="ok", state=state, command=command)
        return self.execute(identity, operation)

    def advance_one_epoch(self, start, scale):
        source = self.conversions[start] if scale == F32_TAG else self.sources[start]
        target = start + 384
        identity = key("c2-one-epoch-diagnostic", scale, CALIBRATION, 384, target,
                       manifest_digest(source), start=start, workers=16, aggregate_cache_bytes=16*MIB)
        def operation(label):
            destination = self.q.path / label
            destination.mkdir()
            run = destination / "run"
            copy_run(source, run)
            v.require_matching(v.inventory(run), self.immutable[str(source)], "immutable C2 input copy")
            value, command = self.q.command(label, ("resume", "--run", run, "--additional-epochs", 1,
                "--workers", 16, "--worker-variant", "w2", "--aggregate-cache-bytes", 16*MIB), run, start=start)
            self.verify_sources()
            result = self.q.boundary(value, command, target, 384)
            if check_state(result) is None:
                return dict(status=refusal_status(value), result=result, run=str(run))
            v.require_matching(value["passes_this_invocation"], 384, "one-epoch diagnostic span")
            v.require_matching(value["worker_variant"], "W2", "diagnostic worker variant")
            v.require_matching(value["configured_workers"], 16, "diagnostic worker count")
            v.require_matching(value["cache_bytes_per_worker"], MIB, "per-worker cache grant")
            v.require_matching(value["aggregate_cache_bytes"], 16*MIB, "aggregate cache grant")
            if scale == F32_TAG:
                v.require_matching(value["regret_format"]["storage"], "f32", "diagnostic storage format")
                if len(value["f32_epoch_total_this_invocation"]) != 4:
                    raise RuntimeError("missing per-street f32 update telemetry")
            return dict(status="ok", run=str(run), state=value, command=command)
        return self.execute(identity, operation)

    def verify_final(self, arm):
        target = arm["identity"]["horizon"]
        scale = F32_TAG if arm["identity"]["format"] == "f32" else 0
        run = Path(arm["run"])
        identity = key("c2-zero-work-verification", scale, CALIBRATION, 384, target, manifest_digest(run))
        def operation(label):
            zero = self.q.resume(label, run, target, target, 384)
            if check_state(zero) is None:
                return dict(status=refusal_status(zero["state"]), result=zero)
            v.require_matching(exact_boundary(zero["state"]), exact_boundary(arm["state"]), "C2 restore boundary")
            v.require_matching(zero["state"]["native_state_digest"], arm["state"]["native_state_digest"],
                               "C2 exact raw state restore")
            return dict(status="ok", state=zero["state"], command=zero["command"])
        return self.execute(identity, operation)

    def continuation_drift(self, start, floating, mixed):
        target = start + 384
        reference, candidate = Path(floating["run"]), Path(mixed["run"])
        identity = key("c2-post-epoch-drift", F32_TAG, CALIBRATION, 384, target, manifest_digest(reference),
                       candidate=manifest_digest(candidate), initial_drift=digest_json(self.initial_drift[start]))
        def operation(label):
            output = self.q.path / f"{label}.json"
            before = {str(run): checkpoint_inventory(run) for run in (reference, candidate)}
            state, command = self.q.command(label, ("regret-drift", "--reference", reference,
                                                    "--candidate", candidate, "--output", output), self.path)
            for run in (reference, candidate):
                v.require_matching(checkpoint_inventory(run), before[str(run)], "unchanged continuation endpoint")
            self.verify_sources()
            if command["exit"] != 0:
                return dict(status=refusal_status(state), state=state, command=command)
            metrics = read_json(output)
            for side in ("reference", "candidate"):
                v.require_matching(metrics[side]["next_pass"], target, "paired continuation drift boundary")
            return dict(status="ok", metrics=metrics, oracle=str(output), oracle_sha256=v.sha256(output),
                        initial_conversion=self.initial_drift[start]["metrics"],
                        f32_update_telemetry=mixed["state"]["f32_epoch_total_this_invocation"], command=command)
        return self.execute(identity, operation)

    def synthetic_hot_rows(self):
        identity = key("synthetic-actual-hot-row-stress", F32_TAG, CALIBRATION, 96, 9600,
                       self.inputs["native_replay_hashes"]["f64"],
                       f32_replay=self.inputs["native_replay_hashes"]["f32"],
                       count=HOT_ROWS, steps=STRESS_STEPS)
        def operation(label):
            rows = top_reference_rows(self.trace_directory)
            bits = {fmt: final_replay_bits(Path(record["replay"]), record["replay_sha256"], rows)
                    for fmt, record in self.replays.items()}
            return stress_hot_rows(rows, bits["f64"], bits["f32"])
        result = self.execute(identity, operation)
        write_json(self.path / "synthetic-hot-row-stress.json", result)
        return result

    def run(self, phase):
        synthetic = self.synthetic_hot_rows()
        if phase == "stress-only":
            return
        if self.runtime()["status"] != "ok":
            return
        reports = {}
        for start in STARTS:
            floating = self.advance_one_epoch(start, 0)
            mixed = self.advance_one_epoch(start, F32_TAG)
            report = dict(source_pass=start, endpoint_pass=start+384, diagnostic_only=True,
                          f64=floating["status"], f32=mixed["status"])
            if floating["status"] == "ok" and mixed["status"] == "ok":
                zeroes = [self.verify_final(arm) for arm in (floating, mixed)]
                report["zero_work"] = [row["status"] for row in zeroes]
                if all(row["status"] == "ok" for row in zeroes):
                    drift = self.continuation_drift(start, floating, mixed)
                    report["drift"] = drift
                    if drift["status"] == "ok":
                        report.update(initial_coverage=drift["initial_conversion"]["coverage"],
                                      continuation_coverage=drift["metrics"]["coverage"],
                                      f32_update_telemetry=drift["f32_update_telemetry"])
            reports[str(start)] = report
            write_json(self.path / "continuation-summary.json", dict(
                diagnostic_only=True, promotion_claim=False, starts=reports, synthetic_hot_rows=synthetic["status"]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--executable", type=Path, required=True)
    parser.add_argument("--model-directory", type=Path, required=True)
    parser.add_argument("--mixed-evidence", type=Path, required=True)
    parser.add_argument("--integer-evidence", type=Path, required=True)
    parser.add_argument("--phase", choices=("all", "stress-only"), default="all")
    args = parser.parse_args()
    experiment = DiagnosticContinuation(args.out.resolve(), args.executable.resolve(), args.model_directory.resolve(),
                                        args.mixed_evidence.resolve(), args.integer_evidence.resolve())
    try:
        experiment.run(args.phase)
    finally:
        experiment.verify_sources()


if __name__ == "__main__":
    main()
