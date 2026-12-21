# Milestone 11 local verification receipts

Run these commands from the workspace root with Python 3.11 or newer and Rustup. Native verification works on Windows and Linux.

```sh
python scripts/verification/verify.py native --local12 --out target/verification/milestone-09-windows
python scripts/verification/verify.py native --out target/verification/milestone-09-linux
python scripts/verification/verify.py docker --out target/verification/milestone-09-docker
```

Run native verification with `--local12` on a host admitted for the 2 GiB local12 card stage. Its two complete local12 artifact builds can be expensive. Full-profile admission still requires the 48 GiB environment reservation and is recorded separately in the card receipts. The other native host can run the standard micro verification. Final platform comparison requires both native micro receipts and the complete local12 artifact evidence from at least one host.

Docker verification needs a running Linux-container engine. Both builder and runtime use immutable linux/amd64 base image digests. The CLI runs without root privileges, with a read-only root filesystem and a writable output bind mount. The micro doctor run uses a 2 GiB environment limit without extra swap. The same container must refuse local12 with exit 3 and a HOST_LIMIT diagnostic, including when its fixture is copied to the writable output mount. Neither run may create a run directory.

Use a new receipt directory for each attempt. Use `--revision` or set the optional `RINNEGAN_BUILD_REVISION` environment variable to a committed source revision to embed in each binary. The local harness records both this optional revision and a digest of its workspace inputs.

Native verification captures toolchain details, the target-specific dependency tree and license metadata, the workspace input digest, integration test listings and uncaptured results, two clean locked release builds with pre/post lockfile checks, version output and a micro manifest. It also runs the exact workspace test gate with a deliberately failing assertion in a disposable copy, requires Cargo exit 101 and the named assertion failure, restores the original file and requires a passing rerun. The checkout is never modified by the probe.

The two platform artifacts contain `dependency-tree.log` for direct comparison. The shared lockfile can contain dependencies gated to a particular operating system. Cargo selects the dependencies appropriate to each reported host triple. Differences such as Windows-only system bindings and Linux-only native platform dependencies are legitimate when their target conditions explain them. The identical lock digest documents that this selection did not modify the workspace dependency resolution.

Native acceptance requires the exact named Phase 02–05 tests, the updated visibility and seeded showdown suites, historical and schema-2 replay checks, and four complete-hand tests. The exact category census is always run. The harness writes deterministic card, stream, observation, rank and census evidence to `chance-vectors.json`. The new `game-vectors.json` captures the historical walk, betting descriptors, settlement ledgers, complete public trace, observations, all-in runout and seeded legal/branch replay evidence. Both native and Docker modes record the schema-3 micro manifest host-independent identity (including its frozen menu digest) to `manifest-identity.json`; host capacity observations remain in their original receipts.

The native harness discovers the three exact named tests in each CFR phase. It runs Phase 06 in release mode first, checks the equilibrium and convergence tests and requires all 100,000 ordered compact iteration digests. Phase 07 then runs in release mode, covering exhaustive external-sampling expectation, zero reach and double weighting. Both phases write `cfr-vectors.json` with numerical and discrete evidence. Their test evidence directory contains `phase06-iterations.jsonl`, `phase07-traces.json` and `phase07-r0.json`, with SHA-256 receipts in `cfr-evidence-sha256.json`. The latter two files preserve complete sampling enumerations, comparison tables and seeded R0 replay details. Rust tests still work without this output directory.

Native abstraction checks run Phase 08 before Phase 09. They require `half_pot`, `jam_alias`, `cap`, `class_census`, `suit_orbit`, `hidden_swap` and the `decision_replay` integration demonstration in the listed test suites. Their deterministic markers produce `abstraction-vectors.json`, retaining exact menu definitions, normalization data and ordered actions, the preflop census, canonical observation corpus, negative controls and public replay traces. Both platforms must produce identical parsed JSON evidence, including list order and the menu definition digests.

A second disposable-copy probe changes the sampled advantage calculation to multiply by opponent reach again. It requires the targeted `double_weight` test to fail with its expected diagnostic and Cargo exit 101, restores the exact source bytes, then requires the test to pass. The original workspace failure/restoration probe is retained. Two further disposable-copy probes change the rational increment from half-up to truncating and incorrectly treat the turn and river as interchangeable. Each requires Cargo exit 101 and the targeted decision replay or suit-orbit assertion to fail, restores the exact source bytes and requires its test to pass. Docker continues to verify the existing CPU-only CLI admission and refusal behavior.

Native Phase 10 acceptance discovers and runs the three named release tests. The harness builds the micro artifact twice in independent receipt directories and reloads each through the CLI in a fresh process. The optional local12 run repeats the same checks for the full local12 corpus. It archives the manifest and immutable component bytes under `card-artifacts/`, checks their SHA-256 receipts and compares their verified model identities and held-out reports. The independent corruption probe modifies a fitted center in a disposable copy while leaving the manifest unchanged, requires verification to fail with the component integrity diagnostic, restores the exact bytes and verifies the restored artifact.

