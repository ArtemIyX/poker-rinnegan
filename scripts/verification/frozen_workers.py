"""Fresh-process R1 acceptance and peer checkpoint interchange."""
import argparse
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import time

import verify as v
from resident_recovery import checkpoint_inventory, semantic_boundary

RUN_ID = "micro-r1-96-seed17"
RESERVATIONS = dict(zip(
    ("payload", "index", "history", "average", "cards", "workers", "merge", "other"),
    (8, 8, 8, 8, 32, 192, 48, 16),
))


def fixture(source, destination, model_directory, workers=16, scale=None):
    v.setup_micro_fixture(source, destination, model_directory)
    config = destination / "configs" / "micro-r1-96.toml"
    content = (source / "configs" / config.name).read_text(encoding="utf-8")
    content = content.replace("workers = 16", f"workers = {workers}")
    if scale == "f32":
        content = content.replace('regret = "f64"', 'regret = "f32"')
    elif scale is not None:
        content = content.replace('regret = "f64"', f'regret = "i32"\nunits_per_chip = {scale}\n'
                                  'rounding = "ties-even"\nquantizer = "epoch-sum-v1"')
    config.write_text(content, encoding="utf-8")
    return config, destination / "runs" / RUN_ID


def boundary(output, expected):
    value = v.object_receipt(output, f"R1 epoch boundary {expected}")
    v.training_receipt(output, expected)
    for field in ("last_committed_pass", "last_durable_pass"):
        v.require_matching(value[field], expected, field)
    v.require_matching(value["potential_lost_passes"], 0, "R1 lost-pass exposure")
    for category, limit in RESERVATIONS.items():
        if not 0 <= value["peak_category_charge"][category] <= limit * 2**20:
            raise RuntimeError(f"R1 {category} charge exceeds reservation")
    if not 0 < value["os_process_peak_bytes"] <= 512 * 2**20:
        raise RuntimeError("R1 OS process peak exceeds environment")
    if expected and value["passes_this_invocation"]:
        configured = value["configured_workers"]
        spawned = value["spawned_workers"]
        active = value["active_workers"]
        if spawned != min(configured, 16) or not 1 <= active <= spawned:
            raise RuntimeError("R1 scheduler concurrency receipt inconsistent")
        if not 1 <= value["max_queue_depth"] <= 2:
            raise RuntimeError("R1 result queue exceeded capacity")
    return value


def train(evidence, executable, config, label, until=None):
    command = [executable, "resident", "--config", config, "--checkpoint"]
    if until is not None:
        command.extend(("--until-pass", str(until)))
    return boundary(evidence.run(label, command, cwd=config.parent.parent, sample_memory=True),
                    until if until is not None else 288)


def resume(evidence, executable, run, label, epochs, expected, workers=None):
    before = v.inventory(run) if epochs == 0 else None
    command = [executable, "resume", "--run", run, "--additional-epochs", str(epochs)]
    if workers is not None:
        command.extend(("--workers", str(workers)))
    value = boundary(evidence.run(label, command, cwd=run, sample_memory=True), expected)
    if before is not None:
        v.require_matching(before, v.inventory(run), "R1 zero-work inventory")
        if value["checkpoint_published"]:
            raise RuntimeError("R1 zero-work resume published")
    return value


def export(evidence, executable, run, label):
    path = evidence.path / f"{label}.f32.bin"
    value = v.object_receipt(evidence.run(label, (
        executable, "export", "--run", run, "--output", path,
    ), cwd=run, sample_memory=True), "R1 policy export")
    v.require_matching(value["next_pass"], 288, "R1 policy boundary")
    return path, v.sha256(path)


def kill_epoch(evidence, executable, run):
    env = os.environ.copy()
    env["RINNEGAN_EPOCH_FAILPOINT"] = "after-first-result"
    command = [str(executable), "resume", "--run", str(run), "--additional-epochs", "1"]
    log = evidence.path / "r1-kill-epoch.log"
    started = time.monotonic()
    with log.open("wb") as stream, subprocess.Popen(
        command, cwd=run, env=env, stdout=stream, stderr=subprocess.STDOUT,
    ) as process:
        try:
            while b"EPOCH_FAILPOINT after-first-result" not in log.read_bytes():
                if process.poll() is not None or time.monotonic() - started > 60:
                    raise RuntimeError("R1 child did not reach mid-epoch failpoint")
                time.sleep(0.01)
            process.kill()
            status = process.wait(timeout=10)
        finally:
            if process.poll() is None:
                process.kill()
                process.wait(timeout=10)
    evidence.write_json("r1-kill-epoch.json", {
        "argv": command, "exit": status, "elapsed_seconds": time.monotonic() - started,
    })


