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

## Cache sweep and combined selection

After available host memory recovered to about 47.7 GiB, qualification resumed from the 58 retained observations. The additional close-result worker repetitions preserved all learning states. W2's 16-worker median was 10,570 passes/s across five repetitions and W3's was 10,526. The W2 worker candidate advanced to the paired comparison.

The W3 cache sweep measured three interleaved repetitions at 10M and 16 workers.

| Aggregate cache budget | Median active passes/s | Range |
|---|---:|---:|
| Disabled | 3,447 | 3,435–3,488 |
| 32 MiB | 10,648 | 10,624–10,679 |
| 128 MiB | 10,664 | 10,629–10,685 |
| 512 MiB | 10,612 | 10,609–10,662 |
| 1,024 MiB | 10,625 | 10,611–10,643 |
| Existing default (16 MiB granted) | 10,544 | 10,287–10,575 |

The top two measured budgets (128 and 32 MiB) and the smallest competitive budget (16 MiB, the existing aggregate grant at 16 workers) were rechecked with fixed aggregate budgets at all worker counts and both occupancies. All 72 observations passed.

| Starting occupancy | Workers | 16 MiB | 32 MiB | 128 MiB |
|---|---:|---:|---:|---:|
| 1M | 1 | 1,684 | 1,685 | 1,686 |
| 1M | 8 | 11,186 | 11,195 | 11,239 |
| 1M | 16 | 17,728 | 17,739 | 17,690 |
| 1M | 32 | 23,238 | 23,225 | 23,040 |
| 10M | 1 | 928 | 969 | 970 |
| 10M | 8 | 6,452 | 6,507 | 6,519 |
| 10M | 16 | 10,562 | 10,651 | 10,528 |
| 10M | 32 | 14,551 | 14,478 | 14,462 |

The 16 MiB aggregate budget is within 2% of the best rechecked 10M 16-worker median. At a single mature worker it loses about 4% to 32 MiB, which is an important distinction if choosing a W3 cache for serial operation.

The combined comparison evaluated W2 with the existing default per-worker cache against W3 with the fixed selected aggregate budget at both 16 and 32 workers. W3's median ratios relative to W2 were 1.0008 and 1.0096, respectively (geometric mean gain 0.52%). The gain was below the 2% selection margin. The primary candidate therefore enables all three persistence improvements and W2 with the original 1 MiB per-worker cache grant. W0–W3 remain selectable. This choice is recorded in `selected-candidate.json`.

## Primary benchmark

All 96 primary observations completed with exact archived logical digests, seat counters, opponent RNG vectors and next-deal vectors. Each table reports three interleaved repetitions per build, with the median and measured range in passes/s. Speedup and parallel efficiency are computed relative to the same build, occupancy and mode's one-worker median.

### Near 1M

| Mode | Workers | Baseline median (range) | Optimized median (range) | Gain | Speedup B/O | Efficiency B/O |
|---|---:|---:|---:|---:|---:|---:|
| Restart | 1 | 764 (762–772) | 1,082 (1,072–1,084) | 41.6% | 1.00/1.00 | 100/100% |
| Restart | 8 | 1,273 (1,187–1,282) | 2,369 (2,246–2,425) | 86.1% | 1.67/2.19 | 20.8/27.4% |
| Restart | 16 | 1,333 (1,257–1,335) | 2,658 (2,508–2,661) | 99.4% | 1.74/2.46 | 10.9/15.3% |
| Restart | 32 | 1,351 (1,309–1,357) | 2,743 (2,620–2,750) | 103.1% | 1.77/2.54 | 5.5/7.9% |
| Active | 1 | 1,653 (1,614–1,658) | 1,660 (1,591–1,661) | 0.4% | 1.00/1.00 | 100/100% |
| Active | 8 | 11,099 (8,479–11,111) | 11,171 (8,751–11,209) | 0.6% | 6.71/6.73 | 83.9/84.1% |
| Active | 16 | 17,103 (14,450–17,171) | 17,334 (14,617–17,645) | 1.4% | 10.35/10.44 | 64.7/65.3% |
| Active | 32 | 21,089 (19,888–21,171) | 22,701 (21,239–22,874) | 7.6% | 12.76/13.67 | 39.9/42.7% |

