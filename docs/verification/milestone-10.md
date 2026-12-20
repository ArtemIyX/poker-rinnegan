# Milestone 10 verification

Accepted 2026-12-20. Phase 17 Frozen Workers passes deterministic epoch, atomic failure, native recovery, Windows/Linux platform, CPU Docker, and checkpoint interchange gates. Tested revision `e52c9c22e86c7e7e8e6a262118b0b14d94ee8fea` on P-10 with pinned Rust 1.99.1 (commit `58cf8f9c35b355199727627d07ae34a4e2846d67`).

The [frozen workers decision](../decisions/frozen-workers-v1.md) defines R1 semantics, ownership, memory reservations, numerical reduction and checkpoint compatibility. The existing R0 acceptance, policy codec, earlier milestone gates and 48 GiB full-profile admission remain supported.

## Acceptance

| Gate | Native Windows | Pinned Linux |
|---|---|---|
| Format and strict workspace Clippy | Pass | Pass |
| Three named Phase 17 release scenarios | Pass | Pass |
| Locked workspace regressions | 129 pass | 129 pass |
| Deliberate failure and restored workspace gate | Pass | Pass |
| Two clean locked release builds | Pass | Pass |
| Prior Phase 00–16 gates | Pass | Pass |
| 43 legacy external process interruptions | Pass | Pass |
| Fresh-process R1 recovery at 96 and 192 | Pass | Pass |
| External mid-epoch termination and retry | Pass | Pass |
| R0 and R1 peer restore, continuation and export | Pass | Pass |

CPU Docker passed the non-root, read-only, network-disabled runtime checks, constrained 48 GiB full-profile admission refusal, and both R0 and R1 restart demonstrations. Windows independently rebuilt and verified the complete local12 card artifacts. The final comparison and a repeat comparison of the archived evidence passed.

The three required tests exercise a full independent single-threaded frozen oracle, all 12 combinations of 1/8/16/32 configured workers and ordered/reversed/delayed delivery over three epochs, worker panic and cancellation, late capacity refusal, stale/malformed results, retry, and controlled policy freshness. The oracle independently reduces full-path contributions using successive adjacent-pair rounds. Exact rows, ordered actions, signed f64 bits, counters and per-pass trace digests match at all three boundaries. Store summation tests cover odd lengths, cancellation-sensitive sums, signed zero, nonfinite operands and overflow. The scheduler records actual completion and forced delivery orders independently, with reverse actual completion demonstrated in the one-worker case and overlapping traversals demonstrated in the multiworker case.

The freshness fixture starts from regrets `[0, 0]` and action values `[2, 0]`. At a later visit R0 reads policy `[1, 0]` after its first commit, while R1 reads `[0.5, 0.5]` from the frozen store. At draw 0.75 the actual sampler selects action 0 under R0 and action 1 under R1. The real six-seat trace independently first diverges at absolute pass 16.

## Native demonstration

| Next pass | Committed epochs | Passes per seat | Rows | Payload slots |
|---:|---:|---:|---:|---:|
| 96 | 1 | 16 | 238 | 610 |
| 192 | 2 | 32 | 461 | 1,176 |
| 288 | 3 | 48 | 766 | 1,970 |

Uninterrupted and restarted runs match across every boundary. All four worker configurations match all 288 ordered trace digests and final current-v1 policy bytes. A continuation from pass 96 with 32 configured workers spawns at most 16 workers, and subsequent continuation defaults to the snapshot's original 16. Zero-work restores preserve the inventory byte-for-byte. A separately killed subprocess during epoch 2 preserves the pass-96 checkpoint inventory and reproduces the pass-192 state on retry. Both platforms read and continue actual peer checkpoints independently at 96 and 192. Independent simulation from a separate configuration/model/policy fixture succeeds.