def epochs(run):
    result = {}
    for first in (0, 96, 192):
        value = json.loads((run / "diagnostics" / f"pass-{first:06}.json").read_text(encoding="utf-8"))
        v.require_matching(value["next_pass"], first + 96, "R1 epoch diagnostic boundary")
        traces = value["report"]["trace_digests"]
        if len(traces) != 96:
            raise RuntimeError("R1 diagnostic must contain 96 ordered pass trace digests")
        result[str(first + 96)] = dict(semantic_boundary(value), trace_digests=traces)
    return result


def run_frozen(evidence, source, executable, model_directory, scale=None):
    root = evidence.path / "frozen-workers"
    root.mkdir()
    control_config, control_run = fixture(source, root / "control", model_directory, scale=scale)
    control = train(evidence, executable, control_config, "r1-control")
    policy, checksum = export(evidence, executable, control_run, "r1-control-export")
    control_epochs = epochs(control_run)
    observations = {}
    for workers in (1, 8, 16, 32):
        config, run = fixture(source, root / f"workers-{workers}", model_directory, workers, scale)
        a = train(evidence, executable, config, f"r1-{workers}-save-96", 96)
        zero = resume(evidence, executable, run, f"r1-{workers}-zero-96", 0, 96)
        v.require_matching(semantic_boundary(a), semantic_boundary(zero), "R1 restore at 96")
        if workers == 16:
            shutil.copytree(run, root / "boundary-96")
        b = resume(evidence, executable, run, f"r1-{workers}-save-192", 1, 192,
                   workers=32 if workers == 16 else None)
        v.require_matching(a["configured_workers"], workers, "R1 configured worker count")
        v.require_matching(b["configured_workers"], 32 if workers == 16 else workers, "R1 resume override")
        zero = resume(evidence, executable, run, f"r1-{workers}-zero-192", 0, 192)
        v.require_matching(semantic_boundary(b), semantic_boundary(zero), "R1 restore at 192")
        if workers == 16:
            shutil.copytree(run, root / "boundary-192")
        c = resume(evidence, executable, run, f"r1-{workers}-save-288", 1, 288)
        v.require_matching(c["configured_workers"], workers, "R1 immutable snapshot worker default")
        if workers == 16 and max(a["active_workers"], b["active_workers"], c["active_workers"]) < 2:
            raise RuntimeError("R1 multiworker run did not overlap traversals")
        v.require_matching(semantic_boundary(c), semantic_boundary(control), "R1 uninterrupted parity")
        v.require_matching(epochs(run), control_epochs, "R1 epoch traces and boundaries")
        _, actual = export(evidence, executable, run, f"r1-{workers}-export")
        v.require_matching(actual, checksum, "R1 worker-independent policy bytes")
        observations[workers] = {str(n): semantic_boundary(s) for n, s in ((96, a), (192, b), (288, c))}
        v.require_matching(observations[workers], observations[1], "R1 worker independence")
        if len(list((run / "checkpoints").glob("gen-*"))) != 2:
            raise RuntimeError("R1 retention did not keep two generations")
    failed = root / "interrupted"
    shutil.copytree(root / "boundary-96", failed)
    before = checkpoint_inventory(failed)
    kill_epoch(evidence, executable, failed)
    v.require_matching(checkpoint_inventory(failed), before, "R1 interrupted epoch checkpoint")
    restored = resume(evidence, executable, failed, "r1-kill-restore", 0, 96)
    v.require_matching(semantic_boundary(restored), observations[1]["96"], "R1 interrupted restore")
    retried = resume(evidence, executable, failed, "r1-kill-retry", 1, 192)
    v.require_matching(semantic_boundary(retried), observations[1]["192"], "R1 interrupted retry")
    reader_config, _ = fixture(source, root / "isolated-reader", model_directory, scale=scale)
    reader = reader_config.parent.parent
    reader_policy = reader / "policy.f32.bin"
    shutil.copy2(policy, reader_policy)
    before = v.inventory(reader)
    play = v.object_receipt(evidence.run("r1-independent-play", (
        executable, "play", "--config", reader_config, "--policy", reader_policy,
        "--seed", "29", "--deal-index", "0",
    ), cwd=reader), "R1 independent play")
    v.require_matching(before, v.inventory(reader), "R1 reader input inventory")
    result = {
        "platform": platform.platform(), "boundaries": observations[1], "epochs": control_epochs,
        "policy_sha256": checksum, "independent_play": play,
        "archive_96_inventory": v.inventory(root / "boundary-96"),
        "archive_192_inventory": v.inventory(root / "boundary-192"),
        "reservations_mib": RESERVATIONS,
    }
    if scale is not None:
        format_name = "f32" if scale == "f32" else "i32"
        if format_name == "i32":
            result["integer_scale"] = scale
        else:
            result["regret_storage"] = "f32"
            result["raw_regret_segment_sha256"] = {
                str(boundary): v.sha256(root / f"boundary-{boundary}" / "checkpoints" /
                    f"gen-{boundary // 96:06d}" / "regrets-0000.bin") for boundary in (96, 192)}
        result["allocated_payload_bytes"] = control["store"]["allocated"]["payload"]
        from resident_recovery import interrupt
        publication = root / "interrupted-publication"
        shutil.copytree(root / "boundary-96", publication)
        before = checkpoint_inventory(publication)
        interrupt(evidence, f"{format_name}-kill-publication", (executable, "resume", "--run", publication,
                  "--additional-epochs", "1"), publication, "before-generation-rename")
        v.require_matching(checkpoint_inventory(publication), before, f"{format_name} interrupted publication")
        restored = resume(evidence, executable, publication, f"{format_name}-publication-zero", 0, 96)
        v.require_matching(semantic_boundary(restored), observations[1]["96"], f"{format_name} publication restore")
        retried = resume(evidence, executable, publication, f"{format_name}-publication-retry", 1, 192)
        v.require_matching(semantic_boundary(retried), observations[1]["192"], f"{format_name} publication retry")
        variants = (("wrong-i32-tag", 'regret = "i32"\nunits_per_chip = 16\nrounding = "ties-even"\nquantizer = "epoch-sum-v1"'),
                    ("wrong-format", 'regret = "f64"')) if scale == "f32" else (
                    ("wrong-scale", f'units_per_chip = {4 if scale != 4 else 16}'),
                    ("wrong-format", 'regret = "f64"'))
        for name, fmt in variants:
            invalid = root / name
            shutil.copytree(root / "boundary-96", invalid)
            snapshot = invalid / "config/micro-r0.toml"
            content = snapshot.read_text(encoding="utf-8")
            if name == "wrong-scale":
                content = content.replace(f"units_per_chip = {scale}", fmt)
            else:
                content = "\n".join(line for line in content.splitlines() if not line.startswith(
                    ("units_per_chip =", "rounding =", "quantizer ="))) + "\n"
                content = content.replace(f'regret = "{format_name}"', fmt)
            snapshot.write_text(content, encoding="utf-8")
            before = checkpoint_inventory(invalid)
            evidence.run(f"{format_name}-{name}", (executable, "resume", "--run", invalid,
                         "--additional-epochs", "0"), cwd=invalid, expected=2)
            v.require_matching(checkpoint_inventory(invalid), before, f"{format_name} {name} rejection")
    evidence.write_json("frozen-workers.json", result)
    return result


