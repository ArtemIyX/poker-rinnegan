"""Sequential immutable coverage replay for the Milestone 16.5 frozen corpora."""
from __future__ import annotations

import argparse
from itertools import zip_longest
import json
from pathlib import Path
import time

import coverage_qualification as q
import paired_arena as paired
import verify as v

ROOT = v.ROOT
ARCHIVE = ROOT / "target/verification/m15/qualification"
FORMATS = ("phase22", "phase23", "supplemental")
STREETS = ("preflop", "flop", "turn", "river")
SEATS = ("BTN", "SB", "BB", "UTG", "HJ", "CO")


def original_counts(counts):
    return {**{field: counts[field] for field in (
        "attempts", "exact", "forced", "unseen_bucket", "undefined_average", "off_tree")},
        "unseen_history": counts["missing_edge"] + counts["missing_decision"],
        "invalid": counts["invalid"]}


def verify_counts(diagnostic, expected, label):
    for field, value in original_counts(diagnostic).items():
        v.require_matching(value, expected[field], f"{label} {field}")


def verify_phase22(report, original, label):
    verify_counts(report["total"]["counts"], original["total"], label)
    for street in range(4):
        for seat in range(6):
            verify_counts(report["by_street_seat"][street][seat]["counts"],
                          original["by_street_seat"][street][seat], f"{label} {street}/{seat}")


def verify_phase23(report, original, arm, label):
    v.require_matching(report["corpus_digest"], original["digest"], f"{label} corpus digest")
    v.require_matching(report["total"]["counts"]["attempts"], original["queries"],
                       f"{label} query count")
    for street in range(4):
        cells = [cell["counts"] for cell in report["by_street_seat"][street]]
        totals = {field: sum(cell[field] for cell in cells) for field in cells[0]}
        verify_counts(totals, original["coverage"]["shadow_by_arm_street"][0][street][arm]["counts"],
                      f"{label} {STREETS[street]}")


def matched_keys(left, right):
    """Match original query identity, then deduplicate exact semantic keys."""
    keys = [set() for _ in STREETS]
    seats = [set() for _ in STREETS]
    attempts = [0 for _ in STREETS]
    with left.open(encoding="utf-8") as lhs, right.open(encoding="utf-8") as rhs:
        left_binding, right_binding = json.loads(next(lhs)), json.loads(next(rhs))
        for field in ("version", "artifact", "rules", "menu"):
            v.require_matching(left_binding[field], right_binding[field], f"matched {field}")
        for a_line, b_line in zip_longest(lhs, rhs):
            if a_line is None or b_line is None:
                raise RuntimeError("matched corpus length differs")
            a, b = json.loads(a_line), json.loads(b_line)
            for field in ("index", "query_digest", "street", "seat", "semantic_key"):
                v.require_matching(a[field], b[field], f"matched query {field}")
            if a["category"] == b["category"] == "exact":
                street = a["street"]
                if not a["semantic_key"]:
                    raise RuntimeError("exact observation missing semantic key")
                keys[street].add(a["semantic_key"])
                seats[street].add(a["seat"])
                attempts[street] += 1
    return keys, seats, attempts


def matched_summary(*corpora):
    result = []
    for street in range(4):
        keys = set().union(*(corpus[0][street] for corpus in corpora))
        seats = set().union(*(corpus[1][street] for corpus in corpora))
        result.append({"distinct_keys": len(keys), "seats": sorted(seats),
                       "attempts": sum(corpus[2][street] for corpus in corpora),
                       "meets_gate": len(keys) >= 32 and len(seats) == 6})
    return result


def phase22_reference(label):
    # Phase 22 cross-seed R1 replications compare with seed 17; R2/R3
    # comparisons use the same-seed R1 control.
    if "-R1-" in label:
        return "primary-R1-17-1-f32"
    return label.replace("-R2-", "-R1-").replace("-R3-", "-R1-") + "-f32"


def frozen_policies(inputs):
    labels = [study["candidate"] for study in q.frozen_studies(paired.read(q.BASE_PROTOCOL))
              if study["id"].startswith("progression-")]
    v.require_matching(len(set(labels)), 9, "qualified 100K policy count")
    return {label: inputs["policies"][label] for label in labels}


def input_paths(policy, inputs):
    fields = {
        "blueprint": (policy["path"], policy["sha256"]),
        "model": (policy["model"], policy["model_sha256"]),
        "rules": (inputs["rules"], inputs["rules_sha256"]),
    }
    paths = {}
    for key, (relative, digest) in fields.items():
        path = ROOT / relative
        v.require_matching(v.sha256(path), digest, f"qualified {key}")
        paths[key] = path
    return paths


