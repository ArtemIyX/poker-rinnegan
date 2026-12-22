"""Independently reconcile M19 durable telemetry, provenance and exact export receipts."""
from __future__ import annotations

import argparse
import hashlib
import json
import math
from pathlib import Path
import re
import struct
import subprocess

from persistence_memory_study import parse_command_json

SEATS = ("BTN", "SB", "BB", "UTG", "HJ", "CO")
STREETS = ("preflop", "flop", "turn", "river")
CONTRACT = b"current-v1/f32-le/exact-public-path-v1/BTN-SB-BB-UTG-HJ-CO/uniform-unseen-v1"
TARGETED_CONTRACT = "targeted-prefix-v1/alpha-0.20/depth-8/high53-grid/rinnegan-stream-v1/adjacent-pair-v1"
MAX_WEIGHT = 1.25 ** 8
WEIGHT_LIMIT = MAX_WEIGHT * (1 + 16 * 2 ** -52)
GRID = 1 << 53
PREFIX_FIELDS = ("reach", "opponent_opportunities", "zero_support", "desired_opportunities",
                 "desired_zero_support", "target_enumerations", "forced", "sampled_entries", "child_entries")
OUTCOME_FIELDS = ("target_decisions", "emitted_deltas", "nonzero_contributions")
COMMITTED_FIELDS = ("contributions", "nonzero_contributions", "reduced_rows", "new_rows")


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def read(path):
    return json.loads(path.read_bytes())


def blake3_file(trainer, path):
    result = subprocess.run([str(trainer), "evidence", "digest", "--file", str(path)],
                            check=True, stdout=subprocess.PIPE, timeout=60)
    receipt = json.loads(result.stdout)
    require(re.fullmatch(r"[a-f0-9]{64}", receipt["blake3"]), "BLAKE3 receipt")
    return receipt["blake3"]


def natural(n):
    return type(n) is int and 0 <= n < (1 << 64)


def path_tokens(path):
    encoded = []
    for edge in path:
        require(type(edge) is dict and len(edge) == 1, "invalid path token")
        if "ActionOrdinal" in edge:
            ordinal = edge["ActionOrdinal"]
            require(natural(ordinal) and ordinal < 5, "invalid action ordinal")
            encoded.append((0, ordinal))
        else:
            require(edge.get("Street") in STREETS[1:], "invalid street token")
            encoded.append((1, STREETS.index(edge["Street"])))
    require(len(encoded) <= 244, "path depth")
    return tuple(encoded)


def actions_bytes(actions):
    require(2 <= len(actions) <= 5, "provenance action width")
    result = bytearray()
    for action in actions:
        if isinstance(action, str):
            require(action in ("fold", "check", "call"), "provenance action tag")
            tag, amount = ("fold", "check", "call").index(action), 0
        else:
            require(type(action) is dict and set(action) == {"raise_to"}
                    and natural(action["raise_to"]) and 1 <= action["raise_to"] <= 10000,
                    "provenance raise total")
            tag, amount = 3, action["raise_to"]
        token = struct.pack("<BQ", tag, amount)
        require(not any(result[i:i+9] == token for i in range(0, len(result), 9)),
                "duplicate provenance action")
        result.extend(token)
    return bytes(result)


def key_tuple(key):
    require(key["street"] in STREETS and key["actor"] in SEATS
            and natural(key["bucket"]) and key["bucket"] <= 65535, "invalid semantic key")
    return path_tokens(key["path"]), STREETS.index(key["street"]), SEATS.index(key["actor"]), key["bucket"]


def prefixes(paths):
    """Rebuild insertion-order trie node identities independently."""
    nodes = {(): 0}
    branch_nodes = []
    for path in paths:
        require(path and path[-1][0] == 0, "selection must end in action")
        current = [0]
        for depth in range(1, len(path) + 1):
            prefix = path[:depth]
            if prefix not in nodes:
                nodes[prefix] = len(nodes)
            current.append(nodes[prefix])
        branch_nodes.append(current)
    return nodes, branch_nodes


def grid(fields, rows, label):
    require(len(rows) == 6 and all(len(row) == 4 for row in rows), label + " shape")
    require(all(set(counter) == set(fields) and all(natural(n) for n in counter.values())
                for row in rows for counter in row), label + " counts")


