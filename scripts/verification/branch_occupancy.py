"""Frozen public-branch discovery, held-out exposure and independent reduction.

Input directories contain the four complete, protocol-bound arena hand receipt
shards. Analysis runs after arena exits. SQLite's file-backed distinct indexes
keep exact identities, including paths, instead of relying on digest uniqueness.
"""
from __future__ import annotations

import argparse
from collections import Counter, defaultdict
from fractions import Fraction
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import shutil
import struct
import tempfile

from paired_statistics import splitmix64

STRATA = ("limped", "single_raised", "multi_raised", "passive_check_down")
STREETS = ("preflop", "flop", "turn", "river")
SEATS = ("BTN", "SB", "BB", "UTG", "HJ", "CO")
BATCHES = ("discovery", "holdout1", "holdout2")
NAMESPACE = "exact-public-path-v1"
MASK = (1 << 64) - 1
CONTROL_DRAWS = 256
CONTROL_SEED = 25003
BOOTSTRAP_SEED = 25004
RESAMPLES = 10_000
BUDGET = 32
SENSITIVITIES = (1, 8, 16, 32, 64, 128)
MAX_LINE_BYTES = 16 << 20
DISK_FLOOR = 50 << 30
SPILL_RESERVATION = 2 << 30
ELIGIBLE = ("exact", "missing_edge", "missing_decision", "missing_bucket")
EXPECTED = (87038, 38885, 28924, 7366, 11863)
CHECK_FIELDS = ("attribution", "independent", "resources", "reproducibility",
                "rollback", "cost", "matched_control", "reversal")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True,
                      allow_nan=False).encode("ascii")


def digest(value):
    return hashlib.sha256(canonical(value)).hexdigest()


def file_digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def read(path):
    return json.loads(path.read_bytes())


def publish(path, value):
    """Atomic immutable publication. Identical replay may reuse a receipt."""
    path.parent.mkdir(parents=True, exist_ok=True)
    data = canonical(value) + b"\n"
    if path.exists():
        require(path.read_bytes() == data, f"immutable output mismatch: {path}")
        return
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as handle:
        temp = Path(handle.name)
        handle.write(data)
        handle.flush()
        os.fsync(handle.fileno())
    try:
        try:
            os.link(temp, path)
        except FileExistsError:
            require(path.read_bytes() == data, f"immutable output mismatch: {path}")
    finally:
        temp.unlink()


def source_binding(directory):
    return {f"{stratum}.jsonl": file_digest(directory / f"{stratum}.jsonl")
            for stratum in STRATA}


def exact_path(key):
    result = bytearray()
    for edge in key["path"]:
        require(len(edge) == 1, "invalid path token")
        if "ActionOrdinal" in edge:
            ordinal = edge["ActionOrdinal"]
            require(type(ordinal) is int and 0 <= ordinal < 5, "invalid ordinal")
            result.extend((0, ordinal))
        else:
            require("Street" in edge, "invalid path tag")
            result.extend((1, STREETS.index(edge["Street"])))
    require(len(result) <= 488, "path exceeds protocol limit")
    return bytes(result)


def verify_protocol(protocol):
    require(protocol["version"] == "public-branch-occupancy-v1" and
            protocol["identity"]["namespace"] == NAMESPACE, "unsupported study protocol")
    require(protocol["corpus"]["strata"] == list(STRATA) and
            protocol["corpus"]["discovery"]["hands_per_stratum"] == 1024 and
            [item["hands_per_stratum"] for item in protocol["corpus"]["validation"]] == [256, 256],
            "protocol corpus parameters mismatch")
    control, bootstrap_protocol = protocol["ranking"]["control"], protocol["metrics"]["bootstrap"]
    require(protocol["ranking"]["budget"] == BUDGET and control["seed"] == CONTROL_SEED and
            control["draws"] == CONTROL_DRAWS and bootstrap_protocol["seed"] == BOOTSTRAP_SEED and
            bootstrap_protocol["replicates"] == RESAMPLES and
            bootstrap_protocol["percentiles"] == [0.025, 0.975], "protocol analysis settings mismatch")
    decision = protocol["decision"]
    require(decision["min_branch_share_each_batch"] == 0.1 and
            decision["min_advantage_each_batch_exclusive_pp"] == 0 and
            decision["min_pooled_ci_lower_exclusive_pp"] == 2 and
            decision["positive_nonpassive_each_batch"] is True, "protocol decision threshold mismatch")
    baseline = protocol["baseline_counts"]
    require(tuple(baseline[key] for key in ("eligible", "exact", "missing_edge", "missing_decision",
                                           "unseen_bucket")) == EXPECTED, "protocol baseline mismatch")


def parse_path(value):
    result = bytes.fromhex(value)
    require(result.hex() == value and len(result) <= 488 and len(result) % 2 == 0,
            "noncanonical path")
    return result