### Near 10M

| Mode | Workers | Baseline median (range) | Optimized median (range) | Gain | Speedup B/O | Efficiency B/O |
|---|---:|---:|---:|---:|---:|---:|
| Restart | 1 | 382 (367–383) | 568 (549–568) | 48.7% | 1.00/1.00 | 100/100% |
| Restart | 8 | 580 (543–584) | 1,168 (1,037–1,169) | 101.4% | 1.52/2.06 | 19.0/25.7% |
| Restart | 16 | 601 (565–602) | 1,254 (1,178–1,258) | 108.6% | 1.57/2.21 | 9.8/13.8% |
| Restart | 32 | 610 (578–614) | 1,263 (1,230–1,287) | 107.0% | 1.60/2.22 | 5.0/6.9% |
| Active | 1 | 945 (893–946) | 946 (918–946) | 0.2% | 1.00/1.00 | 100/100% |
| Active | 8 | 6,470 (4,921–6,473) | 6,489 (4,961–6,518) | 0.3% | 6.85/6.86 | 85.6/85.7% |
| Active | 16 | 10,299 (8,503–10,339) | 10,593 (8,496–10,649) | 2.9% | 10.90/11.20 | 68.1/70.0% |
| Active | 32 | 13,652 (13,280–13,693) | 13,725 (13,717–14,410) | 0.5% | 14.45/14.51 | 45.2/45.3% |

Near 10M, combined persistence duration (startup, admission, restore, logical digest, synchronous save and final physical report) fell as follows.

| Workers | Baseline seconds | Optimized seconds | Reduction |
|---:|---:|---:|---:|
| 1 | 59.46 | 26.72 | 55.1% |
| 8 | 59.98 | 26.69 | 55.5% |
| 16 | 59.88 | 26.73 | 55.4% |
| 32 | 59.86 | 27.30 | 54.4% |

The 10M persistence reduction and restart-inclusive improvement targets are met for every worker count. Active improvement at 16/32 workers is below the 10% target. No cell shows a median regression. The baseline's active gain from 16 to 32 at 10M was 32.6%, whereas restart-inclusive gain was 1.5%; the optimized equivalents were 29.6% and 0.8%. This quantifies the effect of persistence on the previous end-to-end scaling plateau. The result supports 16 workers for short 10M resume jobs when considering its near-identical restart rate and lower worker/cache reservations. Sustained operations are evaluated separately.

### Representative 10M/16 timing decomposition

Median of three restart-inclusive primary repetitions. Coordinator intervals are disjoint within each invocation. Nested restore and save timings below explain their parent intervals; independently calculated medians can differ slightly from the sum of components.

| Coordinator stage | Baseline seconds | Optimized seconds |
|---|---:|---:|
| Startup and admission | 0.014 | 0.013 |
| Restore | 33.548 | 15.564 |
| Other pre-training setup | 0.010 | 0.010 |
| Active epochs | 3.718 | 3.625 |
| Final logical digest | 8.292 | 3.592 |
| Checkpoint publication | 13.130 | 7.610 |
| Other timed work | 0.166 | 0.169 |
| Executor teardown | <0.001 | 0.001 |
| Final report | 4.961 | <0.001 |
| Native invocation | 63.775 | 30.527 |

Restore canonical traversal/hashing fell from 8.908 to 3.868 s and legality replay from 17.624 to 4.827 s, with replay calls falling from 4,720,999 to 1,022,300. Checkpoint segment encoding took 6.254 versus 6.038 s, OS segment writes 0.099 versus 0.106 s, segment synchronization 0.140 versus 0.127 s, and independent checkpoint verification 6.271 versus 0.987 s. Offset ordering took 0.319 versus 0.321 s; the mature checkpoints used the bounded sort and required zero offset windows under either build. The windowed fallback remains covered by store tests. Parent verification and retention remain timed and executed. The optimized final report reuses the physical digest from the independently verified immutable publication.

