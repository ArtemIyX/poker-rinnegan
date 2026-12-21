"""Fresh-process Phase 20 micro acceptance."""
import argparse
import json
import os
from pathlib import Path
import shutil

import verify as v

RUN_ID = "micro-r1-average-seed17"
FIELDS = ("next_pass", "logical_digest", "seat_passes", "counters", "rows", "slots", "next_deal")
IDS = {"preflop-only": "pf-sampled-v1", "postflop-only": "snapshot-v1", "combined": "combined-v1"}


def fixture(root, model, cadence=1):
    config = root / "configs" / "micro-r1-average.toml"
    content = (v.ROOT / "configs" / config.name).read_text(encoding="utf-8")
    content = content.replace("checkpoint_every_epochs = 1", f"checkpoint_every_epochs = {cadence}")
    if config.exists():
        v.require_matching(config.read_text(encoding="utf-8"), content, "reused fixture config")
    else:
        v.setup_micro_fixture(v.ROOT, root, model)
        config.write_text(content, encoding="utf-8")
    return config, root / "runs" / RUN_ID


def checkpoint_digests(run):
    with (run / "events.jsonl").open(encoding="utf-8") as events:
        return {event["next_pass"]: event["logical_digest"] for line in events
                if (event := json.loads(line)).get("event") == "checkpoint"}