Phase 11 follows Phase 10 and runs the three named release tests. On the host containing the design reference, pass `--restricted-reference PATH` to archive the independent Node output and check the two reference counts and 50-bucket GiB displays. The production size command captures both real menus with a deterministic 10,000-node cap, 120-second time cap and 16 MiB memo cap per menu. Reports retain completion status, partial counts, frontier, limits, and capacity estimates. A node-limited report provides reproducible partial evidence; a time-limited report records the actual incomplete result. A partial count cannot establish dense or sparse fit. A disposable suffix undercount probe requires the tiny-tree equality gate to detect counting a shared suffix only once, then restores the source and reruns the gate.

Phase 12 and Phase 13 follow Phase 11. The native harness requires all six named tests and runs true CLI processes for uninterrupted 120 passes, 48 passes, a zero-work restore, then 72 additional passes. It compares the ordered deterministic pass reports at every boundary, initial six public traces, final checkpoint bytes, policy bytes, exact logical state, counters and the next deal. It archives the unchanged boundary-48 run before resuming. The harness also flips a finite regret bit and confirms refusal, restoration and an unchanged failed-run inventory. Identical policy export is idempotent and an attempted export over a checkpoint must refuse without changing any run files. Both final run directories are moved to an evidence archive before independent play starts from a separate fixture with only configuration, rules, model and policy. The fixture must remain byte-identical across two fixed independent deals. One exercises postflop betting and the other a learned nonuniform exact row. Platform comparison revalidates the archived files and every pass report. Full local12 training is outside this micro fixture.

For focused training and round-trip tests, run the phases in order:

```sh
cargo test --locked -p rinnegan-trainer --test phase_12 -- --list
cargo test --release --locked -p rinnegan-trainer --test phase_12 -- --nocapture
cargo test --locked -p rinnegan-trainer --test phase_13 -- --list
cargo test --release --locked -p rinnegan-trainer --test phase_13 -- --nocapture
```

Phase 14 and Phase 15 follow the serial micro regression. The native harness requires the six new named store scenarios, then runs the live trainer resident-parity test. It verifies the recreated Milestone 7 boundary-48 and final checkpoint/policy bytes against the accepted hashes, and independently imports the exact boundary-48 checkpoint into a new resident store. The resident and reference walkers each read their own committed regrets and generate their own updates. Their expanded logical and current-policy digests must match across 120 commits and across Windows/Linux.

Standalone resident commands run in separate processes, with no comparison map in their training path. The endpoint parity runs explicitly expand only after training. The `--measure-only` runs omit that expansion to capture standalone working-set observations, including a separate legacy checkpoint restore measurement and its temporary overlap. Every run reports per-category reservations, allocated/live data, transient preparation and restore charges, and shard occupancy/probe metrics. A one-slot payload capacity probe must fail with exit 3 and preserve all fixture inputs. The prior 48 GiB full-profile admission gate and constrained Docker refusal remain unchanged.

```sh
cargo test --locked -p rinnegan-store --test phase_14 -- --list
cargo test --release --locked -p rinnegan-store --test phase_14 -- --nocapture
cargo test --locked -p rinnegan-store --test phase_15 -- --list
cargo test --release --locked -p rinnegan-store --test phase_15 -- --nocapture
cargo test --release --locked -p rinnegan-trainer --test resident_parity -- --nocapture
```

Phase 16 follows Phase 15. The native harness requires the three named store tests and the live trainer recovery suite. It compares all 120 native pass states and action trace digests with the accepted serial oracle. A split native run publishes at passes 48, 96 and 120, restoring in fresh processes at both intermediate boundaries. The zero-work checkpoints must leave the entire run file inventory unchanged. The control and restarted exports must match the accepted f32 policy bytes and independent hand simulation.

`resident_recovery.py` supervises external process termination at the announced publication boundaries in disposable run copies, checks the selected generation, and continues each recovery to pass 120. It records pointer bytes, manifest hashes, failpoint, exit status, selected pass and continuation digest. It also exercises failed publication, corrupted generations, a first-save refusal and an interrupted third-generation cleanup. Timings and platform/volume/filesystem observations remain separate from deterministic pass and policy comparisons. Native process high-water marks and category charges are checked against 128 MiB and the eight 8 MiB reservations. The Docker CPU run now also performs the native two-restart demonstration with read-only application inputs, no network and the existing 48 GiB full-profile refusal.