The epoch dispatch wall time was 3.372 versus 3.272 s. Deterministic reduction was 0.052 versus 0.055 s, preparation 0.269 versus 0.267 s, and atomic commit 0.008 versus 0.009 s. Aggregate worker traversal was 46.361 versus 45.793 worker-seconds, and assignment was 33.470 versus 33.110 worker-seconds. These totals overlap across threads. Worker starts and cache allocations dropped from 1,600 each to 16 each over the 100 timed epochs; aggregate initialization fell from 0.384 to 0.106 worker-seconds. Median queue-blocked time rounded to zero. The active loop consequently has limited thread-start overhead left to remove.

The optimized restore and segment encoding dominate remaining durable latency. The detailed benchmark receipts retain aggregate chunk-duration maxima, cache/deal hits, misses, queue activity, category charges and nested phase durations. Native live-run capacity samples stream bounded per-chunk timings; the disposable benchmark copies were removed after their observations, so their individual raw epoch streams were not archived separately.

## Sustained durable qualification

All 24 sustained observations (three interleaved repetitions at four counts with two builds) trained exactly 288,000 additional passes in 750 epochs, with the original 250-epoch cadence. The starting generation was 12 and ending generation 16, reflecting three scheduled saves and the final durable publication. Every run reached pass 1,288,320 with logical digest `f8d2d62dc20ff76efc09080dc3c5c2c6aad0436b82f02f0775686b6aa874c9a5`, zero lost passes, and matching counters and RNG vectors.

| Workers | Baseline median passes/s (range) | Optimized median passes/s (range) | Gain | Baseline/optimized command seconds |
|---:|---:|---:|---:|---:|
| 1 | 1,176 (1,159–1,177) | 1,362 (1,345–1,366) | 15.9% | 244.92/211.40 |
| 8 | 3,165 (3,162–3,174) | 5,010 (4,984–5,019) | 58.3% | 90.99/57.49 |
| 16 | 3,533 (3,525–3,538) | 6,036 (5,830–6,074) | 70.8% | 81.51/47.72 |
| 32 | 3,689 (3,606–3,696) | 6,606 (6,591–6,620) | 79.1% | 78.06/43.60 |

32 workers meet the selection rule of choosing the smallest count within 3% of the best sustained median. The 16-worker median is 8.6% below the best; the ranges do not overlap. For sustained local12 operation use `--workers 32 --worker-variant w2` with the original checkpoint cadence and cache setting. The separate short-restart measurement favors 16 workers at 10M.

## Measurement host and executable provenance

Windows 11 build 26300, AMD Ryzen 9 9950X3D (16 physical cores, 32 logical processors), pinned native Rust release builds. The host snapshot at continuation recorded 2% CPU load, reported 4.3 GHz clock, and 849,036,165,120 bytes free disk. Affinity and hardware counters were unavailable to the harness. Active rates varied in the second primary repetition, which is retained in the ranges rather than discarded. Hardware bandwidth and clock bottleneck attribution remains unmeasured.

| Executable | SHA-256 |
|---|---|
| Qualified reference | `722b4b06e31580093c530b35de8ad84260cf3dd518508f1b54a5581b9a7702a9` |
| Instrumented baseline | `00f2e73575f8d0c990797965e01e642f862784bffd872d0b6e8be7a547da4b80` |
| Optimized candidate | `009357cc9ef9fb33663638ed81178f5ea5e8e5c9dc983fa41da1e35ad32c19bf` |

The completion driver is bound to the executable hashes, preserved source inventories, archived learning identities and settings in `target/verification/m11-5-scaling-completion/scalability-inputs.json`.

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

The source archive on the qualification host is under `Documents/poker-rinnegan/CorePlan/Verification/Evidence/Milestone-11-2026-12-20/attempt-2/production`. Its 1M run is `benchmark-boundary-1000320`, its 10M run is `production-benchmark/runs/local12-benchmark-seed17`, and the verified model is `target/verification/p11-production-final/production-benchmark/data/cards/local12` in the workspace. The archive production directory also contains the 24 historical receipt pairs.