| Native identity | BLAKE3 or SHA-256 |
|---|---|
| Learning fingerprint | `6351d492e618ae584e75666022d59f250855d7ea9fd805c73df9e3c6ce84dfa8` |
| Pass 96 logical digest | `1b65584cc81bd6fd07448f0f41a23fd074c1436cc6ee71c2a983056ca867a59d` |
| Pass 192 logical digest | `0c79dd5107896fb6fbc26e1cff7dd6d9825879a6a6ccb9d308c8f7c561156176` |
| Pass 288 logical digest | `e3e12f028560ab7eed8a20e5a9f81270a9d83f73436aefed94864a25630b3a20` |
| Policy file SHA-256 | `56e77d61e72e8d23564d5895bb2e7000392bd0e5a3d6898bdf1fc7c4b6d4d3ac` |

The next unconsumed deal at pass 288 is `[19,1,33,25,0,31,46,49,8,44,16,6,20,26,14,12,15]`. The eight next opponent RNG words are archived in the Phase 17 vectors. All tested deterministic native values, including the policy bytes and ordered trace digests, match bit-for-bit across pinned Windows and Linux. Docker matches the three native logical digests and final policy bytes. There were no cross-platform numeric deviations requiring a tolerance.

## Resource evidence

The micro R1 fixture admits 320 MiB internal and 512 MiB environment reservations. The maximum category charges reported over the 13 native training invocations on each accepted platform were identical.

| Category | Reservation (MiB) | Max charged bytes |
|---|---:|---:|
| Payload | 8 | 262,144 |
| Index | 8 | 786,528 |
| History | 8 | 524,360 |
| Average | 8 | 0 |
| Cards | 32 | 17,840,208 |
| Workers | 192 | 111,025,856 |
| Merge | 48 | 287,166 |
| Other | 16 | 2,231,512 |

These are category charge receipts, including conservative simultaneous-worker scratch and stack accounting. OS process high-water marks and observed execution timings are separate diagnostics.

| Maximum over native training invocations | Windows | Linux |
|---|---:|---:|
| Process peak bytes | 29,409,280 | 25,833,472 |
| Observed concurrent chunk traversals | 16 | 15 |
| Result queue depth | 2 | 2 |
| Reduction preparation time (µs) | 2,660 | 2,063 |
| Checkpoint time (ms, summed per invocation) | 82.40 | 29.76 |

The scheduler test logs retain every tested epoch's configured/spawned/active workers, completion and delivery order, queue depth, reduction timing and category charges. Native command receipts retain checkpoint bytes, elapsed, sync and verification timings, OS memory and source identity. These measurements establish the bounded micro demonstration. Production throughput and the local12 training pilot belong to Phase 18.

## Verification and evidence

Run the [verification harness](../../scripts/verification/README.md) to reproduce the acceptance, including strict formatting and Clippy, release scenarios, native and container gates, and both peer reads.

The first Windows qualification attempt stopped at the command wrapper's 120-second limit. A detached Windows rerun completed all gates. The initial pinned Linux harness also exceeded the wrapper limit but its container continued and passed on virtiofs. The accepted Linux rerun used the pinned container overlay filesystem, independently completing every gate. The completed archive is:

`C:\Users\xeuse\Documents\poker-rinnegan\CorePlan\Verification\Evidence\Milestone-10-2026-12-20\attempt-2`

The archive contains both native receipts, both 43-case recovery matrices, Phase 17 logs and vectors, R1 generation archives at 96 and 192, subprocess interruption and retry evidence, native executables, both cross-read receipts, CPU Docker and platform comparison, and independent reviews. The initial integration review found two test gaps (the literal controlled freshness fixture and explicit reverse delivery assertion); both were corrected and independently re-reviewed. The passing comparison is `compare/platform-parity.json`; `archive-check/completed.json` confirms the copied archive also passes comparison.

Workspace SHA-256 `df72bff523e5e951b89d40ac3c9a64fdd7239e1b8a722a852fd30c617776bb17`.

Lockfile SHA-256 `b2f5651d775c519cf515d31f98bada7e15b72f1a1817c4b9373188a2ce415592`.

Phase 17 is accepted. P6 remains open for Phase 18 Local Pilot, which owns the 100,032-pass local12 feasibility pilot under the 48 GiB environment and 40 GiB internal reservations, capacity forecasts, and production throughput qualification.