```sh
cargo test --locked -p rinnegan-store --test phase_16 -- --list
cargo test --release --locked -p rinnegan-store --test phase_16 -- --nocapture
cargo test --release --locked -p rinnegan-trainer --test resident_recovery -- --nocapture
cargo build --release --locked -p rinnegan-cli
python scripts/verification/resident_recovery.py --out target/verification/resident-recovery-focused --executable target/release/rinnegan --model-directory <verified-micro-artifact-directory>
```

For cross-platform read qualification, make each platform's native receipt directory accessible on the other host. Run the following on Windows with the Linux receipt and then on Linux with the Windows receipt. Use the executable archived under `native-executable/` in that host's native receipt so its revision and toolchain match the acceptance run. The copied peer generation is verified read-only at pass 48 before continuation to 120 and exact policy export.

```sh
python scripts/verification/resident_recovery.py --out target/verification/milestone-09-peer --executable target/release/rinnegan --peer <other-platform-native-receipt>
```

On Windows use `target/release/rinnegan.exe`. Retain both interchange receipts alongside the native and Docker evidence.

Raw command receipts retain machine-specific timings and sampled OS process working-set high-water marks for card commands at 100 ms intervals. The local12 experiment requires an observed peak at most 2 GiB. Sampling can miss an increase at process exit, so the model's allocation reservation remains a separate bound. Phase 10 assignments and Phase 11 named test markers use deterministic JSON evidence, while cache latency markers and production sizing elapsed time remain separate.

After collecting completed Windows, Linux and Docker receipts, compare them locally (substitute the actual directories):

```sh
python scripts/verification/verify.py compare --windows <windows-receipts> --linux <linux-receipts> --docker <docker-receipts> --windows-peer <windows-peer-receipts> --linux-peer <linux-peer-receipts> --shared-conversion <shared-conversion-receipts> --out <new-parity-directory>
```

The comparison requires the same source revision, workspace digest and lock digest, the expected Windows/Linux target triples, matching deterministic test data and matching resolved micro chance, menu and experiment identity in all three environments. Native CFR comparison checks discrete identities, action and row order, seed and pass indices, and replay choices exactly. Finite chip-valued results in the CFR summaries and sampling files use an absolute tolerance of 1e-10. Normalized probabilities, reach and trace mass compare within 1e-12 and must preserve zero-probability support exactly. Accumulated average denominators use a relative tolerance of 1e-12 (or the absolute 1e-10 floor), preserving zero denominators exactly. All scripted traces and R0 replay choices are compared, including their draw indices, optional exact 53-bit draws, node IDs and ordering. It checks each platform's compact iteration records for count and order and verifies their archived hashes independently because a digest of floating-point bits may vary across platforms. The result is `platform-parity.json`.

For CFR-only focused runs, set the optional `CFR_EVIDENCE_DIR` to an existing writable directory to retain evidence. Run Phase 06 before Phase 07:

```sh
cargo test --locked -p rinnegan-cfr --test phase_06 -- --list
cargo test --release --locked -p rinnegan-cfr --test phase_06 -- --nocapture
cargo test --locked -p rinnegan-cfr --test phase_07 -- --list
cargo test --release --locked -p rinnegan-cfr --test phase_07 -- --nocapture
```

For focused abstraction runs, use the following commands in order:

```sh
cargo test --locked -p rinnegan-abstraction --test phase_08 -- --list
cargo test --locked -p rinnegan-abstraction --test phase_08 -- --nocapture
cargo test --locked -p rinnegan-abstraction --test phase_09 -- --list
cargo test --locked -p rinnegan-abstraction --test phase_09 -- --nocapture
cargo test --locked -p rinnegan-abstraction --test decision_replay -- --list
cargo test --locked -p rinnegan-abstraction --test decision_replay -- --nocapture
```

For focused artifact and sizing acceptance runs, run the phases in order:

```sh
cargo test --locked -p rinnegan-abstraction --test phase_10 -- --list
cargo test --release --locked -p rinnegan-abstraction --test phase_10 -- --nocapture
cargo test --locked -p rinnegan-cli --test phase_11 -- --list
cargo test --release --locked -p rinnegan-cli --test phase_11 -- --nocapture
```

Phase 17 adds three named trainer scenarios: `chunk_order`, `worker_abort` and `epoch_freshness`. The native harness runs an uninterrupted R1 control and separate fresh-process runs using 1, 8, 16 and 32 configured workers. Each split run publishes at passes 96, 192 and 288, verifies zero-work recovery and compares exact state and policy bytes. The 16-worker run resumes once with 32 workers. A subprocess is killed after the first result of epoch 2, and the original checkpoint inventory and retry outcome are verified. The native receipt archives both intermediate checkpoints for peer recovery.

The Docker gate runs the R1 restart sequence alongside the existing R0 recovery and full-profile refusal. Peer verification restores both R1 archives in addition to the earlier R0 archive. Platform comparison requires the deterministic R1 boundaries and policy bytes to match across pinned Windows, Linux and Docker, while recording execution diagnostics separately. If a floating-point difference occurs, retain the first differing event and reduction level before accepting any revised numeric rule.

