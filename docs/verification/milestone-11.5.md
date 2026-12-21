# Milestone 11.5 — Performance profiling and parallel scalability

## Scope and implementation

Qualified reference: `3ca77e55d3f8c7a96d1fa440a2ad3085a988725a` (`P-11-fix`).
Benchmark the independent 384-pass local12 R1 schedule (seed 17, M-small-v1, 12/12/12 buckets, 64 six-pass chunks), f64 regrets and occupied-only storage. Phase 18 remains accepted.

- Occupied-row canonical iteration builds bounded prefix offsets and compact physical-slot references, sorts each prefix's rows by actor and bucket, and retains the exhaustive reader as an oracle and scratch-constrained fallback.
- Restore validates legal history once per consecutive distinct path and checks each row's exact action ordering, actor, street, bucket, layout and regret bits. Checkpoint publication independently verifies serialized rows and payload words, keeps synchronous publication and reuses a digest only within the same immutable generation.
- W0 uses fresh threads and caches, W1 persistent Rayon threads with fresh cache contents and allocation, W2 persistent threads and reused empty cache allocations, W3 persistent compatible entries. Scoped epoch borrows end before coordinator reduction and atomic commit. Retained stack/cache charges remain in their reservations during persistence.
- Native telemetry preserves the original wall and recovery metrics. Coordinator intervals reconcile separately from aggregate worker and chunk timings. Same-process warmup is excluded from active epoch throughput.

## Historical baseline

The 24 archived repetitions were loaded by `scalability.py` with exact warmup and timed learning-state agreement. The original metric divides 38,400 passes by elapsed time of the timed resume command.

| Workers | Near 1M passes/s | Near 10M passes/s |
|---:|---:|---:|
| 1 | 749 | 374 |
| 8 | 1,219 | 572 |
| 16 | 1,287 | 587 |
| 32 | 1,293 | 596 |

See [Milestone 11](milestone-11.md) for accepted persistence pauses, capacity forecasts and recovery evidence. These archived rates are historical context. Fresh interleaved controls are needed for measured improvement claims.

Common immutable starting pass counts and digests:

| Passes | Logical digest |
|---:|---|
| 1,000,320 | `791ca92bb6dc944765bf3be5d5dc5d211bfaebfff1199ae3df01f9fbc95b572f` |
| 10,000,128 | `6b8d0371d3079ae7508df22d4cd04e4c88b07cc6e958cc330e2fba687cfd7f18` |

Both short modes end at 1,042,560 and 10,042,368 respectively. Sustained durable training starts at 1,000,320 and ends at 1,288,320 after 750 epochs, with the original 250-epoch cadence.

## Initial restore profiling

The fresh 10M read-only preflight restored the same accepted digest under both builds. Qualified command wall time was 39.59 s and optimized wall time was 21.11 s (46.7% lower for this single preflight). Candidate restore time included 4.12 s for canonical traversal/hashing and 4.98 s for 1,022,159 validated legality replays. The interleaved experiments determine the repeatable performance improvement.

Incremental depth-first replay was evaluated against this remaining measured cost. Even eliminating the entire measured legality stage would save at most 4.98 s from that restore. Current `PublicState` transitions clone a snapshot containing a dynamically allocated public-event history and board. Retaining full states at every ancestor would accumulate nested history copies with depth; a genuinely bounded incremental implementation would require replay-specific reversible or shared-history state and validation of every branch transition. The shared-history candidate retains complete legality verification and avoids that larger gameplay-state change. Incremental DFS remains a possible separate experiment.

## Isolated persistence experiments

Three interleaved repetitions per variant, at 16 workers with the other persistence stages in baseline mode. Rates are restart-inclusive passes/s from a common checkpoint.

| Variant | 1M median (range) | 1M gain | 10M median (range) | 10M gain |
|---|---:|---:|---:|---:|
| Instrumented baseline | 1,334 (1,326–1,336) | — | 600 (598–602) | — |
| Occupied-row canonical traversal | 1,572 (1,571–1,572) | 17.8% | 693 (687–696) | 15.5% |
| Shared legality replay | 1,456 (1,451–1,457) | 9.1% | 752 (749–753) | 25.4% |
| Checkpoint persistence | 1,771 (1,734–1,774) | 32.8% | 710 (709–715) | 18.4% |

All 24 observations matched the exact archived timed and warmup endpoints. Each candidate's range exceeds the baseline range at both boundaries. The combined candidate enables all three changes.

## Initial independent worker sweep

Three same-process repetitions per cell at the 10M source, with baseline persistence stages held fixed and the default cache budget. Rates are active committed passes/s.

| Variant | 16 workers median (range) | 32 workers median (range) |
|---|---:|---:|
| W0 fresh threads, fresh caches | 10,100 (8,623–10,356) | 13,745 (13,692–13,803) |
| W1 persistent threads, fresh caches | 10,368 (8,572–10,405) | 13,538 (13,494–13,741) |
| W2 persistent threads, reset cache contents | 10,565 (10,471–10,570) | 14,315 (13,820–14,391) |
| W3 persistent threads, compatible cache entries | 10,488 (10,386–10,526) | 13,879 (13,718–14,289) |

All 24 endpoints matched. With W0, doubling from 16 to 32 workers increased median active throughput by 36.1%, despite the much smaller historical restart-inclusive gain. W2 has the highest initial median at both counts. W2/W3 ranges overlap; competitive profiles require further repetitions and a paired check of the selected cache/worker combination. Commit history rewording took place during the second worker repetition, without changing source trees or benchmark binaries.

