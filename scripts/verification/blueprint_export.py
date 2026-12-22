"""Milestone 15 immutable archive inventory and serial blueprint qualification."""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import platform
import shutil
import statistics

from policy_averages import row_digests
import verify as v

GIB = 1 << 30
CORPUS_SHA256 = "58761ee4933e89dc0f5d3e931c33977f8bd42306e361b89059cdad4c2d31835c"
ARCHIVES = v.ROOT / "target" / "verification"
M13 = ARCHIVES / "m13-micro-final"
M14 = ARCHIVES / "m14-qualification-final"
MICRO_SHA = {
    "disabled-current": "56e77d61e72e8d23564d5895bb2e7000392bd0e5a3d6898bdf1fc7c4b6d4d3ac",
    "preflop-only-average": "0a04d30d3f98bd18f7c71518079f4bb7e53341ab707f529dd2c7bde1a69059a5",
    "postflop-only-average": "0104dfc6d23b2dd1f1e56d854ec6898f227d4f43a7e318dc4fffc4a3403f67ea",
    "combined-average": "211bf1f80e7e2d198ef736e752a6c45ba28bde2f684bdf2a98a1fedfc008e9a1",
}
PRIMARY_SHA = {
    "R1": "50df55c54d05a4f76321b1c598efa407a77f5a697ce1b0881a5f224927a5fa2a",
    "R2": "16f29a7f1480e9134b6804c9e57fb305fd65ec312d6ae47d01385ccacfcd482c",
    "R3": "6baf709fdbd4d55faa74a9f3e344475dac3be3184b1089dcb38e861b52a38ae8",
}
PRIMARY_FINGERPRINT = {
    "R1": "ad27c3452e2b0922151124ff1810a5f95ab133240cbf910d6d69bf6bb18c1eaf",
    "R2": "6fc1f63f74db2e0b600a6dfbdc3734573126c99c10b12212e8d2693ffcf5bf39",
    "R3": "34a43561ee7d1a0d05dd378f5f0971ed0499a76a14fe0d8e1ff5d713c7c9f0ce",
}


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


def manifest_for(run):
    candidates = sorted((run / "checkpoints").glob("gen-*/manifest.json"))
    if not candidates:
        raise RuntimeError(f"no sealed checkpoint manifests: {run}")
    return candidates[-1]


def source_record(label, source, expected, variant, seed, boundary, run,
                  *, fingerprint=None, generation=None):
    if not source.is_file():
        raise FileNotFoundError(f"missing committed source {source}")
    actual = v.sha256(source)
    v.require_matching(actual, expected, f"{label} archived source")
    manifest = manifest_for(run)
    meta = read_json(manifest)
    v.require_matching(meta["next_pass"], boundary, f"{label} committed boundary")
    v.require_matching(meta["validation"], "sealed", f"{label} sealed generation")
    actual_fingerprint = meta["trainer"]["learning_fingerprint"]
    if fingerprint is not None:
        v.require_matching(actual_fingerprint, fingerprint, f"{label} learning identity")
    if generation is not None:
        v.require_matching(meta["generation"], generation, f"{label} selected generation")
    with source.open("rb") as stream:
        stream.seek(-32, 2)
        source_digest = stream.read(32).hex()
    return dict(label=label, source=str(source), sha256=actual, source_digest=source_digest,
                bytes=source.stat().st_size, variant=variant, seed=seed,
                committed_pass=boundary, generation=meta["generation"],
                manifest=str(manifest), manifest_sha256=v.sha256(manifest),
                variant_fingerprint=actual_fingerprint, model=str(run / "cards" / "manifest.json"),
                buckets=meta["namespace"]["buckets"][1:])


