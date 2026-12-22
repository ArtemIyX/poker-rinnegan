"""Milestone 14 isolated learning and bounded local12 qualification."""
from __future__ import annotations

import argparse
import hashlib
import heapq
import json
import math
from pathlib import Path
import re
import statistics
import struct
import tempfile
import tomllib

import verify as v
from integer_regrets import arm_config, manifest_digest
from local12_qualification import Qualification, copy_run
from mixed_precision import clear_worker_experiments
from policy_averages import CURRENT_CONTRACT, EXPECTED, STARTS, arguments, extent, spread
from scalability import exact_boundary

EPOCH = 96
WARMUP = 9_216
PRIMARY = 100_032
EXTENSION = 1_000_032
PRIMARY_SEED = 17
REPLICATION = (29, 43)
MODES = ("R1", "R2", "R3")
PROBES_PER_STRATUM = 256
R2_PROVENANCE = b"f64-le/lazy-linear-k-over-t-v1/adjacent-pair-v1"
WORKER_OPTIONS = ("--worker-variant", "w2", "--aggregate-cache-bytes", 16 << 20)


def policy_rows(path):
    """Decode current-v1 rows independently, retaining f32 bits and exact keys."""
    with Path(path).open("rb") as stream:
        def read(n):
            value = stream.read(n)
            if len(value) != n:
                raise RuntimeError(f"short policy file: {path}")
            return value

        magic = read(8)
        if magic not in (b"RNGPOL01", b"RNGPOL05") or read(len(CURRENT_CONTRACT)) != CURRENT_CONTRACT:
            raise RuntimeError("unexpected variant policy contract")
        if magic == b"RNGPOL05" and read(len(R2_PROVENANCE)) != R2_PROVENANCE:
            raise RuntimeError("unexpected R2 policy provenance")
        read(144)  # Exact identity differs between variants and seeds.
        boundary, total, *declared = struct.unpack("<6Q", read(48))
        counts = [0] * 4
        for _ in range(total):
            length = read(2)
            tokens = read(struct.unpack("<H", length)[0] * 2)
            suffix = read(4)
            street, seat = suffix[:2]
            if street >= 4 or seat >= 6:
                raise RuntimeError("invalid policy street or seat")
            key = length + tokens + suffix
            width = read(1)[0]
            if not 2 <= width <= 5:
                raise RuntimeError("invalid policy action width")
            actions = read(width * 9)
            bits = read(width * 4)
            probabilities = struct.unpack(f"<{width}f", bits)
            if any(not math.isfinite(p) or p < 0 or p > 1 for p in probabilities):
                raise RuntimeError("invalid policy probability")
            if abs(sum(probabilities) - 1) > 1e-6:
                raise RuntimeError("invalid normalized policy")
            counts[street] += 1
            yield boundary, key, street, seat, actions, bits, probabilities
        read(32)
        if stream.read(1) or counts != declared:
            raise RuntimeError("policy trailing data or street counts")


def frozen_probes(path):
    """Canonical hash-bottom sample; bounded independently within each street/seat."""
    selections = {(street, seat): [] for street in range(4) for seat in range(6)}
    for _, key, street, seat, *_ in policy_rows(path):
        score = int.from_bytes(hashlib.sha256(key).digest(), "big")
        selected = selections[street, seat]
        item = (-score, key)
        if len(selected) < PROBES_PER_STRATUM:
            heapq.heappush(selected, item)
        elif item > selected[0]:
            heapq.heapreplace(selected, item)
    return {key.hex(): [street, seat] for (street, seat), items in sorted(selections.items())
            for _, key in sorted(items)}


def decode(path, probes):
    digest = [hashlib.sha256() for _ in range(4)]
    counts = [0] * 4
    rows = {}
    boundary = None
    for boundary, key, street, seat, actions, bits, probabilities in policy_rows(path):
        counts[street] += 1
        digest[street].update(key + bytes([len(probabilities)]) + actions + bits)
        key_hex = key.hex()
        if key_hex in probes:
            if probes[key_hex] != [street, seat]:
                raise RuntimeError("probe stratum mismatch")
            rows[key_hex] = [actions.hex(), list(probabilities), bits.hex()]
    return {"boundary": boundary, "counts": counts, "row_sha256": [d.hexdigest() for d in digest],
            "probes": rows}


def entropy(values):
    return -sum(p * math.log(p) for p in values if p > 0)


def uniform(values):
    return max(values) == min(values)