def counters_total(fields, records):
    total = dict.fromkeys(fields, 0)
    for row in records:
        for name in fields:
            total[name] += row[name]
    return total


def empty_grid():
    return [[0] * 4 for _ in SEATS]


def weight_report(weight):
    n, total, squared, maximum = (weight[k] for k in ("count", "sum", "sum_squared", "maximum"))
    hist = weight["histogram"]
    require(natural(n) and len(hist) == 32 and all(natural(v) for v in hist)
            and sum(hist) == n, "weight histogram count")
    require(all(type(v) in (float, int) and math.isfinite(v) and v >= 0
                for v in (total, squared, maximum)) and maximum <= WEIGHT_LIMIT,
            "weight moment or bound")
    if n == 0:
        require(total == squared == maximum == 0, "nonempty weight moments")
        return {"count": 0, "mean": None, "variance": None, "effective_sample_size": None,
                "maximum": None, "quantile_bounds": None, "histogram": hist}
    highest_bin = max(i for i, count in enumerate(hist) if count)
    require(highest_bin * MAX_WEIGHT / 32 <= maximum <=
            ((highest_bin + 1) * MAX_WEIGHT / 32 if highest_bin < 31 else WEIGHT_LIMIT),
            "weight histogram maximum")
    tolerance = 1e-10 * max(1, n)
    require(0 < maximum and 0 < total and 0 < squared
            and total <= n * maximum + tolerance
            and squared <= maximum * total + tolerance
            and total * total <= n * squared + tolerance * n,
            "inconsistent weight moments")

    def interval(rank):
        cumulative = 0
        for index, count in enumerate(hist):
            cumulative += count
            if rank < cumulative:
                return index * MAX_WEIGHT / 32, min(maximum, (index + 1) * MAX_WEIGHT / 32
                                                     if index < 31 else WEIGHT_LIMIT)
        raise RuntimeError("missing weight rank")

    def quantile(p):
        if total == squared == n and maximum == 1:
            return [1.0, 1.0]
        rank = (n - 1) * p
        low, high = interval(math.floor(rank)), interval(math.ceil(rank))
        fraction = rank - math.floor(rank)
        return [a + fraction * (b - a) for a, b in zip(low, high)]

    return {"count": n, "mean": total / n, "variance": max(0., squared / n - (total / n) ** 2),
            "effective_sample_size": total * total / squared, "maximum": maximum,
            "quantile_bounds": {str(p): quantile(p) for p in (0.025, 0.5, 0.95, 0.99, 0.975)},
            "histogram": hist}


def read_source_rows(source, provenance, source_receipt, namespace, state):
    """Stream canonical legacy f32 rows; retain only bounded new-key provenance."""
    hits = set()
    uniform = set()
    counts = [0] * 4
    slots = 0
    prior = None
    with source.open("rb") as stream:
        def take(n):
            data = stream.read(n)
            require(len(data) == n, "truncated source export")
            return data

        require(take(8) == b"RNGPOL01" and take(len(CONTRACT)) == CONTRACT, "source format")
        identity = state["identity"]
        fingerprints = [take(32) for _ in range(4)]
        require(fingerprints == [bytes(identity[key]) for key in ("experiment", "rules", "menu", "artifact")],
                "source fingerprints")
        seed, horizon, boundary, rows, *declared = struct.unpack("<8Q", take(64))
        require(seed == identity["seed"] and horizon == identity["stop_after_passes"]
                and boundary == source_receipt["next_pass"] == state["next_pass"]
                and rows == source_receipt["rows"] and rows == sum(declared)
                and declared == source_receipt["rows_by_street"], "source header counts")
        for _ in range(rows):
            length, = struct.unpack("<H", take(2))
            require(length <= 244, "source path depth")
            path = tuple(struct.unpack("BB", take(2)) for _ in range(length))
            require(all((tag == 0 and ordinal < 5) or (tag == 1 and 1 <= ordinal <= 3)
                        for tag, ordinal in path), "source path token")
            street, actor, bucket = struct.unpack("<BBH", take(4))
            require(street < 4 and actor < 6 and bucket < namespace["buckets"][street], "source semantic key")
            key = path, street, actor, bucket
            require(prior is None or prior < key, "source row key order")
            prior = key
            width = take(1)[0]
            require(2 <= width <= 5, "source row width")
            actions = take(width * 9)
            require(len(set(actions[i:i+9] for i in range(0, len(actions), 9))) == width,
                    "source duplicate action")
            probabilities = struct.unpack(f"<{width}f", take(width * 4))
            require(all(math.isfinite(p) and 0 <= p <= 1 for p in probabilities)
                    and abs(sum(probabilities) - 1) <= 1e-6, "source probability mass")
            counts[street] += 1
            slots += width
            if key in provenance:
                require(provenance[key]["wire"] == actions, "exported provenance action layout")
                hits.add(key)
                if all(p == probabilities[0] for p in probabilities):
                    uniform.add(key)
        footer = take(32).hex()
        require(stream.read(1) == b"" and footer == source_receipt["policy_digest"],
                "source footer or extent")
    require(counts == declared and hits == set(provenance), "missing exact provenance or row count")
    return {"rows": rows, "slots": slots, "streets": counts, "policy_digest": footer,
            "uniform_keys": uniform}


