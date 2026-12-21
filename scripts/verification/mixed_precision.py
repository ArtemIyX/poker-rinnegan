"""Milestone 12.5 restartable mixed-precision qualification driver."""
from __future__ import annotations

import argparse
from itertools import combinations, zip_longest
import hashlib
from pathlib import Path
import statistics

from integer_regrets import (
    BLOCKS, CALIBRATION, EVALUATION_SEEDS, Experiment, F32, HELD_OUT, HORIZONS, PROBE_SEEDS,
    STARTS, WORKERS, arm_config, check_state, identifier, key, manifest_digest, matched_prefix_sensitivity,
    paired_differences, paired_interval, read_json, refusal_status, write_json, v,
)
from mixed_precision_oracle import (
    TRACE_ACTIONS, TRACE_INVENTORY_SHA256, TRACE_MANIFEST, TRACE_UPDATES,
    archived_stress, arithmetic_fixtures, reduction_precision, replay,
)


def archived_trace(evidence):
    matches = [record for history in read_json(evidence / "experiments.json").values() for record in history
               if record["status"] == "ok" and record["identity"]["stage"] == "trace"]
    if len(matches) != 1:
        raise RuntimeError("expected exactly one qualified Milestone 12 calibration trace")
    record = matches[0]
    identity = record["identity"]
    v.require_matching((identity["format"], identity["seed"], identity["schedule"], identity["horizon"]),
                       ("f64", CALIBRATION, 96, 9600), "archived calibration trace identity")
    run = Path(record["run"])
    v.require_matching(manifest_digest(run), TRACE_MANIFEST, "archived calibration manifest")
    inventory = record["trace_inventory"]
    digest = hashlib.sha256(v.canonical_json(inventory).encode()).hexdigest()
    v.require_matching(digest, TRACE_INVENTORY_SHA256, "archived calibration trace inventory hash")
    directory = run / "numeric-trace"
    v.require_matching(v.inventory(directory), inventory, "archived immutable raw trace")
    return directory, inventory


def source_provenance(root):
    return {"source_root": str(root), "source_sha256": v.source_digest(root),
            "cargo_lock_sha256": v.sha256(root / "Cargo.lock"),
            "toolchain_sha256": v.sha256(root / "rust-toolchain.toml"),
            "toolchain": (root / "rust-toolchain.toml").read_text(encoding="utf-8")}


def baseline_source_root(executable):
    for root in executable.parents:
        if (root / "Cargo.lock").is_file() and (root / "rust-toolchain.toml").is_file():
            return root
    raise RuntimeError("baseline executable must reside beneath its pinned source checkout")


