"""Independent exact-dyadic binary64-add/binary32-narrow oracle."""
from collections import defaultdict
from fractions import Fraction
import hashlib
from itertools import zip_longest
import json
import math
from pathlib import Path
import statistics

from integer_regrets import read_json, v

F64 = (11, 52)
F32 = (8, 23)
F32_MAX_BITS = 0x7f7fffff
TRACE_UPDATES = 71361
TRACE_ACTIONS = 59115
TRACE_MANIFEST = "8a847d951373cdee95123496117dd52100e83c18aa9349574bcb9f942311214d"
TRACE_INVENTORY_SHA256 = "0b37f3a342dc356a154e1fbfd0efbd20129fac8adb1008e566b5e71e888b54be"


def power_of_two(exponent):
    return Fraction(1 << exponent, 1) if exponent >= 0 else Fraction(1, 1 << -exponent)


def exponent_of(value):
    """floor(log2(value)), using integer arithmetic only."""
    if value <= 0:
        raise ValueError("binary exponent requires a positive magnitude")
    exponent = value.numerator.bit_length() - value.denominator.bit_length()
    return exponent if value >= power_of_two(exponent) else exponent - 1


def decode(bits, layout):
    exponent_bits, fraction_bits = layout
    width = exponent_bits + fraction_bits + 1
    if type(bits) is not int or not 0 <= bits < 1 << width:
        raise ValueError("invalid IEEE bits")
    exponent_mask = (1 << exponent_bits) - 1
    fraction_mask = (1 << fraction_bits) - 1
    sign = bits >> (width - 1)
    exponent = (bits >> fraction_bits) & exponent_mask
    fraction = bits & fraction_mask
    bias = (1 << (exponent_bits - 1)) - 1
    if exponent == exponent_mask:
        raise ValueError("nonfinite IEEE bits")
    magnitude = ((1 << fraction_bits) | fraction) if exponent else fraction
    scale = exponent - bias - fraction_bits if exponent else 1 - bias - fraction_bits
    return (-1 if sign else 1) * magnitude * power_of_two(scale)


def round_ieee(value, layout, *, negative_zero=False):
    """Explicit nearest-even encoding, including subnormal and signed-zero cases."""
    exponent_bits, fraction_bits = layout
    sign_bit = 1 << (exponent_bits + fraction_bits)
    sign = sign_bit if value < 0 or (value == 0 and negative_zero) else 0
    magnitude = abs(value)
    if magnitude == 0:
        return sign
    bias = (1 << (exponent_bits - 1)) - 1
    exponent = max(1 - bias, exponent_of(magnitude))
    units = round(magnitude / power_of_two(exponent - fraction_bits))
    if units == 0:
        return sign
    if units < 1 << fraction_bits:
        return sign | units
    if units == 1 << (fraction_bits + 1):
        exponent += 1
        units >>= 1
    if exponent > bias:
        return sign | (((1 << exponent_bits) - 1) << fraction_bits)
    return sign | ((exponent + bias) << fraction_bits) | (units - (1 << fraction_bits))


def negative_zero(bits, layout):
    exponent_bits, fraction_bits = layout
    return bits == 1 << (exponent_bits + fraction_bits)


def add64(old_bits, layout, delta_bits):
    old = decode(old_bits, layout)
    delta = decode(delta_bits, F64)
    combined = old + delta
    return round_ieee(combined, F64, negative_zero=negative_zero(old_bits, layout)
                      and negative_zero(delta_bits, F64))


def next32(old_bits, delta_bits):
    candidate_bits = add64(old_bits, F32, delta_bits)
    candidate = decode(candidate_bits, F64)
    if abs(candidate) > decode(F32_MAX_BITS, F32):
        raise OverflowError("candidate outside finite binary32 range")
    next_bits = round_ieee(candidate, F32, negative_zero=negative_zero(candidate_bits, F64))
    decode(next_bits, F32)
    return candidate_bits, next_bits


def adjacent32(bits, direction):
    """Neighbor in a signed direction; refuse an infinite neighbor."""
    if direction not in (-1, 1):
        raise ValueError("invalid neighbor direction")
    if bits & 0x7fffffff == 0:
        neighbor = 1 if direction > 0 else 0x80000001
    else:
        neighbor = bits + (direction if bits & 0x80000000 == 0 else -direction)
    decode(neighbor, F32)
    return neighbor