def inventory():
    records = []
    for label, digest in MICRO_SHA.items():
        arm = label.rsplit("-", 1)[0]
        run = M13 / arm / "runs" / "micro-r1-average-seed17"
        records.append(source_record("micro-" + label, M13 / (label + ".bin"), digest,
                                     "R1", 17, 288, run))
    micro = [row_digests(Path(record["source"])) for record in records]
    # The combined source uses the exact rows of the corresponding independently
    # exported estimator on each street, including explicit undefined markers.
    v.require_matching(micro[3]["row_sha256"][0], micro[1]["row_sha256"][0],
                       "combined preflop rows")
    v.require_matching(micro[3]["row_sha256"][1:], micro[2]["row_sha256"][1:],
                       "combined postflop rows")
    for record, decoded in zip(records, micro, strict=True):
        record["independent_rows"] = {key: value for key, value in decoded.items()
                                      if key != "probes"}

    observations = read_json(M14 / "observations.json")
    distinct = set()
    for seed in (17, 29, 43):
        for variant in ("R1", "R2", "R3"):
            stage = "primary" if seed == 17 else "replicate"
            matching = [row for row in observations
                        if row.get("seed") == seed and row.get("mode") == variant
                        and row.get("stage") == stage]
            v.require_matching(len(matching), 3 if seed == 17 else 1, "M14 repetitions")
            for row in sorted(matching, key=lambda item: item["repetition"]):
                v.require_matching(row["status"], "ok", row["label"])
                exported = row["export"]
                fingerprint = row["result"]["state"]["learning_fingerprint"]
                expected = exported["sha256"]
                if seed == 17:
                    v.require_matching(expected, PRIMARY_SHA[variant], "M14 source handoff")
                    v.require_matching(fingerprint, PRIMARY_FINGERPRINT[variant], "M14 fingerprint handoff")
                v.require_matching(row["restored_export"]["sha256"], expected, "M14 restored hash receipt")
                label = row["label"]
                source = M14 / (label + "-current.f32.bin")
                restored = M14 / (label + "-restored-current.f32.bin")
                v.require_matching(v.sha256(restored), expected, "M14 restored source")
                record = source_record(label, source, expected, variant, seed, 100032,
                                       Path(row["run"]), fingerprint=fingerprint,
                                       generation=exported["state"]["recovery"]["identity"]["generation"])
                v.require_matching(record["source_digest"], exported["state"]["policy_digest"],
                                   "M14 source trailer receipt")
                record["m14_manifest_digest"] = row["manifest_digest"]
                if expected not in distinct:
                    records.append(record)
                    distinct.add(expected)
                else:
                    existing = next(item for item in records if item["sha256"] == expected)
                    existing.setdefault("duplicate_sources", []).append(str(source))
    v.require_matching(len(distinct), 9, "distinct accepted 100K policies")
    return records


def disk_gate(out, source_bytes):
    # At most two output files, each conservatively budgeted at 2x source size,
    # and 20% growth. Source and previously completed outputs are retained.
    free = shutil.disk_usage(out).free
    required = 50 * GIB + (48 * source_bytes + 9) // 10
    if free < required:
        raise RuntimeError(f"local12 disk floor: {free} free, {required} required")
    return {"free_bytes": free, "required_bytes": required}


def command(evidence, label, exe, args):
    raw = evidence.run(label, [exe, *args], sample_memory=True)
    parsed = json.loads(raw)
    evidence.write_json(label + ".receipt.json", parsed)
    return parsed


