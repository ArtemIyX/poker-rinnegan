"""Independently verify Phase 23 group-bootstrap arithmetic and golden draws.

Produce the fixtures with RINNEGAN_M16_GOLDEN_DIR set and:
    cargo test --release --locked -p rinnegan-arena bootstrap::tests::golden_cross_check
Then run:
    python scripts/verification/paired_statistics.py <golden-dir>

For held-out reports and saved complete group envelopes:
    python scripts/verification/paired_statistics.py --report <analysis.json> --groups <directory>
"""
import argparse
from fractions import Fraction
import json
import math
from pathlib import Path
import statistics

MASK = (1 << 64) - 1
ROTATIONS = 6
BIG_BLIND_CHIPS = 100
RESAMPLES = 10_000
SEATS = ("BTN", "SB", "BB", "UTG", "HJ", "CO")
FIXTURES = ("zero_variance", "negative_utility", "asymmetric_outliers",
            "swapped_arms", "inconclusive", "team_per_player")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def close(actual, expected, field):
    require(math.isclose(actual, expected, rel_tol=1e-12, abs_tol=1e-12),
            f"{field}: {actual} != {expected}")


def splitmix64(seed):
    """Independent unsigned-64 reference generator."""
    state = seed
    while True:
        state = (state + 0x9E3779B97F4A7C15) & MASK
        value = (state ^ (state >> 30)) * 0xBF58476D1CE4E5B9 & MASK
        value = (value ^ (value >> 27)) * 0x94D049BB133111EB & MASK
        yield value ^ (value >> 31)


def bounded_indices(seed, n):
    threshold = (1 << 64) % n
    for value in splitmix64(seed):
        if value >= threshold:
            yield value % n


def classify(lower, upper):
    if lower > Fraction(5, 1000):
        return "supported_improvement"
    if upper < 0:
        return "supported_loss"
    if upper < Fraction(5, 1000):
        return "evidence_against_improvement"
    return "inconclusive"


def percentile(ordered_totals, probability, divisor):
    index = (len(ordered_totals) - 1) * probability
    low = math.floor(index)
    high = math.ceil(index)
    return ((1 - index + low) * ordered_totals[low]
            + (index - low) * ordered_totals[high]) / divisor


def verify(groups, report, draw_file=None):
    groups = sorted(groups, key=lambda group: group["group_id"])
    n = len(groups)
    require(2 <= n <= 8192, "invalid sample count")
    require(len({group["group_id"] for group in groups}) == n, "duplicate group ID")
    candidate = [sum(group["candidate"][seat] for group in groups) for seat in range(ROTATIONS)]
    incumbent = [sum(group["incumbent"][seat] for group in groups) for seat in range(ROTATIONS)]
    differences = [sum(group["candidate"]) - sum(group["incumbent"]) for group in groups]
    focal_count = report["focal_players_per_arm_hand"]
    require(focal_count in (1, 3), "invalid focal player count")
    divisor = n * ROTATIONS * BIG_BLIND_CHIPS * focal_count
    mean = Fraction(sum(differences), divisor)
    group_means = [Fraction(value, ROTATIONS * BIG_BLIND_CHIPS * focal_count)
                   for value in differences]
    sd = statistics.stdev(group_means)

    require(report["groups"] == n, "group count mismatch")
    require(report["hands"] == n * ROTATIONS * 2, "hand count mismatch")
    require(report["big_blind_chips"] == BIG_BLIND_CHIPS, "big blind mismatch")
    require(report["candidate_net_chips"] == sum(candidate), "candidate chip mismatch")
    require(report["incumbent_net_chips"] == sum(incumbent), "incumbent chip mismatch")
    require(report["paired_net_chips"] == sum(differences), "paired chip mismatch")
    close(report["candidate_bb_per_hand"], Fraction(sum(candidate), divisor), "candidate utility")
    close(report["incumbent_bb_per_hand"], Fraction(sum(incumbent), divisor), "incumbent utility")
    close(report["mean_bb_per_hand"], mean, "mean BB/hand")
    close(report["mean_bb_per_100"], mean * 100, "mean BB/100")
    close(report["mean_mbb_per_hand"], mean * 1000, "mean mBB/hand")
    close(report["group_sd_bb_per_hand"], sd, "group SD")
    close(report["standard_error_bb_per_hand"], sd / math.sqrt(n), "standard error")
    require(len(report["positions"]) == ROTATIONS, "position count mismatch")
    for seat, position in enumerate(report["positions"]):
        difference = candidate[seat] - incumbent[seat]
        require(position["position"] == SEATS[seat], "position order mismatch")
        require(position["candidate_net_chips"] == candidate[seat], "position candidate mismatch")
        require(position["incumbent_net_chips"] == incumbent[seat], "position incumbent mismatch")
        require(position["paired_net_chips"] == difference, "position difference mismatch")
        close(position["paired_bb_per_hand_at_position"],
              Fraction(difference, n * BIG_BLIND_CHIPS * focal_count), "position utility")
        close(position["contribution_bb_per_hand"], Fraction(difference, divisor),
              "position contribution")

    require(report["bootstrap_generator"] == "splitmix64-v1", "unknown generator")
    require(report["bootstrap_resamples"] == RESAMPLES, "unexpected resample count")
    expected = bounded_indices(report["bootstrap_effective_seed"], n)
    totals = []
    if draw_file is None:
        for _ in range(RESAMPLES):
            totals.append(sum(differences[next(expected)] for _ in range(n)))
    else:
        with Path(draw_file).open(encoding="utf-8") as file:
            for index, line in enumerate(file):
                draws = json.loads(line)
                require(index < RESAMPLES, "too many resamples")
                require(len(draws) == n, "wrong resample size")
                require(draws == [next(expected) for _ in range(n)],
                        f"deterministic index mismatch in resample {index}")
                totals.append(sum(differences[i] for i in draws))
    require(len(totals) == RESAMPLES, "missing resamples")
    totals.sort()
    lower = percentile(totals, Fraction(1, 40), divisor)
    upper = percentile(totals, Fraction(39, 40), divisor)
    close(report["lower_bb_per_hand"], lower, "lower percentile")
    close(report["upper_bb_per_hand"], upper, "upper percentile")
    require(report["superiority"] == classify(lower, upper), "superiority label mismatch")
    require(report["noninferiority_statistical_gate"] == (lower > Fraction(-5, 1000)),
            "noninferiority gate mismatch")
    return mean, lower, upper


