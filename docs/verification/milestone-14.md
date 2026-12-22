# Milestone 14 — Discount and Prune

Baseline `62d1ef8`, branch `P-14`. [Frozen decision](../decisions/discount-and-prune-v1.md) defines distinct R2 and R3 learning contracts and the bounded comparison. R1/f64/current-v1 remains the default with averaging disabled.

## Implementation and Phase 21 scenarios

R2 applies one-based committed-epoch linear regret weighting. Its resident store keeps raw f64 balances and one checked u32 last-materialized epoch per occupied index location. Read scales without mutation. Atomic epoch preparation scales the stored balance once and adds the canonical reduced contribution. Versioned native checkpoint rows carry stamps. Logical diagnostics distinguish raw state, timestamp and effective Q. Standalone inference retains current-v1 probabilities.

R3 changes only target traversal. Protection checks use the frozen unweighted regret matcher, exact legal successor and threshold. The mask flows through worker batches and canonical action reduction. Skipped slots with no contribution retain their exact prior bits, and full masks use the original tree. The independent stream and six-seat forced schedule use absolute passes. Committed counters include eligible, evaluated, skipped and protected actions plus disjoint warmup, forced, random-only and selective pass classes.

| Scenario | Result |
|---|---|
| `lazy_gap` | Actual store checkpoint at epoch 4 retained raw 6, stamp 2, read 3; epoch 6 update produced 3 after restore |
| `protected_actions` | Uniform, unseen, river, positive mass, threshold equality and terminal successor protected |
| `forced_block` | Scripted no random hits; exact six targets and overlap handling |
| `direct_weighted_sum` | Independent signed integer weighted sums divided by epoch matched every effective action within tolerance |
| `variant_resume` | Actual R2/R3 checkpoint restore, injected worker failure, reordered retries, learning digest and export parity |
| `no_op_pruning_parity` | Forced-full and no-eligible R3 matched R1 semantic state at every micro boundary |

All six Phase 21 integration tests passed in release. The four focused store tests cover timestamp corruption, raw/effective read parity, abandoned writes, filtered adjacent-pair arithmetic and skipped signed-zero bits. The store suite passed 51 tests. The R2 timestamp allocation for the certified local12 geometry is exactly 268,697,600 bytes (256.25 MiB index capacity; four bytes per live row). R1 and R3 have no timestamp array.

Two independent static review passes built the workspace, including the final candidate, and found no concrete numerical, protection, scheduling or checkpoint defects in the inspected implementation. The final review receipt is `.agent/reviews/m14-final/report.md`.

## Local12 qualification

Candidate `c5b83a433c57adb256638785c918bbe0b4315c73`; embedded revision verified; Windows executable SHA-256 `2388c919d71169dbe3673ae870c1a62be9489c10fdb80a19564d21c8977f2e37`. Rust 1.99.1, locked release build.

Initial certified control admission refused before training: 42,949,672,960 internal bytes requested, 41,833,152,512 bytes of remaining physical headroom after the guard. The idle Docker Desktop VM had no active containers. It was stopped to recover headroom and the unchanged admission was retried. The retry also refused with 42,427,400,192 bytes of headroom. The two refusals are archived in `target/verification/m14-qualification/` and `target/verification/m14-qualification-retry/`. Windows functional verification proceeded while certified timing was paused.

After completing all platform functional checks, the idle host was polled for two minutes with Docker/WSL stopped. The highest observed guarded availability remained below the 40 GiB internal requirement. Final post-micro availability was 42,627,846,144 bytes, leaving a 321,826,816-byte deficit against 42,949,672,960. Both attempted archived R1 controls therefore refused before allocation; the first archive was the 1,000,320-pass source. The second archived control, 9,216-pass calibration, three primary 100K matched sets, replication, and optional seed-17 1M continuation remained gated at entry. No scale timing, threshold calibration, drift comparison or scale memory peak is claimed. The 40/48 GiB limits and 3 GiB guard were preserved.

The qualification driver `scripts/verification/discount_prune.py` is implemented and its five focused tests pass. It preserves immutable archives, captures calibrated threshold bits and executes the frozen stage gates once certified headroom is available. The final candidate requires no implementation changes to retry entry admission.

## Platform verification

