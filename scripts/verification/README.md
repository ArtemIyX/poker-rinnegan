# Milestone 1 build receipts

Run these commands from the workspace root with Python 3.11 or newer and Rustup. Native verification works on Windows and Linux.

```sh
python scripts/verification/verify.py native --out target/verification/native
python scripts/verification/verify.py docker --out target/verification/docker
```

Docker verification needs a running Linux-container engine. Both builder and runtime use immutable linux/amd64 base image digests. The CLI runs without root privileges, with a read-only root filesystem and a writable output bind mount. The micro doctor run uses a 2 GiB environment limit without extra swap. The same container must refuse local12 with exit 3 and a HOST_LIMIT diagnostic, including when its fixture is copied to the writable output mount. Neither run may create a run directory.

Use a new receipt directory for each attempt. Set the optional `RINNEGAN_BUILD_REVISION` environment variable to a committed source revision to embed in each binary. The local harness records both this optional revision and a digest of its workspace inputs.

Native verification captures toolchain details, the target-specific dependency tree and license metadata, the workspace input digest, integration test listings and uncaptured results, two clean locked release builds with pre/post lockfile checks, version output and a micro manifest. It also runs the exact workspace test gate with a deliberately failing assertion in a disposable copy, requires Cargo exit 101 and the named assertion failure, restores the original file and requires a passing rerun. The checkout is never modified by the probe.

The two platform artifacts contain `dependency-tree.log` for direct comparison. The shared lockfile can contain dependencies gated to a particular operating system. Cargo selects the dependencies appropriate to each reported host triple. Differences such as Windows-only system bindings and Linux-only native platform dependencies are legitimate when their target conditions explain them. The identical lock digest documents that this selection did not modify the workspace dependency resolution.

A successful attempt writes `completed.json` only after all checks pass. Each command retains its actual output, UTC start time, monotonic elapsed time and expected/actual exit status. Preserve failed receipts alongside successful attempts.
