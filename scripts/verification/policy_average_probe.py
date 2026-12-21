"""Independent streaming oracle for a captured Phase 20 postflop aggregate."""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import struct

from policy_averages import AVERAGED_CONTRACT


def read_exact(stream, size):
    data = stream.read(size)
    if len(data) != size:
        raise ValueError("truncated policy row")
    return data


def key_actions(stream):
    read = lambda size: read_exact(stream, size)
    size = read(2)
    path = read(struct.unpack("<H", size)[0] * 2)
    suffix = read(4)
    width = read(1)[0]
    return size + path + suffix, width, read(width * 9)


def rows(path, meta, aggregate):
    """Parse full-precision sidecar without the production Rust codec."""
    with path.open("rb") as stream:
        read = lambda size: read_exact(stream, size)
        header_size, = struct.unpack("<I", read(4))
        contract, provenance = json.loads(read(header_size))
        if aggregate:
            assert contract == "snapshot-v1/aggregate-v1/f64-chronological-add/u64-present-count"
            assert provenance == [meta["identity"], meta["buckets"], meta["boundaries"], meta["source_checksums"]]
        else:
            assert contract == "snapshot-v1/current-v1/f64-le/canonical-v1"
            assert provenance == [meta["identity"], meta["buckets"], meta["boundary"], meta["generation"]]
        counts = [0] * 4
        for _ in range(sum(meta["rows_by_street"])):
            key, width, actions = key_actions(stream)
            present = struct.unpack("<Q", read(8))[0] if aggregate else 1
            values = struct.unpack(f"<{width}d", read(width * 8))
            counts[key[-4]] += 1
            yield key, actions, present, values
        assert counts == meta["rows_by_street"]
        assert not stream.read(1)


def exported_rows(path, wanted):
    with path.open("rb") as stream:
        read = lambda size: read_exact(stream, size)
        assert read(8) == b"RNGPOL04"
        assert read(len(AVERAGED_CONTRACT)) == AVERAGED_CONTRACT
        read(144)
        boundary, = struct.unpack("<Q", read(8))
        assert boundary == 1_042_560
        assert read(5) == bytes([3, 1, 2, 2, 2])
        schedule = struct.unpack("<6Q", read(48))
        assert schedule[0] == 1_000_320 and schedule[-2:] == (5, 5)
        for _ in range(3):
            flag = read(1)[0]
            assert flag in (0, 1)
            if flag:
                read(32)
        total, *counts = struct.unpack("<5Q", read(40))
        assert total == sum(counts)
        for _ in range(total):
            key, width, actions = key_actions(stream)
            bits = read(width * 4)
            marker = read(1)[0]
            if key in wanted:
                yield key, actions, bits, marker
        read(32)
        assert not stream.read(1)


def select_probes(path, meta):
    """One deterministic key for each live street/present-count cell plus unseen buckets."""
    selected = {}
    seen_categories = set()
    absent = {}
    group = None
    buckets = set()
    group_actions = None

    def close_group():
        if group is None:
            return
        street = group[-2]
        missing = set(range(meta["buckets"][street - 1])) - buckets
        if missing and street not in absent:
            key = group + struct.pack("<H", min(missing))
            absent[street] = key, group_actions

    for key, actions, present, values in rows(path, meta, True):
        street = key[-4]
        category = street, present
        if category not in seen_categories:
            selected[key] = {"street": street, "present": present, "actions": actions.hex(),
                             "aggregate_f64": list(values), "aggregate_sum_bits": struct.pack(f"<{len(values)}d", *values).hex()}
            seen_categories.add(category)
        prefix = key[:-2]
        if prefix != group:
            close_group()
            group = prefix
            group_actions = actions
            buckets = set()
        buckets.add(struct.unpack("<H", key[-2:])[0])
    close_group()
    for street, (key, actions) in absent.items():
        selected[key] = {"street": street, "present": 0, "actions": actions.hex()}
    return selected