def load_group_utilities(directory, study_hash, focal_count):
    """Independently reduce the seat utility arrays in complete group envelopes."""
    require(focal_count in (1, 3), "invalid focal player count")
    groups = []
    for path in sorted(directory.glob("group-*.json")):
        envelope = json.loads(path.read_text(encoding="utf-8"))
        record = envelope["record"]
        group_id = record["group_id"]
        require(envelope["schema"] == 2 and envelope["complete"] is True,
                f"incomplete or incompatible envelope for group {group_id}")
        require(record["focal_count"] == focal_count, f"layout mismatch at group {group_id}")
        require(record["study_hash"] == study_hash, f"mixed study at group {group_id}")
        require(path.name == f"group-{group_id:020}.json", "group file name mismatch")
        pairs = record["pairs"]
        require([pair["rotation"] for pair in pairs] == list(range(ROTATIONS)),
                f"rotation mismatch at group {group_id}")
        group = {"group_id": group_id, "candidate": [0] * ROTATIONS,
                 "incumbent": [0] * ROTATIONS}
        for pair in pairs:
            rotation = pair["rotation"]
            selected = [(rotation + 2 * player) % ROTATIONS for player in range(focal_count)]
            for arm in ("candidate", "incumbent"):
                utilities = pair[arm]["utilities"]
                seats = pair[arm]["seats"]
                require(len(utilities) == ROTATIONS and all(isinstance(value, int)
                        and -10_000 <= value <= 50_000 for value in utilities),
                        f"out-of-range chip utility in group {group_id}")
                require(sum(utilities) == 0, f"non-zero-sum hand in group {group_id}")
                require(len(seats) == ROTATIONS and all(seats[seat] == seats[rotation]
                        for seat in selected), f"inconsistent focal team at group {group_id}")
                for seat in selected:
                    group[arm][seat] += utilities[seat]
        groups.append(group)
    return groups


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("golden_dir", nargs="?", type=Path)
    parser.add_argument("--report", type=Path)
    parser.add_argument("--groups", type=Path)
    args = parser.parse_args()
    if args.report is not None or args.groups is not None:
        if args.report is None or args.groups is None or args.golden_dir is not None:
            parser.error("--report and --groups must be used together")
        evidence = json.loads(args.report.read_text(encoding="utf-8"))
        report = evidence["statistics"]
        groups = load_group_utilities(args.groups, evidence["study_hash"],
                                      report["focal_players_per_arm_hand"])
        verify(groups, report)
        print(json.dumps({"study_id": report["study_id"], "groups": len(groups),
                          "resamples": RESAMPLES, "arithmetic": "fraction reference",
                          "status": "pass"}))
        return
    if args.golden_dir is None:
        parser.error("provide a golden directory or actual report and groups")
    outcomes = {}
    for name in FIXTURES:
        evidence = json.loads((args.golden_dir / f"{name}.json").read_text(encoding="utf-8"))
        outcomes[name] = verify(evidence["groups"], evidence["analysis"],
                                args.golden_dir / f"{name}-draws.jsonl")
    require(outcomes["zero_variance"] == (Fraction(2, 100),) * 3, "unit conversion mismatch")
    mean, lower, upper = outcomes["asymmetric_outliers"]
    require(outcomes["swapped_arms"] == (-mean, -upper, -lower), "arm swap asymmetry")
    require(outcomes["negative_utility"][2] < 0, "negative fixture interval")
    require(outcomes["team_per_player"][0] == Fraction(2, 100), "team normalization mismatch")
    require(classify(*outcomes["inconclusive"][1:]) == "inconclusive", "inconclusive fixture")
    print(json.dumps({"verified_fixtures": list(outcomes), "resamples_each": RESAMPLES,
                      "arithmetic": "fraction reference", "status": "pass"}))


if __name__ == "__main__":
    main()