def normalized(query):
    """Verify the receipt's full key, branch prefix and classification."""
    result = query["classification"]
    street, seat = result["street"], result["seat"]
    require(street in range(4) and seat in range(6), "invalid query street or seat")
    key, branch = query["key"], query["branch"]
    category = result["category"]
    if category == "forced":
        require(key is None and branch is None, "forced decision classified as miss")
        return (street, seat, "forced", None, None, None, None, None, None, None, None, None)
    require(category in ("exact", "unseen_history", "unseen_bucket"),
            f"inadmissible query category: {category}")
    require(isinstance(key, dict) and isinstance(query["actions"], list),
            "eligible decision without key/actions")
    path = exact_path(key)
    require(path == parse_path(query["path_hex"]), "key/path encoding mismatch")
    bucket, actions = key["bucket"], query["actions"]
    require(key["street"] == STREETS[street] and key["actor"] == SEATS[seat] and
            bucket == result["bucket"] and 0 <= bucket < (169 if street == 0 else 12),
            "key/classification mismatch")
    require(2 <= len(actions) <= 5, "invalid decision layout")
    siblings = result["sibling_buckets"]
    sibling_ids = {row[0] for row in siblings}
    require(len(sibling_ids) == len(siblings), "duplicate sibling bucket")
    missing_index = result["first_missing_edge"]
    branch_path = edge_street = edge_actor = action = forced = event = None
    if category == "unseen_history":
        require(not siblings, "unseen history with represented sibling")
        if missing_index is not None:
            category = "missing_edge"
            require(not result["missing_decision"] and isinstance(branch, dict) and
                    branch["namespace"] == NAMESPACE, "missing branch attribution")
            require(type(missing_index) is int and 0 <= missing_index < len(path) // 2,
                    "invalid missing edge index")
            branch_path = parse_path(branch["path_hex"])
            require(branch_path == path[:2 * (missing_index + 1)] and
                    branch["depth"] == missing_index + 1, "branch prefix mismatch")
            witness = branch["parent_witness"]
            parent = branch_path[:-2]
            require((not parent and witness is None) or
                    (witness is not None and exact_path(witness).startswith(parent) and
                     not exact_path(witness).startswith(branch_path)), "invalid parent witness")
            edge_street, edge_actor = branch["street"], branch["actor"]
            require(edge_street in range(4) and edge_street <= street and
                    (edge_actor is None or edge_actor in range(6)), "invalid edge metadata")
            action = canonical(branch["action"]).decode()
            forced = bool(branch["forced"])
            history = branch["history"]
            require(history and history[-1] == branch["event"], "branch history witness mismatch")
            edge_event = branch["event"]
            if branch_path[-2] == 0:
                require(edge_event["kind"] == "action" and edge_actor is not None and
                        edge_event["actor"] == SEATS[edge_actor] and
                        edge_event["street"] == STREETS[edge_street] and
                        edge_event["action"] == branch["action"], "action edge metadata mismatch")
            else:
                require(edge_event["kind"] == "reveal" and edge_actor is None and
                        edge_event["street"] == STREETS[edge_street], "street edge metadata mismatch")
            event = canonical({"edge": edge_event, "history": history,
                               "parent_witness": witness}).decode()
        else:
            category = "missing_decision"
            require(result["missing_decision"] and branch is None, "missing-decision mismatch")
    else:
        require(branch is None and missing_index is None and not result["missing_decision"],
                "represented decision classified as missing history")
        if category == "unseen_bucket":
            category = "missing_bucket"
            require(siblings and bucket not in sibling_ids, "unseen bucket appears in siblings")
        else:
            require([bucket, False] in siblings, "exact bucket absent")
    semantic = result["semantic_key"]
    require(isinstance(semantic, str) and len(semantic) == 64, "invalid semantic key digest")
    return (street, seat, category, path, bucket, canonical(actions).decode(), len(actions),
            branch_path, edge_street, edge_actor, action, forced, event, semantic)


SCHEMA = """
CREATE TABLE hands(batch TEXT, stratum TEXT, hand INTEGER,
                   PRIMARY KEY(batch,stratum,hand)) WITHOUT ROWID;
CREATE TABLE queries(batch TEXT, stratum TEXT, hand INTEGER, idx INTEGER,
 street INTEGER, seat INTEGER, category TEXT, path BLOB, bucket INTEGER,
 actions TEXT, width INTEGER, branch BLOB, edge_street INTEGER, edge_actor INTEGER,
 edge_action TEXT, edge_forced INTEGER, edge_event TEXT, semantic TEXT, pot TEXT,
 spr TEXT, achieved TEXT, query_digest TEXT, PRIMARY KEY(batch,idx)) WITHOUT ROWID;
CREATE INDEX query_hand ON queries(batch,stratum,hand);
CREATE INDEX query_branch ON queries(branch,batch,street,hand,stratum);
CREATE INDEX query_key ON queries(path,street,seat,bucket,batch);
"""


def database(path):
    db = sqlite3.connect(path)
    db.execute("PRAGMA cache_size=-16384")
    db.execute("PRAGMA temp_store=FILE")
    db.execute("PRAGMA journal_mode=DELETE")
    page_bytes = db.execute("PRAGMA page_size").fetchone()[0]
    db.execute(f"PRAGMA max_page_count={(1 << 30)//page_bytes}")
    db.executescript(SCHEMA)
    return db


def receipt_lines(stream):
    while line := stream.readline(MAX_LINE_BYTES + 1):
        require(len(line) <= MAX_LINE_BYTES and line.endswith(b"\n"), "truncated/oversize receipt")
        yield json.loads(line)


def ingest(db, directory, batch, protocol_sha, *, expected_hands=None):
    """Accept processing order independently of canonical hand identity."""
    expected_hands = expected_hands or (1024 if batch == "discovery" else 256)
    bindings = []
    for stratum in STRATA:
        with (directory / f"{stratum}.jsonl").open("rb") as stream:
            lines = receipt_lines(stream)
            binding = next(lines)
            bindings.append(binding)
            require(binding["protocol_sha256"] == protocol_sha and
                    binding["version"] == "public-branch-occupancy-v1" and
                    binding["batch"] == batch and binding["stratum"] == stratum,
                    "receipt protocol/batch binding mismatch")
            if len(bindings) > 1:
                require({k:v for k,v in binding.items() if k != "stratum"} ==
                        {k:v for k,v in bindings[0].items() if k != "stratum"},
                        "receipt shard source mismatch")
            seen = set()
            for hand in lines:
                h = hand["hand"]
                require(hand["stratum"] == stratum and type(h) is int and
                        0 <= h < expected_hands and h not in seen, "duplicate/invalid hand")
                seen.add(h)
                db.execute("INSERT INTO hands VALUES(?,?,?)", (batch, stratum, h))
                previous = -1
                for query in hand["queries"]:
                    c = query["classification"]
                    require(c["stratum"] == stratum and c["achieved"] == hand["achieved"],
                            "query/hand strata mismatch")
                    idx = c["index"]
                    require(type(idx) is int and idx > previous, "query ordering mismatch")
                    previous = idx
                    row = normalized(query)
                    if row[2] == "forced":
                        row = (*row[:3], *([None] * 11))
                    qdigest = c["query_digest"]
                    require(isinstance(qdigest, str) and len(qdigest) == 64, "invalid query digest")
                    db.execute("INSERT INTO queries VALUES(" + ",".join("?" * 22) + ")",
                               (batch, stratum, h, idx, *row, c["pot_category"],
                                canonical(c["stack_pot_ratio"]).decode(),
                                hand["achieved"], qdigest))
            require(len(seen) == expected_hands, f"incomplete {batch}/{stratum}")
    indices = db.execute("SELECT COUNT(*),MIN(idx),MAX(idx) FROM queries WHERE batch=?",
                         (batch,)).fetchone()
    require(indices == (indices[0], 0, indices[0]-1), f"noncontiguous {batch} queries")
    db.commit()
    return bindings