def adjacent_error(candidate, next_bits):
    next_value = decode(next_bits, F32)
    error = next_value - candidate
    if error:
        neighbor = adjacent32(next_bits, -1 if error > 0 else 1)
        gap = abs(decode(neighbor, F32) - next_value)
        if abs(error) > gap / 2 or (abs(error) == gap / 2 and next_bits & 1):
            raise RuntimeError("nearest-even error exceeds adjacent representable midpoint")
    return error


def spacing_ratio(old_bits, delta):
    if not delta:
        return "zero"
    old = decode(old_bits, F32)
    direction = 1 if delta > 0 else -1
    try:
        neighbor = adjacent32(old_bits, direction)
    except ValueError:
        neighbor = adjacent32(old_bits, -direction)
    spacing = abs(decode(neighbor, F32) - old)
    ratio = abs(delta) / spacing
    if ratio < Fraction(1, 2):
        return "<0.5"
    if ratio == Fraction(1, 2):
        return "=0.5"
    if ratio < 1:
        return "0.5–1"
    if ratio < 2:
        return "1–2"
    return ">=2"


def prior_exponent(bits):
    value = decode(bits, F32)
    if not value:
        return "zero"
    return str(exponent_of(abs(value)))


def frequency_group(visits):
    return "1" if visits == 1 else "2–7" if visits < 8 else "8–31" if visits < 32 else ">=32"


def trace_rows(directory, durable=9600, schedule=96):
    """Validate original committed coverage; deduplicate exact retries."""
    expected = 0
    last_digest = None
    for path in sorted(directory.glob("pass-*.json")):
        envelope = read_json(path)
        first = envelope["first_pass"]
        if envelope["next_pass"] > durable:
            continue
        if envelope["next_pass"] != first + schedule or envelope["generation"] != first // schedule + 1:
            raise RuntimeError("invalid common trace epoch boundary")
        digest = hashlib.sha256(v.canonical_json(envelope).encode()).hexdigest()
        if first == expected - schedule:
            v.require_matching(digest, last_digest, "identical common trace duplicate")
            continue
        if first != expected:
            raise RuntimeError("missing or out-of-order common trace")
        last_digest = digest
        expected += schedule
        seen = set()
        for row in envelope["records"]:
            v.require_matching((row["generation"], row["next_pass"], row["pass_count"]),
                               (envelope["generation"], first, schedule), "common trace row boundary")
            if not 2 <= len(row["actions"]) == len(row["aggregate_bits"]) <= 5 or row["multiplicity"] <= 0:
                raise RuntimeError("invalid aggregate trace width or multiplicity")
            semantic = v.canonical_json(row["key"])
            if semantic in seen:
                raise RuntimeError("duplicated semantic row in common trace")
            seen.add(semantic)
            yield first, semantic, row
    if expected != durable:
        raise RuntimeError("common trace lacks complete durable epochs")


def reduction_statistics():
    return dict(actions=0, raw_contributions=0, tree_nodes=0, lost_operands=0,
                lost_absolute_operand_mass=Fraction(), rounded_nodes=0,
                signed_local_rounding_error=Fraction(), absolute_local_rounding_error=Fraction(),
                maximum_local_rounding_error=Fraction(), signed_aggregate_error=Fraction(),
                absolute_aggregate_error=Fraction(), maximum_aggregate_error=Fraction())