def qualify_source(record, exe, evidence, encoding):
    label = record["label"] + "-" + encoding
    source = Path(record["source"])
    out = evidence.path
    blueprint = out / (label + ".blueprint")
    repeated = out / (label + "-repeat.blueprint")
    record_disk = (disk_gate(out, record["bytes"]) if record["committed_pass"] == 100032 else None)
    export_args = ["export", "--source", source, "--encoding", encoding,
                   "--buckets", *map(str, record["buckets"]),
                   "--variant", record["variant"],
                   "--variant-fingerprint", record["variant_fingerprint"],
                   "--generation", str(record["generation"]),
                   "--expected-source-digest", record["source_digest"]]
    first = command(evidence, label + "-export", exe,
                    [*export_args, "--output", blueprint, "--buffer-bytes", 65536])
    second = command(evidence, label + "-repeat", exe,
                     [*export_args, "--output", repeated, "--buffer-bytes", 1048576])
    digest = v.sha256(blueprint)
    v.require_matching(v.sha256(repeated), digest, "independent repeated export bytes")
    v.require_matching(second["digest"], first["digest"], "canonical repeated export digest")
    repeated.unlink()
    audit = command(evidence, label + "-audit", exe,
                    ["audit", "--source", source, "--blueprint", blueprint])
    v.require_matching(audit["source_digest"], record["source_digest"], "audited source")
    v.require_matching(audit["digest"], first["digest"], "audited blueprint")
    v.require_matching(audit["rows"], first["metadata"]["source"]["rows"], "fully audited rows")
    if encoding == "f32" and audit["max_absolute_error"] > 1e-12:
        raise RuntimeError(f"{label} excess normalized probability error")
    v.require_matching(v.sha256(source), record["sha256"], "immutable archived source")
    return dict(label=label, encoding=encoding, source=record["label"],
                path=str(blueprint), sha256=digest, bytes=blueprint.stat().st_size,
                bytes_per_row=blueprint.stat().st_size / audit["rows"],
                export=first, repeat=second, audit=audit, disk_admission=record_disk)


def coverage_report(receipt):
    return receipt.get("report", receipt)


def matched_coverage(reference, candidate):
    """Compare distinct legal query keys across both sources by street and seat."""
    def exact_keys(receipt):
        return {int(index): key for index, key in coverage_report(receipt)["exact_probe_keys"]}

    left, right = exact_keys(reference), exact_keys(candidate)
    matches = {street: set() for street in ("preflop", "flop", "turn", "river")}
    seats = {street: set() for street in matches}
    for index in left.keys() & right.keys():
        v.require_matching(left[index], right[index], "matched public query key")
        key = left[index]
        street = key["street"].lower()
        matches[street].add(v.canonical_json(key))
        seats[street].add(key["actor"])
    return {street: {"matched_distinct_keys": len(keys),
                     "matched_seats": sorted(seats[street]),
                     "conclusive": len(keys) >= 32 and len(seats[street]) == 6}
            for street, keys in matches.items()}


def run_benchmark(records, qualified, exe, evidence, corpus):
    rules = v.ROOT / "configs" / "rules" / "sixmax-v1.toml"
    v.require_matching(v.sha256(corpus), CORPUS_SHA256, "benchmark frozen corpus")
    benchmark = {}
    evidence.write_json("benchmark-protocol.json", {
        "platform": platform.platform(), "architecture": platform.machine(),
        "logical_cpu_count": os.cpu_count(), "executable_sha256": v.sha256(exe),
        "corpus_sha256": CORPUS_SHA256, "seed": 1722, "hands": 64,
        "launch_order": ["f32", "u8"] * 3, "timed_queries_per_launch": 10000,
        "cache_state": "OS caches uncontrolled; each fresh process warms up on the frozen corpus",
    })
    reference = next(record for record in records if record["label"] == "primary-R1-17-1")
    for repetition in range(1, 4):
        for encoding in ("f32", "u8"):
            label = reference["label"] + "-" + encoding
            item = next(result for result in qualified if result["label"] == label)
            v.require_matching(v.sha256(Path(item["path"])), item["sha256"],
                               "benchmark immutable blueprint")
            query_args = ["--blueprint", item["path"], "--rules", rules,
                          "--model", reference["model"], "--corpus", corpus, "--timed-queries", 10000]
            benchmark.setdefault(encoding, []).append(command(
                evidence, f"{label}-benchmark-{repetition}", exe, ["benchmark", *query_args]))
            evidence.write_json("benchmark.json", benchmark)