def once(exe, out, arguments, binding, output_name=None):
    """Reuse only a hash-verified completed receipt; retain interrupted attempts."""
    out.mkdir(parents=True, exist_ok=True)
    paired.publish(out / "binding.json", binding)
    receipt_path = out / "complete.json"
    if receipt_path.exists():
        receipt = paired.read(receipt_path)
        if output_name:
            output = out / output_name
            v.require_matching(v.sha256(output), receipt["output_sha256"], "completed replay output")
        return receipt
    # A previous interruption may have published the file but not the receipt.
    # Preserve it and require an independent, byte-identical fresh replay.
    attempt = out / f"attempt-{time.time_ns()}"
    attempt.mkdir()
    target = attempt / output_name if output_name else None
    if target:
        arguments = [*arguments, "--output", target]
    result, memory = paired.sampled_command(exe, arguments, attempt, "arena")
    receipt = {"result": result, "measurement": memory}
    if target:
        destination = out / output_name
        digest = v.sha256(target)
        if destination.exists():
            v.require_matching(v.sha256(destination), digest, "interrupted output reproduction")
        else:
            destination.hardlink_to(target)
        receipt["output_sha256"] = digest
        receipt["output_bytes"] = destination.stat().st_size
    paired.publish(receipt_path, receipt)
    return receipt


def create_corpus(exe, out, binding, rules):
    out.mkdir(parents=True, exist_ok=True)
    receipt = once(exe, out / "corpus", ["supplemental-corpus", "--rules", rules],
                   binding, "supplemental.jsonl")
    corpus = out / "corpus/supplemental.jsonl"
    copy = once(exe, out / "corpus-independent", ["supplemental-corpus", "--rules", rules],
                binding, "supplemental.jsonl")
    v.require_matching(receipt["output_sha256"], copy["output_sha256"], "deterministic corpus")
    return corpus


def diagnostic(exe, out, label, policy, inputs, format_name, corpus, common_binding):
    paths = input_paths(policy, inputs)
    arguments = ["coverage-diagnostics", "--blueprint", paths["blueprint"],
                 "--rules", paths["rules"], "--model", paths["model"], "--format", format_name]
    if corpus is not None:
        arguments += ["--corpus", corpus]
    binding = {**common_binding, "policy": label, "blueprint_sha256": policy["sha256"],
               "model_sha256": policy["model_sha256"], "format": format_name,
               "corpus_sha256": v.sha256(corpus) if corpus else None}
    directory = out / label / format_name
    receipt = once(exe, directory, arguments, binding, "diagnostics.jsonl")
    report = receipt["result"]
    v.require_matching(report["diagnostic_only"], True, "diagnostic claim boundary")
    v.require_matching(report["aggregate_limit_bytes"], q.ARENA_LIMIT, "arena aggregate limit")
    charge = sum(report[field] for field in (
        "index_bytes", "model_bytes", "query_scratch_bytes", "analysis_reserved_bytes"))
    if charge > q.ARENA_LIMIT:
        raise RuntimeError("diagnostic category reservation above aggregate limit")
    if format_name == "supplemental":
        v.require_matching(report["hands_by_stratum"], [1024] * 4, "supplemental stratum hands")
    return report, directory / "diagnostics.jsonl"