def mode_args(mode, first=96, count=3):
    return () if mode is None else (
        "--average-mode", mode, "--average-first-pass", str(first),
        "--average-interval", "96", "--average-count", str(count),
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--executable", type=Path, required=True)
    parser.add_argument("--model-directory", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--continue-existing", action="store_true")
    args = parser.parse_args()
    exe, model, root = (value.resolve() for value in (args.executable, args.model_directory, args.output))
    prior_roots = [root]
    inputs = {"executable_sha256": v.sha256(exe), "model_inventory": v.inventory(model)}
    if args.continue_existing:
        prior_roots.extend(sorted(root.glob("continuation-*")))
        v.require_matching(json.loads((root / "inputs.json").read_text(encoding="utf-8")),
                           inputs, "continuation inputs")
        evidence = v.Evidence(root / f"continuation-{len(prior_roots)}")
    else:
        evidence = v.Evidence(root)
        (root / "inputs.json").write_text(json.dumps(inputs, indent=2) + "\n", encoding="utf-8")

    def invoke(label, *command, expected=0, env=None):
        for previous in prior_roots:
            receipt = previous / f"{label}.json"
            if receipt.exists():
                recorded = json.loads(receipt.read_text(encoding="utf-8"))
                v.require_matching(recorded["argv"], [str(value) for value in (exe, *command)], "reused command")
                v.require_matching(recorded["exit"], expected, "reused exit")
                output = (previous / f"{label}.log").read_text(encoding="utf-8")
                return v.object_receipt(output, label) if expected == 0 else None
        output = evidence.run(label, (exe, *command), cwd=root, expected=expected,
                              env=env, sample_memory=True)
        return v.object_receipt(output, label) if expected == 0 else None

    def start(label, config, mode, boundary=288):
        return invoke(label, "resident", "--checkpoint", "--config", config, "--until-pass",
                      str(boundary), *mode_args(mode))

    def resume(label, run, epochs, expected=0, env=None, extra=()):
        return invoke(label, "resume", "--run", run, "--additional-epochs", str(epochs),
                      *extra, expected=expected, env=env)

    def export(label, run, policy="current-v1"):
        path = root / f"{label}.bin"
        invoke(label, "export", "--run", run, "--policy", policy, "--output", path)
        return path, v.sha256(path)

    def equal_state(left, right):
        for field in FIELDS:
            v.require_matching(left[field], right[field], f"learning state {field}")

    def check_window(receipt, samples):
        window = receipt["averaging_window"]
        v.require_matching(window["completed"], samples, "completed sample count")
        expected = 96 * (samples + 1) if samples < 3 else None
        v.require_matching(window["next_due"], expected, "next due boundary")

    def verify_zero(label, run, previous):
        before = v.inventory(run)
        restored = resume(label, run, 0)
        equal_state(previous, restored)
        v.require_matching(previous["averaging_window"], restored["averaging_window"], "restored window")
        v.require_matching(before, v.inventory(run), "zero-work run inventory")
        if restored["checkpoint_published"]:
            raise RuntimeError("zero-work resume published")

    states, current, averaged = {}, {}, {}
    for mode in (None, "combined", "postflop-only", "preflop-only"):
        label = mode or "disabled"
        config, run = fixture(root / label, model)
        states[label] = start(f"{label}-train", config, mode)
        current[label] = export(f"{label}-current", run)[1]
        if mode is not None:
            check_window(states[label], 3)
            equal_state(states["disabled"], states[label])
            v.require_matching(current["disabled"], current[label], "current-v1 policy")
            averaged[mode] = export(f"{label}-average", run, IDS[mode])
    combined_run = root / "combined" / "runs" / RUN_ID
    control_boundaries = checkpoint_digests(root / "disabled" / "runs" / RUN_ID)
    v.require_matching(sorted(control_boundaries), [96, 192, 288], "control sample boundaries")
    for mode in IDS:
        v.require_matching(checkpoint_digests(root / mode / "runs" / RUN_ID),
                           control_boundaries, f"{mode} intermediate learning state")
    for mode in ("preflop-only", "postflop-only"):
        v.require_matching(averaged[mode][1],
                           export(f"combined-as-{mode}", combined_run, IDS[mode])[1],
                           f"independent {mode} rows and provenance")

    config, run = fixture(root / "restarted", model)
    first = start("restart-96", config, "combined", 96)
    check_window(first, 1)
    verify_zero("zero-96", run, first)
    injected = os.environ.copy()
    injected["RINNEGAN_CHECKPOINT_ERRORPOINT"] = "before-manifest-write"
    resume("failed-192", run, 1, expected=4, env=injected)
    verify_zero("rollback-96", run, first)
    second = resume("retry-192", run, 1)
    check_window(second, 2)
    verify_zero("zero-192", run, second)
    final = resume("restart-288", run, 1)
    check_window(final, 3)
    equal_state(states["combined"], final)
    v.require_matching(states["combined"]["averaging_window"], final["averaging_window"],
                       "exact uninterrupted window")
    v.require_matching(averaged["combined"][1],
                       export("restarted-average", run, "combined-v1")[1], "resumed policy bytes")

    config, shifted = fixture(root / "shifted-cadence", model)
    start("shifted-start-96", config, "combined", 96)
    shifted_state = resume("shifted-resume", shifted, 2, extra=("--checkpoint-every-epochs", "3"))
    equal_state(states["combined"], shifted_state)
    v.require_matching(averaged["combined"][1],
                       export("shifted-average", shifted, "combined-v1")[1], "shifted save cadence")
    check_window(shifted_state, 3)
    v.require_matching(checkpoint_digests(run), control_boundaries, "restarted intermediate learning state")
    v.require_matching(checkpoint_digests(shifted), {p: control_boundaries[p] for p in (96, 288)},
                       "shifted common learning boundaries")

    config, legacy = fixture(root / "legacy", model)
    initial = start("legacy-96", config, None, 96)
    initial_failure = os.environ.copy()
    initial_failure["RINNEGAN_CHECKPOINT_ERRORPOINT"] = "before-average-blob-sync"
    resume("legacy-failed-first-sample", legacy, 2, expected=4, env=initial_failure,
           extra=mode_args("postflop-only", 192, 2))
    opened = resume("legacy-window-durable", legacy, 0)
    equal_state(initial, opened)
    v.require_matching(opened["averaging_window"]["completed"], 0, "window opening was durable")
    v.require_matching(opened["averaging_window"]["next_due"], 192, "pending first sample")
    continued = resume("legacy-new-window", legacy, 2)
    equal_state(states["disabled"], continued)
    window = continued["averaging_window"]
    v.require_matching(window["window"]["start"], initial["next_pass"], "late window start")
    v.require_matching(window["completed"], 2, "late sample count")
    if not window["parent_digest"]:
        raise RuntimeError("late window parent missing")
    verify_zero("legacy-zero", legacy, continued)

    isolated_config, _ = fixture(root / "isolated", model)
    isolated_policy = root / "isolated" / "policy.bin"
    shutil.copy2(averaged["combined"][0], isolated_policy)
    play = invoke("isolated-play", "play", "--config", isolated_config, "--policy", isolated_policy,
                  "--seed", "29", "--deal-index", "0")
    v.require_matching(play["street_policy_ids"], ["pf-sampled-v1"] + ["snapshot-v1"] * 3, "street policy IDs")
    v.require_matching(sum(play["final_stacks"]), 60_000, "chip conservation")
    v.require_matching(sum(play["utilities"]), 0, "zero-sum utilities")
    result = {
        "status": "ok", "learning_digest": final["logical_digest"], "current_sha256": current["disabled"],
        "averaged_sha256": {mode: digest for mode, (_, digest) in averaged.items()},
        "window": final["averaging_window"], "play": play,
    }
    (root / "summary.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