def reconcile(db):
    """Match published baseline integer and street totals before ranking."""
    counts = dict(db.execute("SELECT category,COUNT(*) FROM queries WHERE batch='discovery' GROUP BY category"))
    actual = (sum(counts.get(c, 0) for c in ELIGIBLE),
              *(counts.get(c, 0) for c in ELIGIBLE))
    require(actual == EXPECTED, f"primary baseline counts {actual} != {EXPECTED}")
    streets = dict(db.execute("SELECT street,COUNT(*) FROM queries WHERE batch='discovery' "
                              "AND category!='forced' GROUP BY street"))
    require(tuple(streets.get(i, 0) for i in range(4)) ==
            (25600, 29846, 19004, 12588), "baseline street counts mismatch")
    exact_by_street = dict(db.execute("SELECT street,COUNT(*) FROM queries WHERE batch='discovery' "
                                     "AND category='exact' GROUP BY street"))
    require(round(100 * actual[1]/actual[0], 2) == 44.68 and
            round(100 * exact_by_street.get(2, 0)/19004, 2) == 0.57 and
            exact_by_street.get(3, 0) == 0, "baseline rate mismatch")


def collision_check(db):
    # A digest can accelerate matching; equality always retains full path/key.
    conflict = db.execute("SELECT semantic FROM queries WHERE semantic IS NOT NULL GROUP BY semantic "
                          "HAVING COUNT(DISTINCT hex(path)||':'||street||':'||seat||':'||bucket||':'||actions)>1 LIMIT 1").fetchone()
    require(conflict is None, f"semantic digest collision: {conflict}")
    conflict = db.execute("SELECT path FROM queries WHERE path IS NOT NULL GROUP BY path,street,seat "
                          "HAVING COUNT(DISTINCT actions)>1 LIMIT 1").fetchone()
    require(conflict is None, "same public decision with incompatible layouts")


def ranked(db):
    rows = db.execute("SELECT branch,COUNT(DISTINCT stratum||':'||hand),COUNT(*) FROM queries "
                      "WHERE batch='discovery' AND street>=2 AND branch IS NOT NULL "
                      "GROUP BY branch ORDER BY 2 DESC,3 DESC,1").fetchall()
    return [{"path_hex": path.hex(), "hands": hands, "attempts": attempts}
            for path, hands, attempts in rows]


class SplitMix:
    def __init__(self, seed):
        self.state = seed

    def next(self):
        self.state = (self.state + 0x9E3779B97F4A7C15) & MASK
        value = (self.state ^ (self.state >> 30)) * 0xBF58476D1CE4E5B9 & MASK
        value = (value ^ (value >> 27)) * 0x94D049BB133111EB & MASK
        return value ^ (value >> 31)

    def index(self, bound):
        threshold = (1 << 64) % bound
        while (value := self.next()) < threshold:
            pass
        return value % bound


def controls(universe, *, draws=CONTROL_DRAWS, budget=BUDGET):
    """Partial Fisher-Yates from canonical discovery universe, reset per draw."""
    universe = sorted(universe)
    if len(universe) <= budget:
        return []
    rng = SplitMix(CONTROL_SEED)
    result = []
    for _ in range(draws):
        order = universe.copy()
        for i in range(budget):
            j = i + rng.index(len(order) - i)
            order[i], order[j] = order[j], order[i]
        result.append(sorted(order[:budget]))
    return result


def freeze(db, protocol_sha, discovery_sha):
    ranking = ranked(db)
    paths = [row["path_hex"] for row in ranking]
    ordered = sorted(paths)
    require(not any(child.startswith(parent) for parent, child in zip(ordered, ordered[1:])),
            "incompatible first-absent branches are not prefix-free")
    candidate = paths[:BUDGET]
    control = controls(paths)
    return {
        "version": "public-branch-occupancy-v1", "namespace": NAMESPACE,
        "protocol_sha256": protocol_sha, "discovery_sha256": discovery_sha,
        "ranking": ranking, "candidate": candidate, "controls": control,
        "audit_branches": candidate, "saturated": len(paths) <= BUDGET,
        "candidate_sha256": digest(candidate), "control_sha256": digest(control),
        "control_digests": [digest(draw) for draw in control],
        "control_generator": "splitmix64-v1", "control_seed": CONTROL_SEED,
        "control_label": "public-branch-occupancy-v1/control",
    }


def ratio(numerator, denominator):
    return None if denominator == 0 else numerator / denominator


def reduce_metrics(e, m, exact, top, control, draws):
    require(0 <= top <= m <= e and exact + m == e and
            0 <= control <= draws * m, "invalid occupancy count")
    return {"eligible": e, "fallback": m, "exact": exact, "hits": top,
            "control_hit_sum": control, "control_draws": draws,
            "branch_share_of_fallback": ratio(top, m),
            "exposed_pp": ratio(100 * top, e),
            "ranking_advantage_pp": ratio(100 * (draws * top - control), draws * e),
            "optimistic_exact_ceiling": ratio(exact + top, e)}


