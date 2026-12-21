"""Fresh-process Phase 16 acceptance and bidirectional checkpoint interchange."""
import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import time

import verify as v


RUN_ID = "micro-r0-seed17"
BOUNDARY_FIELDS = ("next_pass", "logical_digest", "seat_passes", "next_deal", "counters")
EXPECTED_COUNTS = {48: (111, 282), 120: (277, 705)}
FINAL_DIGEST = "9393318721663fac9772592d187b8c41c23ec028e191a56f53614ac19e987645"
POLICY_SHA256 = "35a1a23dc361c399bc69f85ad998cc874add3b6f9896c78b6b472cae62af6f4d"
PUBLICATION_POINTS = (
    "before-history-write", "after-history-header", "after-history-write",
    "before-history-sync", "after-history-sync", "before-history-close",
    "before-rows-write", "after-rows-header", "after-rows-write",
    "before-rows-sync", "after-rows-sync", "before-rows-close",
    "before-regrets-write", "after-regrets-header", "after-regrets-write",
    "before-regrets-sync", "after-regrets-sync", "before-regrets-close",
    "before-manifest-write", "after-manifest-write", "before-manifest-sync", "after-manifest-sync",
    "before-manifest-close",
    "before-staging-sync", "after-staging-sync",
    "before-generation-rename", "after-generation-rename",
    "before-generation-directory-sync", "after-generation-directory-sync",
    "before-pointer-sync", "after-pointer-sync", "before-pointer-replace",
    "after-pointer-replace", "before-pointer-directory-sync", "after-pointer-directory-sync",
    "before-verification", "after-verification",
    "before-retention", "during-retention", "after-retention",
)


def fixture(source, destination, model_directory):
    config = v.setup_micro_fixture(source, destination, model_directory)
    return config, destination / "runs" / RUN_ID


def boundary(output, expected):
    value = v.object_receipt(output, f"resident checkpoint boundary {expected}")
    v.training_receipt(output, expected)
    if value["last_committed_pass"] != expected or value["last_durable_pass"] != expected:
        raise RuntimeError("resident durable/committed boundary mismatch")
    if value["potential_lost_passes"] != 0:
        raise RuntimeError("verified durable boundary reports lost work")
    checkpoint = value["checkpoint"]
    if checkpoint is not None and (
        checkpoint["bytes_written"] <= 0 or checkpoint["forecast_bytes"] < checkpoint["bytes_written"]
        or not 0 <= checkpoint["sync_nanos"] <= checkpoint["elapsed_nanos"]
        or not 0 <= checkpoint["verify_nanos"] <= checkpoint["elapsed_nanos"]
    ):
        raise RuntimeError("missing or inconsistent publication forecast/timing")
    if expected in EXPECTED_COUNTS:
        v.require_matching((value["rows"], value["slots"]), EXPECTED_COUNTS[expected], "resident row/slot counts")
    if expected == 120:
        v.require_matching(value["logical_digest"], FINAL_DIGEST, "accepted final logical digest")
        v.require_matching(value["counters"]["terminals"], 552, "accepted terminal count")
    ledger = value["peak_category_charge"]
    for category in ("payload", "index", "history", "average", "cards", "workers", "merge", "other"):
        if not 0 <= ledger[category] <= 8 * 2**20:
            raise RuntimeError(f"resident {category} exceeds the 8 MiB reservation")
    if sum(ledger.values()) > 64 * 2**20:
        raise RuntimeError("resident reservation exceeds 64 MiB")
    if not 0 < value["os_process_peak_bytes"] <= 128 * 2**20:
        raise RuntimeError("missing or excessive OS process high-water mark")
    return value


def train(evidence, executable, config, label, until=None):
    command = [executable, "resident", "--config", config, "--checkpoint"]
    if until is not None:
        command.extend(("--until-pass", str(until)))
    return boundary(evidence.run(label, command, cwd=config.parent.parent, sample_memory=True),
                    until if until is not None else 120)


