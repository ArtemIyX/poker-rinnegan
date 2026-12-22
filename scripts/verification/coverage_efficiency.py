"""Milestone 16.5 archived-policy learning and whole-group precision diagnostics."""
from __future__ import annotations

import argparse
import hashlib
import itertools
import math
from pathlib import Path
import statistics
import struct
import tempfile
import tomllib

import blueprint_export as archive
from paired_arena import (
    DEFAULT_OUT as PHASE23, QUALIFICATION, ROOT, archive_path, checked_file,
    publish, read, sampled_command, verify_pilot,
)
from paired_statistics import close, load_group_utilities, require, splitmix64
from policy_averages import CURRENT_CONTRACT, EXPECTED
import verify as v

PROTOCOL = ROOT / "docs/decisions/coverage-progression-v1.json"
OUT = ROOT / "target/verification/m16-5"
CONTROL_FINGERPRINT = "c5805cd55e70dd59eaa706b2444e23966885686ca4f0eb9f3528391ace012624"
CONTROL_IDENTITIES = {
    1_000_320: ("aabec7c5b7a17b564a9e5c432071a76bf63b47404f309a120595774066df69ff",
                "08993e6a39b0b38ab8d096a7619bcd15bdc5b21af14ddea55bb7c45da8ab04fd",
                12, 13, "52b090279c312655c90f64b3a38231c0abfebdc45c030555c17db4673b7c06f1"),
    10_000_128: ("a090789aadbe60d9c3cc1e18ade5db2dfbb7251c30b01ae603f85fc869bc0826",
                 "59b0f3e7d62108232aa44778396c004fb0f78ee67deada4001744425c9123527",
                 107, 108, "ca692af8c50280f661f42876f41c217340ea432b314cf2cf4fd9a6980d686639"),
}


def fisher_yates(size, stream):
    indices = list(range(size))
    for upper in range(size, 1, -1):
        threshold = (1 << 64) % upper
        value = next(stream)
        while value < threshold:
            value = next(stream)
        other = value % upper
        indices[upper - 1], indices[other] = indices[other], indices[upper - 1]
    return indices