def membership(selection):
    top = {bytes.fromhex(path) for path in selection["candidate"]}
    weights = Counter(bytes.fromhex(path) for draw in selection["controls"] for path in draw)
    return top, weights


def hand_values(db, selection, batch, *, stratum=None, street=None):
    """Complete hand totals, including hands with zero eligible attempts."""
    top, weights = membership(selection)
    hands = {(s, h): [0, 0, 0, 0, 0] for s, h in db.execute(
        "SELECT stratum,hand FROM hands WHERE batch=?", (batch,)) if stratum is None or s == stratum}
    where = ["batch=?"]
    args = [batch]
    if stratum is not None:
        where.append("stratum=?")
        args.append(stratum)
    if street is not None:
        where.append("street=?")
        args.append(street)
    else:
        where.append("street>=2")
    for s, h, category, branch, count in db.execute(
            "SELECT stratum,hand,category,branch,COUNT(*) FROM queries WHERE " +
            " AND ".join(where) + " GROUP BY stratum,hand,category,branch", args):
        if category in ELIGIBLE:
            value = hands[s, h]
            value[0] += count
            value[1] += count * (category != "exact")
            value[2] += count * (category == "exact")
            value[3] += count * (branch in top)
            value[4] += count * weights.get(branch, 0)
    return hands


def sums(values):
    result = [0] * 5
    for value in values:
        for index, count in enumerate(value):
            result[index] += count
    return result


def percentiles(values):
    if not values:
        return None, None
    values = sorted(values)

    def quantile(p):
        index = (len(values)-1)*p
        i = index.numerator // index.denominator
        if index.denominator == 1:
            return values[i]
        return values[i] + (index-i)*(values[i+1]-values[i])
    return quantile(Fraction(1, 40)), quantile(Fraction(39, 40))


def bootstrap(cells, *, draws=CONTROL_DRAWS, replicates=RESAMPLES):
    """Paired, stratified whole-hand bootstrap. Retains raw integer totals."""
    rng = SplitMix(BOOTSTRAP_SEED)
    result = []
    indices_sha = hashlib.sha256()
    for _ in range(replicates):
        e = h = c = 0
        for cell in cells:
            for _ in cell:
                index = rng.index(len(cell))
                indices_sha.update(struct.pack("<H", index))
                row = cell[index]
                e += row[0]
                h += row[3]
                c += row[4]
        result.append([100 * (draws*h-c), draws*e])
    defined = [Fraction(n, d) for n, d in result if d]
    lower, upper = percentiles(defined)
    return {"replicates": replicates, "undefined": replicates-len(defined),
            "raw": result, "draw_index_sha256": indices_sha.hexdigest(),
            "lower_pp": None if lower is None else float(lower),
            "upper_pp": None if upper is None else float(upper),
            "lower_exact": None if lower is None else [lower.numerator, lower.denominator],
            "upper_exact": None if upper is None else [upper.numerator, upper.denominator],
            "generator": "splitmix64-v1", "seed": BOOTSTRAP_SEED,
            "label": "public-branch-occupancy-v1/bootstrap"}


def cells_for(db, selection):
    return [[value for (s, h), value in sorted(hand_values(db, selection, batch).items())
             if s == stratum] for batch in BATCHES[1:] for stratum in STRATA]


def metrics(db, selection):
    draws = len(selection["controls"])
    output = {}
    batch_values = {}
    for batch in BATCHES:
        whole = hand_values(db, selection, batch)
        batch_values[batch] = whole
        output[batch] = {
            "deep": reduce_metrics(*sums(whole.values()), draws),
            "streets": {STREETS[i]: reduce_metrics(*sums(
                hand_values(db, selection, batch, street=i).values()), draws) for i in range(4)},
            "strata": {s: reduce_metrics(*sums(v for (stratum, _), v in whole.items()
                                               if stratum == s), draws) for s in STRATA},
            "leave_passive_out": reduce_metrics(*sums(v for (stratum, _), v in whole.items()
                                                      if stratum != STRATA[-1]), draws),
        }
    output["pooled"] = {"deep": reduce_metrics(*sums(
        v for batch in BATCHES[1:] for v in batch_values[batch].values()), draws)}
    output["pooled"]["leave_passive_out"] = reduce_metrics(*sums(
        v for batch in BATCHES[1:] for (s, _), v in batch_values[batch].items() if s != STRATA[-1]), draws)
    output["pooled"]["strata"] = {s: reduce_metrics(*sums(
        v for batch in BATCHES[1:] for (stratum, _), v in batch_values[batch].items() if stratum == s), draws)
        for s in STRATA}
    output["pooled"]["streets"] = {STREETS[i]: reduce_metrics(*sums(
        v for batch in BATCHES[1:] for v in hand_values(db, selection, batch, street=i).values()), draws)
        for i in range(4)}
    return output


def attribution_tables(db):
    """Counts for each requested factor, with exact distinct semantic rows."""
    dimensions = ("street", "seat", "stratum", "pot", "spr", "achieved",
                  "edge_street,street", "edge_actor", "edge_action", "edge_forced")
    result = {}
    for dim in dimensions:
        fields = dim.split(",")
        sql = ("SELECT batch," + dim + ",category,COUNT(*),COUNT(DISTINCT stratum||':'||hand),"
               "COUNT(DISTINCT CASE WHEN path IS NOT NULL THEN hex(path)||':'||street||':'||seat||':'||bucket END) "
               "FROM queries GROUP BY batch," + dim + ",category ORDER BY batch," + dim + ",category")
        result[dim] = [dict(zip(("batch", *fields, "category", "attempts", "hands", "distinct_keys"), row))
                       for row in db.execute(sql)]
    return result


