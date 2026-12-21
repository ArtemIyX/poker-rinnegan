"""Prepare portable diagnostic configs for shared-source native conversion parity."""
from pathlib import Path
import argparse
import re
import shutil
import tomllib

import verify as v


def prepare(source, destination):
    before = v.inventory(source)
    pointer = (source / "checkpoints/CURRENT").read_text(encoding="utf-8").splitlines()
    if len(pointer) != 3 or not re.fullmatch(r"[a-f0-9]{64}", pointer[2]):
        raise RuntimeError("invalid source checkpoint pointer")
    digest = pointer[2]
    snapshot = (source / "config/micro-r0.toml").read_text(encoding="utf-8")
    config = tomllib.loads(snapshot)
    training = config["training"]
    if (training["regret"] != "f64" or training["variant"] != "R1"
            or training["epoch_passes"] != 96):
        raise RuntimeError("shared conversion requires the micro f64 R1 source")
    destination.mkdir(parents=True, exist_ok=False)
    for name in ("config", "cards"):
        shutil.copytree(source / name, destination / name)
    for platform in ("windows", "linux"):
        for format_name in ("i32", "f32"):
            label = platform if format_name == "i32" else f"{platform}-f32"
            numeric = ('regret = "i32"\nunits_per_chip = 16\nrounding = "ties-even"\n'
                       'quantizer = "epoch-sum-v1"' if format_name == "i32" else 'regret = "f32"')
            resolved = snapshot
            for pattern, replacement in (
                (r'(?m)^run_id = "[^"]+"$', f'run_id = "diagnostic-{label}"'),
                (r'(?m)^run_root = "[^"]+"$', 'run_root = "../runs"'),
                (r'(?m)^regret = "f64"$', numeric + f'\ndiagnostic_source = "{digest}"'),
            ):
                resolved, count = re.subn(pattern, replacement, resolved)
                if count != 1:
                    raise RuntimeError("unexpected source snapshot serialization")
            (destination / "config" / f"{label}.toml").write_text(resolved, encoding="utf-8")
    v.require_matching(v.inventory(source), before, "immutable shared conversion source")
    print(f"Shared source manifest {digest}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    prepare(args.source.resolve(), args.out.resolve())