The pinned Windows executable and candidate revision matched the source receipt. Windows locked release workspace passed 223 tests, zero failures, one ignored, across 60 suites. All named Phase 21 scenarios were discovered; strict workspace Clippy and formatting passed. All 53 Python verification tests passed. Evidence resides in `target/verification/m14-platform/summary.json`.

Pinned Linux x86_64 used the same embedded source revision and locked toolchain. It passed 223 tests, zero failures, one ignored, across 60 suites, including the named Phase 21 scenarios. Strict Clippy and formatting passed. Linux executable SHA-256 `6726b316230622df711dcee7ae72347bd87d22e460cf03b21f161ef2f192b055`.

Both variants passed Windows-to-Linux and Linux-to-Windows checkpoint interchange at 96, 192 and 288 passes, exact read-only zero-work inventories and uninterrupted Windows comparison. Restricted nonroot CPU Docker under the unchanged 2 GiB cap reproduced both policies, standalone chip conservation and the expected local12 admission refusal.

| Variant | Micro learning fingerprint | Final policy SHA-256 |
|---|---|---|
| R2 | `63ef6ce18ec1c92110222b6c9519058decd915cbee74c3b81432490f0aba74c2` | `a3c73d65b12112a461c56a61ffd645fa2b7770f34095f6066598e6a423dd7689` |
| R3 | `c300cef0ee4d82a117d9745a696546d0989ba1ce9253eeb2ad277d26f3acee46` | `5343989355599c579a0fbb6c71ac2b51a8e8c86e139377c503678f16c8a28bc1` |

### Measured micro memory

The fixture uses 320 MiB internal and 512 MiB environment grants. Values are maximum observed bytes across the respective native/Docker receipts.

| Variant/platform | Category peak | OS process peak | Allocated timestamp bytes |
|---|---:|---:|---:|
| R1 Windows | 132,996,054 | 30,339,072 | 0 |
| R2 Windows | 133,033,830 | 29,982,720 | 32,768 |
| R2 Linux | 133,021,158 | 24,838,144 | 32,768 |
| R2 Docker | 133,021,158 | 24,682,496 | 32,768 |
| R3 Windows | 132,981,552 | 30,273,536 | 0 |
| R3 Linux | 132,968,880 | 24,068,096 | 0 |
| R3 Docker | 132,968,880 | 23,625,728 | 0 |

Native checkpoint writes were 98,755–98,757 bytes for R2 and 95,622–95,624 bytes for R3. See `target/verification/m14-platform/micro-resource-summary.json` for category breakdowns and save/restore receipts. The matching R1 micro memory control, taken separately with instrumentation excluded from performance claims, reproduced the accepted learning digest at 288 passes.

### R3 bounded revisit diagnostic

A separate immutable copy of the platform R3 96-pass checkpoint ran two additional epochs with bounded choice and numeric traces. The final learning digest and current-policy SHA-256 matched the uninterrupted platform result. Sixteen eligible actions were skipped and 1,983 were evaluated. All 20 full passes, including the mandatory six-seat block, had complete action trace coverage. A deterministic cohort of 11 skipped keys had zero subsequent observed epoch or full-pass matches, so all 11 revisit gaps are explicitly censored. The diagnostic process peak was 30,744,576 bytes, with merge peak 789,630 bytes and workers peak 111,032,000 bytes. Evidence is `target/verification/m14-micro-diagnostic/summary.json` and reproduced by `scripts/verification/discount_prune_micro.py`. Scale revisit and throughput behavior remain unmeasured.

## Closeout

| Scope | Verdict |
|---|---|
| R2 arithmetic, stamps, atomic recovery and inference | Passed functional verification |
| R3 protections, masks, full-seat schedule and recovery | Passed functional verification |
| Windows/Linux locked release and CPU Docker | Passed |
| Archived R1 short controls | 1M archive admission refused twice; 10M control gated off |
| R3 calibration and 100K primary/replication | Gated off at entry |
| Optional 1M continuation | Gated off |

Both experimental learning variants are implemented, with their Phase 21 scenarios and platform evidence passing. Their local12 resource and performance qualification remains open until the host admits the unchanged certified control. R1 remains the default. Phase 22 receives the verified micro artifacts and existing R1 control; promotion of R2 or R3 remains deferred until the frozen scale gates complete.
