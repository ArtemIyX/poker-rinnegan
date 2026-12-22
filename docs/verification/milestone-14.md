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

After completing all platform functional checks, the idle host was polled for two minutes with Docker/WSL stopped. The highest observed guarded availability remained below the 40 GiB internal requirement. Final post-micro availability was 42,627,846,144 bytes, leaving a 321,826,816-byte deficit against 42,949,672,960. Both attempts at the first archived R1 short control refused before allocation. The 40/48 GiB limits and 3 GiB guard were preserved. After the operator freed RAM, guarded headroom was 44,098,682,880 bytes and the unchanged candidate was admitted. The completed retry evidence is under `target/verification/m14-qualification-final/`.

Both archived R1 controls then reproduced their required current-policy SHA-256 values.

| Archive start | Final pass | Wall seconds | Current-policy SHA-256 |
|---:|---:|---:|---|
| 1,000,320 | 1,042,560 | 16.262 | `4cc58d96d7de6c5db345eddf1e9697484dd1486508b8de177155907e242e9af5` |
| 10,000,128 | 10,042,368 | 36.130 | `f93602bb11d8dc5d08df56bea61ed8d30d7734aa137642a2d50c05f68d9125c9` |

Seed-17 R1 calibration at 9,216 passes found 24,357 otherwise-eligible strictly negative action slots. The agreed lower quartile was −5,850 chips (f64 bits `c0b6da0000000000`). The calibration input digest is `610243c065626aef4eb1550fa90ddce2f21e426dd3daefea8d96f4f4c9f2bd68`. Calibration merge charge was 832,952 bytes and process peak was 2,439,995,392 bytes. The exact threshold was locked before candidate comparison.

The qualification driver `scripts/verification/discount_prune.py` preserves immutable archives, checks calibrated threshold bits and executes the frozen stage gates. Its five focused tests passed. All nine primary 100,032-pass observations passed correctness, resource admission, exact learning continuation and current-policy export verification. Each matched set reused its R1 reference for both variants.

| Variant | Median paired wall change | Median active throughput gain | Median visited nodes change | Performance admission |
|---|---:|---:|---:|---|
| R2 | +8.579% | +0.179% | +0.132% | Passed |
| R3 | −9.094% | +19.433% | −30.010% | Passed |

R2 paired wall change ranged from −0.016% to +9.157%. R3 wall change ranged from −16.190% to −8.164%; active gain was positive in every repeat (+17.339% to +19.703%). Both variants reached held-out replication.

| Variant | Median wall seconds | Wall passes/s | Active passes/s | Process CPU seconds |
|---|---:|---:|---:|---:|
| R1 | 19.963 | 5,011 | 16,708 | 58.625 |
| R2 | 19.970 | 5,009 | 16,825 | 58.875 |
| R3 | 16.731 | 5,979 | 19,955 | 44.734 |

Wall percentage comparisons use the change within each matched pair before taking the median.

### Local12 memory and persistence

All values below are medians from the three primary repetitions. Peak process and job measurements are OS observations; index allocation is the charged category capacity.

| Variant | Process peak bytes | Job peak bytes | Index charge bytes | Checkpoint bytes |
|---|---:|---:|---:|---:|
| R1 | 2,472,017,920 | 3,204,927,488 | 1,075,870,176 | 17,634,557 |
| R2 | 2,740,686,848 | 3,473,727,488 | 1,344,567,776 | 18,415,096 |
| R3 | 2,469,859,328 | 3,202,646,016 | 1,075,608,032 | 13,656,482 |

R2 allocated 268,697,600 timestamp bytes, of which 750,644 represented live rows (187,661 rows). Its resident timestamp cost was therefore 256.25 MiB, and the observed process peak increased by approximately 256.22 MiB over R1. R3 used no timestamp array.

Median durable save times for R1/R2/R3 were 1.880/1.935/1.537 seconds; cold restore times were 3.933/4.447/3.541 seconds respectively. All arms remained inside the certified local12 ceilings and disk floor.

### Replication, coverage and extension gate

All six held-out seed-29 and seed-43 R1/R2/R3 observations passed correctness, resource and recovery gates. The 15 primary and replication observations are complete.

The seed-17 100K probe comparisons (all six seats represented on each street) were:

| Street | R2 matched | R2 mean TV | R3 matched | R3 mean TV |
|---|---:|---:|---:|---:|
| Preflop | 617 | 0.39877 | 645 | 0.27044 |
| Flop | 392 | 0.38201 | 477 | 0.26030 |
| Turn | 247 | 0.25147 | 371 | 0.14831 |
| River | 182 | 0.20066 | 293 | 0.06832 |