def audit(capture, policy):
    manifest = json.loads((capture / "manifest.json").read_text())
    window = manifest["trainer"]["averaging_window"]
    aggregate = window["aggregate"]
    meta = aggregate["meta"]

    def path(source):
        file = capture / "averaging" / (source["blob"]["digest"] + ".bin")
        assert file.stat().st_size == source["blob"]["bytes"] == source["meta"]["bytes"]
        return file

    probes = select_probes(path(aggregate), meta)
    snapshots = window["snapshots"]
    assert meta["boundaries"] == [source["meta"]["boundary"] for source in snapshots]
    assert meta["source_checksums"] == [source["meta"]["checksum"] for source in snapshots]
    assert meta["boundaries"] == [1_011_840, 1_019_520, 1_027_200, 1_034_880, 1_042_560]
    for source in snapshots:
        observed = set()
        for key, actions, _, policy_values in rows(path(source), source["meta"], False):
            if key not in probes:
                continue
            probe = probes[key]
            assert actions.hex() == probe["actions"]
            probe.setdefault("observations", []).append(list(policy_values))
            observed.add(key)
        for key, probe in probes.items():
            if key not in observed:
                probe.setdefault("observations", []).append(None)

    exported = {key: (actions, bits, marker) for key, actions, bits, marker in exported_rows(policy, probes)}
    for key, probe in probes.items():
        contributions = [item for item in probe["observations"] if item is not None]
        assert len(contributions) == probe["present"]
        width = len(bytes.fromhex(probe["actions"])) // 9
        if not contributions:
            assert key not in exported
            probe["expected_unseen_uniform"] = [1 / width] * width
            continue
        sums = list(contributions[0])
        for contribution in contributions[1:]:
            for ordinal, value in enumerate(contribution):
                sums[ordinal] += value
        exact = struct.pack(f"<{width}d", *sums).hex()
        assert exact == probe["aggregate_sum_bits"]
        missing = (len(snapshots) - len(contributions)) / width
        probabilities = [(value + missing) / len(snapshots) for value in sums]
        expected = struct.pack(f"<{width}f", *probabilities)
        actions, bits, marker = exported[key]
        assert actions.hex() == probe["actions"]
        assert expected == bits and marker == 0
        probe["chronological_sum_bits"] = exact
        probe["pre_export_f64"] = probabilities
        probe["export_f32_bits"] = bits.hex()
    with policy.open("rb") as stream:
        policy_sha256 = hashlib.file_digest(stream, "sha256").hexdigest()
    return {"status": "ok", "source_boundaries": meta["boundaries"],
            "aggregate_rows": sum(meta["rows_by_street"]), "policy_sha256": policy_sha256,
            "selected": {key.hex(): value for key, value in probes.items()}}


def audit_preflop(capture, summary_path):
    """Reuse the fixed exported-policy probes and independently normalize f64 accumulators."""
    manifest = json.loads((capture / "manifest.json").read_text())
    blob = manifest["trainer"]["averaging_window"]["preflop"]
    accumulator = capture / "averaging" / (blob["digest"] + ".bin")
    assert accumulator.stat().st_size == blob["bytes"]
    scale = json.loads(summary_path.read_text())["windows"]["1000320"]["policy_rows"]["combined"]
    wanted = {bytes.fromhex(key): row for key, row in scale["probes"].items() if row[0] == 0}
    checked = {}
    examples = {}
    with accumulator.open("rb") as stream:
        read = lambda size: read_exact(stream, size)
        assert read(8) == b"RNGPFA01"
        samples, row_count = struct.unpack("<2Q", read(16))
        assert samples == 5
        for _ in range(row_count):
            key, width, actions = key_actions(stream)
            arrivals, = struct.unpack("<Q", read(8))
            numerators = struct.unpack(f"<{width}d", read(width * 8))
            assert 0 < arrivals <= samples
            if key not in wanted:
                continue
            _, action_hex, probabilities, marker = wanted[key]
            assert actions.hex() == action_hex and marker == 0
            normalized = [value / arrivals for value in numerators]
            expected = struct.pack(f"<{width}f", *normalized)
            assert expected == struct.pack(f"<{width}f", *probabilities)
            checked[key] = arrivals
            examples.setdefault(arrivals, {
                "key": key.hex(), "arrivals": arrivals, "numerator_bits": struct.pack(f"<{width}d", *numerators).hex(),
                "pre_export_f64": normalized, "export_f32_bits": expected.hex(),
            })
        assert not stream.read(1)
    undefined = 0
    for key, (_, actions, probabilities, marker) in wanted.items():
        if key in checked:
            continue
        width = len(bytes.fromhex(actions)) // 9
        assert marker == 1
        assert struct.pack(f"<{width}f", *probabilities) == struct.pack(f"<{width}f", *([1 / width] * width))
        undefined += 1
    return {"status": "ok", "samples": samples, "accumulator_rows": row_count,
            "defined_fixed_probes": len(checked), "undefined_uniform_probes": undefined,
            "arrival_count_examples": examples}


def main():
    if not __debug__:
        raise RuntimeError("run the independent oracle without -O so validation assertions execute")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--capture", type=Path, required=True)
    parser.add_argument("--policy", type=Path, help="Combined export for postflop audit")
    parser.add_argument("--preflop-summary", type=Path, help="Existing scale summary with decoded fixed preflop probes")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.policy is None and args.preflop_summary is None:
        parser.error("provide a policy or a preflop summary")
    result = audit(args.capture, args.policy) if args.policy else {"status": "ok"}
    if args.preflop_summary is not None:
        result["preflop"] = audit_preflop(args.capture, args.preflop_summary)
        print("verified", result["preflop"]["defined_fixed_probes"], "defined preflop probes and",
              result["preflop"]["undefined_uniform_probes"], "uniform fallbacks")
    args.out.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    if args.policy is not None:
        print("verified", len(result["selected"]), "deterministic postflop probes")


if __name__ == "__main__":
    main()