def summarize(source_dir, benchmark_dir):
    records = read_json(source_dir / "source-inventory.json")
    qualified = read_json(source_dir / "blueprint-inventory.json")
    pairs = read_json(source_dir / "compression-pairs.json")
    coverage = read_json(source_dir / "coverage.json")
    matched = read_json(source_dir / "matched-coverage.json")
    benchmark_path = benchmark_dir / "benchmark.json"
    benchmark = read_json(benchmark_path) if benchmark_path.is_file() else {}
    v.require_matching(len(qualified), 20, "qualified encoding inventory")
    by_label = {row["label"]: row for row in records}
    results = []
    disk = []
    for item in qualified:
        label = item["label"]
        source = by_label[item["source"]]
        audit = item["audit"]
        v.require_matching(v.sha256(Path(item["path"])), item["sha256"], "verified artifact inventory")
        v.require_matching(item["export"]["digest"], item["repeat"]["digest"], "repeated digest")
        v.require_matching(audit["digest"], item["export"]["digest"], "audit digest")
        v.require_matching(audit["source_digest"], source["source_digest"], "source digest")
        if source["committed_pass"] == 288:
            expected_counts = source["independent_rows"]["counts"]
        else:
            receipt = read_json(M14 / (source["label"] + "-current.state.json"))
            expected_counts = receipt["rows_by_street"]
            disk.append(item["disk_admission"])
        v.require_matching([row["rows"] for row in audit["streets"]], expected_counts,
                           "audit rows against independent source receipt")
        v.require_matching(audit["rows"], sum(expected_counts), "all source rows audited")
        counts = coverage_report(coverage[label])["total"]
        v.require_matching(counts["attempts"], sum(counts[field] for field in
                           ("exact", "forced", "unseen_history", "unseen_bucket",
                            "undefined_average", "off_tree", "invalid")), "coverage reconciliation")
        v.require_matching(counts["invalid"], 0, "valid legal replay corpus")
        memory = [read_json(source_dir / f"{label}-{stage}.json")["process_memory"]
                  for stage in ("export", "repeat", "audit", "coverage")]
        peaks = [row["sampled_peak_working_set_bytes"] for row in memory
                 if row["sampled_peak_working_set_bytes"] is not None]
        results.append({"label": label, "rows": audit["rows"], "bytes": item["bytes"],
                        "index_bytes": audit["index_bytes"], "bytes_per_row": item["bytes_per_row"],
                        "max_absolute_error": audit["max_absolute_error"],
                        "max_tv": max(row["max_tv"] for row in audit["streets"]),
                        "rows_losing_support": sum(row["rows_losing_support"] for row in audit["streets"]),
                        "undefined_rows": sum(row["undefined_average_rows"] for row in audit["streets"]),
                        "peak_sampled_working_set_bytes": max(peaks, default=None),
                        "coverage": counts})
    performance = {}
    for encoding, launches in benchmark.items():
        v.require_matching(len(launches), 3, "independent benchmark launches")
        for launch in launches:
            v.require_matching(launch["report"]["full"]["queries"], 10000, "timed query count")
            v.require_matching(launch["report"]["indexed"]["queries"], 10000, "indexed query count")
        launch_memories = [read_json(benchmark_dir / f"primary-R1-17-1-{encoding}-benchmark-{i}.json")
                           ["process_memory"]["sampled_peak_working_set_bytes"] for i in range(1, 4)]
        performance[encoding] = {
            "peak_sampled_rss_bytes": max((value for value in launch_memories if value is not None), default=None),
            "startup_median_nanos": statistics.median(row["startup_nanos"] for row in launches),
            "index_bytes": launches[0]["index_bytes"],
            "model_bytes": launches[0]["model_bytes"],
            "card_scratch_bytes": launches[0]["card_scratch_bytes"],
            "query_scratch_max_bytes": max(row["report"]["maximum_query_scratch_bytes"] for row in launches),
            "full_median": {metric: statistics.median(row["report"]["full"][metric] for row in launches)
                            for metric in ("queries_per_second", "p50_ns", "p95_ns", "p99_ns")},
            "indexed_median": {metric: statistics.median(row["report"]["indexed"][metric] for row in launches)
                               for metric in ("queries_per_second", "p50_ns", "p95_ns", "p99_ns")},
        }
    return {"sources": len(records), "qualified_encodings": len(qualified),
            "f32_parity": all(row["max_absolute_error"] <= 1e-12
                              for row in results if row["label"].endswith("-f32")),
            "f32_rows": sum(row["rows"] for row in results if row["label"].endswith("-f32")),
            "u8_rows": sum(row["rows"] for row in results if row["label"].endswith("-u8")),
            "results": results, "compression": [{key: value for key, value in pair.items()
                                                  if key != "u8_street_audit"} for pair in pairs],
            "matched_coverage": matched, "benchmark": benchmark,
            "benchmark_medians": performance,
            "disk_admission": {"minimum_free_bytes": min(row["free_bytes"] for row in disk),
                               "maximum_required_bytes": max(row["required_bytes"] for row in disk)}}