def run(exe, out, progression_inputs=None, corpus_only=False):
    frozen = q.contract()
    base = paired.read(q.BASE_INPUTS)
    v.require_matching(base["protocol_sha256"], frozen["phase23"]["sha256"], "original protocol")
    v.require_matching(v.sha256(ROOT / base["rules"]), base["rules_sha256"], "frozen rules")
    v.require_matching(v.sha256(ROOT / base["corpus"]), base["corpus_sha256"], "original Phase 22 corpus")
    common = {"arena_sha256": v.sha256(exe), "protocol_sha256": v.sha256(q.PROTOCOL),
              "phase23_inputs_sha256": v.sha256(q.BASE_INPUTS)}
    out.mkdir(parents=True, exist_ok=True)
    with q._lock_file(out / "coverage.lock"):
        corpus = create_corpus(exe, out, common, ROOT / base["rules"])
        print(f"Frozen supplemental corpus: {corpus}", flush=True)
        if corpus_only:
            return
        original_matched_path = ARCHIVE / "matched-coverage.json"
        original_coverage_path = ARCHIVE / "coverage.json"
        for path in (original_matched_path, original_coverage_path):
            v.require_matching(v.sha256(path), base["archive_receipts"][path.name], path.name)
        original = paired.read(original_coverage_path)
        original_matched = paired.read(original_matched_path)
        probes = paired.read(q.BASE_OUT / "primary-probes.json")

        # Reproduce all existing Phase 22 artifact reports without editing them.
        for label, policy in base["policies"].items():
            paths = input_paths(policy, base)
            receipt = once(exe, out / "phase22-original" / label, [
                "coverage", "--blueprint", paths["blueprint"], "--rules", paths["rules"],
                "--model", paths["model"], "--corpus", ROOT / base["corpus"]],
                {**common, "policy": label, "blueprint_sha256": policy["sha256"],
                 "model_sha256": policy["model_sha256"], "corpus_sha256": base["corpus_sha256"]})
            v.require_matching(receipt["result"], original[label], f"{label} original Phase 22 report")

        policies = frozen_policies(base)
        recovered = {}
        if progression_inputs:
            snapshot = paired.read(progression_inputs)
            v.require_matching(snapshot["protocol_sha256"], frozen["phase23"]["sha256"],
                               "recovered protocol")
            recovered = snapshot["policies"]
            expected = {study["incumbent"] for study in q.frozen_studies(paired.read(q.BASE_PROTOCOL))}
            if not set(recovered) <= expected:
                raise RuntimeError("unapproved recovered policy")
            policies.update(recovered)
        reports = {}
        outputs = {}
        # Replay original corpora for every policy first. Interpret supplemental
        # only after the archived shared-corpus results have reproduced.
        for format_name, source in (("phase22", ROOT / base["corpus"]), ("phase23", None)):
            for label, policy in policies.items():
                report, path = diagnostic(exe, out / "policies", label, policy, base,
                                          format_name, source, common)
                reports[label, format_name] = report
                outputs[label, format_name] = path
                if format_name == "phase22" and label in original:
                    verify_phase22(report, original[label], label)
                if format_name == "phase23" and label in ("primary-R3-17-1-f32", "primary-R1-17-1-f32"):
                    verify_phase23(report, probes["diagnostic"], 0 if "R3" in label else 1, label)
                if format_name == "phase22" and label in ("primary-R3-17-1-f32", "primary-R1-17-1-f32"):
                    verify_phase23(report, probes["phase22"], 0 if "R3" in label else 1, label)
        for label, expected in original_matched.items():
            reference = phase22_reference(label)
            candidate = label + "-f32"
            matching = matched_summary(matched_keys(outputs[reference, "phase22"],
                                                     outputs[candidate, "phase22"]))
            for street, result in zip(STREETS, matching):
                v.require_matching({"matched_distinct_keys": result["distinct_keys"],
                    "matched_seats": sorted(SEATS[seat] for seat in result["seats"]),
                    "conclusive": result["meets_gate"]}, expected[street],
                    f"{candidate} Phase 22 matched {street}")
        primary_matches = [matched_keys(outputs["primary-R1-17-1-f32", format_name],
                                       outputs["primary-R3-17-1-f32", format_name])
                           for format_name in ("phase22", "phase23")]
        for corpus_match, probe_name in zip(primary_matches, ("phase22", "diagnostic")):
            v.require_matching(matched_summary(corpus_match), probes[probe_name]["coverage"]["matched"],
                               f"original {probe_name} matched coverage")
        combined = matched_summary(*primary_matches)
        v.require_matching(combined, probes["combined_matched"], "original combined matched coverage")
        v.require_matching(all(row["meets_gate"] for row in combined), probes["combined_matched_gate"],
                           "original combined gate")
        paired.publish(out / "original-replay.json", {
            "phase22_policy_reports": len(original), "phase22_matched_pairs": len(original_matched),
            "phase23_combined_matched": combined, "phase23_combined_gate": probes["combined_matched_gate"],
            "primary_probes_sha256": v.sha256(q.BASE_OUT / "primary-probes.json"),
            "phase22_coverage_sha256": v.sha256(original_coverage_path),
            "phase22_matched_sha256": v.sha256(original_matched_path),
        })

        for label, policy in policies.items():
            report, path = diagnostic(exe, out / "policies", label, policy, base,
                                      "supplemental", corpus, common)
            reports[label, "supplemental"] = report
            outputs[label, "supplemental"] = path
        transitions = {}
        pairs = [(phase22_reference(label), label + "-f32") for label in original_matched]
        pairs += [(study["incumbent"], study["candidate"])
                  for study in q.frozen_studies(paired.read(q.BASE_PROTOCOL))
                  if study["incumbent"] in recovered]
        for before, after in pairs:
            for format_name in FORMATS:
                a, b = outputs[before, format_name], outputs[after, format_name]
                receipt = once(exe, out / "transitions" / f"{before}--{after}" / format_name,
                    ["coverage-transitions", "--before", a, "--after", b],
                    {**common, "before_sha256": v.sha256(a), "after_sha256": v.sha256(b)})
                transitions[f"{before}--{after}/{format_name}"] = receipt["result"]
        summary = {
            "status": "ok", "diagnostic_only": True, **common,
            "policies": list(policies), "recovered": list(recovered), "corpus_sha256": v.sha256(corpus),
            "reports": {f"{label}/{format_name}": report for (label, format_name), report in reports.items()},
            "transitions": transitions, "original_replay_sha256": v.sha256(out / "original-replay.json"),
        }
        paired.publish(out / f"summary-{time.time_ns()}.json", summary)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arena", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=q.DEFAULT_OUT / "coverage")
    parser.add_argument("--progression-inputs", type=Path)
    parser.add_argument("--corpus-only", action="store_true")
    args = parser.parse_args()
    run(args.arena.resolve(), args.out.resolve(), args.progression_inputs, args.corpus_only)


if __name__ == "__main__":
    main()