def authenticated_receipt(arm, summary, name):
    records = [row for row in summary["resources"]["commands"] if row["directory"] == name]
    require(len(records) == 1, "missing or duplicate command receipt: " + name)
    folder = arm / name
    meta, log, request = (folder / f for f in ("measurement.json", "command.log", "request.json"))
    require(sha256(meta) == records[0]["sha256"], "changed measurement receipt: " + name)
    measurement = read(meta)
    require(sha256(log) == measurement["log_sha256"] and sha256(request) == measurement["request_sha256"],
            "changed command receipt: " + name)
    require(measurement["measurement"]["exit"] == 0, "failed command: " + name)
    return parse_command_json(log.read_text(encoding="utf-8"))


def reconcile(payload, state, source, namespace, source_receipt, require_positive=False):
    """No training dependencies: project overlapping public prefixes and exact row keys."""
    identity = payload["identity"]
    require(payload["contract"] == TARGETED_CONTRACT, "targeting contract")
    paths = [path_tokens(path) for path in identity["paths"]]
    require(0 < len(paths) <= 32 and len(set(paths)) == len(paths), "unique selection")
    nodes, branch_nodes = prefixes(paths)
    t = payload["telemetry"]
    prefix = t["prefix"]
    require(len(prefix) == len(nodes) and all(len(row) == 6 for row in prefix), "prefix count shape")
    for row in prefix:
        require(all(set(c) == set(PREFIX_FIELDS) and all(natural(v) for v in c.values())
                    for c in row), "prefix counter shape")
    adjacency = [[] for _ in nodes]
    for path, index in nodes.items():
        if path and path[-1][0] == 0:
            adjacency[nodes[path[:-1]]].append(index)
    for index, children in enumerate(adjacency):
        for seat, counts in enumerate(prefix[index]):
            require(counts["reach"] == counts["child_entries"] if index else counts["child_entries"] == 0,
                    "prefix reach counts")
            require(counts["sampled_entries"] <= counts["child_entries"]
                    and counts["desired_zero_support"] <= counts["desired_opportunities"]
                    and counts["opponent_opportunities"] <= counts["reach"], "prefix opportunity bounds")
            require(all(prefix[child][seat]["desired_opportunities"] == counts["opponent_opportunities"]
                        for child in children)
                    and sum(prefix[child][seat]["desired_zero_support"] for child in children)
                    == counts["zero_support"], "shared parent/desired edge reconciliation")
    passes = state["next_pass"] - identity["activation_pass"]
    require(passes >= 0 and passes % 6 == 0 and
            [r["reach"] for r in prefix[0]] == [passes // 6] * 6, "target rotation reach")
    initial, final = payload["initial_counters"]["streets"], state["counters"]["streets"]
    work_by_street = [b["action_slots"] - a["action_slots"] for a, b in zip(initial, final)]
    visits_by_street = [b["target_visits"] - a["target_visits"] for a, b in zip(initial, final)]
    require(all(natural(n) for n in work_by_street + visits_by_street)
            and all(2*v <= w <= 5*v for v, w in zip(visits_by_street, work_by_street)),
            "evaluated action work")
    require(len(t["branches"]) == len(paths) == len(payload["committed_branches"]), "branch projection shape")
    arms = [(t["pooled"], payload["committed_pooled"])] + list(zip(t["branches"], payload["committed_branches"]))
    for outcomes, committed in arms:
        grid(OUTCOME_FIELDS, outcomes, "outcome")
        grid(COMMITTED_FIELDS, committed, "committed")
        for row, commit_row in zip(outcomes, committed):
            for outcome, commit in zip(row, commit_row):
                require(outcome["target_decisions"] == commit["contributions"]
                        and 2 * commit["contributions"] <= outcome["emitted_deltas"] <= 5 * commit["contributions"]
                        and commit["nonzero_contributions"] <= outcome["nonzero_contributions"] <= 5 * commit["nonzero_contributions"]
                        and outcome["nonzero_contributions"] <= outcome["emitted_deltas"]
                        and commit["new_rows"] <= commit["reduced_rows"] <= commit["contributions"],
                        "committed update versus traversal mismatch")
    pooled, *branches = [counters_total(COMMITTED_FIELDS, (c for row in committed for c in row))
                         for _, committed in arms]
    require(pooled["contributions"] <= sum(visits_by_street)
            and all(max(b[k] for b in branches) <= pooled[k] <= sum(b[k] for b in branches)
                    for k in COMMITTED_FIELDS), "pooled branch deduplication")
    weights = t["weights"]
    require(len(weights) == 6 and all(len(row) == 4 for row in weights), "weight shape")
    for street in range(4):
        require(sum(weights[seat][street]["count"] for seat in range(6)) == visits_by_street[street],
                "target visits versus weight samples")
    weight_metrics = [[weight_report(w) for w in row] for row in weights]
    require(len(t["traces"]) <= 16, "trace evidence bound")
    for example in t["traces"]:
        require(identity["activation_pass"] <= example["pass"] < state["next_pass"]
                and 0 <= example["node"] < len(prefix), "trace pass and prefix binding")
        q, p, a = example["proposal"], example["baseline"], example["action"]
        unit = example["unit53"]
        require(len(q) == len(p) == 5 and all(natural(x) for x in q + p) and sum(q) == sum(p) == GRID
                and 0 <= a < 5 and 0 <= unit < GRID and sum(q[:a]) <= unit < sum(q[:a+1])
                and p[a] > 0 and example["factor"] == p[a] / q[a]
                and 0 <= example["depth"] <= 8 and 0 < example["weight"] <= WEIGHT_LIMIT,
                "grid trace receipt")
    provenance = {}
    require(len(payload["provenance"]) <= 65536, "provenance bound")
    previous = None
    for row in payload["provenance"]:
        key = key_tuple(row["key"])
        require(previous is None or previous < key, "provenance canonical ordering")
        previous = key
        require(natural(row["contributions"]) and row["contributions"] > 0
                and natural(row["nonzero_contributions"]) and row["nonzero_contributions"] <= row["contributions"],
                "provenance contribution counts")
        provenance[key] = {**row, "wire": actions_bytes(row["actions"])}
    require(payload["initial_rows"] == sum(x["new_rows"] for x in initial)
            and payload["initial_rows"] + len(provenance) == sum(x["new_rows"] for x in final)
            and len(provenance) == sum(b["new_rows"] - a["new_rows"] for a, b in zip(initial, final))
            and sum(r["contributions"] for r in provenance.values()) <= sum(visits_by_street),
            "new row reconciliation")
    exact = read_source_rows(source, provenance, source_receipt, namespace, state)
    uniform = exact.pop("uniform_keys")

    branch_exact = [empty_grid() for _ in paths]
    pooled_exact = empty_grid()
    new_rows = empty_grid()
    quality = {"exact_exported_rows": len(provenance), "one_update_rows": 0,
               "zero_nonzero_contribution_rows": 0, "uniform_rows": len(uniform)}
    for key, row in provenance.items():
        path, street, seat, _ = key
        new_rows[seat][street] += 1
        quality["one_update_rows"] += int(row["contributions"] == 1)
        quality["zero_nonzero_contribution_rows"] += int(row["nonzero_contributions"] == 0)
        matched = [i for i, selected in enumerate(paths) if path[:len(selected)] == selected]
        if matched:
            pooled_exact[seat][street] += 1
            for i in matched:
                branch_exact[i][seat][street] += 1
    require(all(sum(new_rows[s][st] for s in range(6)) == final[st]["new_rows"] - initial[st]["new_rows"]
                for st in range(4)), "new rows by street")
    for expected, (_, commitment) in zip([pooled_exact] + branch_exact, arms):
        require(expected == [[c["new_rows"] for c in row] for row in commitment],
                "selected committed versus exact exported rows")
    quality.update(branch_exact_exported_rows=branch_exact, pooled_selected_exact_exported_rows=pooled_exact)
    selected_nodes = {branch[-1] for branch in branch_nodes}
    selected_sampled = sum(c["sampled_entries"] for i in selected_nodes for c in prefix[i])
    positive = selected_sampled > 0 and pooled["nonzero_contributions"] > 0 and pooled["new_rows"] > 0
    require(not require_positive or positive, "positive fixture missing sampled entry, committed update or exact new row")
    branch_reports = []
    for i, (path, node_ids) in enumerate(zip(paths, branch_nodes)):
        branch_reports.append({"path": bytes(b for edge in path for b in edge).hex(), "prefixes": [
            {"depth": depth, "counts_by_seat": prefix[node], "totals": counters_total(PREFIX_FIELDS, prefix[node])}
            for depth, node in enumerate(node_ids)], "subsequent_target_decisions": t["branches"][i],
            "committed_by_seat_street": payload["committed_branches"][i], "committed_totals": branches[i],
            "exact_exported_rows_by_seat_street": branch_exact[i]})
    deals = payload["deal_digests"]
    require(len(deals) == passes and all(re.fullmatch(r"[a-f0-9]{64}", digest) for digest in deals),
            "actual deal digest coverage")
    return {"passes": passes, "deal_digests": deals, "activation_pass": identity["activation_pass"],
            "evaluated_actions": sum(work_by_street), "work_by_street": work_by_street,
            "target_visits_by_street": visits_by_street, "branches": branch_reports,
            "pooled": {"prefix_node_totals": counters_total(PREFIX_FIELDS, (c for row in prefix for c in row)),
                       "selected_sampled_entries": selected_sampled, "outcomes": t["pooled"],
                       "committed_by_seat_street": payload["committed_pooled"], "committed_totals": pooled},
            "new_rows_by_seat_street": new_rows, "exported_provenance": quality,
            "weights_by_seat_street": weight_metrics, "source": exact, "positive_fixture": positive,
            "trace_examples": t["traces"], "seat_order": SEATS, "street_order": STREETS}


def report_arm(run, arm, trainer):
    run, arm, trainer = map(Path, (run, arm, trainer))
    summary = read(arm / "arm.json")
    require(summary["status"] == "ok", "arm did not complete")
    state = summary["state"]
    trained = authenticated_receipt(arm, summary, "train")
    restored = authenticated_receipt(arm, summary, "restore")
    source_receipt = authenticated_receipt(arm, summary, "source")
    blueprint_receipt = authenticated_receipt(arm, summary, "blueprint")
    audit = authenticated_receipt(arm, summary, "audit")
    for key in ("logical_digest", "next_pass", "counters", "targeted_work", "rows", "slots"):
        require(state[key] == trained[key] == restored[key], "zero-work restore binding: " + key)
    pointer = (run / "checkpoints/CURRENT").read_text(encoding="utf-8").splitlines()
    require(len(pointer) == 3 and pointer[0] == "resident-current-v1"
            and re.fullmatch(r"gen-[0-9]+", pointer[1]) and re.fullmatch(r"[a-f0-9]{64}", pointer[2]),
            "checkpoint pointer shape")
    manifest_path = run / "checkpoints" / pointer[1] / "manifest.json"
    manifest = read(manifest_path)
    require(blake3_file(trainer, manifest_path) == pointer[2]
            and manifest["validation"] == "sealed" and manifest["next_pass"] == state["next_pass"]
            and manifest["logical_digest"] == state["logical_digest"], "checkpoint identity")
    native_state = manifest["trainer"]["state"]
    require(native_state["next_pass"] == state["next_pass"] and native_state["counters"] == state["counters"],
            "checkpoint work counters")
    checkpoint_identity = {"generation": manifest["generation"], "manifest_digest": pointer[2]}
    require(source_receipt["recovery"]["identity"] == checkpoint_identity
            and source_receipt["recovery"]["fallback"] is False, "source checkpoint identity")
    blob = manifest["trainer"]["targeted_blob"]
    require(re.fullmatch(r"[a-f0-9]{64}", blob["digest"]) and 0 < blob["bytes"] <= 16 << 20,
            "sidecar binding shape")
    sidecar = run / ("targeted-state-" + blob["digest"] + ".json")
    require(sidecar.stat().st_size == blob["bytes"] and blake3_file(trainer, sidecar) == blob["digest"],
            "sidecar authentication")
    payload = read(sidecar)
    require(payload["identity"] == read(run / "targeted-fork.json") == state["targeted_work"]["identity"],
            "fork binding")
    source = arm / "source.f32.bin"
    blueprint = arm / "output.bp"
    require(sha256(source) == summary["source_sha256"] and sha256(blueprint) == summary["blueprint_sha256"]
            and blake3_file(trainer, source) == source_receipt["file_checksum"], "sealed export identity")
    metadata = blueprint_receipt["metadata"]
    require(metadata["encoding"] == "f32" and metadata["source"]["policy_digest"] == source_receipt["policy_digest"]
            and metadata["source"]["source_boundary"] == state["next_pass"]
            and metadata["source"]["rows"] == state["rows"]
            and metadata["source"]["identity"] == native_state["identity"]
            and metadata["variant_fingerprint"] == state["learning_fingerprint"]
            and audit["encoding"] == "f32" and audit["digest"] == blueprint_receipt["digest"]
            and audit["source_digest"] == source_receipt["policy_digest"]
            and audit["rows"] == state["rows"] and audit["max_absolute_error"] == 0
            and audit["file_bytes"] == blueprint.stat().st_size == blueprint_receipt["file_bytes"],
            "exact source/blueprint receipt binding")
    result = reconcile(payload, native_state, source, manifest["namespace"], source_receipt)
    require(result["evaluated_actions"] == summary["work"] == state["targeted_work"]["evaluated_actions"]
            and result["source"]["rows"] == state["rows"] and result["source"]["slots"] == state["slots"]
            and result["exported_provenance"]["exact_exported_rows"] == state["targeted_work"]["new_rows"],
            "arm work/export/provenance counters")
    require((run / "checkpoints/CURRENT").read_text(encoding="utf-8").splitlines() == pointer,
            "checkpoint pointer changed during audit")
    pointer_record = state.get("blueprint")
    if pointer_record and pointer_record.get("targeted_provenance"):
        require(pointer_record["targeted_provenance"] == result["exported_provenance"], "native export provenance disagreement")
    return {"schema": "m19-targeted-telemetry-v1", "checkpoint": checkpoint_identity, "sidecar": blob,
            "source_sha256": summary["source_sha256"], "blueprint_sha256": summary["blueprint_sha256"],
            "exact_blueprint_audit": True, **result}


def assert_positive_fixture(report):
    require(report["positive_fixture"], "fixture did not demonstrate sampled branch entry, committed nonzero update and exact new row")


def check_common_deals(control, treatment):
    require(control["activation_pass"] == treatment["activation_pass"], "deal offset mismatch")
    count = min(len(control["deal_digests"]), len(treatment["deal_digests"]))
    require(count > 0 and control["deal_digests"][:count] == treatment["deal_digests"][:count],
            "common pass-ID actual chance deals differ")
    return {"first_pass": control["activation_pass"], "common_passes": count,
            "identical": True}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", type=Path, required=True)
    parser.add_argument("--arm", type=Path, required=True)
    parser.add_argument("--trainer", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--positive-fixture", action="store_true")
    parser.add_argument("--matched-control", type=Path, help="Compare the actual deals against a verified control report")
    args = parser.parse_args()
    report = report_arm(args.run, args.arm, args.trainer)
    if args.matched_control:
        report["common_deals"] = check_common_deals(read(args.matched_control), report)
    if args.positive_fixture:
        assert_positive_fixture(report)
    with args.out.open("x", encoding="utf-8") as output:
        json.dump(report, output, indent=2, allow_nan=False)
        output.write("\n")


if __name__ == "__main__":
    main()
