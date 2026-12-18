# Milestone 3 local verification receipts

Run these commands from the workspace root with Python 3.11 or newer and Rustup. Native verification works on Windows and Linux.

```sh
python scripts/verification/verify.py native --out target/verification/milestone-03-native
python scripts/verification/verify.py docker --out target/verification/milestone-03-docker
```

Docker verification needs a running Linux-container engine. Both builder and runtime use immutable linux/amd64 base image digests. The CLI runs without root privileges, with a read-only root filesystem and a writable output bind mount. The micro doctor run uses a 2 GiB environment limit without extra swap. The same container must refuse local12 with exit 3 and a HOST_LIMIT diagnostic, including when its fixture is copied to the writable output mount. Neither run may create a run directory.

Use a new receipt directory for each attempt. Set the optional `RINNEGAN_BUILD_REVISION` environment variable to a committed source revision to embed in each binary. The local harness records both this optional revision and a digest of its workspace inputs.

Native verification captures toolchain details, the target-specific dependency tree and license metadata, the workspace input digest, integration test listings and uncaptured results, two clean locked release builds with pre/post lockfile checks, version output and a micro manifest. It also runs the exact workspace test gate with a deliberately failing assertion in a disposable copy, requires Cargo exit 101 and the named assertion failure, restores the original file and requires a passing rerun. The checkout is never modified by the probe.

The two platform artifacts contain `dependency-tree.log` for direct comparison. The shared lockfile can contain dependencies gated to a particular operating system. Cargo selects the dependencies appropriate to each reported host triple. Differences such as Windows-only system bindings and Linux-only native platform dependencies are legitimate when their target conditions explain them. The identical lock digest documents that this selection did not modify the workspace dependency resolution.

Native acceptance requires the exact named Phase 02–05 tests, the updated visibility and seeded showdown suites, historical and schema-2 replay checks, and four complete-hand tests. The exact category census is always run. The harness writes deterministic card, stream, observation, rank and census evidence to `chance-vectors.json`. The new `game-vectors.json` captures the historical walk, betting descriptors, settlement ledgers, complete public trace, observations, all-in runout and seeded legal/branch replay evidence. Both native and Docker modes record the schema-2 micro manifest host-independent identity to `manifest-identity.json`; host capacity observations remain in their original receipts.

After collecting completed Windows, Linux and Docker receipts, compare them locally (substitute the actual directories):

```sh
python scripts/verification/verify.py compare --windows target/verification/milestone-03-windows --linux target/verification/milestone-03-linux --docker target/verification/milestone-03-docker --out target/verification/milestone-03-parity
```

The comparison requires the same workspace and lock digests, the expected Windows/Linux target triples, matching deterministic test data and matching resolved micro chance/experiment identity in all three environments. The result is `platform-parity.json`.

A successful attempt writes `completed.json` only after all checks pass. Each command retains its actual output, UTC start time, monotonic elapsed time and expected/actual exit status. Preserve failed receipts alongside successful attempts.