def reduction_precision(archived_directory, fresh_directory, output_path, *, durable=9600, expected_counts=None):
    """Independently reconstruct every f64 reduction node from visit-major raw bits."""
    groups = defaultdict(reduction_statistics)
    overall = reduction_statistics()
    worst = {"local": None, "aggregate": None}
    distinct = set()

    with output_path.open("x", encoding="utf-8") as output:
        archive_rows = trace_rows(archived_directory, durable)
        fresh_rows = trace_rows(fresh_directory, durable)
        for old, new in zip_longest(archive_rows, fresh_rows):
            if old is None or new is None:
                raise RuntimeError("fresh common trace differs from archived row coverage")
            first, semantic, archived = old
            fresh_first, fresh_semantic, fresh = new
            v.require_matching((first, semantic), (fresh_first, fresh_semantic), "fresh trace row sequence")
            v.require_matching(archived, {name: value for name, value in fresh.items() if name != "contribution_bits"},
                               "fresh f64 aggregate trace bytes and multiplicity")
            width, multiplicity = len(fresh["actions"]), fresh["multiplicity"]
            bits = fresh.get("contribution_bits")
            if not isinstance(bits, list) or len(bits) != width * multiplicity:
                raise RuntimeError("missing complete raw visit-major contribution bits")
            street = str(fresh["key"]["street"])
            targets = (overall, groups[street])
            for action_index, action in enumerate(fresh["actions"]):
                action_key = (semantic, v.canonical_json(action))
                if action_key not in distinct and len(distinct) >= 100_000:
                    raise RuntimeError("reduction oracle exceeds declared action capacity")
                distinct.add(action_key)
                contributions = bits[action_index::width]
                common = dict(key=fresh["key"], action=action, generation=fresh["generation"],
                              first_pass=first, multiplicity=multiplicity)
                exact_aggregate = sum((decode(value, F64) for value in contributions), Fraction())
                for stats in targets:
                    stats["actions"] += 1
                    stats["raw_contributions"] += len(contributions)

                def reduce(first_visit, count):
                    if count == 1:
                        return contributions[first_visit]
                    split = 1 << ((count - 1).bit_length() - 1)
                    left_bits = reduce(first_visit, split)
                    right_bits = reduce(first_visit + split, count - split)
                    left, right = decode(left_bits, F64), decode(right_bits, F64)
                    result_bits = add64(left_bits, F64, right_bits)
                    result = decode(result_bits, F64)
                    error = result - (left + right)
                    lost_left = left != 0 and result == right
                    lost_right = right != 0 and result == left
                    lost_mass = (abs(left) if lost_left else Fraction()) + (abs(right) if lost_right else Fraction())
                    for stats in targets:
                        stats["tree_nodes"] += 1
                        stats["lost_operands"] += int(lost_left) + int(lost_right)
                        stats["lost_absolute_operand_mass"] += lost_mass
                        stats["rounded_nodes"] += int(error != 0)
                        stats["signed_local_rounding_error"] += error
                        stats["absolute_local_rounding_error"] += abs(error)
                        stats["maximum_local_rounding_error"] = max(stats["maximum_local_rounding_error"], abs(error))
                    record = dict(common, first_visit=first_visit, end_visit=first_visit + count,
                                  split_visit=first_visit + split, left_bits=left_bits, right_bits=right_bits,
                                  result_bits=result_bits, lost_left=lost_left, lost_right=lost_right,
                                  rounding_error_numerator=str(error.numerator),
                                  rounding_error_denominator=str(error.denominator))
                    output.write(json.dumps(record, separators=(",", ":"), allow_nan=False) + "\n")
                    if worst["local"] is None or abs(error) > worst["local"][0]:
                        worst["local"] = (abs(error), record)
                    return result_bits

                result_bits = reduce(0, multiplicity)
                v.require_matching(result_bits, fresh["aggregate_bits"][action_index],
                                   "independent adjacent-pair tree aggregate raw bits")
                aggregate_error = decode(result_bits, F64) - exact_aggregate
                for stats in targets:
                    stats["signed_aggregate_error"] += aggregate_error
                    stats["absolute_aggregate_error"] += abs(aggregate_error)
                    stats["maximum_aggregate_error"] = max(stats["maximum_aggregate_error"], abs(aggregate_error))
                if worst["aggregate"] is None or abs(aggregate_error) > worst["aggregate"][0]:
                    worst["aggregate"] = (abs(aggregate_error), dict(common, aggregate_bits=result_bits,
                        contribution_bits=contributions, error_numerator=str(aggregate_error.numerator),
                        error_denominator=str(aggregate_error.denominator)))
    if expected_counts is not None:
        v.require_matching((overall["actions"], len(distinct)), expected_counts, "fresh aggregate trace coverage")
    return dict(status="ok", archived_aggregate_bit_parity=True, independent_tree_bit_parity=True,
                distinct_actions=len(distinct), overall=serial_stats(overall),
                groups={street: serial_stats(stats) for street, stats in sorted(groups.items())},
                worst={name: row[1] for name, row in worst.items() if row is not None},
                loss_definition="A nonzero rounded child operand disappears entirely when its parent equals the other child.")