The harness keeps source inventories, executable hashes, historical receipts, per-command state/command logs, every measured observation and selection decisions. It copies source runs into disk-floor-checked temporary directories and verifies source inventories again after each group. A qualified Windows job enforces the 48 GiB environment limit and existing 40 GiB internal ledger. On interruption, a new output directory with `--continue-from <previous-evidence>` retains successful same-configuration observations and raw attempt receipts.

Native platform and Docker commands follow [the existing verification harness](../../scripts/verification/README.md).

## Mature policy parity and resource qualification

All 24 mature parity observations compare the baseline, the selected candidate, and W0–W3 under each short timing mode at the two occupancies. Independent zero-work restores preserved the durable state and file inventory; exported policy SHA-256 values were independently recalculated from every retained binary during the final audit.

| Starting occupancy | Timed endpoint | Matching policy exports | SHA-256 |
|---|---:|---:|---|
| 1M | 1,042,560 | 12 | `4cc58d96d7de6c5db345eddf1e9697484dd1486508b8de177155907e242e9af5` |
| 10M | 10,042,368 | 12 | `f93602bb11d8dc5d08df56bea61ed8d30d7734aa137642a2d50c05f68d9125c9` |

The audit verified 309 successful observations, 454 successful capped commands, all required primary cells and repetition counts, both immutable checkpoint inventories and all 24 policy files. The final state of every observation had zero missing, duplicate or dropped updates and zero lost passes.

| Resource observation | All experiments | Selected candidate |
|---|---:|---:|
| Peak environment/job charge | 4.032 GiB | 3.078 GiB |
| Peak OS process working set | 3.369 GiB | 2.417 GiB |
| Maximum combined ledger category charge | 4.101 GiB | — |
| Retained assignment cache at checkpoint | 1,024 MiB | 32 MiB |
| Retained worker stacks at checkpoint | 64 MiB | 64 MiB |
| Minimum available host memory during commands | 41.206 GiB | — |
| Minimum remaining disk forecast headroom | 734.295 GiB | — |

Maximum category charges over the successful observations were 1,025.02 MiB cards, 1,376.50 MiB history, 1,046.90 MiB index, 605.94 MiB payload, 213.09 MiB workers, 36.07 MiB merge, 2.25 MiB other and zero average. Each category maximum was recorded independently. The 1 GiB cache sweep includes retained cache and stack memory during publication; the selected W2 candidate's smaller cache retains the same accounting. All successful commands stayed within the certified enforced 48 GiB job cap and 40 GiB internal ledger. Forecasts admitted every successful observation with the existing 20% growth constraint and disk floor. The earlier failed physical-admission attempts remain in the audit trail.

Evidence is under `target/verification/m11-5-scaling-completion`: the driver exited zero, `observations.json` contains all 309 successful observations, `summary.json` and `targets.json` contain statistics and target decisions, `selected-candidate.json` records the combination, and `completion-audit.py` / `completion-audit.json` independently check receipt integrity, exact learning states, primary coverage, policy bytes, source inventories, resource caps and platform completion.

## Qualification status

The candidate runtime source revision embedded in native and Docker builds is `15b478009223ae39eec67a2fdf966ea19e03d3b1`; after the requested message-only interactive rebase, its identical source tree is at `de39b7c98d2bfc98e50e5db3a3a632213dad48b0`. The instrumented baseline embeds `4191991c1d085df987c751649d2e5eec77587314` (identical tree at `d65895dae8c6ff93b1275fc508180be8e87435a5`) and uses baseline algorithm switches. The unmodified reference is `3ca77e5`. The running measurements and executable hashes were preserved during history rewording; every rewritten commit tree matched its original.

