"""Independent exact arithmetic checks for the M19 finite-grid sampler."""

from __future__ import annotations

import argparse
from fractions import Fraction
import json
import math
from pathlib import Path
import re

GRID = 2 ** 53


def baseline_counts(policy):
    """Count half-open ordered f64 CDF bins including last-positive fallback."""
    if not policy or any(not math.isfinite(p) or p < 0 for p in policy):
        raise ValueError("invalid policy")
    positive = [index for index, probability in enumerate(policy) if probability > 0]
    if not positive or abs(sum(policy) - 1) > 1e-12:
        raise ValueError("invalid policy support")
    end = 0
    cumulative = 0.0
    counts = []
    for probability in policy:
        cumulative += probability
        next_end = min(GRID, math.ceil(Fraction.from_float(cumulative) * GRID))
        counts.append(next_end - end)
        end = next_end
    counts[positive[-1]] += GRID - end
    return counts


def proposal_counts(policy, selected_mask):
    baseline = baseline_counts(policy)
    selected = [index for index, count in enumerate(baseline)
                if count and selected_mask & (1 << index)]
    if not selected or len(policy) == 1:
        return baseline, baseline.copy()
    reserves = [(4 * count + 4) // 5 for count in baseline]
    residual = GRID - sum(reserves)
    total = sum(baseline[index] for index in selected)
    shares = {index: Fraction(residual * baseline[index], total) for index in selected}
    proposal = reserves.copy()
    for index, share in shares.items():
        proposal[index] += int(share)
    remaining = GRID - sum(proposal)
    order = sorted(selected, key=lambda index: (-(shares[index] % 1), index))
    for index in order[:remaining]:
        proposal[index] += 1
    assert sum(proposal) == GRID
    assert all((c == 0) == (q == 0) for c, q in zip(baseline, proposal))
    assert all(Fraction(c, q) <= Fraction(5, 4)
               for c, q in zip(baseline, proposal) if q)
    mixture = [Fraction(4 * c, 5) +
               (Fraction(GRID * c, 5 * total) if index in selected else 0)
               for index, c in enumerate(baseline)]
    assert sum(abs(Fraction(q) - expected) for q, expected in zip(proposal, mixture)) / GRID <= Fraction(1, 10**12)
    return baseline, proposal


def read_markers(log, marker):
    pattern = re.compile(rf"{re.escape(marker)} (\{{.*\}})")
    return [json.loads(match.group(1)) for match in pattern.finditer(log)]


def check_proposals(log):
    fixtures = read_markers(log, "M19_PROPOSAL")
    if not fixtures:
        raise ValueError("finite-grid Rust fixture markers missing")
    for fixture in fixtures:
        baseline, proposal = proposal_counts(fixture["policy"], fixture["selected_mask"])
        if fixture["baseline"][:len(baseline)] != baseline or fixture["proposal"][:len(proposal)] != proposal or any(
            fixture["baseline"][len(baseline):] + fixture["proposal"][len(proposal):]
        ):
            raise ValueError(f"finite-grid allocation mismatch: {fixture}")
    return len(fixtures)


def weighted_reference():
    """Enumerate both opponent outcomes in the independently specified tree."""
    baseline, proposal = proposal_counts([.5, .5], 1)
    reference = [Fraction(0)] * 4
    corrected = reference.copy()
    for root in range(2):
        if root == 1:
            continue  # This branch terminates before either target.
        for child in range(2):
            left = Fraction(4 if child == 0 else 0)
            right = Fraction(5)  # Forced transition, target B policy (1/4, 3/4).
            b_regrets = [Fraction(-3), Fraction(1)]
            a_value = left / 4 + 3 * right / 4
            direct = [left - a_value, right - a_value, *b_regrets]
            direct_probability = Fraction(baseline[root] * baseline[child], GRID**2)
            for index, value in enumerate(direct):
                reference[index] += direct_probability * value

            upstream = Fraction(baseline[root], proposal[root])
            downstream = Fraction(baseline[child], proposal[child])
            corrected_left = downstream * left
            corrected_value = corrected_left / 4 + 3 * right / 4
            deltas = [corrected_left - corrected_value, right - corrected_value, *b_regrets]
            sampled_probability = Fraction(proposal[root] * proposal[child], GRID**2)
            for index, delta in enumerate(deltas):
                corrected[index] += sampled_probability * upstream * delta
    assert reference == corrected
    return reference


def biased_references():
    """Compute each intentionally incorrect estimator using rational arithmetic."""
    baseline, proposal = proposal_counts([.5, .5], 1)
    names = ("omitted_upstream", "omitted_downstream", "double_weight",
             "sibling_leakage", "proposal_for_regret_matching")
    references = {name: [Fraction(0)] * 4 for name in names}
    root_ratio = Fraction(baseline[0], proposal[0])
    for child in range(2):
        downstream = Fraction(baseline[child], proposal[child])
        mass = Fraction(proposal[0] * proposal[child], GRID**2)
        leaf = Fraction(4 if child == 0 else 0)
        for name in names:
            matching = Fraction(2, 5) if name == "proposal_for_regret_matching" else Fraction(1, 4)
            right = 2 * matching + 6 * (1 - matching)
            left = leaf if name == "omitted_downstream" else leaf * downstream
            value = matching * left + (1 - matching) * right
            prefix = {
                "omitted_upstream": Fraction(1),
                "double_weight": root_ratio**2,
                "sibling_leakage": root_ratio * downstream,
            }.get(name, root_ratio)
            for index, delta in enumerate((left - value, right - value, 2 - right, 6 - right)):
                references[name][index] += mass * prefix * delta
    return references


def check_weighted_oracle(log):
    fixtures = read_markers(log, "M19_ORACLE")
    if len(fixtures) != 1:
        raise ValueError("expected one independent Rust weighted-oracle marker")
    fixture = fixtures[0]
    expected = weighted_reference()

    def matches(values):
        return len(values) == len(expected) and all(
            math.isfinite(value) and abs(value - float(answer)) <= 1e-10
            for value, answer in zip(values, expected)
        )

    if not matches(fixture["baseline"]) or not matches(fixture["corrected"]):
        raise ValueError("weighted oracle differs from independent rational enumeration")
    negatives = {negative["name"]: negative["values"] for negative in fixture["negative_controls"]}
    biased = biased_references()
    if negatives.keys() != biased.keys():
        raise ValueError("weighted oracle negative control identities changed")
    for name, negative in negatives.items():
        if len(negative) != len(expected) or matches(negative) or any(
            not math.isfinite(value) or abs(value - float(answer)) > 1e-10
            for value, answer in zip(negative, biased[name])
        ):
            raise ValueError(f"weighted oracle negative control mismatch: {name}")
    chance_reference = [Fraction(0), Fraction(1, 2) * (
        Fraction(1, 4) * 8 + Fraction(3, 4) * (-4))]
    if fixture["chance_zero_reach"] != [float(value) for value in chance_reference]:
        raise ValueError("chance/zero-reach target regression")
    return [str(value) for value in expected]


def audit(log):
    traces = read_markers(log, "M19_TRACE_ORACLE")
    if len(traces) != 1 or any(traces[0][field] <= 0 for field in (
        "sampled_examples", "weighted_targets", "unit_targets"
    )):
        raise ValueError("actual traversal trace oracle evidence missing")
    return {"proposal_fixtures": check_proposals(log),
            "weighted_rational_reference": check_weighted_oracle(log),
            "trace_oracle": traces[0]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    args = parser.parse_args()
    log = args.log.read_text(encoding="utf-8")
    print(json.dumps(audit(log), sort_keys=True))


if __name__ == "__main__":
    main()