class ExistingEvidence(v.Evidence):
    def __init__(self, path):
        if not path.is_dir():
            raise FileNotFoundError(path)
        self.path = path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--executable", type=Path)
    parser.add_argument("--candidate", help="source revision used to build the executable")
    parser.add_argument("--inventory-only", action="store_true")
    parser.add_argument("--resume", action="store_true", help="resume completed immutable receipts")
    parser.add_argument("--defer-benchmark", action="store_true",
                        help="leave timing to a separate quiet-host run")
    parser.add_argument("--benchmark-input", type=Path,
                        help="rerun only the paired benchmark from previous qualification receipts")
    parser.add_argument("--summary-input", type=Path,
                        help="summarize a completed qualification")
    parser.add_argument("--benchmark-summary-input", type=Path,
                        help="separate benchmark receipts for the qualification summary")
    parser.add_argument("--smoke", action="store_true",
                        help="exercise the detached current micro source only")
    args = parser.parse_args()
    evidence = (ExistingEvidence if args.resume else v.Evidence)(args.out.resolve())
    if args.summary_input:
        source_dir = args.summary_input.resolve()
        bench_dir = (args.benchmark_summary_input or source_dir).resolve()
        summary = summarize(source_dir, bench_dir)
        evidence.write_json("summary.json", summary)
        print(f"Sources: {summary['sources']}; encodings: {summary['qualified_encodings']}; "
              f"f32 rows: {summary['f32_rows']}; u8 rows: {summary['u8_rows']}")
        for row in summary["results"]:
            print(row["label"], "rows", row["rows"], "bytes", row["bytes"],
                  "index", row["index_bytes"], "error", row["max_absolute_error"],
                  "maxTV", row["max_tv"], "support loss rows", row["rows_losing_support"],
                  "peak RSS", row["peak_sampled_working_set_bytes"], "exact", row["coverage"]["exact"])
        for label, streets in summary["matched_coverage"].items():
            print(label, "matched", [(row["matched_distinct_keys"], len(row["matched_seats"]))
                                     for row in streets.values()])
        print("disk admission", summary["disk_admission"])
        print("benchmark medians", json.dumps(summary["benchmark_medians"]))
        return
    if args.benchmark_input:
        if not args.executable:
            parser.error("--benchmark-input requires --executable")
        source_dir = args.benchmark_input.resolve()
        exe = args.executable.resolve()
        original = read_json(source_dir / "executable.json")
        v.require_matching(v.sha256(exe), original["sha256"], "benchmark executable")
        evidence.write_json("executable.json", original)
        run_benchmark(read_json(source_dir / "source-inventory.json"),
                      read_json(source_dir / "blueprint-inventory.json"), exe, evidence,
                      source_dir / "corpus.json")
        return
    records = inventory()
    if args.resume:
        v.require_matching(records, read_json(evidence.path / "source-inventory.json"),
                           "resumed archive inventory")
    else:
        evidence.write_json("source-inventory.json", records)
    print(f"Verified {len(records)} distinct sources.", flush=True)
    if args.inventory_only:
        return
    if not args.executable:
        parser.error("--executable is required for qualification")
    exe = args.executable.resolve()
    executable = {"path": str(exe), "sha256": v.sha256(exe), "candidate": args.candidate}
    if args.resume:
        v.require_matching(executable, read_json(evidence.path / "executable.json"),
                           "resumed executable identity")
    else:
        evidence.write_json("executable.json", executable)
    rules = v.ROOT / "configs" / "rules" / "sixmax-v1.toml"
    corpus = evidence.path / "corpus.json"
    if args.resume:
        corpus_receipt = read_json(evidence.path / "frozen-corpus.receipt.json")
    else:
        corpus_receipt = command(evidence, "frozen-corpus", exe,
                                 ["corpus", "--rules", rules, "--output", corpus,
                                  "--seed", 1722, "--hands", 64])
    v.require_matching(v.sha256(corpus), CORPUS_SHA256, "frozen legal replay corpus")
    evidence.write_json("corpus-identity.json", {"sha256": v.sha256(corpus),
                                                 "seed": 1722, "hands": 64,
                                                 "receipt": corpus_receipt})
    inventory_path = evidence.path / "blueprint-inventory.json"
    qualified = read_json(inventory_path) if args.resume and inventory_path.is_file() else []
    for item in qualified:
        v.require_matching(v.sha256(Path(item["path"])), item["sha256"],
                           "resumed blueprint identity")
    complete = {item["label"] for item in qualified}
    if args.smoke:
        records = records[:1]
    for record in records:
        for encoding in (("f32", "u8") if record["seed"] == 17 else ("f32",)):
            if record["label"] + "-" + encoding in complete:
                continue
            qualified.append(qualify_source(record, exe, evidence, encoding))
            evidence.write_json("blueprint-inventory.json", qualified)
    pairs = []
    for record in records:
        if record["seed"] != 17:
            continue
        label = record["label"]
        f32 = next(item for item in qualified if item["label"] == label + "-f32")
        u8 = next(item for item in qualified if item["label"] == label + "-u8")
        pairs.append({"source": label, "f32": f32["path"], "u8": u8["path"],
                      "f32_sha256": f32["sha256"], "u8_sha256": u8["sha256"],
                      "f32_bytes": f32["bytes"], "u8_bytes": u8["bytes"],
                      "saved_bytes": f32["bytes"] - u8["bytes"],
                      "saved_fraction": 1.0 - u8["bytes"] / f32["bytes"],
                      "u8_street_audit": u8["audit"]["streets"]})
    evidence.write_json("compression-pairs.json", pairs)
    coverage = {}
    by_label = {record["label"]: record for record in records}
    for item in qualified:
        source = by_label[item["source"]]
        query_args = ["--blueprint", item["path"], "--rules", rules,
                      "--model", source["model"], "--corpus", corpus]
        coverage[item["label"]] = command(evidence, item["label"] + "-coverage", exe,
                                          ["coverage", *query_args])
        evidence.write_json("coverage.json", coverage)
    if args.smoke:
        return
    paired = {}
    for record in records:
        label = record["label"]
        if record["seed"] == 17:
            f32 = coverage_report(coverage[label + "-f32"])
            u8 = coverage_report(coverage[label + "-u8"])
            v.require_matching(u8, f32, "encoding-independent coverage")
        if record["committed_pass"] != 100032 or record["variant"] == "R1":
            continue
        control = ("primary" if record["seed"] == 17 else "replicate") + f"-R1-{record['seed']}-1"
        paired[label] = matched_coverage(coverage[control + "-f32"], coverage[label + "-f32"])
    for seed in (29, 43):
        label = f"replicate-R1-{seed}-1"
        paired[label] = matched_coverage(coverage["primary-R1-17-1-f32"], coverage[label + "-f32"])
    evidence.write_json("matched-coverage.json", paired)
    if not args.defer_benchmark:
        run_benchmark(records, qualified, exe, evidence, corpus)
        evidence.write_json("summary.json", summarize(evidence.path, evidence.path))


if __name__ == "__main__":
    main()