def branch_details(db, selection):
    """Report each ranked path's exposure and a reproducible discovery witness."""
    details = {row["path_hex"]: {"ranking": row, "exposure": []}
               for row in selection["ranking"]}
    for branch, batch, street, hands, attempts, keys in db.execute(
            "SELECT branch,batch,street,COUNT(DISTINCT stratum||':'||hand),COUNT(*),"
            "COUNT(DISTINCT hex(path)||':'||street||':'||seat||':'||bucket) "
            "FROM queries WHERE branch IS NOT NULL GROUP BY branch,batch,street ORDER BY branch,batch,street"):
        path_hex = branch.hex()
        if path_hex in details:
            details[path_hex]["exposure"].append({"batch": batch, "street": STREETS[street],
                                                   "hands": hands, "attempts": attempts, "keys": keys})
    for path, stratum, hand, index, edge_street, actor, action, forced, event in db.execute(
            "SELECT q.branch,q.stratum,q.hand,q.idx,q.edge_street,q.edge_actor,q.edge_action,"
            "q.edge_forced,q.edge_event FROM queries q JOIN "
            "(SELECT branch,MIN(idx) AS idx FROM queries WHERE batch='discovery' AND branch IS NOT NULL "
            "GROUP BY branch) b ON q.batch='discovery' AND q.idx=b.idx"):
        if path.hex() in details:
            details[path.hex()]["witness"] = {
                "stratum": stratum, "hand": hand, "query_index": index,
                "depth": len(path)//2, "edge_street": STREETS[edge_street],
                "edge_actor": None if actor is None else SEATS[actor], "action": json.loads(action),
                "forced": bool(forced), **json.loads(event)}
    return [details[row["path_hex"]] for row in selection["ranking"]]


def control_exposure(db, selection):
    outputs = {}
    for batch in BATCHES:
        counts = dict(db.execute("SELECT branch,COUNT(*) FROM queries WHERE batch=? AND street>=2 "
                                 "AND branch IS NOT NULL GROUP BY branch", (batch,)))
        outputs[batch] = [sum(counts.get(bytes.fromhex(path), 0) for path in draw)
                          for draw in selection["controls"]]
    return outputs


def sensitivity(db, selection):
    ranking = [bytes.fromhex(row["path_hex"]) for row in selection["ranking"]]
    result = {}
    for batch in BATCHES:
        counts = dict(db.execute("SELECT branch,COUNT(*) FROM queries WHERE batch=? AND street>=2 "
                                 "AND branch IS NOT NULL GROUP BY branch", (batch,)))
        e, exact = db.execute("SELECT COUNT(*),SUM(category='exact') FROM queries WHERE batch=? "
                              "AND street>=2 AND category!='forced'", (batch,)).fetchone()
        result[batch] = {}
        for n in SENSITIVITIES:
            hits = sum(counts.get(path, 0) for path in ranking[:n])
            result[batch][str(n)] = {"branches": min(n,len(ranking)), "hits": hits,
                                      "exposed_pp":ratio(100*hits,e),
                                      "branch_share_of_fallback":ratio(hits,e-(exact or 0)),
                                      "optimistic_exact_ceiling":ratio((exact or 0)+hits,e)}
    return result


def costs(db, selection):
    """Observed-support and all-legal bucket prices across sampled decisions.

    First absent prefixes are prefix-free in a fixed source; descendant costs
    of distinct branches therefore add. Missing continuations are deduplicated
    independently from public decisions and bucket/action rows.
    """
    top, weights = membership(selection)
    universe = top | set(weights)
    db.execute("CREATE TABLE prefixes(scope INTEGER, branch BLOB, path BLOB, "
               "PRIMARY KEY(scope,branch,path)) WITHOUT ROWID")
    db.execute("CREATE TABLE decisions(scope INTEGER, branch BLOB, path BLOB,street INTEGER,seat INTEGER,"
               "width INTEGER,PRIMARY KEY(scope,branch,path,street,seat)) WITHOUT ROWID")
    db.execute("CREATE TABLE rows(scope INTEGER, branch BLOB, path BLOB,street INTEGER,seat INTEGER,bucket INTEGER,"
               "width INTEGER,PRIMARY KEY(scope,branch,path,street,seat,bucket)) WITHOUT ROWID")
    for batch, branch, path, street, seat, bucket, width in db.execute(
            "SELECT batch,branch,path,street,seat,bucket,width FROM queries WHERE branch IS NOT NULL"):
        if branch not in universe:
            continue
        for scope in (0, 1) if batch == "discovery" else (1,):
            for depth in range(len(branch), len(path)+1, 2):
                db.execute("INSERT OR IGNORE INTO prefixes VALUES(?,?,?)", (scope, branch, path[:depth]))
            db.execute("INSERT OR IGNORE INTO decisions VALUES(?,?,?,?,?,?)",
                       (scope, branch, path, street, seat, width))
            db.execute("INSERT OR IGNORE INTO rows VALUES(?,?,?,?,?,?,?)",
                       (scope, branch, path, street, seat, bucket, width))
    output = {}
    for scope, label in enumerate(("discovery", "observed_union")):
        prefix_counts = dict(db.execute("SELECT branch,COUNT(*) FROM prefixes WHERE scope=? GROUP BY branch", (scope,)))
        decisions = {b: (n, rows, slots, blueprint) for b, n, rows, slots, blueprint in db.execute(
            "SELECT branch,COUNT(*),SUM(CASE street WHEN 0 THEN 169 ELSE 12 END),"
            "SUM(width*(CASE street WHEN 0 THEN 169 ELSE 12 END)),"
            "SUM((8+length(path)+13*width)*(CASE street WHEN 0 THEN 169 ELSE 12 END)) "
            "FROM decisions WHERE scope=? GROUP BY branch", (scope,))}
        rows = {b: (n, slots, blueprint) for b, n, slots, blueprint in db.execute(
            "SELECT branch,COUNT(*),SUM(width),SUM(8+length(path)+13*width) "
            "FROM rows WHERE scope=? GROUP BY branch", (scope,))}

        def price(branches, all_buckets):
            prefixes = sum(prefix_counts.get(b, 0) for b in branches)
            public = sum(decisions.get(b, (0,)*4)[0] for b in branches)
            if all_buckets:
                counts = [decisions.get(b, (0,)*4)[1:] for b in branches]
            else:
                counts = [rows.get(b, (0,)*3) for b in branches]
            count, slots, blueprint = (sum(row[i] for row in counts) for i in range(3))
            return price_counts(prefixes, public, count, slots, blueprint)

        output[label] = {}
        for label_mode, all_buckets in (("observed_support", False), ("all_legal_buckets", True)):
            candidate = price(top, all_buckets)
            controls_cost = [price([bytes.fromhex(b) for b in draw], all_buckets)
                             for draw in selection["controls"]]
            output[label][label_mode] = {
                "candidate": candidate, "control_costs": controls_cost,
                "candidate_branch_costs": {b.hex(): price([b], all_buckets) for b in sorted(top)},
                "control_mean": {key: ratio(sum(c[key] for c in controls_cost), len(controls_cost))
                                 for key in candidate},
            }
    return output