def new_stats():
    return dict(updates=0, absorbed=0, absorbed_mass=Fraction(), underflow_to_zero=0,
                f64_addition_losses=0, f64_addition_lost_mass=Fraction(),
                f64_reference_addition_losses=0, f64_reference_addition_lost_mass=Fraction(),
                repeated_same_direction_absorptions=0, sign_crossings=0, positive_support_lost=0,
                narrowing_error_sum=Fraction(), narrowing_absolute_error=Fraction(),
                max_narrowing_error=Fraction(), max_cumulative_f64_error=Fraction(),
                max_cumulative_exact_error=Fraction())


def observe(stats, update):
    stats["updates"] += 1
    for name in ("absorbed", "underflow_to_zero", "f64_addition_losses", "f64_reference_addition_losses",
                 "repeated_same_direction_absorptions", "sign_crossings", "positive_support_lost"):
        stats[name] += int(update[name])
    for name in ("absorbed_mass", "f64_addition_lost_mass", "f64_reference_addition_lost_mass"):
        stats[name] += update[name]
    error = update["narrowing_error"]
    stats["narrowing_error_sum"] += error
    stats["narrowing_absolute_error"] += abs(error)
    stats["max_narrowing_error"] = max(stats["max_narrowing_error"], abs(error))
    stats["max_cumulative_f64_error"] = max(stats["max_cumulative_f64_error"], abs(update["f64_error"]))
    stats["max_cumulative_exact_error"] = max(stats["max_cumulative_exact_error"], abs(update["exact_error"]))


def serial_stats(stats):
    result = {name: float(value) if isinstance(value, Fraction) else value for name, value in stats.items()}
    if stats.get("updates"):
        result["mean_narrowing_error"] = float(stats["narrowing_error_sum"] / stats["updates"])
        result["absorption_fraction"] = stats["absorbed"] / stats["updates"]
    return result


def distribution(values):
    if not values:
        return None
    values = sorted(map(float, values))
    quantile = lambda p: values[max(0, math.ceil(len(values) * p / 100) - 1)]
    return dict(count=len(values), mean=statistics.mean(values), p50=quantile(50), p95=quantile(95),
                p99=quantile(99), minimum=values[0], maximum=values[-1],
                rms=math.sqrt(statistics.mean(value * value for value in values)))