def resume(evidence, executable, run, label, additional, expected):
    before = v.inventory(run) if additional == 0 else None
    value = boundary(evidence.run(label, (
        executable, "resume", "--run", run, "--additional-epochs", str(additional),
    ), cwd=run, sample_memory=True), expected)
    if before is not None:
        v.require_matching(before, v.inventory(run), "zero-work restore file inventory")
        if value["checkpoint_published"]:
            raise RuntimeError("zero-work restore published a checkpoint")
    return value


def semantic_boundary(value):
    return {key: value[key] for key in BOUNDARY_FIELDS}


def semantic_passes(run, count):
    return [dict(semantic_boundary(report), trace_digest=report["report"]["trace_digest"])
            for report in v.read_pass_reports(run, count)]


def export(evidence, executable, run, label):
    path = evidence.path / f"{label}.f32.bin"
    value = v.object_receipt(evidence.run(label, (
        executable, "export", "--run", run, "--policy", "current-v1", "--encoding",
        "f32", "--output", path,
    ), cwd=run, sample_memory=True), "native current policy export")
    v.require_matching(v.sha256(path), POLICY_SHA256, "accepted current policy bytes")
    v.require_matching(value["next_pass"], 120, "policy source boundary")
    return path, {key: value[key] for key in ("next_pass", "rows", "rows_by_street", "policy_digest", "file_checksum")}


def completed_generations(run):
    return sorted(path for path in (run / "checkpoints").glob("gen-*") if path.is_dir())


def checkpoint_inventory(run):
    checkpoints = run / "checkpoints"
    pointer = checkpoints / "CURRENT"
    return {
        "pointer": pointer.read_text(encoding="utf-8") if pointer.is_file() else None,
        "manifest_sha256": {path.name: v.sha256(path / "manifest.json")
                            for path in completed_generations(run) if (path / "manifest.json").is_file()},
    }


def interrupt(evidence, label, args, cwd, point, while_locked=None):
    """Wait for a deterministic announced boundary, then kill the child externally."""
    env = os.environ.copy()
    env["RINNEGAN_CHECKPOINT_FAILPOINT"] = point
    env.pop("RINNEGAN_CHECKPOINT_ERRORPOINT", None)
    args = [str(arg) for arg in args]
    log = evidence.path / f"{label}.log"
    started = time.monotonic()
    with log.open("wb") as stream, subprocess.Popen(
        args, cwd=cwd, env=env, stdout=stream, stderr=subprocess.STDOUT,
    ) as process:
        try:
            announced = f"CHECKPOINT_FAILPOINT {point}".encode()
            while announced not in log.read_bytes():
                if process.poll() is not None:
                    raise RuntimeError(f"{label} exited before failpoint: {log.read_text(errors='replace')}")
                if time.monotonic() - started > 60:
                    raise RuntimeError(f"{label} did not reach failpoint")
                time.sleep(0.01)
            if while_locked is not None:
                while_locked()
            process.kill()
            status = process.wait(timeout=10)
        finally:
            if process.poll() is None:
                process.kill()
                process.wait(timeout=10)
    if status == 0:
        raise RuntimeError(f"{label} was not interrupted")
    receipt = {"argv": args, "failpoint": point, "status": "interrupted", "exit": status,
               "elapsed_seconds": time.monotonic() - started}
    evidence.write_json(f"{label}.json", receipt)
    return receipt


def filesystem(path):
    if os.name == "nt":
        import ctypes
        fs_name = ctypes.create_unicode_buffer(256)
        volume = Path(path).resolve().anchor
        ok = ctypes.windll.kernel32.GetVolumeInformationW(
            volume, None, 0, None, None, None, fs_name, len(fs_name),
        )
        return {"volume": volume, "filesystem": fs_name.value if ok else "unknown"}
    resolved = Path(path).resolve()
    mounts = []
    for line in Path("/proc/self/mountinfo").read_text().splitlines():
        left, right = line.split(" - ", 1)
        mount = Path(left.split()[4].replace(r"\040", " "))
        if resolved.is_relative_to(mount):
            parts = right.split()
            mounts.append((len(mount.parts), str(mount), parts[0], parts[1]))
    _, mount, kind, device = max(mounts) if mounts else (0, "unknown", "unknown", "unknown")
    return {"volume": device, "mountpoint": mount, "filesystem": kind}