def choice_epoch(directory, first):
    envelope = None
    digest = None
    for path in sorted(directory.glob(f"pass-{first:012d}-*.json")):
        record = read_json(path)
        v.require_matching((record["first_pass"], record["next_pass"], record["generation"]),
                           (first, first + 96, first // 96 + 1), "choice trace committed boundary")
        current = hashlib.sha256(v.canonical_json(record).encode()).hexdigest()
        if digest is not None:
            v.require_matching(current, digest, "identical duplicate choice epoch")
        else:
            envelope, digest = record, current
    if envelope is None:
        raise RuntimeError("missing durable sampled-choice trace")
    previous = None
    for chunk in envelope["records"]:
        for row in chunk:
            identity = (row["pass"], row["event"])
            if not first <= identity[0] < first + 96 or (previous is not None and identity <= previous):
                raise RuntimeError("sampled-choice records not in canonical pass/event order")
            if not 0 <= row["unit53"] < (1 << 53) or not 0 <= row["selected"] < len(row["actions"]):
                raise RuntimeError("invalid sampled-choice draw or action ordinal")
            if not len(row["actions"]) <= len(row["policy_bits"]) <= 5:
                raise RuntimeError("sampled-choice policy width differs from actions")
            previous = identity
            yield row


def compare_choice_epoch(reference, candidate, first):
    matched = 0
    fields = ("pass", "event", "key", "actions", "unit53")
    for left, right in zip_longest(choice_epoch(reference, first), choice_epoch(candidate, first)):
        if left is None or right is None or any(left[field] != right[field] for field in fields):
            return dict(matched_draws=matched, kind="trace-alignment-divergence", reference=left, candidate=right)
        matched += 1
        if left["selected"] != right["selected"]:
            return dict(matched_draws=matched, kind="sampled-choice-divergence", reference=left, candidate=right,
                        reference_active_policy_bits=left["policy_bits"][:len(left["actions"])],
                        candidate_active_policy_bits=right["policy_bits"][:len(right["actions"])])
    return dict(matched_draws=matched, kind="identical")


def clear_worker_experiments(environment):
    for name in ("RINNEGAN_WORKER_CPUS", "RINNEGAN_WORKER_PROFILE",
                 "RINNEGAN_WORKER_PLACEMENT_RECEIPT", "RINNEGAN_EQUITY_KERNEL",
                 "RINNEGAN_WORKER_DEAL_LOCAL_ONLY"):
        environment.pop(name, None)


class MixedPrecision(Experiment):
    def __init__(self, path, executable, baseline, model, sources, integer_evidence, platform_parity,
                 baseline_source=None, candidate_revision=None):
        self.candidate_revision = candidate_revision
        self.trace_directory, self.trace_inventory = archived_trace(integer_evidence)
        self.platform_parity = platform_parity
        decision = v.ROOT / "docs/decisions/mixed-precision-v1.md"
        super().__init__(path, executable, baseline, model, sources, qualification_format=F32,
                         extra_inputs={
                             "source_baseline_revision": "3d1838c",
                             "candidate_revision": candidate_revision,
                             "baseline_source": source_provenance(baseline_source or baseline_source_root(baseline)),
                             "candidate_source": source_provenance(v.ROOT),
                             "numeric_contract_sha256": v.sha256(decision),
                             "trace_directory": str(self.trace_directory),
                             "trace_manifest": TRACE_MANIFEST,
                             "trace_inventory_sha256": TRACE_INVENTORY_SHA256,
                             "trace_inventory": self.trace_inventory,
                         })
        clear_worker_experiments(self.q.env)

    def verify_sources(self):
        super().verify_sources()
        v.require_matching(v.inventory(self.trace_directory), self.trace_inventory, "immutable calibration trace")

    def native_replay(self, scale):
        identity = key("native-replay", scale, CALIBRATION, 96, 9600, TRACE_MANIFEST,
                       trace_sha256=TRACE_INVENTORY_SHA256)

        def operation(label):
            config, _ = arm_config(self.q.path / label, self.model, self.geometry, scale, CALIBRATION, 96)
            output = self.q.path / f"{label}.jsonl"
            state, command = self.q.command(label, ("regret-replay", "--config", config,
                "--trace-directory", self.trace_directory, "--durable-pass", 9600, "--output", output), config.parent.parent)
            self.verify_sources()
            if command["exit"] != 0:
                return dict(status=refusal_status(state), state=state, command=command)
            if not output.is_file():
                raise RuntimeError("native replay did not publish raw per-action records")
            v.require_matching(state["action_count"], TRACE_UPDATES, "native replay action count")
            v.require_matching(state["next_pass"], 9600, "native replay boundary")
            v.require_matching(state["format"], "f32" if scale == F32 else "f64", "native replay storage format")
            return dict(status="ok", replay=str(output), replay_sha256=v.sha256(output), state=state, command=command)

        return self.execute(identity, operation)

    def build_provenance(self):
        for format_name, executable in (("baseline", self.baseline), ("candidate", self.executable)):
            identity = key("build-provenance", 0, CALIBRATION, 0, 0, v.sha256(executable), role=format_name)
            def operation(label):
                old = self.q.executable
                self.q.executable = executable
                try:
                    state, command = self.q.command(label, ("doctor", "--version"), self.path)
                finally:
                    self.q.executable = old
                if command["exit"] != 0:
                    return dict(status=refusal_status(state), state=state, command=command)
                revision = state.get("revision")
                if not isinstance(revision, str) or len(revision) < 7 or any(c not in "0123456789abcdef" for c in revision.lower()):
                    raise RuntimeError("qualification requires a committed binary source revision")
                expected = "3d1838c" if format_name == "baseline" else self.candidate_revision
                if expected and not revision.lower().startswith(expected.lower()):
                    raise RuntimeError(f"{format_name} binary embedded revision differs from pinned source")
                return dict(status="ok", build=state, command=command)
            if self.execute(identity, operation)["status"] != "ok":
                return False
        return True

    def replay_resources(self, floating, mixed):
        def measurements(record):
            state, command = record["state"], record["command"]
            return dict(allocated=state["store"]["allocated"], live=state["store"]["live"],
                        merge_peak_bytes=state["merge_peak_bytes"],
                        process_peak_bytes=state.get("os_process_peak_bytes", command.get("peak_process_memory_bytes")),
                        environment_peak_bytes=command.get("peak_job_memory_bytes") or
                            (state.get("host_monitor") or {}).get("maximum_environment_charge_bytes"),
                        host_monitor=state.get("host_monitor"), action_count=state["action_count"])
        control, candidate = measurements(floating), measurements(mixed)
        status = "ok" if candidate["allocated"]["payload"] * 2 == control["allocated"]["payload"] else "fail"
        result = dict(status=status, same_reduced_action_updates=TRACE_UPDATES,
                      equal_work=True, f64=control, f32=candidate)
        write_json(self.path / "common-replay-resources.json", result)
        return result

    def arithmetic(self, floating, mixed):
        identity = key("independent-ieee-oracle", F32, CALIBRATION, 96, 9600, TRACE_MANIFEST,
                       trace_sha256=TRACE_INVENTORY_SHA256, f64_replay=floating["replay_sha256"],
                       f32_replay=mixed["replay_sha256"], oracle_version="exact-dyadic-v1")

        def operation(label):
            outputs = [Path(record["replay"]) for record in (floating, mixed)]
            for path, record in zip(outputs, (floating, mixed)):
                v.require_matching(v.sha256(path), record["replay_sha256"], "immutable native replay")
            oracle = self.q.path / f"{label}.jsonl"
            measured = replay(self.trace_directory, *outputs, oracle, expected_counts=(TRACE_UPDATES, TRACE_ACTIONS))
            self.verify_sources()
            return dict(status="ok", oracle=str(oracle), oracle_sha256=v.sha256(oracle), arithmetic=measured,
                        fixtures=arithmetic_fixtures(), synthetic_hot_row_stress=archived_stress())

        result = self.execute(identity, operation)
        write_json(self.path / "common-delta-oracle.json", result)
        return result

    def contribution_reduction(self):
        fresh = self.train(0, CALIBRATION, 9600, trace=True, stage="reduction-contribution-trace")
        if fresh["status"] != "ok":
            return fresh
        directory = Path(fresh["run"]) / "numeric-trace"
        v.require_matching(v.inventory(directory), fresh["trace_inventory"], "immutable fresh contribution trace")
        trace_sha = hashlib.sha256(v.canonical_json(fresh["trace_inventory"]).encode()).hexdigest()
        identity = key("independent-reduction-oracle", 0, CALIBRATION, 96, 9600, TRACE_MANIFEST,
                       archived_trace_sha256=TRACE_INVENTORY_SHA256, fresh_trace_sha256=trace_sha,
                       fresh_manifest=manifest_digest(Path(fresh["run"])), oracle_version="exact-adjacent-tree-v1")

        def operation(label):
            output = self.q.path / f"{label}.jsonl"
            result = reduction_precision(self.trace_directory, directory, output, expected_counts=(TRACE_UPDATES, TRACE_ACTIONS))
            self.verify_sources()
            v.require_matching(v.inventory(directory), fresh["trace_inventory"], "immutable fresh contribution trace")
            return dict(status="ok", reduction=result, oracle=str(output), oracle_sha256=v.sha256(output),
                        fresh_trace_inventory=fresh["trace_inventory"])

        result = self.execute(identity, operation)
        write_json(self.path / "reduction-oracle.json", result)
        return result

    def conversion_drift(self, start, converted):
        source = self.sources[start]
        identity = key("initial-conversion-drift", F32, CALIBRATION, 384, start, manifest_digest(source),
                       candidate=manifest_digest(Path(converted["run"])))

        def operation(label):
            output = self.q.path / f"{label}.json"
            state, command = self.q.command(label, ("regret-drift", "--reference", source,
                "--candidate", converted["run"], "--output", output), self.path)
            self.verify_sources()
            if command["exit"] != 0:
                return dict(status=refusal_status(state), state=state, command=command)
            return dict(status="ok", metrics=read_json(output), command=command)

        return self.execute(identity, operation)

    def sampled_choice_trace(self):
        identity = key("independent-training-choice-trace", F32, CALIBRATION, 96, HORIZONS[0], "empty",
                       f64_control=True, trace_contract="canonical-choice-v1")

        def operation(label):
            destination = self.q.path / label
            destination.mkdir()
            runs = {}
            configs = {}
            latest = {}
            for token in (0, F32):
                tag = "f64" if not token else F32
                config, run = arm_config(destination / tag, self.model, self.geometry, token, CALIBRATION, 96)
                configs[tag], runs[tag] = config, run
            boundary = 0
            matched = 0
            first_divergence = None
            while boundary < HORIZONS[0] and first_divergence is None:
                span = 96 if boundary < 288 else 25 * 96
                target = min(HORIZONS[0], boundary + span)
                for tag in ("f64", F32):
                    result = (self.q.start(f"{label}-{tag}-0", configs[tag], choice_trace=True) if boundary == 0 else
                              self.q.resume(f"{label}-{tag}-{boundary}", runs[tag], boundary, target, 96,
                                            workers=16, choice_trace=True))
                    latest[tag] = result
                    if check_state(result) is None:
                        return dict(status=refusal_status(result["state"]), refusal=result,
                                    completed_comparison_pass=boundary)
                for first in range(boundary, target, 96):
                    outcome = compare_choice_epoch(runs["f64"] / "choice-trace", runs[F32] / "choice-trace", first)
                    matched += outcome["matched_draws"]
                    if outcome["kind"] != "identical":
                        first_divergence = dict(outcome, first_pass=first)
                        break
                boundary = target
            traces = {tag: v.inventory(run / "choice-trace") for tag, run in runs.items()}
            return dict(status="ok" if first_divergence is None or first_divergence["kind"] == "sampled-choice-divergence"
                        else "incomplete", first_sampled_choice_divergence=first_divergence, matched_choices=matched,
                        last_traced_pass=boundary, runs={tag: str(run) for tag, run in runs.items()},
                        choice_trace_inventory=traces, last_states={tag: outcome["state"] for tag, outcome in latest.items()})

        result = self.execute(identity, operation)
        if result["status"] == "ok":
            for tag, run in result["runs"].items():
                v.require_matching(v.inventory(Path(run) / "choice-trace"),
                                   result["choice_trace_inventory"][tag], "immutable sampled-choice trace")
        write_json(self.path / "training-choice-divergence.json", result)
        return result

    def platform_gate(self):
        if self.platform_parity is None:
            return dict(status="unmeasured", reason="full mixed-precision platform/recovery parity receipt unavailable")
        receipt = read_json(self.platform_parity)
        required = ("mixed_precision_workers", "mixed_precision_docker", "mixed_precision_interchange")
        if receipt.get("passed") is not True or not all(field in receipt for field in required):
            return dict(status="unmeasured", reason="receipt lacks mixed-precision platform evidence")
        sources = receipt.get("sources", [])
        expected = source_provenance(v.ROOT)
        if (not self.candidate_revision or len(sources) != 3 or any(
                row.get("source_revision") != self.candidate_revision
                or row.get("workspace_sha256") != expected["source_sha256"]
                or row.get("lockfile_sha256") != expected["cargo_lock_sha256"]
                or row.get("verification_script_sha256") != v.sha256(Path(v.__file__))
                or row.get("recovery_script_sha256") != v.sha256(Path(v.__file__).with_name("resident_recovery.py"))
                or row.get("frozen_script_sha256") != v.sha256(Path(v.__file__).with_name("frozen_workers.py"))
                for row in sources)):
            return dict(status="unmeasured", reason="platform result does not bind the candidate source and verification driver")
        return dict(status="ok", receipt=str(self.platform_parity), sha256=v.sha256(self.platform_parity))

    def pilot(self):
        reference = self.train(0, CALIBRATION, HORIZONS[0])
        candidate = self.train(F32, CALIBRATION, HORIZONS[0])
        if reference["status"] != "ok" or candidate["status"] != "ok":
            return dict(status="open", reference=reference["status"], candidate=candidate["status"])
        ref_bytes = reference["state"]["store"]["allocated"]["payload"]
        candidate_bytes = candidate["state"]["store"]["allocated"]["payload"]
        memory = dict(status="ok" if candidate_bytes * 2 == ref_bytes else "fail",
                      equal_slot_f64_bytes=ref_bytes, equal_slot_f32_bytes=candidate_bytes,
                      f64_allocated=reference["state"]["store"]["allocated"],
                      f32_allocated=candidate["state"]["store"]["allocated"],
                      f64_peak_category_charge=reference["state"]["peak_category_charge"],
                      f32_peak_category_charge=candidate["state"]["peak_category_charge"])
        write_json(self.path / "memory-f32-equal-slot.json", memory)
        expanded = self.equal_byte_memory(reference, F32, equal_slot=candidate)
        forecast = expanded.get("forecast") or {}
        resource_forecast = {"status": "ok" if forecast.get("admitted") is True else
                             "fail" if forecast.get("admitted") is False else "unmeasured",
                             "admitted": forecast.get("admitted") is True,
                             "limiting_resource": forecast.get("limiting_resource"),
                             "safe_passes": forecast.get("safe_passes"),
                             "same_format_equal_slot_parity": expanded.get("same_format_equal_slot_parity")}
        write_json(self.path / "equal-byte-forecast-gate.json", resource_forecast)
        choices = self.sampled_choice_trace()
        frozen = self.frozen_policy()
        if frozen["status"] != "ok":
            return dict(status="open", reason="frozen policy unavailable", resources=memory)
        reference_policy = self.export(reference)
        candidate_policy = self.export(candidate)
        if reference_policy["status"] != "ok" or candidate_policy["status"] != "ok":
            return dict(status="open", reason="policy export unavailable", resources=memory)
        probe = self.probes(reference, frozen, reference_policy)
        comparison = self.drift(reference, candidate, probe) if probe["status"] == "ok" else {"status": "incomplete"}
        reference_eval = self.evaluate(reference, frozen, reference_policy, calibration=True)
        candidate_eval = self.evaluate(candidate, frozen, candidate_policy, calibration=True)
        sampling = (self.calibration_pair(reference_eval, candidate_eval, F32, HORIZONS[0])
                    if reference_eval["status"] == "ok" and candidate_eval["status"] == "ok" else {"status": "incomplete"})
        quality = comparison.get("gate", {})
        admitted = (memory["status"] == "ok" and expanded["status"] == "ok"
                    and expanded.get("equal_byte_payload_verified") is True
                    and resource_forecast["admitted"] and choices["status"] == "ok"
                    and comparison["status"] == "ok" and quality.get("admitted") is True
                    and sampling["status"] == "ok")
        failed = (memory["status"] == "fail" or expanded.get("equal_byte_payload_verified") is False
                  or resource_forecast["status"] == "fail" or quality.get("status") == "fail")
        gate = {"status": "ok" if admitted else "fail" if failed else "open",
                "admitted": admitted, "quality": quality, "memory": memory, "equal_byte": expanded["status"],
                "sampling": sampling["status"], "training_choice_trace": choices["status"],
                "equal_byte_forecast": resource_forecast, "platform": self.platform_gate(),
                "drift_receipt": comparison.get("label")}
        write_json(self.path / "calibration-gate.json", gate)
        return gate

    def held_out(self, frozen):
        previous = {}
        for horizon in HORIZONS:
            current = {}
            references, probes = {}, {}
            differences, metrics, sensitivities = {}, {}, {}
            for seed in HELD_OUT:
                reference = self.train(0, seed, horizon, previous.get((0, seed)))
                candidate = self.train(F32, seed, horizon, previous.get((F32, seed)))
                if reference["status"] != "ok" or candidate["status"] != "ok":
                    continue
                current[(0, seed)], current[(F32, seed)] = reference, candidate
                references[seed] = reference
                left, right = self.export(reference), self.export(candidate)
                if left["status"] != "ok" or right["status"] != "ok":
                    continue
                probe = self.probes(reference, frozen, left)
                if probe["status"] != "ok":
                    continue
                probes[seed] = probe
                comparison = self.drift(reference, candidate, probe)
                if comparison["status"] != "ok":
                    continue
                metrics[seed] = comparison["gate"]
                a = self.evaluate(reference, frozen, left)
                b = self.evaluate(candidate, frozen, right)
                if a["status"] == "ok" and b["status"] == "ok":
                    differences[seed] = paired_differences(a, b)
                    sensitivities[str(seed)] = matched_prefix_sensitivity(a, b)
            for a, b in combinations(HELD_OUT, 2):
                if a in probes and a in references and b in references:
                    self.drift(references[a], references[b], probes[a])
            utility = paired_interval(differences) if len(differences) == len(HELD_OUT) else None
            admitted = (utility is not None and utility["lower_95_mbb"] > -5
                        and len(metrics) == len(HELD_OUT) and all(row.get("admitted") for row in metrics.values()))
            failed = (any(row.get("status") == "fail" for row in metrics.values()) or
                      (utility is not None and utility["lower_95_mbb"] <= -5))
            result = dict(status="ok" if admitted else "fail" if failed else "open", horizon=horizon, admitted=admitted,
                          quality=metrics, utility=utility, sampling_sensitivity=sensitivities)
            write_json(self.path / f"held-out-{horizon}.json", result)
            if not admitted:
                return False
            previous = current
        return True

    def run(self, phase):
        if phase == "sampling-analysis":
            self.recompute_calibration_sampling()
            return
        if not self.build_provenance():
            return
        controls = [self.golden(start, baseline=baseline)
                    for start in STARTS for baseline in (True, False)]
        if any(control["status"] != "ok" for control in controls) or phase == "baseline":
            return
        floating, mixed = [self.native_replay(scale) for scale in (0, F32)]
        if floating["status"] != "ok" or mixed["status"] != "ok":
            return
        resource = self.replay_resources(floating, mixed)
        oracle = self.arithmetic(floating, mixed)
        reduction = self.contribution_reduction()
        conversions = {start: self.convert(F32, start) for start in STARTS}
        initial_drift = {start: self.conversion_drift(start, conversion) for start, conversion in conversions.items()
                         if conversion["status"] == "ok"}
        if (oracle["status"] != "ok" or reduction["status"] != "ok" or resource["status"] != "ok"
                or any(record["status"] != "ok" for record in conversions.values())
                or phase == "arithmetic"):
            return
        gate = self.pilot()
        if (phase == "pilot" or not gate.get("admitted") or gate.get("platform", {}).get("status") != "ok"
                or len(initial_drift) != len(STARTS) or any(row["status"] != "ok" for row in initial_drift.values())):
            return
        frozen = self.frozen_policy()
        if frozen["status"] != "ok" or not self.held_out(frozen) or phase != "all":
            return
        for repetition in range(1, 4):
            formats = (0, F32) if repetition % 2 else (F32, 0)
            for start in STARTS:
                for workers in WORKERS:
                    modes = ("restart", "same", "sustained") if start == STARTS[0] and workers == 32 else ("restart", "same")
                    for mode in modes:
                        for scale in formats:
                            source = self.sources[start] if not scale else Path(conversions[start]["run"])
                            self.performance(scale, start, source, workers, mode, repetition)

    def summarize(self):
        records = [row for history in self.observations.values() for row in history]
        numeric = [row for row in records if row["status"] == "numeric_refusal"]
        calibration_path = self.path / "calibration-gate.json"
        calibration = read_json(calibration_path) if calibration_path.exists() else None
        held_out = {str(horizon): read_json(path) for horizon in HORIZONS
                    if (path := self.path / f"held-out-{horizon}.json").exists()}
        rejected = bool(numeric) or bool(calibration and calibration["status"] == "fail")
        rejected |= any(gate["utility"] is not None and gate["utility"]["lower_95_mbb"] <= -5
                        or any(row["status"] == "fail" for row in gate["quality"].values())
                        for gate in held_out.values())
        cells = {}
        references = {}
        for row in records:
            identity = row["identity"]
            if row["status"] != "ok" or identity["stage"] != "performance":
                continue
            parity = (identity["format"], identity["start"], "sustained" if identity["mode"] == "sustained" else "short")
            exact = (row["endpoint"], row["policy_sha256"])
            v.require_matching(exact, references.setdefault(parity, exact), "same-format mixed benchmark parity")
            cell = (identity["start"], identity["workers"], identity["mode"])
            cells.setdefault(cell, {}).setdefault(identity["format"], []).append(row["rate"])
        performance = {}
        for cell, formats in cells.items():
            performance[str(cell)] = {fmt: dict(count=len(values), median=statistics.median(values),
                                                range=[min(values), max(values)]) for fmt, values in formats.items()}
            if len(formats.get("f64", [])) == len(formats.get("f32", [])) == 3:
                ratio = statistics.median(formats["f32"]) / statistics.median(formats["f64"])
                performance[str(cell)]["slowdown"] = 1 - ratio
                performance[str(cell)]["investigate"] = ratio < 0.95
        def stage(stage_name):
            selected = [history[-1] for history in self.observations.values()
                        if history[-1]["identity"]["stage"] == stage_name]
            return [{"identity": row["identity"], "status": row["status"], "receipt": row["label"],
                     "receipt_directory": row["receipt_directory"]} for row in selected] or [{"status": "unmeasured"}]
        resources_path = self.path / "common-replay-resources.json"
        replay_resources = read_json(resources_path) if resources_path.exists() else None
        rejected |= bool(replay_resources and replay_resources["status"] == "fail")
        stages = {name: stage(name) for name in (
            "build-provenance", "golden", "native-replay", "independent-ieee-oracle",
            "reduction-contribution-trace", "independent-reduction-oracle", "prescreen",
            "initial-conversion-drift", "train", "equal-byte-memory", "independent-training-choice-trace",
            "drift", "calibration-sampling", "utility-arm", "performance")}
        has_calibrated = calibration is not None
        summary = dict(format="f32", status="rejected" if rejected else "bounded experiments" if has_calibrated else "unmeasured",
                       default="f64", platform=self.platform_gate(), calibration=calibration, held_out=held_out,
                       stages=stages, common_replay_resources=replay_resources,
                       unmeasured_held_out_horizons=[horizon for horizon in HORIZONS if str(horizon) not in held_out],
                       numeric_refusals=len(numeric),
                       refusals_or_incomplete=sum(row["status"] in ("refused", "incomplete") for row in records),
                       performance=performance, held_out_promoted=bool(held_out),
                       downstream_unmeasured=not all(str(horizon) in held_out for horizon in HORIZONS))
        write_json(self.path / "summary.json", summary)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--baseline", type=Path, required=True, help="pinned 3d1838c executable")
    parser.add_argument("--baseline-source", type=Path, help="pinned checkout if executable is archived elsewhere")
    parser.add_argument("--candidate-revision", help="expected committed runtime revision embedded in candidate")
    parser.add_argument("--executable", type=Path, required=True)
    parser.add_argument("--one-million", type=Path, required=True)
    parser.add_argument("--ten-million", type=Path, required=True)
    parser.add_argument("--model-directory", type=Path, required=True)
    parser.add_argument("--integer-evidence", type=Path, required=True)
    parser.add_argument("--platform-parity", type=Path)
    parser.add_argument("--phase", choices=("all", "baseline", "arithmetic", "pilot", "held-out", "sampling-analysis"), default="all")
    args = parser.parse_args()
    experiment = MixedPrecision(args.out.resolve(), args.executable.resolve(), args.baseline.resolve(),
        args.model_directory.resolve(), {STARTS[0]: args.one_million.resolve(), STARTS[1]: args.ten_million.resolve()},
        args.integer_evidence.resolve(), args.platform_parity.resolve() if args.platform_parity else None,
        args.baseline_source.resolve() if args.baseline_source else None, args.candidate_revision)
    try:
        experiment.run(args.phase)
    finally:
        experiment.verify_sources()
        experiment.summarize()


if __name__ == "__main__":
    main()
