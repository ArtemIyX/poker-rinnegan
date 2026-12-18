"""Milestone 1 native build/test and CPU Docker receipts (Python 3.11+)."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import stat
import subprocess
import tempfile
import time


ROOT = Path(__file__).resolve().parents[2]
TEST_COMMAND = ("cargo", "test", "--workspace", "--locked")
FAILURE_TEST = "ci_deliberate_failure_probe"
FAILURE_ASSERTION = (
    '\n#[test]\nfn ci_deliberate_failure_probe() {\n'
    '    assert!(false, "CI deliberate failure probe");\n}\n'
)


def sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


class Evidence:
    def __init__(self, path):
        self.path = path
        path.mkdir(parents=True, exist_ok=False)

    def run(self, name, args, cwd=ROOT, env=None, expected=0):
        args = [str(arg) for arg in args]
        print(f"{name}: {shlex.join(args)}", flush=True)
        started_at = datetime.now(timezone.utc).isoformat()
        started = time.monotonic()
        result = subprocess.run(
            args, cwd=cwd, env=env, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, check=False,
        )
        elapsed_seconds = time.monotonic() - started
        output = result.stdout.decode("utf-8", errors="replace")
        (self.path / f"{name}.log").write_bytes(result.stdout)
        record = {
            "argv": args,
            "cwd": str(cwd),
            "started_at_utc": started_at,
            "elapsed_seconds": elapsed_seconds,
            "exit": result.returncode,
            "expected_exit": expected,
        }
        (self.path / f"{name}.json").write_text(
            json.dumps(record, indent=2) + "\n", encoding="utf-8"
        )
        if result.returncode != expected:
            print(output[-8000:])
            raise RuntimeError(f"{name}: expected exit {expected}, got {result.returncode}")
        return output

    def write_json(self, name, value):
        (self.path / name).write_text(
            json.dumps(value, indent=2) + "\n", encoding="utf-8"
        )


def source_digest(root):
    paths = [root / name for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml")]
    for directory in ("crates", "configs"):
        paths.extend(
            path for path in (root / directory).rglob("*")
            if path.is_file()
            and not {"target", ".git", "__pycache__"}.intersection(path.relative_to(root).parts)
        )
    digest = hashlib.sha256()
    for path in sorted(paths, key=lambda path: path.relative_to(root).as_posix()):
        name = path.relative_to(root).as_posix().encode("utf-8")
        contents = path.read_bytes()
        digest.update(len(name).to_bytes(8, "little"))
        digest.update(name)
        digest.update(len(contents).to_bytes(8, "little"))
        digest.update(contents)
    return digest.hexdigest()


def write_source_receipt(evidence):
    evidence.write_json("source.json", {
        "source_revision": os.environ.get("RINNEGAN_BUILD_REVISION"),
        "lockfile_sha256": sha256(ROOT / "Cargo.lock"),
        "workspace_sha256": source_digest(ROOT),
        "verification_script_sha256": sha256(Path(__file__)),
    })


def copy_workspace(destination):
    for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
        shutil.copy2(ROOT / name, destination / name)
    for name in ("crates", "configs"):
        shutil.copytree(
            ROOT / name, destination / name,
            ignore=shutil.ignore_patterns("target", ".git", "__pycache__"),
        )


def check_listing(output, required):
    names = set(re.findall(r"^([^\r\n]+): test\s*$", output, re.MULTILINE))
    if not names or not required.issubset(names):
        raise RuntimeError(f"acceptance tests missing: {sorted(required - names)}")


def native(evidence):
    source_lock = sha256(ROOT / "Cargo.lock")
    write_source_receipt(evidence)
    original_source = source_digest(ROOT)
    for name, args in (
        ("rustc", ("rustc", "-Vv")),
        ("cargo", ("cargo", "-V")),
    ):
        result = evidence.run(name, args)
        if name == "rustc":
            host = re.search(r"^host: (\S+)", result, re.MULTILINE)
            if not host:
                raise RuntimeError("rustc did not report a host target")
            target = host.group(1)

    with tempfile.TemporaryDirectory(prefix="rinnegan-verify-") as work:
        work = Path(work)
        source = work / "source"
        source.mkdir()
        copy_workspace(source)
        if source_digest(source) != original_source:
            raise RuntimeError("copied workspace differs from verification source")
        env = os.environ.copy()
        env["CARGO_TARGET_DIR"] = str(work / "tests")
        for name, args in (
            ("format", ("cargo", "fmt", "--all", "--", "--check")),
            ("clippy", ("cargo", "clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings")),
        ):
            evidence.run(name, args, cwd=source, env=env)
        phases = (
            ("phase_00", "rinnegan-cli", {"build_receipt", "bad_command", "clean_build"}),
            ("phase_01", "rinnegan-cli", {"budget_sum", "bad_budget", "semantic_hash"}),
            ("walk", "rinnegan-game", {"walk"}),
        )
        for name, package, required in phases:
            args = ("cargo", "test", "--locked", "-p", package, "--test", name)
            listing = evidence.run(f"{name}-list", (*args, "--", "--list"), cwd=source, env=env)
            check_listing(listing, required)
            evidence.run(name, (*args, "--", "--nocapture"), cwd=source, env=env)
        evidence.run("workspace-tests", TEST_COMMAND, cwd=source, env=env)
        evidence.run("dependency-tree", (
            "cargo", "tree", "--locked", "-p", "rinnegan-cli",
            "--target", target, "--edges", "normal,build,dev"
        ), cwd=source, env=env)

        metadata = evidence.run("dependency-metadata", (
            "cargo", "metadata", "--locked", "--format-version", "1",
            "--filter-platform", target
        ), cwd=source, env=env)
        metadata_json = json.loads(next(
            line for line in metadata.splitlines() if line.startswith("{")
        ))
        evidence.write_json("dependency-licenses.json", sorted(
            [{"package": package["name"], "version": package["version"], "license": package["license"]}
             for package in metadata_json["packages"] if package["source"]],
            key=lambda package: (package["package"], package["version"])
        ))

        builds = []
        for attempt in (1, 2):
            release_env = env.copy()
            release_env["CARGO_TARGET_DIR"] = str(work / f"clean-release-{attempt}")
            before = sha256(source / "Cargo.lock")
            evidence.run(f"release-{attempt}", (
                "cargo", "build", "--release", "--locked", "-p", "rinnegan-cli"
            ), cwd=source, env=release_env)
            after = sha256(source / "Cargo.lock")
            if before != source_lock or after != source_lock:
                raise RuntimeError("Cargo.lock changed during release build")
            executable = Path(release_env["CARGO_TARGET_DIR"]) / "release" / (
                "rinnegan.exe" if os.name == "nt" else "rinnegan"
            )
            version = evidence.run(f"release-{attempt}-version", (executable, "doctor", "--version"), cwd=source)
            builds.append({"lock_before": before, "lock_after": after, "version": version.strip()})
        if builds[0]["version"] != builds[1]["version"]:
            raise RuntimeError("release builds reported different identities")
        evidence.write_json("clean-build.json", {"target": target, "builds": builds})
        evidence.run("micro-manifest", (
            executable, "doctor", "--config", source / "configs" / "micro.toml"
        ), cwd=source)

        test_source = source / "crates" / "cli" / "tests" / "phase_00.rs"
        original = test_source.read_bytes()
        try:
            test_source.write_bytes(original + FAILURE_ASSERTION.encode("utf-8"))
            failed = evidence.run(
                "deliberate-failure", TEST_COMMAND, cwd=source, env=env, expected=101
            )
            if f"{FAILURE_TEST} ... FAILED" not in failed or "CI deliberate failure probe" not in failed:
                raise RuntimeError("test gate failed for an unexpected reason")
        finally:
            test_source.write_bytes(original)
        restored = evidence.run("restored-passing", TEST_COMMAND, cwd=source, env=env)
        if FAILURE_TEST in restored:
            raise RuntimeError("deliberate test remained in the restored suite")
        if sha256(source / "Cargo.lock") != source_lock or sha256(ROOT / "Cargo.lock") != source_lock:
            raise RuntimeError("Cargo.lock changed during verification")
        if source_digest(source) != original_source or source_digest(ROOT) != original_source:
            raise RuntimeError("workspace changed during verification")


def docker(evidence):
    write_source_receipt(evidence)
    original_source = source_digest(ROOT)
    evidence.run("docker-version", ("docker", "version"))
    image = "rinnegan:milestone-01"
    args = ["docker", "build", "--platform=linux/amd64", "--tag", image]
    revision = os.environ.get("RINNEGAN_BUILD_REVISION")
    if revision:
        args += ["--build-arg", f"RINNEGAN_BUILD_REVISION={revision}"]
    evidence.run("docker-build", (*args, ROOT))
    evidence.run("docker-image", ("docker", "image", "inspect", image))
    mounted = evidence.path / "mounted-output"
    mounted.mkdir()
    if os.name == "posix":
        mounted.chmod(stat.S_IRWXU | stat.S_IRWXG | stat.S_IRWXO)
    script = (
        'set -eu; test "$(id -u)" -ne 0; test ! -w .; '
        'id > /output/user.txt; pwd > /output/cwd.txt; '
        'rinnegan doctor --version > /output/version-readonly.json; '
        'cd /output; rinnegan doctor --version > version-output.json; '
        'cmp version-readonly.json version-output.json; '
        'rinnegan doctor --config /app/configs/micro.toml > micro-manifest.json; '
        'if rinnegan doctor --config /app/configs/local12.toml > local12-stdout.log 2> local12-stderr.log; '
        'then status=0; else status=$?; fi; '
        'printf "%s\\n" "$status" > local12-exit.txt; test "$status" -eq 3; '
        'grep -q HOST_LIMIT local12-stderr.log; test ! -e /app/runs; '
        'mkdir -p probe; cp -R /app/configs probe/configs; '
        'if rinnegan doctor --config probe/configs/local12.toml > local12-writable-stdout.log '
        '2> local12-writable-stderr.log; then status=0; else status=$?; fi; '
        'printf "%s\\n" "$status" > local12-writable-exit.txt; test "$status" -eq 3; '
        'grep -q HOST_LIMIT local12-writable-stderr.log; test ! -e probe/runs'
    )
    evidence.run("docker-run", (
        "docker", "run", "--rm", "--platform=linux/amd64", "--memory=2g", "--memory-swap=2g",
        "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges",
        "--mount", f"type=bind,source={mounted},target=/output",
        "--entrypoint", "/bin/sh", image, "-c", script,
    ))
    if (mounted / "version-readonly.json").read_bytes() != (mounted / "version-output.json").read_bytes():
        raise RuntimeError("Docker CLI version changed across working directories")
    json.loads((mounted / "micro-manifest.json").read_text(encoding="utf-8"))
    if source_digest(ROOT) != original_source:
        raise RuntimeError("workspace changed during Docker verification")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("native", "docker"))
    parser.add_argument("--out", type=Path, required=True, help="new directory for receipts")
    args = parser.parse_args()
    evidence = Evidence(args.out.resolve())
    (native if args.mode == "native" else docker)(evidence)
    evidence.write_json("completed.json", {"mode": args.mode, "passed": True})


if __name__ == "__main__":
    main()
