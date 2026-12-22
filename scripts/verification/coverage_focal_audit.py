"""Independently reduce immutable Phase 23 focal/shadow observations."""
from __future__ import annotations

import argparse
from collections import Counter, defaultdict
import hashlib
import json
from pathlib import Path
import re

from paired_arena import publish
from verify import ROOT, require_matching, sha256

CATEGORIES = ("exact", "unseen_history", "unseen_bucket", "undefined_average",
              "forced", "off_tree", "incompatible", "invalid")
STREETS = range(4)
ARMS = range(2)
SEATS = range(6)
STRATUM = ("arm", "seat", "street", "pot_category", "stack_pot_ratio")
HEX_DIGEST = re.compile(r"[0-9a-f]{64}")


def rate(counts):
    counts = {category: counts[category] for category in CATEGORIES}
    exact = counts["exact"]
    eligible = exact + counts["unseen_history"] + counts["unseen_bucket"]
    fallback = eligible - exact + counts["undefined_average"]
    return {
        "counts": dict(counts, attempts=sum(counts.values())),
        "coverage": exact / eligible if eligible else None,
        "fallback_exposure": fallback / (exact + fallback) if exact + fallback else None,
    }


def actual_gate(counts):
    return (not any(counts[key] for key in ("off_tree", "invalid", "incompatible"))
            and counts["exact"] > sum(counts[key] for key in (
                "unseen_history", "unseen_bucket", "undefined_average")))


def reduce_observations(directory, study_hash, groups):
    actual = defaultdict(Counter)
    shadow = defaultdict(Counter)
    strata = defaultdict(Counter)
    keys = [set() for _ in STREETS]
    seats = [set() for _ in STREETS]
    matches = Counter()
    archive_digest = hashlib.sha256()
    paths = sorted(directory.glob("group-*.json"))
    require_matching(len(paths), groups, "complete primary inventory")
    for group_id, path in enumerate(paths):
        require_matching(path.name, f"group-{group_id:020}.json", "group file sequence")
        data = path.read_bytes()
        archive_digest.update(hashlib.sha256(data).digest())
        envelope = json.loads(data)
        require_matching((envelope["schema"], envelope["complete"]), (2, True),
                         "complete schema v2 group")
        record = envelope["record"]
        require_matching((record["group_id"], record["study_hash"], record["focal_count"]),
                         (group_id, study_hash, 1), "frozen primary identity")
        require_matching([pair["rotation"] for pair in record["pairs"]], list(SEATS),
                         "group rotation sequence")
        for pair in record["pairs"]:
            for arm, name in enumerate(("candidate", "incumbent")):
                for observation in pair[name]["coverage"]:
                    seat = observation["seat"]
                    street = observation["street"]
                    classifications = observation["categories"]
                    key = observation["matched_exact_key"]
                    require_matching((observation["arm"], seat), (arm, pair["rotation"]),
                                     "focal arm and seat")
                    if street not in STREETS or len(classifications) != 2 or any(
                            item not in CATEGORIES for item in classifications):
                        raise ValueError("invalid coverage observation")
                    if (key is not None) != (classifications == ["exact", "exact"]):
                        raise ValueError("inconsistent matched key")
                    actual[arm, street][classifications[arm]] += 1
                    stratum = tuple(observation[field] for field in STRATUM)
                    for policy, category in enumerate(classifications):
                        shadow[arm, street, policy][category] += 1
                        strata[stratum, policy][category] += 1
                    if key is not None:
                        if not HEX_DIGEST.fullmatch(key):
                            raise ValueError("invalid semantic key digest")
                        keys[street].add(key)
                        seats[street].add(seat)
                        matches[street] += 1
    matched = [
        {"distinct_keys": len(keys[street]), "attempts": matches[street],
         "seats": sorted(seats[street]),
         "meets_gate": len(keys[street]) >= 32 and len(seats[street]) == 6}
        for street in STREETS
    ]
    stratified = []
    for stratum in sorted({stratum for stratum, _ in strata}):
        stratified.append({
            "stratum": dict(zip(STRATUM, stratum)),
            "actual": rate(strata[stratum, stratum[0]]),
            "shadow": [rate(strata[stratum, policy]) for policy in ARMS],
        })
    return {
        "actual_by_arm_street": [[rate(actual[arm, street]) for street in STREETS] for arm in ARMS],
        "shadow_by_arm_street": [[[rate(shadow[arm, street, policy]) for policy in ARMS]
                                  for street in STREETS] for arm in ARMS],
        "strata": stratified,
        "matched": matched,
        "matched_gate": all(row["meets_gate"] for row in matched),
        "actual_gate": all(actual_gate(actual[arm, street]) for arm in ARMS for street in STREETS),
    }, archive_digest.hexdigest()


def verify_primary(phase23, output):
    report_path = phase23 / "primary/analysis.json"
    archived = json.loads(report_path.read_text(encoding="utf-8"))
    report, digest = reduce_observations(phase23 / "primary/groups", archived["study_hash"], 8192)
    expected = archived["coverage"]
    for field in ("actual_by_arm_street", "shadow_by_arm_street", "matched", "matched_gate",
                  "actual_gate"):
        require_matching(report[field], expected[field], f"independent focal {field}")
    def sort_strata(rows):
        return sorted(rows, key=lambda row: tuple(row["stratum"][field] for field in STRATUM))
    require_matching(sort_strata(report["strata"]), sort_strata(expected["strata"]),
                     "independent focal strata")
    require_matching(report["actual_gate"], False, "frozen played coverage refusal")
    receipt = {
        "schema": "coverage-progression-focal-audit-v1",
        "study_hash": archived["study_hash"],
        "groups": 8192,
        "hands": 8192 * 12,
        "analysis_sha256": sha256(report_path),
        "ordered_group_sha256_chain": digest,
        "coverage": report,
        "status": "pass",
    }
    publish(output, receipt)
    return receipt


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--phase23", type=Path, default=ROOT / "target/verification/m16")
    parser.add_argument("--out", type=Path,
                        default=ROOT / "target/verification/m16-5/focal-audit.json")
    args = parser.parse_args()
    receipt = verify_primary(args.phase23, args.out)
    print(json.dumps({key: receipt[key] for key in ("groups", "hands", "status")}))


if __name__ == "__main__":
    main()
