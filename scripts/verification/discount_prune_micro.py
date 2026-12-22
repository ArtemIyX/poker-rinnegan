"""Untimed Milestone 14 micro diagnostic against exact platform checkpoints."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import re
import shutil
import subprocess

from discount_prune import diagnostic_revisits, validate_pruning
import verify as v


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--platform", type=Path, required=True)
    parser.add_argument("--executable", type=Path, required=True)
    args = parser.parse_args()
    root, platform, executable = args.out.resolve(), args.platform.resolve(), args.executable.resolve()
    evidence = v.Evidence(root)
    source_fixture = platform / "r3-windows-source"
    source = source_fixture / "runs/micro-r3-96-seed17"
    expected = json.loads((platform / "summary.json").read_text())["stages"]["r3"]
    inventory = v.inventory(source)

    def invoke(label, *command):
        command = [str(executable), *map(str, command)]
        result = subprocess.run(command, cwd=root, stdout=subprocess.PIPE,
                                stderr=subprocess.STDOUT, check=False)
        (root / f"{label}.log").write_bytes(result.stdout)
        evidence.write_json(f"{label}.command.json", {"argv": command, "exit": result.returncode})
        if result.returncode != 0:
            raise RuntimeError(f"{label} exited {result.returncode}: {result.stdout.decode(errors='replace')}")
        value = json.loads(result.stdout)
        evidence.write_json(f"{label}.state.json", value)
        return value

    summary = {"executable_sha256": v.sha256(executable), "status": "incomplete"}
    try:
        diagnostic = root / "r3-diagnostic"
        shutil.copytree(source, diagnostic)
        state = invoke("r3-diagnostic", "resume", "--run", diagnostic, "--additional-epochs", 2,
                       "--choice-trace-bytes", 4 << 20, "--numeric-trace-bytes", 4 << 20)
        v.require_matching(state["next_pass"], 288, "micro diagnostic boundary")
        v.require_matching(state["logical_digest"], expected["boundaries"]["288"],
                           "untimed diagnostic learning parity")
        pruning = validate_pruning(state, warmup_epochs=1, interval_epochs=2)
        policy = root / "r3-diagnostic-current.bin"
        exported = invoke("r3-diagnostic-export", "export", "--run", diagnostic,
                          "--output", policy, "--semantic-digest")
        v.require_matching(v.sha256(policy), expected["policy_sha256"],
                           "micro diagnostic current policy")
        revisits = diagnostic_revisits(diagnostic, 288, forced_epoch=3)
        if not revisits["traced_full_passes"]:
            raise RuntimeError("no diagnostic full-pass coverage")
        summary["r3_diagnostic"] = dict(pruning=pruning, revisits=revisits,
                                        logical_digest=state["logical_digest"],
                                        policy_sha256=v.sha256(policy),
                                        full_opportunity_gaps=exported["full_opportunity_gaps_post_warmup"],
                                        category_peak=state["peak_category_charge"],
                                        process_peak_bytes=state["os_process_peak_bytes"])

        control = root / "r1-control"
        shutil.copytree(source_fixture / "configs", control / "configs")
        shutil.copytree(source_fixture / "data", control / "data")
        config = control / "configs/micro-r1-96.toml"
        content = config.read_text(encoding="utf-8").replace("micro-r3-96-seed17", "micro-r1-96-seed17")
        content = content.replace('variant = "R3"', 'variant = "R1"').replace("pruning = true", "pruning = false")
        content = re.sub(r"(?m)^prune_[^\n]*\n", "", content)
        config.write_text(content, encoding="utf-8")
        state = invoke("r1-control", "resident", "--config", config, "--checkpoint", "--until-pass", 288)
        v.require_matching(state["next_pass"], 288, "R1 micro control boundary")
        summary["r1_control"] = dict(logical_digest=state["logical_digest"], rows=state["rows"],
                                     category_peak=state["peak_category_charge"],
                                     process_peak_bytes=state["os_process_peak_bytes"])
        summary["status"] = "ok"
    finally:
        v.require_matching(v.inventory(source), inventory, "immutable platform source")
        evidence.write_json("summary.json", summary)


if __name__ == "__main__":
    main()