def drift(reference, candidate, probes):
    """Compare only both present rows; count missing and uniform rates separately."""
    strata = []
    street_samples = [[] for _ in range(4)]
    first_difference = None
    for street in range(4):
        for seat in range(6):
            keys = sorted(key for key, group in probes.items() if group == [street, seat])
            missing_reference = missing_candidate = missing_both = support_changes = 0
            reference_uniform = candidate_uniform = 0
            distances, entropies = [], []
            for key in keys:
                left = reference["probes"].get(key)
                right = candidate["probes"].get(key)
                if left is None or right is None:
                    missing_reference += left is None and right is not None
                    missing_candidate += right is None and left is not None
                    missing_both += left is None and right is None
                    continue
                v.require_matching(left[0], right[0], "probe action layout")
                a, b = left[1], right[1]
                tv = sum(abs(x - y) for x, y in zip(a, b, strict=True)) / 2
                distances.append((tv, key))
                street_samples[street].append((tv, key))
                entropies.append([entropy(a), entropy(b)])
                if left[2] != right[2] and (first_difference is None or key < first_difference["key"]):
                    first_difference = dict(key=key, street=street, seat=seat, reference=a,
                                            candidate=b, tv=tv)
                support_changes += any((x == 0) != (y == 0) for x, y in zip(a, b, strict=True))
                reference_uniform += uniform(a)
                candidate_uniform += uniform(b)
            distances.sort()
            matched = len(distances)
            strata.append(dict(street=street, seat=seat, probes=len(keys), matched=matched,
                               missing_reference=missing_reference, missing_candidate=missing_candidate,
                               missing_both=missing_both, support_changes=support_changes,
                               reference_uniform=reference_uniform, candidate_uniform=candidate_uniform,
                               mean_tv=statistics.mean(x[0] for x in distances) if matched else None,
                               p99_tv=distances[math.ceil(0.99 * matched)-1][0] if matched else None,
                               worst_rows=[{"key": key, "tv": tv} for tv, key in distances[-3:][::-1]],
                               mean_entropy=[statistics.mean(x[i] for x in entropies) for i in range(2)]
                               if matched else None))
    streets = []
    for street, samples in enumerate(street_samples):
        samples.sort()
        rows = [row for row in strata if row["street"] == street]
        matched = len(samples)
        counts = {key: sum(row[key] for row in rows) for key in
                  ("probes", "missing_reference", "missing_candidate", "missing_both",
                   "support_changes", "reference_uniform", "candidate_uniform")}
        streets.append(dict(street=street, matched=matched,
                            seats=sum(row["matched"] > 0 for row in rows),
                            mean_tv=statistics.mean(x[0] for x in samples) if matched else None,
                            p99_tv=samples[math.ceil(0.99 * matched)-1][0] if matched else None,
                            worst_rows=[{"key": key, "tv": tv} for tv, key in samples[-3:][::-1]],
                            **counts))
    return dict(strata=strata, streets=streets, first_differing_probe=first_difference)


def sufficient_coverage(report, baseline=False):
    return all(row["matched"] >= (16 if baseline else 32) and (baseline or row["seats"] == 6)
               for row in report["streets"])


def nodes(counters):
    return sum(counters[name] for name in ("terminals", "reveals", "showdowns")) + sum(
        sum(row[name] for name in ("target_visits", "opponent_reads", "forced"))
        for row in counters["streets"])


def active_seconds(state):
    return sum(int(state["timings"][phase]["active_epoch_nanos"]) for phase in ("warmup", "timed")) / 1e9


PROTECTED = ("unseen", "uniform", "river", "mass", "threshold", "terminal", "uncertain")


def period_metrics(result, passes, previous_counters=None):
    state = result["state"]
    active = active_seconds(state)
    wall = result["command"]["elapsed_seconds"]
    legal = sum(row["action_slots"] for row in state["counters"]["streets"])
    evaluated = sum(row.get("pruning", {}).get("evaluated", row["action_slots"])
                    for row in state["counters"]["streets"])
    node_count = nodes(state["counters"])
    if previous_counters is not None:
        legal -= sum(row["action_slots"] for row in previous_counters["streets"])
        evaluated -= sum(row.get("pruning", {}).get("evaluated", row["action_slots"])
                         for row in previous_counters["streets"])
        node_count -= nodes(previous_counters)
    return dict(passes=passes, active_seconds=active, wall_seconds=wall,
                active_passes_per_second=passes / active, wall_passes_per_second=passes / wall,
                process_cpu_seconds=int(state["process_cpu_nanos"]) / 1e9,
                nodes_per_pass=node_count / passes, legal_actions_per_pass=legal / passes,
                evaluated_actions_per_pass=evaluated / passes)


def sampled_chunk_imbalance(run, start, end):
    samples = []
    with (run / "events.jsonl").open(encoding="utf-8") as events:
        for line in events:
            event = json.loads(line)
            if event.get("event") == "capacity" and start < event.get("next_pass", 0) <= end:
                chunks = event["epoch"].get("chunk_micros", [])
                if chunks and sum(chunks):
                    samples.append(max(chunks) / statistics.mean(chunks))
    return spread(samples)