```sh
cargo test --locked -p rinnegan-trainer --test phase_17 -- --list
cargo test --release --locked -p rinnegan-trainer --test phase_17 -- --nocapture
python -B scripts/verification/frozen_workers.py --out target/verification/frozen-focused --executable target/release/rinnegan --model-directory <verified-micro-artifact-directory>
```

Phase 18 extends the native regression harness with `pilot_receipt`, `slope_stop`, `cycle_growth`, and the lossless action-layout comparison. The CPU Docker runtime also refuses the certified local12 pilot in its 2 GiB enclosure. These fast gates and their platform comparisons are separate from production qualification.

Phase 19 adds integer arithmetic and lifecycle markers, native/Docker scheduler parity, integer publication retry and checkpoint interchange. Diagnostic conversion binds the source manifest digest, so converting two independently published native manifests produces two diagnostic identities. Verify exact conversion parity from one immutable Windows R1 boundary-96 archive shared with Linux.

```sh
python -B scripts/verification/shared_conversion.py --source <windows-receipts>/frozen-workers/boundary-96 --out <shared-conversion-receipts>
```

On Windows use its archived native executable with the source archive and the generated `config/windows.toml`. Redirect `regret-convert --source <windows-receipts>/frozen-workers/boundary-96 --config <shared-conversion-receipts>/config/windows.toml` to `windows.json` in the shared directory. Redirect `resume --run <shared-conversion-receipts>/runs/diagnostic-windows --additional-epochs 0` to `windows-zero.json`. On Linux use its archived native executable against the same source, generated `config/linux.toml`, and run `runs/diagnostic-linux`, retaining `linux.json` and `linux-zero.json` in the shared directory. Pass the directory to `verify.py compare --shared-conversion`.

Run the restartable production qualification with `integer_regrets.py` using the pinned baseline, candidate and immutable mature inputs described in [Milestone 12](../../docs/verification/milestone-12.md). It retains successful observations and expected numeric and admission refusals. The held-out and mature performance stages require the frozen preceding gates.

On a target host with the verified local12 artifact, run:

```sh
cargo build --release --locked -p rinnegan-cli
python -B scripts/verification/local12_qualification.py --out target/verification/local12-qualification --executable target/release/rinnegan --model-directory <verified-local12-artifact-directory>
```

On Windows use `rinnegan.exe`. The launcher assigns the workload to an enforced 48 GiB Windows Job Object before allowing it to execute, and records the verified job limit and peak commit. On Linux launch inside an independently administered 48 GiB cgroup; the trainer verifies the effective enclosing limits and records available measurements. The launcher leaves the host's runtime configuration intact. The certified profile requires the 40 GiB internal ledger, 3 GiB availability guard, and 50 GiB free disk floor.

The qualification starts with ten exact local12 epochs across wide, compact and occupied-only action representations. It then runs three measured layout repeats, bounded discovery and the independent 384-pass diagnostic worker cohort. Pass `--diagnostic` to stop there; those receipts are explicitly noncertified. The default continues to the 100,032-pass pilot, its five checkpoint events and exact zero-work/isolated continuation. Each longer segment is subject to independent growth forecasting with a 20% margin. The 384-pass benchmark has its own common checkpoints and uses three warmup/timed repeats at each admitted mature boundary. R1 learning state is compared at identical schedules and pass ranges.

A retained capacity refusal allows a new measured assessment from the actual durable generation. Use the same binary and snapshot; request the original whole-epoch target. The harness verifies a fresh read-only restore, runs only forecast-admitted measurement spans of at most 100 epochs (four regular observation intervals), then requests a new forecast. Refusal receipts remain intact, and no existing snapshot is edited.

```sh
python -B scripts/verification/local12_qualification.py --out target/verification/local12-reassessment --executable target/release/rinnegan --model-directory <verified-local12-artifact-directory> --reassess-run <existing-run> --target 10000032 --checkpoint-every-epochs 925
```

Add `--benchmark-cohort` for a 384-pass common-checkpoint reassessment. A production target qualifies only after the actual forecast-admitted boundary and exact zero-work restore pass. When the measured pause budget permits, align the save interval with the 25-epoch observation cadence to avoid short, high-variance growth samples.

Long native or production runs should be launched with a process supervisor that preserves their logs and allows runs to finish beyond interactive command timeouts. `qualification.json` records each completed stage and any capacity refusal. `phase18_accepted` is true only after the actual certified pilot, both required extensions and both production benchmark cohorts pass.

A successful regression attempt writes `completed.json` only after all checks pass. Each command retains its actual output, UTC start time, monotonic elapsed time and expected/actual exit status. Preserve failed receipts alongside successful attempts.