def permutation_statistics(groups, *, seed, repetitions):
    """Shuffle whole incumbent groups; use integer chip moments before rounding."""
    candidate = [sum(row["candidate"]) for row in groups]
    incumbent = [sum(row["incumbent"]) for row in groups]
    n = len(groups)
    require(n >= 2 and repetitions > 0, "insufficient groups or permutations")
    chip_divisor = 600
    scale = n * (n - 1) * chip_divisor ** 2
    sum_candidate, sum_incumbent = sum(candidate), sum(incumbent)
    individual = [(n * sum(value * value for value in arm) - total ** 2) / scale
                  for arm, total in ((candidate, sum_candidate), (incumbent, sum_incumbent))]
    independent = sum(individual)

    def paired_moments(indices):
        cross = sum(a * incumbent[j] for a, j in zip(candidate, indices, strict=True))
        covariance = (n * cross - sum_candidate * sum_incumbent) / scale
        differences = [a - incumbent[j] for a, j in zip(candidate, indices, strict=True)]
        # Direct variance is independent of the covariance decomposition.
        variance = (n * sum(d * d for d in differences) - sum(differences) ** 2) / scale
        close(variance, independent - 2 * covariance, "covariance identity")
        return {"covariance": covariance, "variance": variance, "sd": math.sqrt(variance)}

    paired = paired_moments(range(n))
    close(paired["variance"], statistics.variance(
        [(a - b) / chip_divisor for a, b in zip(candidate, incumbent, strict=True)]),
        "independent paired variance")
    stream = splitmix64(seed)
    shuffled = []
    order_hash = hashlib.sha256()
    for _ in range(repetitions):
        indices = fisher_yates(n, stream)
        order_hash.update(struct.pack(f"<{n}I", *indices))
        shuffled.append(paired_moments(indices))
    means = {field: statistics.fmean(row[field] for row in shuffled)
             for field in ("covariance", "variance", "sd")}
    differences = [(a - b) / chip_divisor for a, b in zip(candidate, incumbent, strict=True)]
    center = statistics.fmean(differences)
    squared = [(value - center) ** 2 for value in differences]
    ranked = sorted(range(n), key=lambda i: (-squared[i], groups[i]["group_id"]))
    influence = []
    for count in sorted({1, min(5, n - 1), min(10, n - 1), max(1, n // 20)}):
        if count >= n:
            continue
        selected = ranked[:count]
        retained = [value for i, value in enumerate(differences) if i not in selected]
        influence.append(dict(groups=count,
                              group_ids=[groups[i]["group_id"] for i in selected],
                              centered_sum_squares_fraction=(sum(squared[i] for i in selected)
                                                             / sum(squared) if any(squared) else None),
                              sensitivity_mean=statistics.fmean(retained),
                              sensitivity_sd=statistics.stdev(retained) if len(retained) > 1 else None))
    return dict(groups=n, paired=paired, individual_variances=individual,
                independent_arm_variance=independent, shuffled_mean=means,
                shuffled_range={field: [min(row[field] for row in shuffled),
                                        max(row[field] for row in shuffled)] for field in means},
                paired_to_shuffled_variance_ratio=paired["variance"] / means["variance"]
                if means["variance"] else None,
                permutation_seed=seed, permutation_count=repetitions,
                permutation_indices_sha256=order_hash.hexdigest(),
                all_observations_retained=True, paired_mean=center, influence=influence,
                permutation_observations=shuffled)


def precision_projection(sd, shuffled_variance, targets, z, seconds_per_group):
    return [dict(half_width_bb_per_hand=width,
                 paired_groups=(groups := math.ceil((z * sd / width) ** 2)),
                 paired_hands=12 * groups,
                 paired_seconds=groups * seconds_per_group,
                 shuffled_groups=(other := math.ceil(z ** 2 * shuffled_variance / width ** 2)),
                 shuffled_hands=12 * other, shuffled_seconds=other * seconds_per_group)
            for width in targets]


def statistical_analysis(out):
    frozen = read(PROTOCOL)["statistics"]
    pilot_dir = PHASE23 / "primary-pilot"
    pilot = read(pilot_dir / "analysis.json")
    admission = read(PHASE23 / "primary-admission.json")
    require(pilot["study_hash"] == admission["pilot_study_hash"], "pilot identity")
    verify_pilot(pilot, pilot_dir)
    groups = load_group_utilities(pilot_dir / "groups", pilot["study_hash"], 1)
    require([row["group_id"] for row in groups] == list(range(frozen["pilot_groups"])),
            "pilot must contain every original group")
    result = permutation_statistics(groups, seed=frozen["seed"], repetitions=frozen["permutations"])
    close(result["paired"]["sd"], pilot["pilot_admission"]["pilot_group_sd_bb_per_hand"],
          "frozen pilot SD")
    runtime = admission["projected_elapsed_seconds"] / admission["admitted_groups"]
    result["precision_projection"] = precision_projection(
        result["paired"]["sd"], result["shuffled_mean"]["variance"],
        frozen["precision_targets_bb_per_hand"], frozen["z"], runtime)
    require(result["precision_projection"][1]["paired_groups"] == admission["pilot"]["required_groups"],
            "frozen .010 precision projection")
    observations = result.pop("permutation_observations")
    publish(out / "permutations.json", observations)
    result.update(protocol_sha256=v.sha256(PROTOCOL), pilot_study_hash=pilot["study_hash"],
                  pilot_analysis_sha256=v.sha256(pilot_dir / "analysis.json"),
                  pilot_admission_sha256=v.sha256(PHASE23 / "primary-admission.json"),
                  group_hashes={p.name: v.sha256(p) for p in sorted((pilot_dir / "groups").glob("group-*.json"))},
                  measured_seconds_per_group=runtime,
                  permutation_evidence_sha256=v.sha256(out / "permutations.json"),
                  claim="Precision diagnostic only; all original actual-play gates remain in force.",
                  qualified_ryzen_settings=[
                      dict(workload="1M restart", workers=32, placement="pinned SMT",
                           kernel="prepared AVX-512", cache_per_worker_bytes=1 << 20, wall_passes_per_second=2747),
                      dict(workload="10M restart", workers=16, placement="pinned physical cores",
                           kernel="prepared portable", cache_per_worker_bytes=1 << 20, wall_passes_per_second=1212),
                      dict(workload="1M sustained", workers=32, placement="pinned SMT",
                           kernel="prepared AVX-512", cache_per_worker_bytes=1 << 20, wall_passes_per_second=6531)],
                  ryzen_reference="docs/verification/milestone-12.5.md, worker decision")
    publish(out / "summary.json", result)
    print(f"Pilot paired SD {result['paired']['sd']:.6f}; shuffled SD {result['shuffled_mean']['sd']:.6f}",
          flush=True)


def source_header(path):
    """Read the fixed current-v1 header independently from the standalone arena."""
    with path.open("rb") as stream:
        magic = stream.read(8)
        require(magic == b"RNGPOL01", "expected R1 current-policy magic")
        require(stream.read(len(CURRENT_CONTRACT)) == CURRENT_CONTRACT, "current-v1 source contract")
        fingerprints = [stream.read(32).hex() for _ in range(4)]
        seed, horizon, boundary, rows, *streets = struct.unpack("<8Q", stream.read(64))
        stream.seek(-32, 2)
        digest = stream.read(32).hex()
    require(seed == 17 and sum(streets) == rows, "source seed or row counts")
    return dict(fingerprints=fingerprints, seed=seed, horizon=horizon, passes=boundary,
                rows=rows, streets=streets, source_digest=digest)


def inventory():
    frozen = read(PROTOCOL)["learning"]
    verified_inputs = read(PHASE23 / "inputs.json")
    source_inventory = QUALIFICATION / "source-inventory.json"
    require(v.sha256(source_inventory) == verified_inputs["archive_receipts"]["source-inventory.json"],
            "frozen Phase 22 source inventory")
    items = read(source_inventory)
    primary = next(row for row in items if row["label"] == "primary-R1-17-1")
    source = checked_file(primary["source"], archive.PRIMARY_SHA["R1"], primary["bytes"])
    manifest_path = checked_file(primary["manifest"], primary["manifest_sha256"])
    manifest = read(manifest_path)
    require(manifest["next_pass"] == 100032 and manifest["generation"] == primary["generation"]
            and manifest["validation"] == "sealed", "primary generation")
    require(manifest["trainer"]["learning_fingerprint"] == archive.PRIMARY_FINGERPRINT["R1"],
            "primary learning fingerprint")
    policy = verified_inputs["policies"]["primary-R1-17-1-f32"]
    model = checked_file(primary["model"], policy["model_sha256"])
    first = source_header(source)
    identity = policy["metadata"]["source"]["identity"]
    require(first["source_digest"] == primary["source_digest"]
            and first["fingerprints"] == [bytes(identity[key]).hex() for key in
                                        ("experiment", "rules", "menu", "artifact")]
            and first["horizon"] == identity["stop_after_passes"]
            and first["rows"] == policy["metadata"]["source"]["rows"], "primary source identity")
    records = [dict(passes=100032, epoch=96, source=str(source), sha256=primary["sha256"],
                    generation=primary["generation"], endpoint_manifest=primary["m14_manifest_digest"],
                    parent_manifest=None, variant_fingerprint=archive.PRIMARY_FINGERPRINT["R1"],
                    header=first, buckets=primary["buckets"], model=str(model),
                    identity_receipts={str(manifest_path): v.sha256(manifest_path)})]
    controls = archive.M14
    originals = read(controls / "source-inventories.json")
    paths = read(archive.ARCHIVES / "m125-mixed/mixed-precision-inputs.json")["source_paths"]
    for start, (parent, endpoint, prior_generation, generation, logical) in CONTROL_IDENTITIES.items():
        label = f"control-{start}"
        resume_path = controls / (label + ".state.json")
        export_path = controls / (label + "-current.state.json")
        training = read(resume_path)
        exported = read(export_path)
        run = Path(paths[str(start)])
        # These original archives remain immutable. The disposable endpoint
        # copies used by the controls were retired after exporting the policies.
        expected = originals[str(start)]
        v.require_matching(v.inventory(run), expected, "archived 384-pass parent inventory")
        config = tomllib.loads((run / "config/micro-r0.toml").read_text(encoding="utf-8"))
        require(config["training"]["epoch_passes"] == 384, "archive epoch schedule")
        pointer = (run / "checkpoints/CURRENT").read_text(encoding="utf-8").splitlines()
        require(pointer[-1] == parent, "archived parent manifest digest")
        parent_manifest = read(run / "checkpoints" / f"gen-{prior_generation:06d}" / "manifest.json")
        require(parent_manifest["generation"] == prior_generation and parent_manifest["next_pass"] == start
                and parent_manifest["validation"] == "sealed"
                and parent_manifest["trainer"]["learning_fingerprint"] == CONTROL_FINGERPRINT
                and parent_manifest["trainer"]["state"]["identity"]["seed"] == 17
                and parent_manifest["trainer"]["state"]["epoch_passes"] == 384,
                "archived parent manifest identity")
        recovery = training["recovery"]
        require(training["status"] == "ok" and training["learning_fingerprint"] == CONTROL_FINGERPRINT
                and recovery["identity"] == dict(generation=prior_generation, manifest_digest=parent)
                and not recovery["fallback"] and recovery["next_pass"] == start
                and training["next_pass"] == start + 110 * 384
                and training["passes_this_invocation"] == 110 * 384
                and training["logical_digest"] == logical, "control ancestry and exact endpoint")
        identity = dict(generation=generation, manifest_digest=endpoint)
        require(training["checkpoint"]["identity"] == identity
                and training["checkpoint"]["next_pass"] == training["next_pass"]
                and exported["recovery"]["identity"] == identity and not exported["recovery"]["fallback"]
                and exported["next_pass"] == training["next_pass"]
                and exported["recovery"]["next_pass"] == training["next_pass"], "generation/export receipt")
        source = controls / (label + "-current.f32.bin")
        require(v.sha256(source) == EXPECTED[start], "archived current source SHA-256")
        header = source_header(source)
        parent_identity = parent_manifest["trainer"]["state"]["identity"]
        require(header["source_digest"] == exported["policy_digest"]
                and header["fingerprints"] == [bytes(parent_identity[key]).hex() for key in
                                              ("experiment", "rules", "menu", "artifact")]
                and header["horizon"] == parent_identity["stop_after_passes"]
                and header["passes"] == training["next_pass"]
                and header["streets"] == exported["rows_by_street"]
                and header["fingerprints"][1:] == first["fingerprints"][1:],
                "control source metadata and artifact identity")
        records.append(dict(passes=training["next_pass"], epoch=384, source=str(source),
                            sha256=EXPECTED[start], generation=generation, endpoint_manifest=endpoint,
                            parent_manifest=parent, parent_passes=start, variant_fingerprint=CONTROL_FINGERPRINT,
                            header=header, buckets=primary["buckets"], model=str(model),
                            identity_receipts={str(path): v.sha256(path) for path in (resume_path, export_path)},
                            parent_inventory_sha256=hashlib.sha256(v.canonical_json(expected).encode()).hexdigest()))
    for record, horizon in zip(records, frozen["horizons"], strict=True):
        require(record["passes"] == horizon["passes"] == record["header"]["passes"]
                and record["epoch"] == horizon["epoch"], "frozen horizon identity")
    return records


def verify_blueprint(record, arena, out):
    source = Path(record["source"])
    dest = out / f"r1-{record['passes']}.blueprint"
    receipt = out / f"r1-{record['passes']}-export.json"
    if receipt.exists():
        result = read(receipt)
        require(result["source"] == record and v.sha256(dest) == result["blueprint_sha256"],
                "immutable learning export")
        return result
    args = ["export", "--source", source, "--encoding", "f32",
            "--buckets", *record["buckets"], "--variant", "R1",
            "--variant-fingerprint", record["variant_fingerprint"],
            "--generation", record["generation"],
            "--expected-source-digest", record["header"]["source_digest"],
            "--output", dest]
    disk = archive.disk_gate(out, source.stat().st_size)
    # An interrupted publication may leave a fully published artifact but no
    # receipt; inspect and audit it before accepting the resumed stage.
    exported, export_cost = sampled_command(
        arena, ["inspect", "--blueprint", dest] if dest.exists() else args, out, "export")
    metadata = exported["metadata"]
    require(metadata["variant"] == "R1" and metadata["encoding"] == "f32"
            and metadata["generation"] == str(record["generation"])
            and metadata["variant_fingerprint"] == record["variant_fingerprint"]
            and metadata["source"]["source_boundary"] == record["passes"]
            and metadata["source"]["identity"]["seed"] == 17
            and metadata["buckets"] == record["buckets"], "blueprint source identity")
    audit, audit_cost = sampled_command(arena, ["audit", "--source", source, "--blueprint", dest],
                                        out, "audit")
    require(audit["digest"] == exported["digest"] and audit["source_digest"] == record["header"]["source_digest"]
            and audit["rows"] == record["header"]["rows"] and audit["max_absolute_error"] == 0
            and [r["rows"] for r in audit["streets"]] == record["header"]["streets"], "full source audit")
    require(v.sha256(source) == record["sha256"], "immutable archived export source")
    result = dict(source=record, path=str(dest), blueprint_sha256=v.sha256(dest),
                  executable_sha256=v.sha256(arena),
                  file_bytes=dest.stat().st_size, export=exported, audit=audit,
                  export_cost=export_cost, audit_cost=audit_cost, disk=disk)
    publish(receipt, result)
    return result


def compare_eligibility(before, after):
    return (before["epoch"] == after["epoch"]
            and before["variant_fingerprint"] == after["variant_fingerprint"]
            and before["endpoint_manifest"] == after["parent_manifest"])


def rate_change(before, after):
    left, right = before["rates"]["exact"], after["rates"]["exact"]
    return None if left is None or right is None else right - left


def learning_delta(before, after, transition, *, passes, eligible):
    exact_rate = rate_change(before["total"], after["total"])
    change_by_street_seat = [
        [rate_change(a, b) for a, b in zip(left, right, strict=True)]
        for left, right in zip(before["by_street_seat"], after["by_street_seat"], strict=True)]
    new_keys = transition["distinct_new_exact"]
    lost_keys = transition["distinct_lost_exact"]
    return dict(exact_rate_change=exact_rate, exact_rate_change_by_street_seat=change_by_street_seat,
                distinct_new_exact_by_street=new_keys, distinct_lost_exact_by_street=lost_keys,
                coverage_gain_per_million_additional_passes=(
                    exact_rate * 1_000_000 / passes if eligible and exact_rate is not None else None),
                net_distinct_keys_per_million_additional_passes=(
                    (sum(new_keys) - sum(lost_keys)) * 1_000_000 / passes if eligible else None))


def reuse_primary_coverage(directory, arena, corpus, exported, destination):
    binding = read(directory / "binding.json")
    expected = dict(arena_sha256=v.sha256(arena), protocol_sha256=v.sha256(PROTOCOL),
                    phase23_inputs_sha256=v.sha256(PHASE23 / "inputs.json"),
                    policy="primary-R1-17-1-f32", format="supplemental",
                    blueprint_sha256=exported["blueprint_sha256"],
                    model_sha256=v.sha256(Path(exported["source"]["model"])),
                    corpus_sha256=v.sha256(corpus))
    require(binding == expected, "reused primary coverage binding")
    receipt_path = directory / "complete.json"
    receipt = read(receipt_path)
    classifications = directory / "diagnostics.jsonl"
    digest = v.sha256(classifications)
    require(digest == receipt["output_sha256"], "reused primary classification checksum")
    require(0 < receipt["measurement"]["process_memory"]["sampled_peak_working_set_bytes"] <= 512 << 20,
            "reused primary resource qualification")
    if destination.exists():
        require(v.sha256(destination) == digest, "interrupted primary classification link")
    else:
        destination.hardlink_to(classifications)
    return dict(report=receipt["result"], cost=receipt["measurement"], classification_sha256=digest,
                reused_receipt=str(receipt_path), reused_receipt_sha256=v.sha256(receipt_path))


def learning_analysis(arena, out, corpus, reuse_coverage=None):
    out.mkdir(parents=True, exist_ok=True)
    records = inventory()
    publish(out / "inputs.json", dict(records=records, corpus=str(corpus), corpus_sha256=v.sha256(corpus),
                                     protocol_sha256=v.sha256(PROTOCOL), arena_sha256=v.sha256(arena),
                                     reuse_primary_receipt=str(reuse_coverage) if reuse_coverage else None))
    qualified = []
    for record in records:
        exported = verify_blueprint(record, arena, out)
        destination = out / f"r1-{record['passes']}-queries.jsonl"
        report_path = out / f"r1-{record['passes']}-coverage.json"
        if report_path.exists():
            coverage = read(report_path)
            require(v.sha256(destination) == coverage["classification_sha256"], "learning classification receipt")
        elif reuse_coverage is not None and record["passes"] == 100032:
            coverage = reuse_primary_coverage(reuse_coverage, arena, corpus, exported, destination)
            publish(report_path, coverage)
        else:
            # Publication is atomic; use a distinct staging location on retry.
            with tempfile.TemporaryDirectory(dir=out) as staging:
                proposed = Path(staging) / "queries.jsonl"
                result, cost = sampled_command(arena, ["coverage-diagnostics", "--blueprint", exported["path"],
                    "--rules", ROOT / "configs/rules/sixmax-v1.toml", "--model", record["model"],
                    "--corpus", corpus, "--format", "supplemental", "--output", proposed], out, "coverage")
                digest = v.sha256(proposed)
                if destination.exists():
                    require(v.sha256(destination) == digest, "interrupted classifications differ")
                else:
                    destination.hardlink_to(proposed)
            coverage = dict(report=result, cost=cost, classification_sha256=digest)
            publish(report_path, coverage)
        report = coverage["report"]
        require(report["blueprint_digest"] == exported["export"]["digest"]
                and report["row_count"] == record["header"]["rows"]
                and report["artifact_bytes"] == exported["file_bytes"]
                and report["hands_by_stratum"] == [1024] * 4
                and report["diagnostic_only"], "learning coverage identity")
        if qualified:
            require(report["corpus_digest"] == qualified[0]["coverage"]["report"]["corpus_digest"]
                    and report["total"]["counts"]["attempts"]
                    == qualified[0]["coverage"]["report"]["total"]["counts"]["attempts"],
                    "matched learning corpus")
        qualified.append(dict(export=exported, coverage=coverage, classifications=str(destination)))
    transitions = []
    for before, after in itertools.combinations(qualified, 2):
        a, b = before["export"]["source"], after["export"]["source"]
        stage = out / f"transitions-{a['passes']}-{b['passes']}.json"
        eligible = compare_eligibility(a, b)
        if stage.exists():
            comparison = read(stage)
        else:
            result, cost = sampled_command(arena, ["coverage-transitions", "--before", before["classifications"],
                                                   "--after", after["classifications"]], out, "transitions")
            comparison = dict(before=a["passes"], after=b["passes"],
                              longitudinal_eligible=eligible, additional_passes=b["passes"] - a["passes"],
                              reason=("exact endpoint parent" if eligible else
                                      "different schedule" if a["epoch"] != b["epoch"] else
                                      "no verified exact endpoint ancestry"),
                              transitions=result, cost=cost,
                              **learning_delta(before["coverage"]["report"], after["coverage"]["report"],
                                               result, passes=b["passes"] - a["passes"], eligible=eligible))
            publish(stage, comparison)
        transitions.append(comparison)
    publish(out / "summary.json", dict(horizons=qualified, comparisons=transitions,
                                      note="Cross-schedule or unproven endpoint ancestry is descriptive only."))
    print(f"Learning analysis: {len(qualified)} archived horizons", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    pilot = commands.add_parser("statistics")
    pilot.add_argument("--out", type=Path, default=OUT / "statistics")
    sources = commands.add_parser("inventory")
    sources.add_argument("--out", type=Path, default=OUT / "learning")
    exports = commands.add_parser("exports")
    exports.add_argument("--out", type=Path, default=OUT / "learning")
    exports.add_argument("--arena", type=Path, required=True)
    learning = commands.add_parser("learning")
    learning.add_argument("--out", type=Path, default=OUT / "learning")
    learning.add_argument("--arena", type=Path, required=True)
    learning.add_argument("--corpus", type=Path, required=True)
    learning.add_argument("--reuse-coverage", type=Path,
                          help="completed primary R1 100K supplemental diagnostic directory")
    args = parser.parse_args()
    if args.command == "statistics":
        statistical_analysis(args.out.resolve())
    elif args.command == "inventory":
        records = inventory()
        publish(args.out / "archive-inventory.json", records)
        print(f"Verified {len(records)} archived horizons", flush=True)
    elif args.command == "exports":
        records = inventory()
        out = args.out.resolve()
        publish(out / "archive-inventory.json", records)
        for record in records:
            verify_blueprint(record, args.arena.resolve(), out)
        print(f"Exported and audited {len(records)} archived horizons", flush=True)
    else:
        learning_analysis(args.arena.resolve(), args.out.resolve(), args.corpus.resolve(),
                          args.reuse_coverage.resolve() if args.reuse_coverage else None)


if __name__ == "__main__":
    main()