| Verification gate | Status | Evidence under `target/verification/` |
|---|---|---|
| Workspace tests (153 tests), locked strict Clippy and formatting | Pass | `m11-5-windows-final`, `m11-5-linux`, final checkout `m11-5-scaling-completion/final-workspace-tests.log` |
| Native Windows with local12 artifact verification | Pass | `m11-5-windows-final/completed.json` |
| Pinned Linux native verification | Pass | `m11-5-linux/completed.json` |
| CPU Docker, read-only and constrained capacity refusal | Pass | `m11-5-docker/completed.json` |
| Native Windows and Linux recovery matrices (43 cases each) | Pass | Both native `resident-recovery.json` receipts and `completion-audit.json` |
| Windows restores Linux R0/R1 and Linux restores Windows R0/R1 | Pass | `m11-5-windows-peer`, `m11-5-linux-peer` |
| Cross-platform comparison | Pass | `m11-5-platform-parity/platform-parity.json` |
| `timing_boundaries` | Pass | Seven Python harness tests and CLI native timing/parity test |
| `canonical_scan_parity` | Pass | Store unit tests, including malformed index and bounded fallback |
| `replay_validation_parity` | Pass | Trainer resident recovery tests, exact digest and invalid shared-history actor/menu rejection |
| `pool_epoch_isolation` | Pass | Phase 17 tests for persistent workers, reverse delivery, stale results, cancellation and panic retry |
| `cache_lifetime_parity` | Pass | Phase 10 and Phase 17 cache tests, artifact identity, eviction and disabled cache |
| `durable_scaling_parity` (mature) | Pass | `m11-5-scaling-completion/completion-audit.json`, 24 matching policy exports |

The first fresh baseline restore was refused by the existing host admission guard while Docker was running. The platform gates completed first and Docker was stopped before the sequential mature benchmark. A subsequent preflight detected incompatible zero-work CLI override arguments, which were removed and covered by a harness test. Both failed preflight receipts are preserved. The first 58 successful observations are preserved in `target/verification/m11-5-scaling-final`: nine overhead controls, 24 persistence-isolation observations, 24 initial worker observations and one disabled-cache observation. All match the required learning states. At the completed worker-sweep boundary, the harness was continued to apply tested close-result repetitions and paired worker/cache combination selection. Subsequent host admission refusals are retained in `m11-5-scaling-continued`, `m11-5-scaling-resumed` and `m11-5-scaling-retry`. The final bounded sequence of ten unchanged-copy attempts stopped at a pre-dispatch refusal. Its physical allocation headroom after the 3 GiB availability guard was 42,794,446,848 bytes against the required 42,949,672,960-byte internal ledger. No checkpoint was published by the refused command.

Qualification continued after host headroom recovered, using `--continue-from target/verification/m11-5-scaling-retry` and the same executable and archive inputs. Worker rechecks, cache sweep, paired combination selection, the 96 primary observations, 24 sustained runs and 24 mature policy comparisons are complete. Earlier refused commands remain preserved. The final audit verified exact source inventories, identical executable hashes and the certified resource limits.

The three native/Docker receipts agree on their raw workspace digest `304d9b19c394581a9385b0ba143e700578e64817cb2e332027d2b237439b2b93`. The current checkout raw digest after the requested message-only rebase is `cd77903f8e9c54e59de592d1d80f0645348eea769a996083a8df8f31788f23e6`; Grit confirms the change set from the measured revision contains only this report and Python qualification scripts. The committed Rust, lockfile, toolchain and configuration trees are identical. The current-checkout workspace tests, strict Clippy, formatting and Python harness tests were rerun.

| Target | Status |
|---|---|
| 10M persistence duration reduction ≥25% | Met (54.4–55.5% across worker counts) |
| 10M restart-inclusive throughput improvement ≥15% | Met (48.7–108.6% across worker counts) |
| 16/32-worker active throughput improvement ≥10% | Missed (+2.9% and +0.5%, respectively) |
| Zero learning-state mismatches in the final matrix | Met (0/96 primary mismatches, 0/24 sustained mismatches and 0/24 mature policy mismatches) |
| Instrumentation overhead ≤2% | Met (−0.04% median command-time difference with detailed profiling enabled; three interleaved repetitions) |

Milestone 11.5 qualification is complete with all correctness and resource gates passing. The active-throughput improvement target was missed; the measured trade-off and the baseline W0 implementation are retained. Phase 18 remains accepted. Integer-regret and learning-semantic changes remain deferred to Phase 19.