def interchange(evidence, executable, peer):
    receipt = json.loads((peer / "frozen-workers.json").read_text(encoding="utf-8"))
    results = {}
    for start in (96, 192):
        archive = peer / "frozen-workers" / f"boundary-{start}"
        v.require_matching(v.inventory(archive), receipt[f"archive_{start}_inventory"], "R1 peer inventory")
        run = evidence.path / f"r1-peer-{start}"
        shutil.copytree(archive, run)
        restored = resume(evidence, executable, run, f"r1-peer-zero-{start}", 0, start)
        v.require_matching(semantic_boundary(restored), receipt["boundaries"][str(start)], "R1 peer restore")
        continued = resume(evidence, executable, run, f"r1-peer-continue-{start}", (288-start)//96, 288)
        v.require_matching(semantic_boundary(continued), receipt["boundaries"]["288"], "R1 peer continuation")
        _, checksum = export(evidence, executable, run, f"r1-peer-export-{start}")
        v.require_matching(checksum, receipt["policy_sha256"], "R1 peer policy")
        results[str(start)] = {"boundary": semantic_boundary(continued), "policy_sha256": checksum}
    evidence.write_json("frozen-interchange.json", results)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--executable", type=Path, required=True)
    numeric = parser.add_mutually_exclusive_group()
    numeric.add_argument("--scale", type=int, choices=(1, 4, 16, 64, 256))
    numeric.add_argument("--f32", action="store_true")
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--model-directory", type=Path)
    group.add_argument("--peer", type=Path)
    args = parser.parse_args()
    evidence = v.Evidence(args.out.resolve())
    if args.peer:
        interchange(evidence, args.executable.resolve(), args.peer.resolve())
    else:
        run_frozen(evidence, v.ROOT, args.executable.resolve(), args.model_directory.resolve(),
                   "f32" if args.f32 else args.scale)
    evidence.write_json("completed.json", {"mode": "frozen-workers", "passed": True})