def replay(directory, native_f64, native_f32, oracle_output, *, durable=9600, expected_counts=None):
    """Compare every native stored bit to independent explicit IEEE rounding."""
    # The archived calibration contains 59,115 distinct actions; cap retained
    # state independently and reject unexpected expansion before insertion.
    frequencies = defaultdict(int)
    for _, semantic, row in trace_rows(directory, durable):
        for action in row["actions"]:
            key = (semantic, v.canonical_json(action))
            if key not in frequencies and len(frequencies) >= 100_000:
                raise RuntimeError("common trace exceeds declared oracle action capacity")
            frequencies[key] += row["multiplicity"]
    states = {}
    groups = defaultdict(new_stats)
    overall = new_stats()
    worst = {}
    uniform = defaultdict(int)
    with native_f64.open(encoding="utf-8") as control, native_f32.open(encoding="utf-8") as mixed, oracle_output.open("x", encoding="utf-8") as output:
        for first, semantic, row in trace_rows(directory, durable):
            row_f64 = []
            row_f32 = []
            for action, delta_bits in zip(row["actions"], row["aggregate_bits"]):
                key = (semantic, v.canonical_json(action))
                prior = states.get(key, (0, 0, Fraction(), 0, 0))
                old64_bits, old32_bits, exact, prior_absorption_sign, prior_absorption_run = prior
                delta = decode(delta_bits, F64)
                candidate64 = add64(old64_bits, F64, delta_bits)
                candidate32, next_bits = next32(old32_bits, delta_bits)
                common = dict(key=row["key"], action=action, generation=row["generation"], first_pass=first,
                              multiplicity=row["multiplicity"], delta_bits=delta_bits)
                expected64 = dict(common, prior_bits=old64_bits, candidate_bits=candidate64, next_bits=candidate64)
                expected32 = dict(common, prior_bits=old32_bits, candidate_bits=candidate32, next_bits=next_bits)
                lines = (control.readline(), mixed.readline())
                if not all(lines):
                    raise RuntimeError("native replay ended before oracle")
                v.require_matching(json.loads(lines[0]), expected64, "f64 replay raw bits")
                v.require_matching(json.loads(lines[1]), expected32, "f32 replay raw bits")
                old32, old64 = decode(old32_bits, F32), decode(old64_bits, F64)
                candidate, actual, reference = decode(candidate32, F64), decode(next_bits, F32), decode(candidate64, F64)
                exact += delta
                error = adjacent_error(candidate, next_bits)
                lost_add = bool(delta and candidate == old32)
                lost_reference_add = bool(delta and reference == old64)
                underflow = candidate != 0 and actual == 0
                absorbed = candidate != old32 and actual == old32 and not underflow
                absorption_sign = (1 if delta > 0 else -1) if absorbed else 0
                absorption_run = (prior_absorption_run + 1 if absorption_sign == prior_absorption_sign else 1) if absorbed else 0
                update = dict(narrowing_error=error, f64_error=actual - reference, exact_error=actual - exact,
                              absorbed=absorbed, absorbed_mass=abs(candidate - old32) if absorbed else Fraction(),
                              underflow_to_zero=underflow, f64_addition_losses=lost_add,
                              f64_addition_lost_mass=abs(delta) if lost_add else Fraction(),
                              f64_reference_addition_losses=lost_reference_add,
                              f64_reference_addition_lost_mass=abs(delta) if lost_reference_add else Fraction(),
                              repeated_same_direction_absorptions=absorption_run > 1,
                              sign_crossings=old32 * actual < 0,
                              positive_support_lost=reference > 0 and actual <= 0)
                states[key] = (candidate64, next_bits, exact, absorption_sign, absorption_run)
                row_f64.append(reference)
                row_f32.append(actual)
                street = str(row["key"]["street"])
                dimensions = (("street", street), ("action", key[1]),
                              ("delta_sign", "positive" if delta > 0 else "negative" if delta < 0 else "zero"),
                              ("prior_exponent", prior_exponent(old32_bits)),
                              ("delta_to_spacing", spacing_ratio(old32_bits, delta)),
                              ("reference_contribution_visits", frequency_group(frequencies[key])))
                observe(overall, update)
                for dimension, value in dimensions:
                    observe(groups[(dimension, value)], update)
                    observe(groups[(dimension + "_by_street", street + ":" + value)], update)
                evidence = dict(expected32, reference_prior_bits=old64_bits, reference_next_bits=candidate64,
                                narrowing_error_numerator=str(error.numerator),
                                narrowing_error_denominator=str(error.denominator),
                                error_vs_f64_chips=float(update["f64_error"]),
                                error_vs_exact_sum_chips=float(update["exact_error"]),
                                absorbed=absorbed, underflow_to_zero=underflow,
                                f64_addition_loss=lost_add, f64_reference_addition_loss=lost_reference_add,
                                absorption_run=absorption_run)
                output.write(json.dumps(evidence, separators=(",", ":"), allow_nan=False) + "\n")
                for name, magnitude in (("local", abs(error)), ("f64", abs(update["f64_error"])),
                                        ("exact", abs(update["exact_error"]))):
                    for key_name in (name, f"{street}:{name}"):
                        if key_name not in worst or magnitude > worst[key_name][0]:
                            worst[key_name] = (magnitude, evidence)
            uniform["observed_rows"] += 1
            if (not any(value > 0 for value in row_f32)) != (not any(value > 0 for value in row_f64)):
                uniform["changed"] += 1
                uniform["f32_uniform_only" if not any(value > 0 for value in row_f32) else "f64_uniform_only"] += 1
                uniform[f"street_{row['key']['street']}_changed"] += 1
        if control.readline() or mixed.readline():
            raise RuntimeError("native replay contains extra updates")
    if expected_counts is not None:
        v.require_matching((overall["updates"], len(states)), expected_counts, "archived trace coverage")
    final_f64 = [decode(state[1], F32) - decode(state[0], F64) for state in states.values()]
    final_exact = [decode(state[1], F32) - state[2] for state in states.values()]
    return dict(status="ok", bitwise_native_parity=True, distinct_actions=len(states), overall=serial_stats(overall),
                groups={f"{kind}:{value}": serial_stats(stats) for (kind, value), stats in sorted(groups.items())},
                uniform_fallback=dict(uniform), final_signed_error_vs_f64=distribution(final_f64),
                final_absolute_error_vs_f64=distribution(map(abs, final_f64)),
                final_signed_error_vs_exact=distribution(final_exact),
                final_absolute_error_vs_exact=distribution(map(abs, final_exact)),
                worst={name: row for name, (_, row) in worst.items()},
                f64_reduction_lost_mass=None,
                reduction_loss_note="Archived trace retains reduced aggregates, not individual contributions.")