def validate_pruning(state, *, warmup_epochs=96, interval_epochs=16):
    """Check committed R3 pass fairness and exact legal/evaluated accounting."""
    total = state["next_pass"]
    counters = state["counters"]
    passes = counters["pruning_passes"]
    warmup = warmup_epochs * EPOCH
    warmup_per_seat = min(total, warmup) // 6
    forced_epochs = max(0, (total // EPOCH - warmup_epochs) // interval_epochs)
    v.require_matching(passes["warmup"], [warmup_per_seat] * 6, "absolute pruning warmup")
    v.require_matching(passes["forced"], [forced_epochs] * 6, "forced six-seat schedule")
    for seat in range(6):
        actual = sum(passes[key][seat] for key in ("warmup", "forced", "random_only", "selective"))
        v.require_matching(actual, state["seat_passes"][seat], "pruning pass class partition")
        if not 0 <= passes["forced_random_overlap"][seat] <= passes["forced"][seat]:
            raise RuntimeError("invalid forced/random overlap")
    counts = dict(legal=0, evaluated=0, skipped=0, eligible=0, full_evaluated=0,
                  **{f"protected_{key}": 0 for key in PROTECTED})
    for street, row in enumerate(counters["streets"]):
        pruning = row.get("pruning", {})
        legal = row["action_slots"]
        evaluated, skipped = (pruning.get(key, 0) for key in ("evaluated", "skipped"))
        v.require_matching(evaluated + skipped, legal, "legal/evaluated action partition")
        classified = pruning.get("full_evaluated", 0) + pruning.get("eligible", 0) + sum(
            pruning.get(f"protected_{key}", 0) for key in PROTECTED)
        v.require_matching(classified, legal, "classified target actions")
        if skipped > pruning.get("eligible", 0) or (street == 3 and skipped):
            raise RuntimeError("pruning protection invariant failed")
        if total <= warmup and skipped:
            raise RuntimeError("warmup pruned target actions")
        counts["legal"] += legal
        for key in counts.keys() - {"legal"}:
            counts[key] += pruning.get(key, 0)
    return dict(passes=passes, counts=counts,
                skipped_fraction=counts["skipped"] / counts["eligible"] if counts["eligible"] else 0)


def trace_records(value):
    """Flatten worker chunk vectors; individual trace entries remain dictionaries."""
    if isinstance(value, dict):
        yield value
    elif isinstance(value, list):
        for item in value:
            yield from trace_records(item)
    else:
        raise RuntimeError("invalid diagnostic trace shape")


def example_identity(example):
    key = example["key"]
    streets = ("preflop", "flop", "turn", "river")
    seats = ("BTN", "SB", "BB", "UTG", "HJ", "CO")
    path = [{"Action": edge["ActionOrdinal"]} if "ActionOrdinal" in edge else
            {"Street": streets.index(edge["Street"])} for edge in key["path"]]
    logical = dict(actor=seats.index(key["actor"]), street=streets.index(key["street"]),
                   bucket=key["bucket"], path=path)
    action = example["action"]
    token = {"tag": 3, "total": action["raise_to"]} if isinstance(action, dict) else {
        "tag": ("fold", "check", "call").index(action), "total": 0}
    return v.canonical_json([logical, token])


def diagnostic_revisits(run, end, *, forced_epoch=112):
    """Fixed skipped cohort and exact later epoch-level mask evidence."""
    examples = []
    for path in sorted((run / "pruning-examples").glob("pass-*.json")):
        trace = json.loads(path.read_text(encoding="utf-8"))
        if trace["next_pass"] <= end:
            examples.extend(trace_records(trace["records"]))
    examples.sort(key=lambda row: (row["pass"], example_identity(row)))
    cohort = {}
    full_hits = {}
    for example in examples:
        identity = example_identity(example)
        if example["skipped"]:
            if (example["reason"] != "eligible" or example["probability"] != 0
                    or not example["regret"] < example["threshold"] < 0
                    or example["key"]["street"] == "river"):
                raise RuntimeError("observed protected action skipped")
            if len(cohort) < 64 and identity not in cohort:
                cohort[identity] = dict(skip=example, revisit_epoch=None, full_revisit_pass=None)
        elif example["reason"] == "full_pass" and identity in cohort and example["pass"] > cohort[identity]["skip"]["pass"]:
            full_hits.setdefault(identity, example["pass"])
    if not cohort:
        raise RuntimeError("no diagnostic skip cohort")
    for path in sorted((run / "numeric-trace").glob("pass-*.json")):
        trace = json.loads(path.read_text(encoding="utf-8"))
        if trace["next_pass"] > end:
            continue
        for row in trace_records(trace["records"]):
            masks = row.get("contribution_masks") or [(1 << len(row["actions"])) - 1] * row["multiplicity"]
            if len(masks) != row["multiplicity"]:
                raise RuntimeError("invalid numeric trace contribution masks")
            for index, action in enumerate(row["actions"]):
                identity = v.canonical_json([row["key"], action])
                if identity not in cohort:
                    continue
                item = cohort[identity]
                if (item["revisit_epoch"] is None and trace["first_pass"] > item["skip"]["pass"]
                        and any(mask & (1 << index) for mask in masks)):
                    item["revisit_epoch"] = trace["generation"]
                    item["revisit_gap_pass_range"] = [trace["first_pass"] - item["skip"]["pass"],
                                                      trace["next_pass"] - 1 - item["skip"]["pass"]]
    for identity, item in cohort.items():
        item["full_revisit_pass"] = full_hits.get(identity)
        if item["full_revisit_pass"] is not None:
            item["full_revisit_gap_passes"] = item["full_revisit_pass"] - item["skip"]["pass"]
        if item["revisit_epoch"] is None:
            item["censored_followup_passes"] = end - item["skip"]["pass"] - 1
    coverage = {}
    for path in sorted((run / "pruning-full-coverage").glob("pass-*.json")):
        trace = json.loads(path.read_text(encoding="utf-8"))
        if trace["next_pass"] <= end:
            for row in trace_records(trace["records"]):
                if not 0 <= row["recorded"] <= row["evaluated"]:
                    raise RuntimeError("invalid full trace coverage")
                if row["pass"] in coverage:
                    raise RuntimeError("duplicate full-pass example coverage")
                coverage[row["pass"]] = row
    if coverage:
        forced_block = range((forced_epoch - 1) * EPOCH, (forced_epoch - 1) * EPOCH + 6)
        if not all(p in coverage for p in forced_block):
            raise RuntimeError("missing forced full-pass diagnostic coverage")
    return dict(observed_examples=len(examples), selected=len(cohort),
                actual_later_epoch_revisits=sum(item["revisit_epoch"] is not None for item in cohort.values()),
                sampled_full_pass_revisits=len(full_hits),
                censored_epoch_observations=sum(item["revisit_epoch"] is None for item in cohort.values()),
                traced_full_passes=len(coverage),
                completely_traced_full_passes=sum(row["recorded"] == row["evaluated"] for row in coverage.values()),
                full_pass_coverage=list(coverage.values()),
                full_pass_sample_scope="bounded examples; absence from an incomplete pass is censored",
                cohort=list(cohort.values()))


def qualification_gate(mode, candidate, reference):
    if len(candidate) != 3 or len(reference) != 3:
        return {"admitted": False, "reason": "incomplete three matched observations"}
    overheads, gains, node_changes = [], [], []
    for arm, base in zip(candidate, reference, strict=True):
        if arm["status"] != "ok" or base["status"] != "ok":
            return {"admitted": False, "reason": "failed correctness/resource observation"}
        overheads.append(100 * (arm["wall_seconds"] / base["wall_seconds"] - 1))
        gains.append(100 * (arm["active_passes_per_second"] / base["active_passes_per_second"] - 1))
        node_changes.append(100 * (arm["nodes_per_pass"] / base["nodes_per_pass"] - 1))
    admitted = statistics.median(overheads) <= 10 if mode == "R2" else (
        statistics.median(overheads) <= 3 and statistics.median(gains) >= 5
        and all(gain > 0 for gain in gains) and statistics.median(node_changes) < 0)
    return dict(admitted=admitted, reason="performance gate passed" if admitted else "performance gate failed",
                wall_overhead_percent=spread(overheads), active_gain_percent=spread(gains),
                node_change_percent=spread(node_changes))


def cost_metrics(primary):
    metrics = {}
    for mode, observations in primary.items():
        rows = [row for row in observations if row["status"] == "ok"]
        if not rows:
            continue
        result = {key: spread([row[key] for row in rows]) for key in (
            "wall_seconds", "active_seconds", "wall_passes_per_second", "active_passes_per_second",
            "nodes_per_pass", "retained_disk_bytes", "process_peak_bytes", "job_peak_bytes",
            "process_cpu_seconds", "timestamp_allocated_bytes", "timestamp_live_bytes", "bytes_per_row",
            "evaluated_action_slots", "legal_action_slots")}
        result["category_peak_bytes"] = {category: spread([row["category_peak"][category] for row in rows])
                                       for category in rows[0]["category_peak"]}
        result["final_checkpoint_seconds"] = spread([
            int(row["result"]["state"]["checkpoint"]["elapsed_nanos"]) / 1e9 for row in rows])
        result["cold_restore_seconds"] = spread([
            row["fresh_restore"]["command"]["elapsed_seconds"] for row in rows])
        result["final_checkpoint_bytes"] = spread([
            row["result"]["state"]["checkpoint"]["bytes_written"] for row in rows])
        result["periods"] = {name: {
            key: spread([row["periods"][name][key] for row in rows]) for key in
            ("wall_seconds", "active_seconds", "process_cpu_seconds", "wall_passes_per_second",
             "active_passes_per_second", "nodes_per_pass", "legal_actions_per_pass", "evaluated_actions_per_pass")
        } for name in ("warmup", "continuation")}
        metrics[mode] = result
    return metrics


def arm_fixture(root, model, geometry, mode, seed, threshold):
    config, run = arm_config(root, model, geometry, None, seed, EPOCH)
    text = config.read_text(encoding="utf-8").replace('variant = "R1"', f'variant = "{mode}"')
    text = re.sub(r"(?m)^stop_after_passes = \d+$", f"stop_after_passes = {EXTENSION}", text)
    if mode == "R3":
        if not isinstance(threshold, str) or not re.fullmatch(r"[a-f0-9]{16}", threshold):
            raise RuntimeError("missing exact R3 threshold bits")
        text = text.replace("pruning = false", f'pruning = true\nprune_threshold_bits = "{threshold}"')
    config.write_text(text, encoding="utf-8")
    return config, run


class Driver:
    def __init__(self, q, sources):
        self.q, self.sources = q, sources
        self.original = {str(start): v.inventory(source) for start, source in sources.items()}
        self.geometry = tomllib.loads((sources[STARTS[0]] / "config/micro-r0.toml").read_text(
            encoding="utf-8"))["resident_geometry"]
        self.records, self.probes, self.decoded, self.references = [], {}, {}, {}
        self.threshold = None
        q.evidence.write_json("source-inventories.json", self.original)

    def verify_sources(self):
        for start, source in self.sources.items():
            v.require_matching(v.inventory(source), self.original[str(start)], f"immutable archive {start}")

    def record(self, value):
        self.records.append(value)
        self.q.evidence.write_json("observations.json", self.records)
        print(value["label"], value["status"], flush=True)
        return value

    def export(self, label, run, boundary, semantic=False):
        path = self.q.path / f"{label}.f32.bin"
        args = ["export", "--run", run, "--output", path]
        if semantic:
            args.append("--semantic-digest")
        state, command = self.q.command(label, args, run)
        if command["exit"] != 0:
            raise RuntimeError("policy export refused")
        v.require_matching(state["next_pass"], boundary, "policy export boundary")
        return {"path": str(path), "sha256": v.sha256(path), "state": state}

    def control(self, imported=None):
        if imported:
            expected = json.loads((imported / "qualification-inputs.json").read_text())
            v.require_matching(expected["executable_sha256"], v.sha256(self.q.executable), "control binary")
            v.require_matching(expected["model_components"], v.artifact_component_bytes(self.q.model),
                               "control model components")
            v.require_matching(json.loads((imported / "source-inventories.json").read_text()),
                               self.original, "control source inventories")
            records = json.loads((imported / "observations.json").read_text())
            for start in STARTS:
                row = next(r for r in records if r["label"] == f"control-{start}")
                v.require_matching(row["status"], "ok", "imported control status")
                v.require_matching(v.sha256(Path(row["export"]["path"])), EXPECTED[start], "control policy")
                self.record(row | {"imported_from": str(imported)})
            return True
        for start in STARTS:
            label = f"control-{start}"
            with tempfile.TemporaryDirectory(prefix=label, dir=self.q.path) as work:
                run = Path(work) / "run"
                copy_run(self.sources[start], run)
                state, command = self.q.command(label, arguments(run, start, "disabled"), run)
                target = start + 110 * 384
                result = self.q.boundary(state, command, target, 384)
                if result["status"] != "ok":
                    self.record(dict(label=label, status="rejected", result=result))
                    return False
                exported = self.export(label + "-current", run, target)
                v.require_matching(exported["sha256"], EXPECTED[start], "archived current policy")
                self.record(dict(label=label, status="ok", boundary=exact_boundary(state),
                                 command=command, export=exported))
        return True

    def train(self, label, config, run, start, target):
        if start == 0:
            args = ("resident", "--config", config, "--checkpoint", "--until-pass", target, *WORKER_OPTIONS)
            cwd = config.parent.parent
        else:
            args = ("resume", "--run", run, "--additional-epochs", (target - start) // EPOCH,
                    "--workers", 16, *WORKER_OPTIONS)
            cwd = run
        value, command = self.q.command(label, args, cwd)
        return self.q.boundary(value, command, target, EPOCH)

    def calibrate(self):
        config, run = arm_fixture(self.q.path / "calibration", self.q.model, self.geometry,
                                  "R1", PRIMARY_SEED, None)
        result = self.train("calibration", config, run, 0, WARMUP)
        self.record(dict(label="calibration", status=result["status"], result=result, run=str(run)))
        if result["status"] != "ok":
            raise RuntimeError("R1 calibration refused")
        value, command = self.q.command("calibration-threshold", ("prune-calibrate", "--run", run), run)
        bits = value.get("threshold_bits")
        if command["exit"] != 0 or bits is None:
            self.record(dict(label="calibration-threshold", status="rejected", result=value, command=command))
            return False
        if not isinstance(bits, str) or not re.fullmatch(r"[a-f0-9]{16}", bits):
            raise RuntimeError("calibration returned invalid threshold bits")
        threshold = struct.unpack(">d", bytes.fromhex(bits))[0]
        if not math.isfinite(threshold) or threshold >= 0 or value["count"] <= 0:
            raise RuntimeError("calibration threshold must be finite negative with observations")
        v.require_matching(value["source_logical_digest"], result["state"]["logical_digest"],
                           "threshold source learning digest")
        v.require_matching(value["source_manifest_digest"], manifest_digest(run),
                           "threshold source manifest digest")
        v.require_matching(value["threshold_chips"], threshold, "threshold exact bits")
        if not re.fullmatch(r"[a-f0-9]{64}", value["input_digest"]):
            raise RuntimeError("calibration lacks exact input digest")
        self.threshold = bits
        self.record(dict(label="calibration-threshold", status="ok", result=value, command=command))
        return True

    def observe(self, stage, mode, seed, repetition, previous=None):
        label = f"{stage}-{mode}-{seed}-{repetition}"
        record = dict(label=label, mode=mode, seed=seed, repetition=repetition, stage=stage)
        try:
            if previous:
                root = self.q.path / label
                root.mkdir()
                run = root / "run"
                source = Path(previous["run"])
                before = v.inventory(source)
                copy_run(source, run)
                v.require_matching(v.inventory(source), before, "immutable extension start")
                config = None
                start = PRIMARY
                target = EXTENSION
                warmup = None
            else:
                config, run = arm_fixture(self.q.path / label, self.q.model, self.geometry,
                                          mode, seed, self.threshold)
                start, target = WARMUP, PRIMARY
                warmup = self.train(label + "-warmup", config, run, 0, start)
                if warmup["status"] != "ok":
                    return self.record(record | {"status": "rejected", "warmup": warmup})
                record["warmup_export"] = self.export(label + "-warmup-policy", run, start,
                                                      semantic=mode in ("R1", "R3"))
                record["warmup"] = warmup
                if mode == "R3":
                    validate_pruning(warmup["state"])
                    if stage == "primary" and repetition == 1:
                        capture = self.q.path / "diagnostic-warmup"
                        copy_run(run, capture)
                        v.require_matching(manifest_digest(capture), manifest_digest(run),
                                           "diagnostic warmup checkpoint identity")
            result = self.train(label + "-train", config, run, start, target)
            if result["status"] != "ok":
                return self.record(record | {"status": "rejected", "result": result, "run": str(run)})
            exported = self.export(label + "-current", run, target, semantic=mode == "R3")
            state = result["state"]
            zero = self.q.resume(label + "-zero", run, target, target, EPOCH)
            if zero["status"] != "ok":
                raise RuntimeError("zero-work restore refused")
            v.require_matching(exact_boundary(zero["state"]), exact_boundary(state),
                               "zero-work learning boundary")
            if mode == "R3":
                record["pruning"] = validate_pruning(state)
                gaps = exported["state"]["full_opportunity_gaps_post_warmup"]
                if len(gaps) != 6 or any(gap["count"] < 1 or any(
                        gap[key] is not None and gap[key] > 1536 for key in
                        ("max_completed_gap", "leading_censored_gap", "trailing_censored_gap")) for gap in gaps):
                    raise RuntimeError("pruning full opportunities violated the forced schedule")
                record["full_opportunity_gaps"] = gaps
                v.require_matching(validate_pruning(zero["state"]), record["pruning"],
                                   "zero-work committed pruning counters")
            elif mode == "R2":
                v.require_matching(state["timestamp_live_bytes"], 4 * state["rows"], "R2 live timestamps")
                if state["timestamp_allocated_bytes"] < state["timestamp_live_bytes"]:
                    raise RuntimeError("R2 timestamp capacity undercharged")
                v.require_matching(zero["state"]["timestamp_live_bytes"], state["timestamp_live_bytes"],
                                   "restored R2 live timestamps")
                v.require_matching(zero["state"]["timestamp_allocated_bytes"],
                                   state["timestamp_allocated_bytes"], "restored R2 timestamp charge")
            record["restored_export"] = self.export(label + "-restored-current", run, target)
            v.require_matching(record["restored_export"]["sha256"], exported["sha256"],
                               "zero-work exact current-policy bytes")
            phases = [result] + ([warmup] if warmup else [])
            passes = target - (PRIMARY if previous else 0)
            wall = sum(x["command"]["elapsed_seconds"] for x in phases)
            active = sum(active_seconds(x["state"]) for x in phases)
            cumulative_nodes = nodes(state["counters"])
            if previous:
                cumulative_nodes -= nodes(previous["result"]["state"]["counters"])
            reference = self.references.setdefault((seed, mode, target), exact_boundary(state))
            v.require_matching(exact_boundary(state), reference, "within-mode repeated endpoint")
            previous_counters = (previous["result"]["state"]["counters"] if previous else warmup["state"]["counters"])
            record["periods"] = {"continuation": period_metrics(result, target - start, previous_counters)}
            if warmup:
                record["periods"]["warmup"] = period_metrics(warmup, start)
            for name, period in record["periods"].items():
                begin = start if name == "continuation" else 0
                end = target if name == "continuation" else start
                period["sampled_chunk_max_to_mean"] = sampled_chunk_imbalance(run, begin, end)
            record.update(status="ok", result=result, run=str(run), manifest_digest=manifest_digest(run),
                          export=exported, fresh_restore=zero, wall_seconds=wall, active_seconds=active,
                          wall_passes_per_second=passes / wall, active_passes_per_second=passes / active,
                          nodes_per_pass=cumulative_nodes / passes, retained_disk_bytes=extent(run),
                          process_cpu_seconds=sum(int(x["state"]["process_cpu_nanos"]) for x in phases) / 1e9,
                          timestamp_allocated_bytes=state.get("timestamp_allocated_bytes", 0),
                          timestamp_live_bytes=state.get("timestamp_live_bytes", 0),
                          bytes_per_row=sum(state["peak_category_charge"][category]
                                            for category in ("payload", "history", "index")) / state["rows"],
                          legal_action_slots=sum(row["action_slots"] for row in state["counters"]["streets"]),
                          evaluated_action_slots=(record["pruning"]["counts"]["evaluated"] if mode == "R3"
                                                  else sum(row["action_slots"] for row in state["counters"]["streets"])),
                          category_peak={category: max(x["state"]["peak_category_charge"][category]
                                                      for x in phases)
                                         for category in state["peak_category_charge"]},
                          process_peak_bytes=max(x["state"].get("os_process_peak_bytes", 0) for x in phases),
                          job_peak_bytes=max(x["command"].get("peak_job_memory_bytes") or 0 for x in phases))
            for prior in self.records:
                if prior.get("mode") == mode and prior.get("seed") == seed and prior["status"] == "ok" \
                        and prior.get("stage") == stage:
                    v.require_matching(exported["sha256"], prior["export"]["sha256"],
                                       "within-mode repeated policy bytes")
            for boundary, item in [(target, exported), *([(start, record["warmup_export"])] if warmup else [])]:
                if boundary not in self.probes:
                    if mode != "R1":
                        raise RuntimeError("probe set must be fixed from R1 before candidate inspection")
                    self.probes[boundary] = frozen_probes(item["path"])
                    self.q.evidence.write_json(f"frozen-probes-{boundary}.json", self.probes[boundary])
                decoded = decode(item["path"], self.probes[boundary])
                self.decoded[seed, mode, boundary] = decoded
                self.q.evidence.write_json(f"{label}-decoded-{boundary}.json", decoded)
                if mode == "R3" and boundary == WARMUP:
                    v.require_matching(decoded["row_sha256"], self.decoded[seed, "R1", boundary]["row_sha256"],
                                       "R3 unpruned warmup rows")
                    reference_arm = next(r for r in self.records if r.get("seed") == seed
                                         and r.get("mode") == "R1" and r["status"] == "ok")
                    r1 = reference_arm["warmup"]["state"]
                    for field in ("seat_passes", "next_deal", "next_opponent_words", "rows", "slots"):
                        v.require_matching(warmup["state"][field], r1[field], f"R3 warmup {field}")
                    v.require_matching(item["state"]["semantic_digest"],
                                       reference_arm["warmup_export"]["state"]["semantic_digest"],
                                       "R3 exact variant-independent warmup learning")
            if previous:
                v.require_matching(v.inventory(source), before, "immutable extension source")
        except Exception as error:
            record.update(status="failed", error=str(error))
        return self.record(record)

    def diagnostic(self):
        source = self.q.path / "diagnostic-warmup"
        run = self.q.path / "diagnostic-pruning"
        before = v.inventory(source)
        copy_run(source, run)
        end = WARMUP + 16 * EPOCH
        try:
            value, command = self.q.command("diagnostic-revisit", [
                "resume", "--run", run, "--additional-epochs", 16, "--workers", 16,
                "--choice-trace-bytes", 64 << 20, "--numeric-trace-bytes", 64 << 20,
                *WORKER_OPTIONS], run)
            result = self.q.boundary(value, command, end, EPOCH)
            if result["status"] != "ok":
                return self.record(dict(label="diagnostic-revisit", status="rejected", result=result))
            receipt = diagnostic_revisits(run, end)
            self.q.evidence.write_json("diagnostic-revisit-probes.json", receipt)
            return self.record(dict(label="diagnostic-revisit", status="ok", result=result,
                                    pruning=validate_pruning(value), revisits=receipt, run=str(run)))
        except Exception as error:
            return self.record(dict(label="diagnostic-revisit", status="failed", error=str(error)))
        finally:
            v.require_matching(v.inventory(source), before, "immutable diagnostic warmup source")

    def compare_seed(self, seed, mode, boundary):
        return drift(self.decoded[seed, "R1", boundary], self.decoded[seed, mode, boundary],
                     self.probes[boundary])

    def qualify(self, calibration):
        candidates = set(("R2", "R3") if calibration else ("R2",))
        primary = {mode: [] for mode in MODES}
        order = (MODES, ("R3", "R2", "R1"), ("R1", "R3", "R2"))
        for repetition, arms in enumerate(order, 1):
            # Decode/control R1 first at initial repetition; subsequent ordering rotates.
            for mode in arms:
                if mode != "R1" and mode not in candidates:
                    continue
                row = self.observe("primary", mode, PRIMARY_SEED, repetition)
                primary[mode].append(row)
                if row["status"] != "ok":
                    if mode == "R1":
                        return {"status": "failed", "reason": "R1 primary control failed"}
                    candidates.discard(mode)
        gates = {mode: qualification_gate(mode, primary[mode], primary["R1"]) for mode in ("R2", "R3")}
        candidates.intersection_update(mode for mode, gate in gates.items() if gate["admitted"])
        self.q.evidence.write_json("primary-gates.json", gates)
        reports = {}
        for mode in ("R2", "R3"):
            if (PRIMARY_SEED, mode, PRIMARY) in self.decoded:
                reports[f"17-{mode}"] = {str(boundary): self.compare_seed(PRIMARY_SEED, mode, boundary)
                                        for boundary in (WARMUP, PRIMARY)}
        for seed in REPLICATION:
            if not candidates:
                break
            control = self.observe("replicate", "R1", seed, 1)
            if control["status"] != "ok":
                candidates.clear()
                break
            reports[f"17-vs-{seed}-R1"] = {
                str(boundary): drift(self.decoded[PRIMARY_SEED, "R1", boundary],
                                     self.decoded[seed, "R1", boundary], self.probes[boundary])
                for boundary in (WARMUP, PRIMARY)}
            for mode in tuple(sorted(candidates)):
                row = self.observe("replicate", mode, seed, 1)
                if row["status"] != "ok":
                    candidates.discard(mode)
                    continue
                reports[f"{seed}-{mode}"] = {str(boundary): self.compare_seed(seed, mode, boundary)
                                             for boundary in (WARMUP, PRIMARY)}
        for mode in tuple(sorted(candidates)):
            if not all(f"{seed}-{mode}" in reports and
                       sufficient_coverage(reports[f"{seed}-{mode}"][str(PRIMARY)])
                       for seed in (PRIMARY_SEED, *REPLICATION)):
                candidates.discard(mode)
                gates[mode]["extension_reason"] = "insufficient matched candidate probe coverage"
            elif not all(f"17-vs-{seed}-R1" in reports and sufficient_coverage(
                         reports[f"17-vs-{seed}-R1"][str(PRIMARY)], baseline=True) for seed in REPLICATION):
                candidates.discard(mode)
                gates[mode]["extension_reason"] = "insufficient cross-seed R1 probe coverage"
        self.q.evidence.write_json("drift-coverage.json", reports)
        diagnostic = None
        if any(row["status"] == "ok" for row in primary["R3"]):
            diagnostic = self.diagnostic()
            if diagnostic["status"] != "ok":
                candidates.discard("R3")
                gates["R3"]["extension_reason"] = "bounded revisit diagnostic incomplete"
        extension = {}
        if candidates:
            control = self.observe("extension", "R1", PRIMARY_SEED, 1, previous=primary["R1"][0])
            extension["R1"] = control
            if control["status"] == "ok":
                for mode in sorted(candidates):
                    extension[mode] = self.observe("extension", mode, PRIMARY_SEED, 1,
                                                   previous=primary[mode][0])
        return dict(status="ok", gates=gates, primary_cost=cost_metrics(primary),
                    extension_admitted=sorted(candidates), extension=extension, diagnostic=diagnostic,
                    drift=reports, mature_10m="outside bounded qualification")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--executable", type=Path, required=True)
    parser.add_argument("--one-million", type=Path, required=True)
    parser.add_argument("--ten-million", type=Path, required=True)
    parser.add_argument("--model-directory", type=Path, required=True)
    parser.add_argument("--controls-only", action="store_true")
    parser.add_argument("--controls-from", type=Path)
    args = parser.parse_args()
    q = Qualification(args.out.resolve(), args.executable.resolve(), args.model_directory.resolve())
    clear_worker_experiments(q.env)
    for name in ("RINNEGAN_M11_5_BASELINE_REPLAY", "RINNEGAN_M11_5_BASELINE_PERSISTENCE",
                 "RINNEGAN_CANONICAL_ORACLE", "RINNEGAN_M11_5_PROFILE"):
        q.env.pop(name, None)
    driver = Driver(q, dict(zip(STARTS, (args.one_million.resolve(), args.ten_million.resolve()))))
    summary = {"controls_ok": False}
    try:
        summary["controls_ok"] = driver.control(args.controls_from.resolve() if args.controls_from else None)
        if summary["controls_ok"] and not args.controls_only:
            summary["qualification"] = driver.qualify(driver.calibrate())
    finally:
        driver.verify_sources()
        q.evidence.write_json("summary.json", summary)
    return 0 if summary["controls_ok"] and summary.get("qualification", {}).get("status") != "failed" else 1


if __name__ == "__main__":
    raise SystemExit(main())
