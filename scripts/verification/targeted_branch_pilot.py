"""M19 matched-work pilot and independent whole-hand coverage evaluation."""
from __future__ import annotations

import argparse
from collections import Counter, defaultdict
from itertools import zip_longest
import json
import math
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time
import tomllib

from coverage_qualification import _lock_file, host_resources
from job_launcher import run_job
from paired_arena import publish, read
from paired_statistics import splitmix64
from persistence_memory_study import parse_command_json
import verify as v

ROOT = v.ROOT
VERSION = "m19-targeted-v1"
STRATA = ("limped", "single_raised", "multi_raised", "passive_check_down")
PHASE23_INPUTS_SHA256 = "88e9cbf187788dafb0afccbc60dda3f19a6c4706dc5e68ef86bd8ccc610a193f"
PHASE23_PROTOCOL_SHA256 = "c703a7189c44da9efd02f7ec9b1e8ff923968a580704abf0732dcab517e6a212"
ARMS = ("parent", "control", "treatment")
MAX_EPOCHS = 125
SECONDS = 120
GIB = 1 << 30
WRITES = 2 * GIB
FINAL_SECONDS = 12
RECEIPT_RESERVE = 1 << 20
MASK = (1 << 64) - 1
ELIGIBLE = {"exact", "unseen_history", "unseen_bucket"}


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def matches_work(control, treatment):
    return control > 0 and 100 * abs(control - treatment) <= control


def next_epoch(work, target, epochs, cap=MAX_EPOCHS):
    require(type(work) is int and work >= 0 and 0 <= epochs <= cap <= MAX_EPOCHS,
            "invalid work or epoch count")
    return epochs < cap and (target is None or work < target)


def gain(eligible, control, treatment):
    return None if eligible == 0 else (treatment - control) * 100.0 / eligible


def bootstrap(strata, replicates=10000):
    """Independent Python SplitMix64 draws, pooled ratio, paired whole hands."""
    require(len(strata) == 8 and all(len(s) == 256 for s in strata), "invalid strata")
    require(all(0 <= c <= n and 0 <= t <= n for s in strata for n, c, t in s),
            "impossible hand counts")
    point = gain(*map(sum, zip(*(hand for s in strata for hand in s))))
    if point is None:
        return None
    rng = splitmix64(190005)
    values = []
    for _ in range(replicates):
        n = c = t = 0
        for stratum in strata:
            bound = len(stratum)
            threshold = ((-bound) & MASK) % bound
            for _ in stratum:
                draw = next(rng)
                while draw < threshold:
                    draw = next(rng)
                en, co, tr = stratum[draw % bound]
                n += en
                c += co
                t += tr
        result = gain(n, c, t)
        if result is None:
            return None
        values.append(result)
    values.sort()

    def percentile(numerator):
        low, rem = divmod((len(values) - 1) * numerator, 40)
        return values[low] + rem / 40 * (values[low + 1] - values[low])

    return {"estimate_pp": point, "lower_pp": percentile(1), "upper_pp": percentile(39)}


def verdict(e):
    if not e["trigger_pass"]:
        return "defer_trigger"
    if not e["checks_pass"] or not e["equal_work"]:
        return "reject_checks"
    if (e["safety_groups"], e["safety_hands"]) != (256, 3072):
        return "defer_incomplete"
    interval = e["interval"]
    if interval is None:
        return "defer_incomplete"
    values = [*interval.values(), *e["nonpassive_gain_pp"], *e["street_gain_pp"], e["safety_upper"]]
    if any(value is None or not math.isfinite(value) for value in values):
        return "defer_incomplete"
    if interval["lower_pp"] > interval["upper_pp"]:
        return "defer_incomplete"
    if e["safety_upper"] < 0:
        return "reject_safety"
    if (interval["lower_pp"] <= 2 or min(e["nonpassive_gain_pp"]) <= 0
            or min(e["street_gain_pp"]) < 0):
        return "do_not_advance"
    return "recommend_confirmation"


def receipts(path):
    with path.open(encoding="utf-8") as file:
        for line in file:
            require(len(line) <= 16 << 20, "receipt line capacity")
            yield json.loads(line)


def classify(query):
    classification = query["receipt"]["classification"]
    kind = classification["category"]
    if kind == "unseen_history":
        missing = classification["first_missing_edge"] is not None
        require(missing != classification["missing_decision"], "ambiguous missing history")
        return "missing_edge" if missing else "missing_decision"
    require(kind in ELIGIBLE | {"forced"}, "invalid M19 coverage")
    return kind