def arithmetic_fixtures():
    """Frozen exact boundary cases and two archived mature source bit fixtures."""
    def delta(value):
        return round_ieee(Fraction(value), F64)
    old = 0x4b800000
    cases = [
        ("tie_even", old, delta(1), old),
        ("tie_odd", old + 1, delta(1), old + 2),
        ("negative_mirror", (old + 1) | 0x80000000, delta(-1), (old + 2) | 0x80000000),
        ("sum_once", old, delta(2), old + 1),
        ("cancellation", old, delta(Fraction(-1677721575, 100)), 0x3e800000),
        ("half_subnormal_positive", 0, delta(power_of_two(-150)), 0),
        ("half_subnormal_negative", 0, delta(-power_of_two(-150)), 0x80000000),
        ("smallest_subnormal", 0, delta(power_of_two(-149)), 1),
        ("negative_zero", 0x80000000, 0x8000000000000000, 0x80000000),
        ("range_fixture_64", 0, 0xc1826fd387b50df4, 0xcc137e9c),
        ("range_fixture_256", 0, 0xc17f1ffe9dded87d, 0xcbf8fff5),
    ]
    outputs = {}
    for name, prior, bits, expected in cases:
        candidate, actual = next32(prior, bits)
        v.require_matching(actual, expected, name)
        outputs[name] = dict(prior_bits=prior, delta_bits=bits, candidate_bits=candidate, next_bits=actual)
    for name, prior, bits in (("overflow", F32_MAX_BITS, delta(decode(F32_MAX_BITS, F32))),
                               ("nan", 0, 0x7ff8000000000000), ("positive_infinity", 0, 0x7ff0000000000000),
                               ("negative_infinity", 0, 0xfff0000000000000)):
        try:
            next32(prior, bits)
        except (OverflowError, ValueError):
            outputs[name] = dict(status="numeric_refusal", prior_bits=prior, delta_bits=bits)
        else:
            raise RuntimeError(f"expected numeric refusal: {name}")
    return outputs


def archived_stress():
    """Synthetic sequences initialized from actual archived hot-row values."""
    outcomes = []
    for source in (0xc1826fd387b50df4, 0xc17f1ffe9dded87d):
        _, old = next32(0, source)
        start = old
        # Same-direction tiny updates, cancellation, then an exact move toward zero.
        sequences = {"tiny_positive": [Fraction(1, 2)] * 1024,
                     "alternating": [Fraction(1, 2), Fraction(-1, 2)] * 512,
                     "move_towards_zero": [Fraction(4)] * 1024}
        for name, deltas in sequences.items():
            current = old
            exact = decode(start, F32)
            absorbed = 0
            maximum_error = Fraction()
            for value in deltas:
                delta_bits = round_ieee(value, F64)
                candidate, narrowed = next32(current, delta_bits)
                if decode(candidate, F64) != decode(current, F32) and decode(narrowed, F32) == decode(current, F32):
                    absorbed += 1
                exact += value
                maximum_error = max(maximum_error, abs(decode(narrowed, F32) - exact))
                current = narrowed
            outcomes.append(dict(source_f64_bits=source, starting_f32_bits=start, sequence=name,
                                 updates=len(deltas), absorbed=absorbed, final_bits=current,
                                 maximum_absolute_error_chips=float(maximum_error),
                                 final_error_chips=float(decode(current, F32) - exact)))
    return outcomes