## Reproduction

Build the exact qualified revision in a separate checkout with the pinned Rust toolchain. Build a telemetry-enabled baseline and optimized CLI in release mode using the same locked dependency and build flags. The harness selects exhaustive canonical traversal, per-row legality replay, baseline persistence and W0 for its instrumented baseline. This preserves identical timing boundaries for both algorithms. Its additional qualified-build control measures the original executable independently.

```sh
cargo build --release --locked -p rinnegan-cli
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
python -B scripts/verification/test_scalability.py
python -B scripts/verification/scalability.py --out target/verification/m11-5-scaling \
  --qualified-baseline <qualified-executable> --baseline <instrumented-baseline-executable> \
  --optimized <candidate-executable> --one-million <archived-1m-run> \
  --ten-million <archived-10m-run> --model-directory <verified-local12-model> \
  --historical-receipts <milestone-11-production-receipts>
```

The harness keeps source inventories, executable hashes, historical receipts, per-command state/command logs, every measured observation and selection decisions. It copies source runs into disk-floor-checked temporary directories and verifies source inventories again after each group. A qualified Windows job enforces the 48 GiB environment limit and existing 40 GiB internal ledger. On interruption, a new output directory with `--continue-from <previous-evidence>` retains successful same-configuration observations and raw attempt receipts.

Native platform and Docker commands follow [the existing verification harness](../../scripts/verification/README.md).

## Qualification status

The candidate runtime source revision embedded in native and Docker builds is `15b478009223ae39eec67a2fdf966ea19e03d3b1`; after the requested message-only interactive rebase, its identical source tree is at `de39b7c98d2bfc98e50e5db3a3a632213dad48b0`. The instrumented baseline embeds `4191991c1d085df987c751649d2e5eec77587314` (identical tree at `d65895dae8c6ff93b1275fc508180be8e87435a5`) and uses baseline algorithm switches. The unmodified reference is `3ca77e5`. The running measurements and executable hashes were preserved during history rewording; every rewritten commit tree matched its original.

| Verification gate | Status | Evidence under `target/verification/` |
|---|---|---|
| Workspace tests, locked strict Clippy and formatting | Pass | `m11-5-windows-final`, `m11-5-linux` |
| Native Windows with local12 artifact verification | Pass | `m11-5-windows-final/completed.json` |
| Pinned Linux native verification | Pass | `m11-5-linux/completed.json` |
| CPU Docker, read-only and constrained capacity refusal | Pass | `m11-5-docker/completed.json` |
| Native Windows and Linux recovery matrices | Pass | Both native `resident-recovery.json` receipts |
| Windows restores Linux R0/R1 and Linux restores Windows R0/R1 | Pass | `m11-5-windows-peer`, `m11-5-linux-peer` |
| Cross-platform comparison | Pass | `m11-5-platform-parity/platform-parity.json` |
| `timing_boundaries` | Pass | Python timing-reconciliation test and CLI native timing/parity test |
| `canonical_scan_parity` | Pass | Store unit tests, including malformed index and bounded fallback |
| `replay_validation_parity` | Pass | Trainer resident recovery tests, exact digest and invalid shared-history actor/menu rejection |
| `pool_epoch_isolation` | Pass | Phase 17 tests for persistent workers, reverse delivery, stale results, cancellation and panic retry |
| `cache_lifetime_parity` | Pass | Phase 10 and Phase 17 cache tests, artifact identity, eviction and disabled cache |
| `durable_scaling_parity` (mature) | Incomplete, host admission refused | `m11-5-scaling-retry` |

The first fresh baseline restore was refused by the existing host admission guard while Docker was running. The platform gates completed first and Docker was stopped before the sequential mature benchmark. A subsequent preflight detected incompatible zero-work CLI override arguments, which were removed and covered by a harness test. Both failed preflight receipts are preserved. The first 58 successful observations are preserved in `target/verification/m11-5-scaling-final`: nine overhead controls, 24 persistence-isolation observations, 24 initial worker observations and one disabled-cache observation. All match the required learning states. At the completed worker-sweep boundary, the harness was continued to apply tested close-result repetitions and paired worker/cache combination selection. Subsequent host admission refusals are retained in `m11-5-scaling-continued`, `m11-5-scaling-resumed` and `m11-5-scaling-retry`. The final bounded sequence of ten unchanged-copy attempts stopped at a pre-dispatch refusal. Its physical allocation headroom after the 3 GiB availability guard was 42,794,446,848 bytes against the required 42,949,672,960-byte internal ledger. No checkpoint was published by the refused command.

The remaining worker rechecks, cache sweep, combination check, 96-observation primary matrix, sustained run matrix and mature policy parity are therefore incomplete. Resume with the same executable and archive arguments above, a new output directory, and `--continue-from target/verification/m11-5-scaling-retry` when certified host headroom is available. The verified source inventories, executable hashes and successful observations will be reused. The existing resource limits remain in force.

| Target | Status |
|---|---|
| 10M persistence duration reduction ≥25% | Unmeasured in combined primary matrix |
| 10M restart-inclusive throughput improvement ≥15% | Unmeasured in combined primary matrix |
| 16/32-worker active throughput improvement ≥10% | Unmeasured in combined primary matrix |
| Zero learning-state mismatches in the final matrix | 0 mismatches in 58 completed observations; final matrix incomplete |
| Instrumentation overhead ≤2% | Met (−0.04% median command-time difference with detailed profiling enabled; three interleaved repetitions) |

Phase 19 integer-regret changes are deferred.