def run_recovery(evidence, source, executable, model_directory, reference=None):
    started_at = datetime.now(timezone.utc).isoformat()
    source, executable, model_directory = map(Path, (source, executable, model_directory))
    root = evidence.path / "resident-recovery"
    root.mkdir()
    control_config, control_run = fixture(source, root / "control", model_directory)
    split_config, split_run = fixture(source, root / "restarted", model_directory)
    control = train(evidence, executable, control_config, "resident-native-control")
    control_passes = semantic_passes(control_run, 120)
    if reference is not None:
        expected = [dict(semantic_boundary(row), trace_digest=row["report"]["trace_digest"])
                    for row in reference["pass_reports"]]
        v.require_matching(control_passes, expected, "native control versus serial oracle")
    a = train(evidence, executable, split_config, "resident-native-save-48", 48)
    v.require_matching(semantic_boundary(a), semantic_boundary(control_passes[47]), "boundary A")
    zero_a = resume(evidence, executable, split_run, "resident-native-zero-48", 0, 48)
    v.require_matching(semantic_boundary(a), semantic_boundary(zero_a), "cold restore A")
    archive_a = root / "boundary-48"
    shutil.copytree(split_run, archive_a)
    b = resume(evidence, executable, split_run, "resident-native-save-96", 48, 96)
    v.require_matching(semantic_boundary(b), semantic_boundary(control_passes[95]), "boundary B")
    zero_b = resume(evidence, executable, split_run, "resident-native-zero-96", 0, 96)
    v.require_matching(semantic_boundary(b), semantic_boundary(zero_b), "cold restore B")
    archive_b = root / "boundary-96"
    shutil.copytree(split_run, archive_b)
    finish = resume(evidence, executable, split_run, "resident-native-save-120", 24, 120)
    v.require_matching(semantic_boundary(finish), semantic_boundary(control), "final boundary")
    v.require_matching(semantic_passes(split_run, 120), control_passes, "all restarted pass states")
    for run in (control_run, split_run):
        if len(completed_generations(run)) != 2:
            raise RuntimeError("third save did not retain exactly two eligible generations")
    _, control_policy = export(evidence, executable, control_run, "resident-native-control-export")
    policy, restarted_policy = export(evidence, executable, split_run, "resident-native-restarted-export")
    v.require_matching(control_policy, restarted_policy, "native export metadata")
    if reference is not None:
        v.require_matching(control_policy, reference["policy_export"], "serial/native policy export")
    reader_config, _ = fixture(source, root / "isolated-reader", model_directory)
    reader = reader_config.parent.parent
    reader_policy = reader / "policy.f32.bin"
    shutil.copy2(policy, reader_policy)
    reader_before = v.inventory(reader)
    play = []
    for deal in (0, 1):
        play.append(v.check_independent_play(v.object_receipt(evidence.run(f"resident-native-play-{deal}", (
            executable, "play", "--config", reader_config, "--policy", reader_policy,
            "--seed", "29", "--deal-index", str(deal),
        ), cwd=reader), "native policy independent play"), require_exact=deal == 1))
    v.require_matching(reader_before, v.inventory(reader), "independent reader input bytes")
    faults = []
    with tempfile.TemporaryDirectory(prefix="fault-", dir=root) as work:
        work = Path(work)
        for index, point in enumerate(PUBLICATION_POINTS):
            branch = work / f"kill-{index:02}"
            shutil.copytree(archive_a, branch)
            before = checkpoint_inventory(branch)
            label = f"resident-kill-{point}"
            command = (executable, "resume", "--run", branch, "--additional-epochs", "48")
            def competing_writer():
                evidence.run("resident-competing-writer", (
                    executable, "resume", "--run", branch, "--additional-epochs", "1",
                ), cwd=branch, expected=2)
            receipt = interrupt(evidence, label, command, branch, point,
                                while_locked=competing_writer if index == 0 else None)
            after = checkpoint_inventory(branch)
            expected = 48 if index <= PUBLICATION_POINTS.index("before-pointer-replace") else 96
            recovered = resume(evidence, executable, branch, f"{label}-restore", 0, expected)
            v.require_matching(semantic_boundary(recovered), semantic_boundary(control_passes[expected - 1]),
                               f"{point} recovery")
            v.require_matching(recovered["selected_generation"], a["selected_generation"] if expected == 48
                               else b["selected_generation"], f"{point} selected storage generation")
            v.require_matching(recovered["recovery"]["fallback"], False, f"{point} authoritative pointer")
            done = resume(evidence, executable, branch, f"{label}-continue", 120 - expected, 120)
            v.require_matching(semantic_boundary(done), semantic_boundary(control), f"{point} continuation")
            v.require_matching(semantic_passes(branch, 120), control_passes, f"{point} pass parity")
            faults.append(dict(receipt, before=before, after=after, selected=recovered["selected_generation"],
                               selected_pass=expected, final_digest=done["logical_digest"]))
        # A first failed publication has no prior recovery point. It must refuse.
        first_config, first_run = fixture(source, work / "first-save", model_directory)
        first = interrupt(evidence, "resident-kill-first-save", (
            executable, "resident", "--config", first_config, "--checkpoint", "--until-pass", "48",
        ), first_config.parent.parent, "before-generation-rename")
        evidence.run("resident-first-save-refusal", (
            executable, "resume", "--run", first_run, "--additional-epochs", "0",
        ), cwd=first_run, expected=4)
        faults.append(dict(first, before={"pointer": None, "manifest_sha256": {}},
                           after=checkpoint_inventory(first_run), selected_pass=None))
        first_complete_config, first_complete_run = fixture(source, work / "first-complete", model_directory)
        first_complete = interrupt(evidence, "resident-kill-first-complete", (
            executable, "resident", "--config", first_complete_config, "--checkpoint", "--until-pass", "48",
        ), first_complete_config.parent.parent, "after-generation-rename")
        first_restored = resume(evidence, executable, first_complete_run, "resident-first-complete-restore", 0, 48)
        v.require_matching(semantic_boundary(first_restored), semantic_boundary(a), "first complete orphan restore")
        if not first_restored["recovery"]["fallback"]:
            raise RuntimeError("first completed orphan must report fallback")
        faults.append(dict(first_complete, before={"pointer": None, "manifest_sha256": {}},
                           after=checkpoint_inventory(first_complete_run), selected_pass=48))
        # Interrupt retention of a third generation, where real pruning is eligible.
        third = work / "third-save"
        shutil.copytree(archive_b, third)
        third_before = checkpoint_inventory(third)
        marker = interrupt(evidence, "resident-kill-third-retention", (
            executable, "resume", "--run", third, "--additional-epochs", "24",
        ), third, "after-retention-file-remove")
        third_result = resume(evidence, executable, third, "resident-third-retention-restore", 0, 120)
        v.require_matching(semantic_boundary(third_result), semantic_boundary(control), "interrupted third retention")
        faults.append(dict(marker, before=third_before, after=checkpoint_inventory(third), selected_pass=120))
        # Exercise I/O refusal without manufacturing a real host-wide disk-full event.
        errors = {
            "disk-full": ("before-history-write:disk-full", 4),
            "short-write": ("after-history-header:short-write", 4),
            "denied-rename": ("before-generation-rename:denied-rename", 4),
            "failed-sync": ("before-history-sync:failed-sync", 4),
            "pointer-replace": ("before-pointer-replace", 4),
            "controlled-interruption": ("before-staging-sync:controlled-interruption", 6),
        }
        for label, (point, exit_code) in errors.items():
            branch = work / f"error-{label}"
            shutil.copytree(archive_a, branch)
            injected = os.environ.copy()
            injected["RINNEGAN_CHECKPOINT_ERRORPOINT"] = point
            failure = evidence.run(f"resident-error-{label}", (
                executable, "resume", "--run", branch, "--additional-epochs", "48",
            ), cwd=branch, env=injected, expected=exit_code)
            failure_receipt = v.object_receipt(failure.partition(": ")[2], "publication refusal")
            if exit_code == 6 and failure_receipt["status"] != "interrupted":
                raise RuntimeError("controlled interruption is missing its final status")
            v.require_matching(failure_receipt["last_committed_pass"], 96, "failed save committed boundary")
            v.require_matching(failure_receipt["last_durable_pass"], 48, "failed save durable boundary")
            v.require_matching(failure_receipt["potential_lost_passes"], 48, "failed save lost-work exposure")
            recovered = resume(evidence, executable, branch, f"resident-error-{label}-restore", 0, 48)
            v.require_matching(semantic_boundary(recovered), semantic_boundary(a), "failed publication preserves A")
        floor_config, floor_run = fixture(source, work / "disk-floor", model_directory)
        floor_config.write_text(floor_config.read_text(encoding="utf-8").replace(
            "min_free_gib = 1", "min_free_gib = 1000000"), encoding="utf-8")
        evidence.run("resident-disk-floor-refusal", (
            executable, "resident", "--config", floor_config, "--checkpoint", "--until-pass", "48",
        ), cwd=floor_config.parent.parent, expected=3)
        if completed_generations(floor_run):
            raise RuntimeError("disk floor refusal published a generation")
        for case in ("missing", "truncated", "swapped", "pointer"):
            branch = work / f"corrupt-{case}"
            shutil.copytree(archive_b, branch)
            old, new = completed_generations(branch)
            segment = new / "regrets-0000.bin"
            if case == "missing":
                segment.unlink()
            elif case == "truncated":
                with segment.open("r+b") as stream:
                    stream.truncate(segment.stat().st_size - 1)
            elif case == "swapped":
                shutil.copyfile(old / segment.name, segment)
            else:
                (branch / "checkpoints" / "CURRENT").write_bytes(b"invalid pointer\n")
            expected = 96 if case == "pointer" else 48
            restored = resume(evidence, executable, branch, f"resident-corruption-{case}", 0, expected)
            v.require_matching(semantic_boundary(restored), semantic_boundary(control_passes[expected - 1]),
                               f"{case} candidate fallback")
            if not restored["recovery"]["fallback"]:
                raise RuntimeError(f"{case} fallback did not report selection")
            if case != "pointer":
                v.require_matching(restored["recovery"]["lost_pass_range"], [48, 96],
                                   f"{case} fallback lost-pass range")
        # Corrupt each generation in isolation and require explicit fallback/refusal.
        damaged = work / "damaged"
        shutil.copytree(archive_b, damaged)
        generations = completed_generations(damaged)
        if len(generations) != 2:
            raise RuntimeError("expected A and B fixtures")
        for generation in reversed(generations):
            segment = generation / "regrets-0000.bin"
            with segment.open("r+b") as stream:
                stream.seek(-1, os.SEEK_END)
                byte = stream.read(1)
                stream.seek(-1, os.SEEK_END)
                stream.write(bytes([byte[0] ^ 1]))
            if generation == generations[-1]:
                restored = resume(evidence, executable, damaged, "resident-corruption-fallback", 0, 48)
                v.require_matching(semantic_boundary(restored), semantic_boundary(a), "corruption fallback A")
                v.require_matching(restored["recovery"]["lost_pass_range"], [48, 96], "bitflip lost-pass range")
        unchanged = v.inventory(damaged)
        evidence.run("resident-corruption-refusal", (
            executable, "resume", "--run", damaged, "--additional-epochs", "0",
        ), cwd=damaged, expected=4)
        v.require_matching(unchanged, v.inventory(damaged), "all-candidate failure is read-only")
    result = {
        "platform": platform.platform(), "filesystem": filesystem(root),
        "started_at_utc": started_at,
        "boundaries": {"48": semantic_boundary(a), "96": semantic_boundary(b), "120": semantic_boundary(finish)},
        "pass_reports": control_passes, "policy_export": control_policy, "policy_sha256": v.sha256(policy),
        "independent_play": play, "faults": faults,
        "archive_48": checkpoint_inventory(archive_a), "archive_96": checkpoint_inventory(archive_b),
        "archive_48_inventory": v.inventory(archive_a), "archive_96_inventory": v.inventory(archive_b),
    }
    evidence.write_json("resident-recovery.json", result)
    return result