def price_counts(prefixes, public, rows, slots, blueprint):
    # Marginal capacity estimate at Phase 24's 70% warning occupancy, pricing
    # row/index, exact prefix interning and durable representation separately.
    # Actual shards require geometry rounding; no particular shard is forecast.
    padded_rows = (10 * rows + 6) // 7
    padded_prefixes = (10 * prefixes + 6) // 7
    regret = 8 * slots
    index = 16 * padded_rows
    layout = 10 * rows
    history = 16 * prefixes + 8 * padded_prefixes
    durable = 18 * prefixes + 61 * rows + regret
    resident = regret + index + layout + history
    return {"missing_continuations": prefixes, "public_decisions": public,
            "bucket_rows": rows, "action_slots": slots, "regret_bytes": regret,
            "index_capacity_bytes": index, "occupied_action_layout_bytes": layout,
            "exact_history_bytes": history, "resident_increment_bytes": resident,
            "f32_export_bytes": blueprint, "reader_index_bytes": 40 * rows,
            "durable_increment_bytes": durable, "staging_copy_bytes": durable + blueprint,
            "two_generation_recovery_bytes": 2 * durable,
            "resident_plus_staging_bytes": resident + durable + blueprint}


def repeats_and_seats(db, selection):
    results = {}
    selected, _ = membership(selection)
    for batch in BATCHES[1:]:
        rows = db.execute("SELECT DISTINCT v.path,v.street,v.seat,v.bucket, "
                          "EXISTS(SELECT 1 FROM queries d WHERE d.batch='discovery' AND d.path=v.path "
                          "AND d.street=v.street AND d.seat=v.seat AND d.bucket=v.bucket) "
                          "FROM queries v WHERE v.batch=? AND v.street>=2 AND v.path IS NOT NULL", (batch,))
        repeated = Counter()
        new = Counter()
        seats = set()
        for _, street, seat, _, found in rows:
            (repeated if found else new)[street] += 1
            seats.add(seat)
        repeated_branches = new_branches = 0
        selected_seats = set()
        exact_seats = set()
        for branch, seat, category in db.execute(
                "SELECT DISTINCT branch,seat,category FROM queries WHERE batch=? AND street>=2", (batch,)):
            if branch in selected:
                selected_seats.add(seat)
            if category == "exact":
                exact_seats.add(seat)
        for found, count in db.execute("SELECT EXISTS(SELECT 1 FROM queries d WHERE d.batch='discovery' "
                                       "AND d.branch=v.branch AND d.street>=2),COUNT(DISTINCT v.branch) "
                                       "FROM queries v WHERE v.batch=? AND v.street>=2 AND v.branch IS NOT NULL "
                                       "GROUP BY 1", (batch,)):
            if found:
                repeated_branches = count
            else:
                new_branches = count
        results[batch] = {"repeated_keys_by_street": dict(repeated), "new_keys_by_street": dict(new),
                          "eligible_seats": sorted(seats), "selected_branch_seats": sorted(selected_seats),
                          "exact_seats": sorted(exact_seats), "repeated_branches": repeated_branches,
                          "new_branches": new_branches}
    return results


def decide(metrics_report, interval, selection, checks):
    batches = [metrics_report[b]["deep"] for b in BATCHES[1:]]
    nonpassive = [any((metrics_report[b]["strata"][s]["ranking_advantage_pp"] or 0) > 0
                      for s in STRATA[:-1]) for b in BATCHES[1:]]
    lower = None if interval is None else interval["lower_exact"]
    evidence = {"fallback_share": [b["branch_share_of_fallback"] for b in batches],
                "advantage_pp": [b["ranking_advantage_pp"] for b in batches],
                "pooled_lower_pp": None if lower is None else float(Fraction(*lower)),
                "nonpassive_positive": nonpassive,
                "checks_pass": all(checks.get(name, False) for name in CHECK_FIELDS[:4]),
                "cost_and_rollback_pass": all(checks.get(name, False) for name in CHECK_FIELDS[4:])}
    gates = {
        "ranking_not_saturated": not selection["saturated"],
        "fallback_share_each": all(b["fallback"] > 0 and b["hits"]*10 >= b["fallback"] for b in batches),
        "positive_advantage_each": all(b["control_draws"]*b["hits"] > b["control_hit_sum"] and
                                       b["eligible"] > 0 for b in batches),
        "pooled_lower_strictly_gt_2": lower is not None and Fraction(*lower) > 2,
        "nonpassive_positive_each": all(nonpassive),
        "checks_pass": evidence["checks_pass"],
        "cost_and_rollback_pass": evidence["cost_and_rollback_pass"],
    }
    missing = [key for key, passed in gates.items() if not passed]
    recommend = not missing
    return evidence, {"recommend": recommend, "gates": gates, "failed": missing,
                      "reopen_condition": None if recommend else
                      "Reopen after frozen diagnostic evidence establishes: " + ", ".join(missing),
                      "recommendation_only": recommend}