def metrics(receipt_paths):
    """Align three policy receipt streams and preserve every hand boundary."""
    strata = [[] for _ in range(8)]
    grouped = defaultdict(Counter)
    distinct = {arm: set() for arm in ARMS}
    transitions = Counter()
    uniform = Counter()
    support = defaultdict(lambda: [0, 0.0, 0.0])
    policy_tv = defaultdict(lambda: [0, 0.0])
    exact_key_sets = {arm: set() for arm in ARMS}
    seen_deals = set()
    for batch in (1, 2):
        streams = [receipts(Path(receipt_paths[arm][batch - 1])) for arm in ARMS]
        bindings = [next(stream) for stream in streams]
        names = ("version", "batch", "protocol_sha256", "corpus_blake3", "selection_blake3", "binding")
        require(all(all(b[key] == bindings[0][key] for key in names) for b in bindings)
                and bindings[0]["version"] == VERSION and bindings[0]["batch"] == batch,
                "incompatible diagnostic binding")
        hand_count = 0
        for records in zip_longest(*streams):
            require(all(record is not None for record in records), "incomplete hand stream")
            parent, control, treatment = records
            stratum = STRATA[hand_count // 256] if hand_count < 1024 else None
            expected = (batch, stratum, hand_count % 256)
            hfields = ("batch", "stratum", "hand", "deal_blake3", "all_in", "early_termination",
                       "achieved", "actual_raise")
            require(tuple(parent[k] for k in hfields[:3]) == expected
                    and all(all(record[k] == parent[k] for k in hfields) for record in records),
                    "hand alignment mismatch")
            require(parent["deal_blake3"] not in seen_deals, "duplicate deal")
            seen_deals.add(parent["deal_blake3"])
            deep = [0, 0, 0]
            for queries in zip_longest(*(r["queries"] for r in records)):
                require(all(query is not None for query in queries), "missing paired query")
                rows = [q["receipt"]["classification"] for q in queries]
                row = rows[0]
                qfields = ("index", "query_digest", "semantic_key", "street", "seat", "stratum",
                           "pot_category", "bucket")
                require(all(all(r[k] == row[k] for k in qfields) for r in rows)
                        and len({q["selected"] for q in queries}) == 1
                        and all(q["receipt"]["actions"] == queries[0]["receipt"]["actions"] for q in queries),
                        "query, semantic key or layout mismatch")
                kinds = [classify(q) for q in queries]
                require(len(set(kind == "forced" for kind in kinds)) == 1, "forced decision mismatch")
                groups = ["pooled", f"batch:{batch}", f"street:{row['street']}",
                          f"seat:{row['seat']}", f"pot:{row['pot_category']}",
                          f"selected:{queries[0]['selected']}", f"stratum:{stratum}",
                          f"achieved:{parent['achieved']}", f"actual_raise:{parent['actual_raise']}"]
                if row["street"] >= 2:
                    groups += ["deep", f"deep:batch:{batch}", f"deep:seat:{row['seat']}",
                               f"deep:pot:{row['pot_category']}", f"deep:selected:{queries[0]['selected']}",
                               f"deep:achieved:{parent['achieved']}", f"deep:actual_raise:{parent['actual_raise']}"]
                    if stratum != STRATA[-1]:
                        groups += [f"deep:nonpassive:{batch}"]
                    if kinds[0] != "forced":
                        deep[0] += 1
                        deep[1] += kinds[1] == "exact"
                        deep[2] += kinds[2] == "exact"
                for arm, kind, query in zip(ARMS, kinds, queries):
                    for group in groups:
                        grouped[group][f"{arm}:{kind}"] += 1
                        if kind != "forced":
                            grouped[group][f"{arm}:eligible"] += 1
                    if row["semantic_key"]:
                        distinct[arm].add(row["semantic_key"])
                        if kind == "exact":
                            exact_key_sets[arm].add(row["semantic_key"])
                            uniform[arm] += query["uniform"]
                    if kind != "forced":
                        probabilities = query["probabilities"]
                        count, entropy, active = support[f"{arm}:{row['street']}"]
                        support[f"{arm}:{row['street']}"] = [
                            count + 1,
                            entropy - sum(p * math.log(p) for p in probabilities if p > 0),
                            active + sum(p > 0 for p in probabilities),
                        ]
                if kinds[0] != "forced":
                    for left, right in ((0, 1), (0, 2), (1, 2)):
                        lhs, rhs = queries[left]["probabilities"], queries[right]["probabilities"]
                        require(len(lhs) == len(rhs) and bool(lhs), "probability width mismatch")
                        key = f"{ARMS[right]}-{ARMS[left]}:street:{row['street']}"
                        count, total = policy_tv[key]
                        policy_tv[key] = [count + 1, total + sum(abs(a - b) for a, b in zip(lhs, rhs)) / 2]
                transitions[f"{kinds[1]}->{kinds[2]}"] += 1
                require(all(len(s) <= 500000 for s in distinct.values()), "distinct key capacity")
            strata[(batch - 1) * 4 + STRATA.index(stratum)].append(tuple(deep))
            hand_count += 1
        require(hand_count == 1024, "incomplete batch")
    summaries = {}
    for key, counts in grouped.items():
        n = counts["control:eligible"]
        require(all(counts[f"{arm}:eligible"] == n for arm in ARMS), "eligible denominator mismatch")
        c = counts["control:exact"]
        t = counts["treatment:exact"]
        p = counts["parent:exact"]
        summaries[key] = {"counts": dict(counts), "eligible": n,
                          "treatment_control_pp": gain(n, c, t),
                          "control_parent_pp": gain(n, p, c),
                          "treatment_parent_pp": gain(n, p, t)}
    exact_gains = sum(value for transition, value in transitions.items()
                      if transition.endswith("->exact") and not transition.startswith("exact->"))
    exact_losses = sum(value for transition, value in transitions.items()
                       if transition.startswith("exact->") and not transition.endswith("->exact"))
    return {"groups": summaries, "transitions": dict(transitions),
            "exact_gains": exact_gains, "exact_losses": exact_losses,
            "policy_total_variation_by_street": {key: {"count": count, "mean": total / count}
                                                for key, (count, total) in policy_tv.items()},
            "distinct": {arm: len(distinct[arm]) for arm in ARMS},
            "new_exact_keys": {arm: len(exact_key_sets[arm] - exact_key_sets["parent"]) for arm in ARMS[1:]},
            "lost_exact_keys": {arm: len(exact_key_sets["parent"] - exact_key_sets[arm]) for arm in ARMS[1:]},
            "uniform_exact_attempts": dict(uniform), "support_entropy_totals": dict(support),
            "strata": strata}


def read_trigger(path, selection, micro):
    selection = selection.resolve()
    receipt = read(path)
    require(receipt["schema"] == "targeted-branch-trigger-v1"
            and type(receipt["admitted"]) is bool, "trigger receipt binding")
    if micro:
        require(receipt.get("fixture_only") is True
                and receipt["selection_sha256"] == v.sha256(selection), "fixture trigger mismatch")
        return receipt["admitted"]
    from targeted_trigger import PROTOCOL, bind, validate_source
    protocol = read(PROTOCOL)
    frozen = protocol["selection"]
    require(receipt["selection_sha256"] == frozen["sha256"]
            and v.sha256(selection) == frozen["paths_sha256"], "frozen selection hash mismatch")
    identity = receipt["identity"]
    require(identity["protocol"] == bind(PROTOCOL)
            and identity["paths"] == bind(selection, frozen["paths_sha256"])
            and receipt["parent_logical_digest"] == protocol["parent"]["logical_digest"]
            and receipt["generation_manifests"] == protocol["parent"]["generations"], "trigger identity mismatch")
    for label, record in identity.items():
        # The audit executable may have been rebuilt during fixture verification.
        # Its identity is bound to the archived command receipt, while inputs
        # and protected release executables must still match their files.
        if label == "auditor":
            continue
        require(bind(Path(record["path"]), record["sha256"]) == record, "protected trigger input changed")
    for label, measurement in receipt["measurements"].items():
        require(measurement["executable"] == identity["auditor"], "auditor receipt identity mismatch")
        for record in (measurement["request"], measurement["measurement"], measurement["output"]):
            require(bind(Path(record["path"]), record["sha256"]) == record, "trigger measurement changed")
        require(read(Path(measurement["output"]["path"])) == receipt[label], "trigger report mismatch")
    ancestor = read(Path(identity["generation_80"]["path"]))
    paths = read(selection)
    require(len(paths) == len(set(paths)) == 32, "frozen selection count mismatch")
    for label in ("discovery", "parent"):
        counts = validate_source(receipt[label], protocol, protocol[label], paths, ancestor["namespace"])
        require(counts == receipt["counts"][label], "trigger status count mismatch")
    admitted = all(receipt["counts"][label]["represented_parent_absent_child"] == 32
                   for label in ("discovery", "parent"))
    require(admitted == receipt["admitted"], "inconsistent trigger admission")
    return admitted


def publish_checked(path, value):
    require(not path.exists(), f"duplicate publication {path}")
    publish(path, value)


def extent(path):
    return sum(file.stat().st_size for file in path.rglob("*") if file.is_file())


class ArmBudget:
    """One cumulative clock, application-write and authenticated command ledger."""
    def __init__(self, path, micro=False):
        self.path = path
        self.path.mkdir()
        self.start = time.monotonic()
        self.micro = micro
        self.writes = 0
        self.cpu = 0.0
        self.peak = 0
        self.commands = []

    def admit(self, reserve, finalization=False):
        require(self.writes + reserve + RECEIPT_RESERVE <= WRITES, "HOST_LIMIT write preflight")
        require(time.monotonic() - self.start + (0 if finalization else FINAL_SECONDS) < SECONDS,
                "HOST_LIMIT wall preflight")
        if not self.micro:
            resources = host_resources(self.path)
            require(resources["physical_available_bytes"] >= 3 * GIB, "HOST_LIMIT physical guard")
            require(shutil.disk_usage(self.path).free >= 50 * GIB + reserve, "HOST_LIMIT disk guard")

    def command(self, label, argv, cwd, reserve, finalization=False, final_reserve=0):
        self.admit(reserve + final_reserve, finalization)
        directory = self.path / label
        directory.mkdir()
        log = directory / "command.log"
        request = {"argv": [str(x) for x in argv], "cwd": str(cwd), "reserve_bytes": reserve,
                   "prior_write_bytes": self.writes, "final_reserve_bytes": final_reserve}
        publish_checked(directory / "request.json", request)
        started_writes = self.writes

        def guard(measured):
            require(measured["application_write_bytes"] is not None, "HOST_LIMIT missing live writes")
            require(started_writes + measured["application_write_bytes"] + RECEIPT_RESERVE + final_reserve <= WRITES,
                    "HOST_LIMIT live writes/finalization reserve")
            if not self.micro:
                self.admit(reserve, finalization)

        measured = run_job(request["argv"], cwd, os.environ.copy(), log, 48 * GIB,
                           deadline=self.start + SECONDS - (0 if finalization else FINAL_SECONDS),
                           sample_working_set=os.name == "nt",
                           resource_guard=guard if os.name == "nt" else None)
        io = measured["application_write_bytes"]
        # On an interrupted/failed measurement, the last Job snapshot may precede
        # termination. Conservatively charge the entire admitted reservation.
        fallback = reserve if io is None or measured["timed_out"] or measured["launch_error"] else 0
        self.writes += max(io or 0, fallback, log.stat().st_size)
        self.cpu += sum(measured.get(k) or 0 for k in ("job_user_cpu_seconds", "job_kernel_cpu_seconds"))
        self.peak = max(self.peak, measured.get("peak_job_memory_bytes") or 0)
        record = {"request_sha256": v.sha256(directory / "request.json"),
                  "log_sha256": v.sha256(log), "measurement": measured,
                  "cumulative_write_bytes": self.writes}
        publish_checked(directory / "measurement.json", record)
        self.writes += (directory / "measurement.json").stat().st_size + (directory / "request.json").stat().st_size
        self.commands.append({"directory": label, "sha256": v.sha256(directory / "measurement.json")})
        require(self.writes <= WRITES and (self.micro or measured["job_verified"] and io is not None),
                "HOST_LIMIT uncertified write or job accounting")
        require(not measured["timed_out"] and not (measured["launch_error"] and "HOST_LIMIT" in measured["launch_error"]),
                f"HOST_LIMIT {label} exhausted resource envelope; see {log}")
        require(measured["exit"] == 0 and not measured["launch_error"], f"{label} failed; see {log}")
        return parse_command_json(log.read_text(encoding="utf-8"))

    def copy_parent(self, parent, final_reserve):
        destination = self.path / "parent-copy"
        total = extent(parent)
        reserve = max((total * 6 + 4) // 5, 1 << 20)
        remaining = self.start + SECONDS - FINAL_SECONDS - time.monotonic()
        result = self.command("copy-parent", [sys.executable, Path(__file__).resolve(), "copy-parent",
                              "--source", parent, "--destination", destination,
                              "--binding", self.path.parent / "binding.json",
                              "--max-bytes", total, "--seconds", remaining],
                              ROOT, reserve, final_reserve=final_reserve)
        require(result["bytes"] == total and result["destination"] == str(destination)
                and result["inventory"] == read(self.path.parent / "binding.json")["parent_inventory"],
                "parent copy receipt mismatch")
        self.admit(final_reserve)
        return destination

    def summary(self):
        return {"elapsed_seconds": time.monotonic() - self.start, "application_write_bytes": self.writes,
                "cpu_seconds": self.cpu if os.name == "nt" else None,
                "peak_job_memory_bytes": self.peak if os.name == "nt" else None,
                "certified_host": os.name == "nt" and not self.micro, "commands": self.commands}


def verify_receipts(path, summary):
    cumulative = 0
    for command in summary["commands"]:
        directory = path / command["directory"]
        measured = directory / "measurement.json"
        require(v.sha256(measured) == command["sha256"], "measurement receipt changed")
        receipt = read(measured)
        require(receipt["request_sha256"] == v.sha256(directory / "request.json")
                and receipt["log_sha256"] == v.sha256(directory / "command.log"), "command receipt changed")
        request = read(directory / "request.json")
        measurement = receipt["measurement"]
        require(request["prior_write_bytes"] == cumulative
                and request["argv"] == measurement["argv"] and request["cwd"] == measurement["cwd"],
                "command measurement binding mismatch")
        io = measurement["application_write_bytes"]
        fallback = request["reserve_bytes"] if io is None or measurement.get("timed_out") or measurement.get("launch_error") else 0
        cumulative += max(io or 0, fallback, (directory / "command.log").stat().st_size)
        if command["directory"] == "copy-parent" and measurement["exit"] == 0:
            record = read(directory / "command.log")
            require(v.inventory(path / "parent-copy") == record["inventory"]
                    and extent(path / "parent-copy") == record["bytes"], "parent copy receipt mismatch")
        require(receipt["cumulative_write_bytes"] == cumulative, "write counter mismatch")
        cumulative += measured.stat().st_size + (directory / "request.json").stat().st_size
    require(summary["application_write_bytes"] == cumulative, "final write accounting mismatch")


def semantic(state):
    fields = ("next_pass", "logical_digest", "rows", "slots", "counters", "seat_passes",
              "learning_fingerprint", "targeted_work")
    return {key: state[key] for key in fields}


def run_arm(root, manifest, arm, target_work, micro):
    spec = manifest[arm]
    config = Path(spec["config"]).resolve()
    run = Path(spec["run"]).resolve()
    parent = Path(manifest["parent_run"]).resolve()
    require(not run.exists() and run != parent and parent not in run.parents, "nonisolated arm")
    cfg = tomllib.loads(config.read_text(encoding="utf-8"))
    activation = manifest["activation_pass"]
    epochs = manifest["epochs"]
    epoch_passes = cfg["training"]["epoch_passes"]
    require(0 < epochs <= MAX_EPOCHS and epochs * epoch_passes <= 12000, "invalid pass cap")
    if not micro:
        require(os.name == "nt" and activation == 1000032 and epochs == 125 and epoch_passes == 96
                and cfg["memory"]["environment_mib"] == 48 * 1024
                and cfg["memory"]["internal_mib"] == 40 * 1024
                and cfg["storage"]["min_free_gib"] == 50
                and cfg["storage"]["keep_generations"] == 2, "uncertified training profile")
    fork_path = Path(spec["fork"]).resolve()
    fork = read(fork_path)
    require(fork["activation_pass"] == activation and fork["treatment"] == (arm == "treatment"),
            "incorrect arm fork identity")
    budget = ArmBudget(root / arm, micro)
    trainer, arena = map(Path, (manifest["trainer"], manifest["arena"]))
    growth = (extent(parent) * 6 + 4) // 5
    final_reserve = max(growth * 2, 1 << 20)
    command_reserve = max(growth, 1 << 20)
    try:
        # Keep export/recovery capacity available before the first mutable call.
        budget.admit(command_reserve * 2 + final_reserve)
        copied_parent = budget.copy_parent(parent, command_reserve + final_reserve)
        state = budget.command("fork", [trainer, "resident", "--config", config, "--checkpoint",
                               "--import-run", copied_parent, "--until-pass", activation, "--targeted-fork", fork_path],
                               ROOT, command_reserve, final_reserve=final_reserve)
        require(state["next_pass"] == activation and state["logical_digest"] == fork["parent_logical_digest"]
                and state["targeted_work"]["evaluated_actions"] == 0, "fork did not preserve parent")
        # A single persistent training invocation preserves the periodic checkpoint schedule.
        budget.admit(command_reserve + final_reserve)
        argv = [trainer, "resume", "--run", run, "--additional-epochs", epochs]
        if target_work is not None:
            argv += ["--target-action-work", target_work]
        state = budget.command("train", argv, ROOT, command_reserve, final_reserve=final_reserve)
        work = state["targeted_work"]["evaluated_actions"]
        completed = (state["next_pass"] - activation) // epoch_passes
        require(0 < completed <= epochs and state["next_pass"] == activation + completed * epoch_passes
                and state["next_pass"] == state["last_durable_pass"], "invalid final boundary")
        require((target_work is None and completed == epochs)
                or (target_work is not None and (work >= target_work or completed == epochs)),
                "unexpected endpoint")
        restored = budget.command("restore", [trainer, "resume", "--run", run, "--additional-epochs", 0],
                                  ROOT, command_reserve, True)
        require(semantic(restored) == semantic(state), "zero-work restore changed state")
        source, blueprint = root / arm / "source.f32.bin", root / arm / "output.bp"
        exported = budget.command("source", [trainer, "export", "--run", run, "--policy", "current-v1",
                                                 "--encoding", "f32", "--output", source], ROOT, command_reserve, True)
        require(exported["next_pass"] == state["next_pass"], "export boundary mismatch")
        buckets = ",".join(str(n) for n in cfg["abstraction"]["buckets"])
        budget.command("blueprint", [arena, "export", "--source", source, "--encoding", "f32", "--buckets", buckets,
                                      "--variant", "R1", "--variant-fingerprint", state["learning_fingerprint"],
                                      "--generation", exported["recovery"]["identity"]["generation"],
                                      "--expected-source-digest", exported["policy_digest"], "--output", blueprint],
                       ROOT, command_reserve, True)
        audit = budget.command("audit", [arena, "audit", "--source", source, "--blueprint", blueprint],
                               ROOT, command_reserve, True)
        require(audit["rows"] == state["rows"] and audit["max_absolute_error"] == 0, "f32 audit mismatch")
        if cfg["storage"].get("export_blueprint") == "on-success":
            direct = run / "blueprints" / f"pass-{state['next_pass']:012d}.bp"
            parity = budget.command("direct-parity", [arena, "compare-policy", "--blueprint", blueprint,
                                                      "--reference", direct], ROOT, command_reserve, True)
            require(parity["equivalent"], "automatic f32 export parity")
        result = {"status": "ok", "work": work, "completed_epochs": completed, "state": state,
                  "blueprint": str(blueprint), "blueprint_sha256": v.sha256(blueprint),
                  "source_sha256": v.sha256(source), "resources": budget.summary()}
    except RuntimeError as err:
        result = {"status": "host_limit" if "HOST_LIMIT" in str(err) else "rejected",
                  "reason": str(err), "resources": budget.summary()}
    publish_checked(root / arm / "arm.json", result)
    verify_receipts(root / arm, result["resources"])
    return result


def pilot(args):
    manifest = read(args.manifest)
    root = args.out.resolve()
    root.mkdir(exist_ok=True, parents=True)
    with _lock_file(root / ".pilot.lock"):
        require(not (root / "pilot.json").exists(), "pilot already sealed")
        selection = Path(manifest["selection"])
        if not read_trigger(Path(manifest["trigger"]), selection, args.micro):
            publish_checked(root / "pilot.json", {"version": VERSION, "verdict": "defer_trigger",
                                                   "training_gain": None, "coverage_gain_pp": None})
            return
        require(args.micro or manifest.get("independent_reviews"), "missing independent admission reviews")
        if not args.micro:
            require(manifest.get("corpora"), "missing pretraining frozen corpus binding")
            corpus_binding = read(Path(manifest["corpora"]))
            require(corpus_binding["version"] == VERSION
                    and corpus_binding["deal_audit"]["distinct_m19_deals"] == 2048
                    and corpus_binding["deal_audit"]["collisions"] == 0,
                    "invalid pretraining corpus binding")
        parent = Path(manifest["parent_run"])
        protected = v.inventory(parent)
        bound_files = [Path(manifest[key]) for key in ("trainer", "arena", "selection", "trigger")]
        bound_files += [Path(manifest[arm][key]) for arm in ("control", "treatment") for key in ("config", "fork")]
        bound_files += [args.manifest]
        if not args.micro:
            bound_files.append(Path(manifest["corpora"]))
            bound_files.extend(Path(record["path"]) for record in corpus_binding["corpora"])
            bound_files.extend(Path(path) for path in manifest["independent_reviews"])
        file_hashes = {str(path.resolve()): v.sha256(path) for path in bound_files}
        publish_checked(root / "binding.json", {"version": VERSION, "manifest_sha256": v.sha256(args.manifest),
                         "trainer_sha256": v.sha256(Path(manifest["trainer"])),
                         "arena_sha256": v.sha256(Path(manifest["arena"])),
                         "parent_inventory": protected, "file_hashes": file_hashes,
                         "fixture": args.micro})
        control = run_arm(root, manifest, "control", None, args.micro)
        treatment = None
        if control["status"] == "ok":
            treatment = run_arm(root, manifest, "treatment", control["work"], args.micro)
        require(v.inventory(parent) == protected, "protected parent inventory changed")
        require(all(v.sha256(Path(path)) == digest for path, digest in file_hashes.items()),
                "bound pilot inputs changed")
        matched = bool(treatment and treatment["status"] == "ok"
                       and matches_work(control["work"], treatment["work"]))
        failure = next((record for record in (control, treatment) if record and record["status"] != "ok"), None)
        verdict_name = ("ready_for_coverage" if matched else "defer_unmatched_work" if failure is None
                        else "defer_host_limit" if failure["status"] == "host_limit" else "reject_integrity_or_execution")
        publish_checked(root / "pilot.json", {"version": VERSION, "fixture": args.micro,
                        "binding_sha256": v.sha256(root / "binding.json"),
                        "control_sha256": v.sha256(root / "control/arm.json"),
                        "treatment_sha256": v.sha256(root / "treatment/arm.json") if treatment else None,
                        "control_status": control["status"], "treatment_status": treatment and treatment["status"],
                        "equal_work": matched,
                        "verdict": verdict_name, "reason": failure and failure["reason"]})


def measured_command(out, label, argv, cap=512 << 20):
    directory = out / label
    directory.mkdir()
    log = directory / "result.json"
    command = [str(x) for x in argv]
    publish_checked(directory / "request.json", {"argv": command, "cwd": str(ROOT)})
    measured = run_job(command, ROOT, dict(os.environ, PYTHONDONTWRITEBYTECODE="1"), log, cap,
                       sample_working_set=os.name == "nt")
    publish_checked(directory / "measurement.json", measured)
    require(measured["exit"] == 0 and not measured["launch_error"]
            and (os.name != "nt" or measured["job_verified"]), f"measurement failed: {directory}")
    publish_checked(directory / "receipt.json", {
        "request_sha256": v.sha256(directory / "request.json"), "measurement_sha256": v.sha256(directory / "measurement.json"),
        "result_sha256": v.sha256(log)})
    return read(log)


def freeze_corpus(args):
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=False)
    arena, rules = args.arena.resolve(), args.rules.resolve()
    corpora = [out / f"batch-{batch}.jsonl" for batch in (1, 2)]
    generated = [measured_command(out, f"generate-{batch}", [arena, "targeted-corpus", "--rules", rules,
                                                           "--batch", batch, "--output", corpus])
                 for batch, corpus in enumerate(corpora, 1)]
    audit = measured_command(out, "deal-audit", [arena, "targeted-deal-audit", "--corpus1", corpora[0],
                                                 "--corpus2", corpora[1], "--frozen-prior"])
    require(audit["distinct_m19_deals"] == 2048 and audit["collisions"] == 0
            and audit["prior_deals_scanned"] >= 10042368, "incomplete frozen deal audit")
    publish_checked(out / "binding.json", {"version": VERSION, "arena_sha256": v.sha256(arena),
                    "rules_sha256": v.sha256(rules), "corpora": [
                        {"path": str(path), "sha256": v.sha256(path), "identity": identity}
                        for path, identity in zip(corpora, generated)], "deal_audit": audit})


def seal_trigger(args):
    from targeted_trigger import PROTOCOL
    protocol = read(PROTOCOL)
    selection = ROOT / protocol["selection"]["paths"]
    admitted = read_trigger(args.trigger, selection, False)
    require(not admitted, "trigger passed; a reviewed pilot manifest is required")
    publish_checked(args.output, {"version": VERSION, "verdict": "defer_trigger",
                                 "trigger_sha256": v.sha256(args.trigger),
                                 "training_gain": None, "coverage_gain_pp": None})


def compare_report(report, evidence, output, statistics_input):
    strata = report.pop("strata")
    interval = bootstrap(strata)
    evidence = dict(evidence)
    evidence.update(interval=interval,
                    nonpassive_gain_pp=[report["groups"].get(f"deep:nonpassive:{batch}", {}).get("treatment_control_pp")
                                        for batch in (1, 2)],
                    street_gain_pp=[report["groups"].get(f"street:{street}", {}).get("treatment_control_pp")
                                    for street in (2, 3)])
    report.update(evidence=evidence, verdict=verdict(evidence))
    publish_checked(statistics_input, {"strata": [
        [{"eligible": n, "control_exact": c, "treatment_exact": t} for n, c, t in s] for s in strata],
        "evidence": evidence})
    publish_checked(output, report)
    return report


def compare(args):
    # Independent statistical replay alone cannot authorize an actual recommendation.
    evidence = {"trigger_pass": False, "checks_pass": False, "equal_work": False,
                "safety_groups": 0, "safety_hands": 0, "safety_upper": None}
    compare_report(metrics(read(args.receipts)), evidence, args.output, args.statistics_input)


def common_deals(manifest, arms):
    sequences = {}
    raw = {}
    for arm in ("control", "treatment"):
        run = Path(manifest[arm]["run"])
        state = arms[arm]["state"]
        generation = state["checkpoint"]["identity"]["generation"]
        header = run / "checkpoints" / f"gen-{generation:06d}/manifest.json"
        blob = read(header)["trainer"]["targeted_blob"]
        sidecar = run / f"targeted-state-{blob['digest']}.json"
        identity = parse_command_json(subprocess.check_output([manifest["trainer"], "evidence", "digest",
                                                               "--file", str(sidecar)], cwd=ROOT, text=True))
        require(identity["blake3"] == blob["digest"] and identity["bytes"] == blob["bytes"],
                "chance receipt sidecar mismatch")
        payload = read(sidecar)
        activation = payload["identity"]["activation_pass"]
        sequence = payload["deal_digests"]
        require(activation == manifest["activation_pass"] and len(sequence) == state["next_pass"] - activation
                and all(len(digest) == 64 for digest in sequence), "deal receipt boundary")
        if payload["identity"]["domain"] == "m19-targeted-micro-fixture-v1":
            observed = []
            for path in sorted((run / "diagnostics").glob("pass-*.json")):
                report = read(path)["report"]
                require(report["first_pass"] == activation + len(observed), "noncanonical epoch deal order")
                observed.extend(report["deal_digests"])
            require(observed == sequence, "durable deal receipt differs from epoch observations")
        sequences[arm] = sequence
        raw[arm] = {"sidecar": str(sidecar), "sha256": v.sha256(sidecar), "digests": sequence}
    shared = min(map(len, sequences.values()))
    require(shared > 0 and sequences["control"][:shared] == sequences["treatment"][:shared],
            "common absolute pass-ID deals differ")
    return {"activation_pass": manifest["activation_pass"], "shared_passes": shared, "equal": True, "arms": raw}


def verify_pilot(root, manifest_path):
    sealed = read(root / "pilot.json")
    binding = read(root / "binding.json")
    require(sealed["binding_sha256"] == v.sha256(root / "binding.json")
            and binding["manifest_sha256"] == v.sha256(manifest_path)
            and all(v.sha256(Path(path)) == digest for path, digest in binding["file_hashes"].items()),
            "pilot binding mismatch")
    manifest = read(manifest_path)
    require(v.inventory(Path(manifest["parent_run"])) == binding["parent_inventory"], "parent changed")
    micro = sealed["fixture"]
    require(read_trigger(Path(manifest["trigger"]), Path(manifest["selection"]), micro), "trigger failed")
    arms = {}
    for arm in ("control", "treatment"):
        path = root / arm / "arm.json"
        require(v.sha256(path) == sealed[f"{arm}_sha256"], "arm receipt changed")
        record = read(path)
        require(record["status"] == "ok" and v.sha256(Path(record["blueprint"])) == record["blueprint_sha256"]
                and v.sha256(root / arm / "source.f32.bin") == record["source_sha256"], "arm export mismatch")
        verify_receipts(root / arm, record["resources"])
        train = parse_command_json((root / arm / "train/command.log").read_text(encoding="utf-8"))
        restore = parse_command_json((root / arm / "restore/command.log").read_text(encoding="utf-8"))
        audit = parse_command_json((root / arm / "audit/command.log").read_text(encoding="utf-8"))
        require(train == record["state"] and semantic(train) == semantic(restore)
                and train["targeted_work"]["evaluated_actions"] == record["work"]
                and audit["rows"] == train["rows"] and audit["max_absolute_error"] == 0,
                "arm state/recovery/export evidence mismatch")
        require(record["resources"]["elapsed_seconds"] <= SECONDS
                and record["resources"]["application_write_bytes"] <= WRITES, "arm budget exceeded")
        if not micro:
            require(record["resources"]["certified_host"], "uncertified training arm")
        arms[arm] = record
    require(matches_work(arms["control"]["work"], arms["treatment"]["work"])
            and sealed["equal_work"], "unmatched work")
    common_deals(manifest, arms)
    return manifest, micro, arms


def safety_screen(out, manifest, micro, arms, arena, rules, model, prior_inputs):
    from paired_statistics import load_group_utilities, verify
    phase23_protocol = ROOT / "docs/decisions/paired-arena-v1.json"
    require(v.sha256(phase23_protocol) == PHASE23_PROTOCOL_SHA256, "Phase23 protocol changed")
    phase23 = read(phase23_protocol)
    study = next(item for item in phase23["studies"] if item["id"] == "primary-pilot").copy()
    study.update(id="m19-targeted-v1-safety", candidate="m19-treatment", incumbent="m19-control",
                 groups=256, deck_seed=190003, strategy_seed=190004, bootstrap_seed=190005)
    if micro:
        study.update(profile="micro", opponents=["micro-parent"] * 5)
        inputs = {"version": "paired-arena-inputs-v1", "rules": str(rules), "corpus": str(rules), "policies": {}}
    else:
        require(prior_inputs is not None and v.sha256(prior_inputs) == PHASE23_INPUTS_SHA256,
                "frozen Phase23 input identity mismatch")
        inputs = read(prior_inputs)
        inputs["policies"] = {name: inputs["policies"][name] for name in study["opponents"]}
    for arm in ("control", "treatment", "parent"):
        if arm == "parent" and not micro:
            continue
        blueprint = Path(manifest["parent_blueprint"] if arm == "parent" else arms[arm]["blueprint"])
        info = measured_command(out, f"safety-inspect-{arm}", [arena, "inspect", "--blueprint", blueprint])
        label = "micro-parent" if arm == "parent" else f"m19-{arm}"
        inputs["policies"][label] = {"path": str(blueprint.resolve()), "digest": info["digest"],
                                      "model": str(model), "metadata": info["metadata"]}
    protocol_file, inputs_file = out / "safety-protocol.json", out / "safety-inputs.json"
    publish_checked(protocol_file, {"version": "paired-arena-v1", "studies": [study]})
    publish_checked(inputs_file, inputs)
    directory = out / "safety-groups"
    directory.mkdir()
    args = ["--protocol", protocol_file, "--inputs", inputs_file, "--study", study["id"], "--out", directory]
    measured_command(out, "safety-execute", [arena, "paired-execute", *args])
    analysis = measured_command(out, "safety-analyze", [arena, "paired-analyze", *args])
    stats = analysis["statistics"]
    groups = load_group_utilities(directory / "groups", analysis["study_hash"], 1)
    require(len(groups) == 256 and stats["groups"] == 256 and stats["hands"] == 3072,
            "incomplete Phase23 safety groups")
    mean, lower, upper = verify(groups, stats)
    publish_checked(out / "safety-verification.json", {"group_count": len(groups), "hands": 3072,
                    "mean": str(mean), "lower": str(lower), "upper": str(upper),
                    "group_inventory": v.inventory(directory / "groups")})
    return stats


def evaluate(args):
    manifest, micro, arms = verify_pilot(args.pilot.resolve(), args.manifest.resolve())
    root = args.out.resolve()
    root.mkdir(exist_ok=False, parents=True)
    publish_checked(root / "common-deals.json", common_deals(manifest, arms))
    if not micro:
        require(args.corpora.resolve() == Path(manifest["corpora"]).resolve(), "evaluation corpus was not frozen before training")
    corpus = read(args.corpora)
    for label in ("generate-1", "generate-2", "deal-audit"):
        directory = args.corpora.parent / label
        receipt = read(directory / "receipt.json")
        for file in ("request", "measurement", "result"):
            require(v.sha256(directory / f"{file}.json") == receipt[f"{file}_sha256"],
                    "immutable corpus receipt mismatch")
    require(read(args.corpora.parent / "deal-audit/result.json") == corpus["deal_audit"]
            and corpus["deal_audit"]["prior_deals_scanned"] >= 10042368
            and corpus["deal_audit"]["phase23_group_deals_scanned"] > 0
            and corpus["deal_audit"]["m19_safety_group_deals_scanned"] == 256
            and len(corpus["corpora"]) == 2, "incomplete disjointness evidence")
    require(corpus["version"] == VERSION and corpus["deal_audit"]["distinct_m19_deals"] == 2048
            and corpus["deal_audit"]["collisions"] == 0, "invalid corpus binding")
    arena, model = Path(manifest["arena"]), Path(manifest["model"])
    rules = ROOT / "configs/rules/sixmax-v1.toml"
    require(corpus["rules_sha256"] == v.sha256(rules), "rules binding mismatch")
    protocol_digest = v.sha256(ROOT / "docs/decisions/targeted-branch-v1.json")
    paths = {arm: [] for arm in ARMS}
    for arm in ARMS:
        blueprint = Path(manifest["parent_blueprint"] if arm == "parent" else arms[arm]["blueprint"])
        for batch, record in enumerate(corpus["corpora"], 1):
            source = Path(record["path"])
            require(v.sha256(source) == record["sha256"]
                    and read(args.corpora.parent / f"generate-{batch}/result.json") == record["identity"]
                    and record["identity"]["batch"] == batch and record["identity"]["hands"] == 1024,
                    "corpus identity changed")
            output = root / f"{arm}-{batch}.jsonl"
            receipt = measured_command(root, f"diagnostic-{arm}-{batch}", [
                arena, "targeted-diagnostics", "--rules", rules, "--model", model, "--blueprint", blueprint,
                "--batch", batch, "--corpus", source, "--selection", manifest["selection"],
                "--protocol-sha256", protocol_digest, "--output", output])
            require(receipt["corpus_blake3"] == record["identity"]["corpus_blake3"]
                    and receipt["hands"] == 1024, "incomplete diagnostic replay")
            paths[arm].append(str(output))
    stats = safety_screen(root, manifest, micro, arms, arena, rules, model, args.safety_inputs)
    evidence = {"trigger_pass": not micro, "checks_pass": not micro, "equal_work": True,
                "safety_groups": stats["groups"], "safety_hands": stats["hands"],
                "safety_upper": stats["upper_bb_per_hand"]}
    report = metrics(paths)
    for arm in ("control", "treatment"):
        gain_pp = report["groups"]["deep"][f"{arm}_parent_pp"]
        resources = arms[arm]["resources"]
        report.setdefault("work_efficiency", {})[arm] = {
            "gain_pp_per_million_actions": None if gain_pp is None else gain_pp * 1e6 / arms[arm]["work"],
            "gain_pp_per_cpu_hour": None if gain_pp is None or not resources["cpu_seconds"]
            else gain_pp * 3600 / resources["cpu_seconds"],
            "new_rows": arms[arm]["state"]["targeted_work"]["new_rows"], "resources": resources}
    from targeted_branch_telemetry import report_arm
    provenance = {}
    for arm in ("control", "treatment"):
        provenance[arm] = report_arm(Path(manifest[arm]["run"]), args.pilot / arm, Path(manifest["trainer"]))
        publish_checked(root / f"{arm}-telemetry.json", provenance[arm])
    report["telemetry_quality"] = {arm: record["exported_provenance"] for arm, record in provenance.items()}
    report["fixture_positive"] = provenance["treatment"]["positive_fixture"] if micro else None
    if micro:
        require(report["fixture_positive"], "micro treatment did not prove sampled entry and exact new committed row")
    report["fixture_only"] = micro
    report["incremental_peak_job_memory_bytes"] = (arms["treatment"]["resources"]["peak_job_memory_bytes"]
        - arms["control"]["resources"]["peak_job_memory_bytes"]) if os.name == "nt" else None
    report = compare_report(report, evidence, root / "coverage-report.json", root / "statistics-input.json")
    rust = measured_command(root, "statistics", [arena, "targeted-statistics", "--input", root / "statistics-input.json"])
    require(rust["verdict"] == report["verdict"]
            and all(math.isclose(rust["interval"][field], report["evidence"]["interval"][field], abs_tol=1e-12)
                    for field in ("estimate_pp", "lower_pp", "upper_pp")), "independent M19 bootstrap mismatch")
    publish_checked(root / "evaluation-binding.json", {"pilot_sha256": v.sha256(args.pilot / "pilot.json"),
                    "corpus_binding_sha256": v.sha256(args.corpora), "coverage_sha256": v.sha256(root / "coverage-report.json"),
                    "receipt_files": {p: v.sha256(Path(p)) for files in paths.values() for p in files},
                    "safety_sha256": v.sha256(root / "safety-verification.json")})


def copy_parent_command(args):
    """Bounded child workload; its Job tracks writes/CPU, including aborted copies."""
    source, destination = args.source.resolve(), args.destination.resolve()
    require(source.is_dir() and not destination.exists() and source not in destination.parents,
            "invalid isolated copy")
    expected = read(args.binding)["parent_inventory"]
    deadline = time.monotonic() + args.seconds
    total = 0

    def copy_file(src, dst):
        nonlocal total
        with open(src, "rb") as reader, open(dst, "xb") as writer:
            while block := reader.read(1 << 20):
                require(time.monotonic() < deadline and total + len(block) <= args.max_bytes,
                        "HOST_LIMIT copy envelope")
                writer.write(block)
                total += len(block)
        return dst

    shutil.copytree(source, destination, copy_function=copy_file)
    require(total == args.max_bytes and v.inventory(destination) == expected
            and time.monotonic() < deadline, "parent copy verification or deadline failed")
    print(json.dumps({"bytes": total, "destination": str(destination), "inventory": expected}))


def prepare_micro(args):
    """Build a reproducible isolated R1 parent and freeze an exact absent edge."""
    root = args.out.resolve()
    root.mkdir(exist_ok=False, parents=True)
    model = root / "model"
    shutil.copytree(args.model.resolve().parent, model)
    model = model / args.model.name
    executables = root / "executables"
    executables.mkdir()
    trainer = Path(shutil.copy2(args.trainer.resolve(), executables))
    arena = Path(shutil.copy2(args.arena.resolve(), executables))
    rules = ROOT / "configs/rules/sixmax-v1.toml"
    template = (ROOT / "configs/micro-r1-96.toml").read_text(encoding="utf-8").replace("schema = 1", "schema = 2")
    template += '\nsave_policy = "periodic"\nexport_blueprint = "none"\ncheckpoint_codec = "uncompressed"\n'

    def config_for(arm):
        directory = root / arm
        config = directory / "configs/micro.toml"
        config.parent.mkdir(parents=True)
        (config.parent / "rules").mkdir()
        shutil.copyfile(rules, config.parent / "rules/sixmax-v1.toml")
        contents = template.replace('artifact = "../data/cards/micro/manifest.json"',
                                    f'artifact = {json.dumps(model.as_posix())}')
        if arm != "parent":
            contents = contents.replace('export_blueprint = "none"', 'export_blueprint = "on-success"')
        config.write_text(contents, encoding="utf-8")
        return config, directory / "runs/micro-r1-96-seed17"

    def cmd(label, argv):
        log = root / f"{label}.log"
        result = subprocess.run([str(x) for x in argv], cwd=ROOT, capture_output=True, check=False)
        log.write_bytes(result.stdout + result.stderr)
        require(result.returncode == 0, f"{label} failure: {log}")
        return parse_command_json(result.stdout.decode("utf-8"))

    if args.reuse_parent:
        prior = read(args.reuse_parent)
        parent, blueprint = Path(prior["parent_run"]), Path(prior["parent_blueprint"])
        state = json.JSONDecoder().raw_decode((args.reuse_parent.parent / "parent-train.log").read_text(encoding="utf-8").lstrip())[0]
        exported = json.JSONDecoder().raw_decode((args.reuse_parent.parent / "parent-export.log").read_text(encoding="utf-8").lstrip())[0]
        require(state["next_pass"] == 96 and exported["next_pass"] == 96, "incorrect fixture parent")
    else:
        config, parent = config_for("parent")
        state = cmd("parent-train", [trainer, "resident", "--config", config, "--checkpoint", "--until-pass", 96])
        source, blueprint = root / "parent.f32.bin", root / "parent.bp"
        exported = cmd("parent-export", [trainer, "export", "--run", parent, "--output", source])
        cmd("parent-blueprint", [arena, "export", "--source", source, "--encoding", "f32",
                                 "--buckets", "4,4,4", "--variant", "R1",
                                 "--variant-fingerprint", state["learning_fingerprint"],
                                 "--generation", exported["recovery"]["identity"]["generation"],
                                 "--expected-source-digest", exported["policy_digest"], "--output", blueprint])
    # The explicit path can come from the trainer recovery fixture.
    selection_path = args.path or "0001000100000003"
    selected = root / "selection.json"
    publish(selected, [selection_path])
    # The checkpoint activation independently verifies represented-parent/absent-child
    # for the single fixture branch. The actual study still requires all 32.
    decoded = []
    for i in range(0, len(selection_path), 4):
        tag, value = bytes.fromhex(selection_path[i:i + 4])
        decoded.append({"ActionOrdinal": value} if tag == 0 else {"Street": ("preflop", "flop", "turn", "river")[value]})
    paths_file = root / "paths.json"
    paths_file.write_text(json.dumps([decoded], separators=(",", ":")), encoding="utf-8")
    selection_digest = cmd("selection-digest", [trainer, "evidence", "digest", "--file", paths_file])["blake3"]
    current = exported["recovery"]["identity"]
    trigger = root / "fixture-trigger.json"
    publish(trigger, {"schema": "targeted-branch-trigger-v1", "admitted": True,
                      "selection_sha256": v.sha256(selected), "fixture_only": True})
    manifest = {"parent_run": str(parent), "activation_pass": 96, "epochs": 2,
                "trainer": str(trainer), "arena": str(arena), "trigger": str(trigger),
                "selection": str(selected), "parent_blueprint": str(blueprint), "model": str(model)}
    for arm in ("control", "treatment"):
        config, run = config_for(arm)
        fork = root / f"{arm}-fork.json"
        publish(fork, {"domain": "m19-targeted-micro-fixture-v1", "activation_pass": 96,
                       "parent_logical_digest": state["logical_digest"],
                       "parent_manifest_digest": current["manifest_digest"], "predecessor_manifest_digest": None,
                       "selection_digest": selection_digest, "paths": [decoded], "treatment": arm == "treatment"})
        manifest[arm] = {"config": str(config), "run": str(run), "fork": str(fork)}
    publish(root / "manifest.json", manifest)
    print(f"micro selection: {selection_path}")


def micro_search(args):
    """Fixed fixture candidate order only; stop at first matched admitted pair."""
    args.out.mkdir(exist_ok=False, parents=True)
    results = []
    from targeted_branch_telemetry import report_arm
    for index, path in enumerate(("0000000300010001", "0001000000030001", "0002000000010003",
                                  "0002000000020002", "0002000100030001",
                                  "00000001000000020003", "00000001000200020002"), 1):
        inputs = args.out / f"candidate-{index}"
        prepare_micro(argparse.Namespace(out=inputs, trainer=args.trainer, arena=args.arena,
                                         model=args.model, reuse_parent=args.reuse_parent, path=path))
        measured = args.out / f"trial-{index}"
        pilot(argparse.Namespace(out=measured, manifest=inputs / "manifest.json", micro=True))
        record = read(measured / "pilot.json")
        results.append({"path": path, "receipt": str(measured / "pilot.json"), "result": record})
        if record["equal_work"]:
            manifest = read(inputs / "manifest.json")
            reports = {}
            for arm in ("control", "treatment"):
                reports[arm] = report_arm(Path(manifest[arm]["run"]), measured / arm, Path(manifest["trainer"]))
                publish_checked(measured / f"{arm}-telemetry.json", reports[arm])
            results[-1]["positive_fixture"] = reports["treatment"]["positive_fixture"]
            if reports["treatment"]["positive_fixture"]:
                break
    publish_checked(args.out / "search.json", {"fixture_only": True,
                    "rule": "first candidate in fixed list with matched work and independently reconciled selected nonzero contribution and exact exported new row",
                    "results": results})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    run = sub.add_parser("run")
    run.add_argument("--manifest", type=Path, required=True)
    run.add_argument("--out", type=Path, required=True)
    run.add_argument("--micro", action="store_true")
    copy = sub.add_parser("copy-parent")
    copy.add_argument("--source", type=Path, required=True)
    copy.add_argument("--destination", type=Path, required=True)
    copy.add_argument("--binding", type=Path, required=True)
    copy.add_argument("--max-bytes", type=int, required=True)
    copy.add_argument("--seconds", type=float, required=True)
    prepare = sub.add_parser("prepare-micro")
    prepare.add_argument("--out", type=Path, required=True)
    prepare.add_argument("--trainer", type=Path, required=True)
    prepare.add_argument("--arena", type=Path, required=True)
    prepare.add_argument("--model", type=Path, required=True)
    prepare.add_argument("--path")
    prepare.add_argument("--reuse-parent", type=Path)
    search = sub.add_parser("micro-search")
    search.add_argument("--out", type=Path, required=True)
    search.add_argument("--trainer", type=Path, required=True)
    search.add_argument("--arena", type=Path, required=True)
    search.add_argument("--model", type=Path, required=True)
    search.add_argument("--reuse-parent", type=Path, required=True)
    freeze = sub.add_parser("freeze-corpus")
    freeze.add_argument("--out", type=Path, required=True)
    freeze.add_argument("--arena", type=Path, required=True)
    freeze.add_argument("--rules", type=Path, required=True)
    seal = sub.add_parser("seal-trigger")
    seal.add_argument("--trigger", type=Path, required=True)
    seal.add_argument("--output", type=Path, required=True)
    score = sub.add_parser("compare")
    score.add_argument("--receipts", type=Path, required=True)
    score.add_argument("--output", type=Path, required=True)
    score.add_argument("--statistics-input", type=Path, required=True)
    evaluate_parser = sub.add_parser("evaluate")
    evaluate_parser.add_argument("--pilot", type=Path, required=True)
    evaluate_parser.add_argument("--manifest", type=Path, required=True)
    evaluate_parser.add_argument("--corpora", type=Path, required=True)
    evaluate_parser.add_argument("--out", type=Path, required=True)
    evaluate_parser.add_argument("--safety-inputs", type=Path)
    args = parser.parse_args()
    {"run": pilot, "compare": compare, "prepare-micro": prepare_micro,
     "micro-search": micro_search, "freeze-corpus": freeze_corpus,
     "seal-trigger": seal_trigger, "evaluate": evaluate, "copy-parent": copy_parent_command}[args.command](args)


if __name__ == "__main__":
    main()