def compare(windows, linux):
    left, right = [json.loads((directory / "resident-recovery.json").read_text(encoding="utf-8"))
                   for directory in (windows, linux)]
    for field in ("boundaries", "pass_reports", "policy_export", "policy_sha256", "independent_play"):
        v.require_matching(left[field], right[field], f"resident recovery platform {field}")
    for directory, receipt in ((windows, left), (linux, right)):
        for boundary in (48, 96):
            archive = directory / "resident-recovery" / f"boundary-{boundary}"
            v.require_matching(receipt[f"archive_{boundary}_inventory"], v.inventory(archive),
                               "archived native generation bytes")
    v.require_matching(
        [(fault["failpoint"], fault["selected_pass"]) for fault in left["faults"]],
        [(fault["failpoint"], fault["selected_pass"]) for fault in right["faults"]],
        "process interruption selected boundaries",
    )
    return {"boundaries": left["boundaries"], "policy_sha256": left["policy_sha256"],
            "windows_filesystem": left["filesystem"], "linux_filesystem": right["filesystem"]}


def interchange(evidence, executable, peer):
    """Recover a run archived by the other platform, then train it to pass 120."""
    receipt = json.loads((peer / "resident-recovery.json").read_text(encoding="utf-8"))
    archive = peer / "resident-recovery" / "boundary-48"
    v.require_matching(v.inventory(archive), receipt["archive_48_inventory"], "peer checkpoint archive")
    destination = evidence.path / "peer-run"
    shutil.copytree(archive, destination)
    restored = resume(evidence, executable, destination, "peer-zero", 0, 48)
    v.require_matching(semantic_boundary(restored), receipt["boundaries"]["48"], "peer native zero-work restore")
    result = resume(evidence, executable, destination, "peer-continue", 72, 120)
    v.require_matching(semantic_boundary(result), receipt["boundaries"]["120"], "peer checkpoint continuation")
    v.require_matching(semantic_passes(destination, 120), receipt["pass_reports"], "peer pass evidence")
    _, policy = export(evidence, executable, destination, "peer-export")
    v.require_matching(policy, receipt["policy_export"], "peer policy export")
    evidence.write_json("interchange.json", {
        "peer_platform": receipt["platform"], "platform": platform.platform(),
        "peer_archive": receipt["archive_48"], "executable_sha256": v.sha256(executable),
        "boundary": semantic_boundary(result), "policy_sha256": POLICY_SHA256, "passed": True,
    })


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--executable", type=Path, required=True)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--model-directory", type=Path)
    group.add_argument("--peer", type=Path)
    args = parser.parse_args()
    evidence = v.Evidence(args.out.resolve())
    if args.peer:
        interchange(evidence, args.executable.resolve(), args.peer.resolve())
        from frozen_workers import interchange as frozen_interchange
        frozen_interchange(evidence, args.executable.resolve(), args.peer.resolve())
        integer_peer = args.peer.resolve() / "integer-acceptance"
        if integer_peer.is_dir():
            frozen_interchange(v.Evidence(evidence.path / "integer-acceptance"), args.executable.resolve(), integer_peer)
        mixed_peer = args.peer.resolve() / "mixed-precision-acceptance"
        if mixed_peer.is_dir():
            frozen_interchange(v.Evidence(evidence.path / "mixed-precision-acceptance"), args.executable.resolve(), mixed_peer)
    else:
        run_recovery(evidence, v.ROOT, args.executable.resolve(), args.model_directory.resolve())
    evidence.write_json("completed.json", {"mode": "resident-recovery", "passed": True})