def efficiency(report, cost, branch_count, control_hits):
    hit = report["pooled"]["deep"]["hits"]
    eligible = report["pooled"]["deep"]["eligible"]

    def prices(hits, price, branches):
        return {"heldout_exposed_pp_per_branch": ratio(100*hits, eligible*branches),
                "heldout_attempts_per_missing_decision": ratio(hits, price["public_decisions"]),
                "heldout_attempts_per_resident_mib": ratio(hits*(1 << 20), price["resident_increment_bytes"])}

    controls_prices = [prices(hits, price, BUDGET) for hits, price in zip(control_hits, cost["control_costs"])]
    candidate = prices(hit, cost["candidate"], branch_count)
    return {"candidate": candidate,
            "control_mean": {key: ratio(sum(value[key] for value in controls_prices if value[key] is not None),
                                         sum(value[key] is not None for value in controls_prices))
                             for key in candidate},
            "control_cost_ratios": controls_prices}


def score(db, selection, checks):
    collision_check(db)
    measured = metrics(db, selection)
    interval = None if selection["saturated"] else bootstrap(cells_for(db, selection))
    cost = costs(db, selection)
    control_hits = control_exposure(db, selection)
    pooled_control_hits = [sum(pair) for pair in zip(*(control_hits[b] for b in BATCHES[1:]))]
    evidence, decision = decide(measured, interval, selection, checks)
    return {"selection_sha256": digest(selection), "metrics": measured, "bootstrap": interval,
            "attribution": attribution_tables(db), "sensitivity": sensitivity(db, selection),
            "ranked_branches": branch_details(db, selection),
            "control_exposure": control_hits,
            "distinct_keys": repeats_and_seats(db, selection), "cost": cost,
            "exposure_efficiency": efficiency(measured, cost["observed_union"]["observed_support"],
                                              len(selection["candidate"]), pooled_control_hits),
            "cost_assumptions": [
                "Observed sampled paths only; all legal buckets expand these paths, not the full game tree.",
                "8-byte f64 regret, 16-byte index cell, 10-byte occupied action row, "
                "16-byte prefix node and 8-byte prefix index cell; marginal capacity at 70% occupancy.",
                "Durable widths are 18-byte history, 61-byte row and 8-byte regret; "
                "f32 row is 8 + 2*path_depth + 13*action_width (including undefined-average marker); reader index 40 bytes per row.",
                "Marginal estimates exclude fixed headers, slab and per-shard rounding, "
                "worker/merge/card memory and full-generation copies. Staging and recovery estimate "
                "incremental copy bytes separately. Equal branch lists may need unequal row capacities.",
                "The optimistic ceiling assumes every affected downstream decision and bucket learned exactly."
            ],
            "checks": checks, "decision_evidence": evidence, "decision": decision}


def verify_independent(db, selection, report):
    """Independent streamed counting and fraction reduction of frozen evidence."""
    attempts = Counter()
    hands = defaultdict(set)
    for branch, stratum, hand in db.execute("SELECT branch,stratum,hand FROM queries "
                                           "WHERE batch='discovery' AND street>=2 AND branch IS NOT NULL"):
        attempts[branch.hex()] += 1
        hands[branch.hex()].add((stratum, hand))
    expected = sorted(attempts, key=lambda p: (-len(hands[p]), -attempts[p], bytes.fromhex(p)))
    require(selection["ranking"] == [{"path_hex": p, "hands": len(hands[p]), "attempts": attempts[p]}
                                    for p in expected], "independent rank mismatch")
    stream = splitmix64(CONTROL_SEED)
    universe = sorted(expected)
    if not selection["saturated"]:
        for draw in selection["controls"]:
            rest = list(universe)
            selected = []
            for _ in range(BUDGET):
                n = len(rest)
                threshold = (1 << 64) % n
                value = next(stream)
                while value < threshold:
                    value = next(stream)
                index = value % n
                # Fisher-Yates swaps the chosen position with the first,
                # then advances. This reduced list reproduces that operation.
                selected.append(rest[index])
                rest[index] = rest[0]
                rest.pop(0)
            require(sorted(selected) == draw, "independent control draw mismatch")
    memberships = defaultdict(set)
    for draw_idx, draw in enumerate(selection["controls"]):
        for path in draw:
            memberships[bytes.fromhex(path)].add(draw_idx)
    selected = set(bytes.fromhex(p) for p in selection["candidate"])
    values = {}
    for batch in BATCHES:
        individual = {(s,h): [0,0,0,0,0] for s,h in db.execute(
            "SELECT stratum,hand FROM hands WHERE batch=?", (batch,))}
        for stratum, hand, category, branch in db.execute("SELECT stratum,hand,category,branch "
                                                           "FROM queries WHERE batch=? AND street>=2", (batch,)):
            if category in ELIGIBLE:
                item = individual[stratum, hand]
                item[0] += 1
                item[1] += category != "exact"
                item[2] += category == "exact"
                item[3] += branch in selected
                item[4] += len(memberships.get(branch, ()))
        values[batch] = individual
        counts = [sum(v[i] for v in individual.values()) for i in range(5)]
        observed = report["metrics"][batch]["deep"]
        fields = ("eligible", "fallback", "exact", "hits", "control_hit_sum")
        require(counts == [observed[k] for k in fields], "independent deep count mismatch")
        for stratum in STRATA:
            rows = [v for (s, _), v in individual.items() if s == stratum]
            observed = report["metrics"][batch]["strata"][stratum]
            require([sum(v[i] for v in rows) for i in range(5)] == [observed[k] for k in fields],
                    "independent stratum count mismatch")
            e, m, exact, top, control = [observed[k] for k in fields]
            draws = len(selection["controls"])
            for name, numerator, denominator in (
                    ("branch_share_of_fallback", top, m), ("exposed_pp", 100*top, e),
                    ("ranking_advantage_pp", 100*(draws*top-control), draws*e),
                    ("optimistic_exact_ceiling", exact+top, e)):
                expected_ratio = float(Fraction(numerator, denominator)) if denominator else None
                require(observed[name] == expected_ratio, f"independent {name} mismatch")
    if report["bootstrap"] is not None:
        cells = [[v for (s,h),v in sorted(values[b].items()) if s == stratum]
                 for b in BATCHES[1:] for stratum in STRATA]
        stream = splitmix64(BOOTSTRAP_SEED)
        raw = []
        draw_digest = hashlib.sha256()
        for _ in range(RESAMPLES):
            numerator = denominator = 0
            for cell in cells:
                n = len(cell)
                threshold = (1 << 64) % n
                for _ in range(n):
                    value = next(stream)
                    while value < threshold:
                        value = next(stream)
                    index = value % n
                    draw_digest.update(index.to_bytes(2, "little"))
                    item = cell[index]
                    numerator += CONTROL_DRAWS * item[3] - item[4]
                    denominator += item[0]
            raw.append([100*numerator, CONTROL_DRAWS*denominator])
        boot = report["bootstrap"]
        require(raw == boot["raw"] and draw_digest.hexdigest() == boot["draw_index_sha256"],
                "independent resample receipt mismatch")
        ordered = sorted(Fraction(n,d) for n,d in raw if d)
        for key, p in (("lower_exact", 1), ("upper_exact", 39)):
            if ordered:
                index, residue = divmod((len(ordered)-1)*p, 40)
                expected_value = ordered[index] if not residue else (
                    (40-residue)*ordered[index]+residue*ordered[index+1])/40
                expected_value = [expected_value.numerator, expected_value.denominator]
            else:
                expected_value = None
            require(boot[key] == expected_value, f"independent percentile {key} mismatch")
        require(boot["undefined"] == RESAMPLES-len(ordered), "independent undefined count mismatch")