The measured drift expresses different learning trajectories. The detailed coverage receipt separates missing keys and uniform fallbacks, and reports entropy, support and p99 TV.

R3's seed-17 traversal recorded 614,901 legal target action slots, 521,818 evaluated and 93,083 skipped (15.14% of legal slots). All 93,083 eligible slots were skipped. Full passes evaluated 106,137 target slots. Mandatory blocks covered every seat exactly 59 times; warmup covered every seat 1,536 times. Random-only counts by seat (BTN/SB/BB/UTG/HJ/CO) were 720/743/693/786/772/752. Forced and random overlap was counted only in the forced class.

| Variant | Seed-17 100K learning fingerprint | Current-policy SHA-256 |
|---|---|---|
| R1 | `ad27c3452e2b0922151124ff1810a5f95ab133240cbf910d6d69bf6bb18c1eaf` | `50df55c54d05a4f76321b1c598efa407a77f5a697ce1b0881a5f224927a5fa2a` |
| R2 | `6fc1f63f74db2e0b600a6dfbdc3734573126c99c10b12212e8d2693ffcf5bf39` | `16f29a7f1480e9134b6804c9e57fb305fd65ec312d6ae47d01385ccacfcd482c` |
| R3 | `34a43561ee7d1a0d05dd378f5f0971ed0499a76a14fe0d8e1ff5d713c7c9f0ce` | `6baf709fdbd4d55faa74a9f3e344475dac3be3184b1089dcb38e861b52a38ae8` |

The repeated seed-17 policies reproduced these hashes exactly.

The independent coverage gate requires at least 32 matched probes per street with all six seats represented. Both candidates failed river coverage on the held-out seeds.

| Variant | Seed 29 river matches / seats | Seed 43 river matches / seats |
|---|---:|---:|
| R2 | 18 / 5 | 16 / 5 |
| R3 | 20 / 5 | 18 / 4 |

R1 cross-seed river coverage was 81 and 68 matched probes and passed its separate minimum. R2 and R3 therefore have two successful 100K performance/correctness admissions, with both optional 1M continuations gated off by candidate probe coverage. The 10M current-policy control was a short archived continuation; no fresh 10M training was scheduled.

The separately timed-out-of-band R3 diagnostic continued the immutable 9,216-pass checkpoint through the first mandatory block at epoch 112. All 65 full passes were completely traced. Of 64 selected skipped keys, five had actual later evaluated epoch revisits and five had witnessed full-pass revisits. The observed full-pass revisit gaps were 648, 648, 1,134, 1,134 and 984 passes; the other 59 were censored. The largest completed full-pass opportunity gap per seat in the primary runs was 972 passes, within the 1,536-pass bound.

Final evidence: `target/verification/m14-qualification-final/summary.json`, `drift-coverage.json` and `diagnostic-revisit-probes.json`. All 15 scale observations passed and the driver exited successfully.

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

A separate immutable copy of the platform R3 96-pass checkpoint ran two additional epochs with bounded choice and numeric traces. The final learning digest and current-policy SHA-256 matched the uninterrupted platform result. Sixteen eligible actions were skipped and 1,983 were evaluated. All 20 full passes, including the mandatory six-seat block, had complete action trace coverage. A deterministic cohort of 11 skipped keys had zero subsequent observed epoch or full-pass matches, so all 11 revisit gaps are explicitly censored. The diagnostic process peak was 30,744,576 bytes, with merge peak 789,630 bytes and workers peak 111,032,000 bytes. Evidence is `target/verification/m14-micro-diagnostic/summary.json` and reproduced by `scripts/verification/discount_prune_micro.py`. The admitted local12 revisit and throughput evidence is reported above.

## Closeout

| Scope | Verdict |
|---|---|
| R2 arithmetic, stamps, atomic recovery and inference | Passed functional verification |
| R3 protections, masks, full-seat schedule and recovery | Passed functional verification |
| Windows/Linux locked release and CPU Docker | Passed |
| Archived R1 short controls | Passed both exact hashes after host admission recovered |
| R3 threshold calibration | Passed |
| 100K primary and held-out replication | Both R2 and R3 admitted |
| Optional 1M continuation | Gated off for both by measured candidate coverage |

Phase 21 is complete with two independent 100K admissions. R1 remains the default. Phase 22 receives the verified R1 control and the separately identified R2/R3 100K artifacts for later paired evaluation. Playing strength remains unmeasured.