def parse_checks(path):
    values = {} if path is None else read(path)
    require(set(values).issubset(CHECK_FIELDS) and all(type(v) is bool for v in values.values()),
            "invalid attestation fields")
    return {name: values.get(name, False) for name in CHECK_FIELDS}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    stages = parser.add_subparsers(dest="command", required=True)
    for stage in ("freeze", "score", "verify"):
        command = stages.add_parser(stage)
        command.add_argument("--protocol", type=Path, required=True)
        command.add_argument("--discovery", type=Path, required=True)
        if stage == "freeze":
            command.add_argument("--audit-branches", type=Path)
        else:
            command.add_argument("--selection", type=Path, required=True)
            command.add_argument("--validation", type=Path, nargs=2, required=True)
            command.add_argument("--checks", type=Path)
        command.add_argument("--report" if stage == "verify" else "--output", type=Path, required=True)
    args = parser.parse_args()
    verify_protocol(read(args.protocol))
    protocol_sha = file_digest(args.protocol)
    discovery_sha = source_binding(args.discovery)
    require(shutil.disk_usage(args.discovery.parent).free >= DISK_FLOOR + SPILL_RESERVATION,
            "disk admission: 2 GiB bounded analysis-spill reserve above 50 GiB floor required")
    with tempfile.TemporaryDirectory(prefix="occupancy-", dir=args.discovery.parent) as scratch:
        db = database(Path(scratch) / "analysis.sqlite")
        try:
            discovery_binding = ingest(db, args.discovery, "discovery", protocol_sha)[0]
            require(source_binding(args.discovery) == discovery_sha, "discovery shard changed during ingest")
            reconcile(db)
            collision_check(db)
            selection = freeze(db, protocol_sha, discovery_sha)
            if args.command == "freeze":
                require(shutil.disk_usage(args.discovery.parent).free >= DISK_FLOOR,
                        "analysis exceeded free disk floor")
                publish(args.output, selection)
                if args.audit_branches:
                    publish(args.audit_branches, selection["audit_branches"])
                return
            require(read(args.selection) == selection, "frozen selection or discovery binding mismatch")
            corpus_digests = {discovery_binding["corpus_blake3"]}
            for batch, directory in zip(BATCHES[1:], args.validation):
                binding = ingest(db, directory, batch, protocol_sha)[0]
                require(binding["blueprint_digest"] == discovery_binding["blueprint_digest"] and
                        binding["binding"] == discovery_binding["binding"], "holdout source mismatch")
                require(binding["corpus_blake3"] not in corpus_digests, "holdout corpus reuse")
                corpus_digests.add(binding["corpus_blake3"])
            if args.command == "score":
                result = score(db, selection, parse_checks(args.checks))
                result["validation_sha256"] = [source_binding(p) for p in args.validation]
                require(shutil.disk_usage(args.discovery.parent).free >= DISK_FLOOR,
                        "analysis exceeded free disk floor")
                publish(args.output, result)
            else:
                report = read(args.report)
                require(report["selection_sha256"] == digest(selection) and
                        report["validation_sha256"] == [source_binding(p) for p in args.validation],
                        "report source binding mismatch")
                expected = score(db, selection, parse_checks(args.checks))
                expected["validation_sha256"] = report["validation_sha256"]
                require(canonical(expected) == canonical(report), "report reproduction mismatch")
                verify_independent(db, selection, report)
                require(shutil.disk_usage(args.discovery.parent).free >= DISK_FLOOR,
                        "verification exceeded free disk floor")
                print(json.dumps({"verified": True, "report_sha256": file_digest(args.report)}))
        finally:
            db.close()


if __name__ == "__main__":
    main()
