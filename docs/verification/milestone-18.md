# Milestone 18 — Public branch occupancy and strategy coverage

**Decision — recommend one bounded targeted-branch research pilot.** The diagnostic completed, all predeclared measured triggers passed and the independent and platform checks passed. The recommendation authorizes the design and review of a separate experiment. R1, f64 training, f32 inference, current-v1, M-small-v1, the 12/12/12 artifact and the locally qualified Phase 24 release retain their exact identities. No new research training or strength campaign occurred.

## Frozen protocol and identities

P-18 started at `7ee4fe58519eed6bf2d218c1284fa96a536ad2de`. The [study decision](../decisions/public-branch-occupancy-v1.md) and [machine protocol](../decisions/public-branch-occupancy-v1.json) were committed before primary discovery. The audit sample algorithm was specified precisely in the arena implementation commit before primary analysis. The numerical study settings and thresholds were unchanged.

- Final protocol SHA-256 `0d5b4dd68260ba480b67da7e044674577b50a033ca6cf5e5bbf23ff5f8d465b0`.
- Measured revision `7582556824c12aa2d3423a8d75d67d0f90b6fb88`, workspace SHA-256 `6efe17f6a079c01c61943de0d447ebd9f225119e7fe670f9a235b188abb1c986`, 239 source file hashes and arena SHA-256 `380c5b0939439048bde793a369eacd69f7d822f054044c131904e1ad0aa0ec03`.
- Study evidence `target/verification/m18/study-7582556/`. Each stage has immutable input, command, output and resource receipts. The source and release verification receipts bind archived sources, policy digests, independently audited blueprints, manifests, menu, rules, model, seat order, seed and schedule.

The primary is the archived 10,042,368-pass research blueprint (384-pass epochs, 4,728,411 rows, seed 17). The 100,032- and 1,042,560-pass blueprints are descriptive controls. The 100K schedule differs, and direct ancestry is unverified. Phase 24 qualified only through 1,000,032 passes. The three complete source-to-blueprint audits matched the archived digests and had zero normalized absolute error.

## Baseline and exact attribution

Discovery regenerated the original 139,000,053-byte, 4,096-hand corpus with SHA-256 `2533e12134cb02883485f681859a232691cd83e9fbf340f0b5942b8a7cf787b3`. All 87,038 ordered query and semantic classifications reconciled with the archived stream. Eligible counts by street were 25,600 / 29,846 / 19,004 / 12,588. Exact results totaled 38,885 (44.68%), first missing edges 28,924, missing decisions 7,366 and unseen buckets 11,863. The original turn and river exact rates were 0.57% and 0.00%.

The deep-street decomposition uses each street's eligible denominator.

| Population | Street | Eligible | Exact | Missing edge | Missing decision | Missing bucket |
|---|---|---:|---:|---:|---:|---:|
| Discovery | Turn | 19,004 | 108 | 13,784 | 4,348 | 764 |
| Discovery | River | 12,588 | 0 | 12,588 | 0 | 0 |
| Holdout 1 | Turn | 4,729 | 33 | 3,435 | 1,091 | 170 |
| Holdout 1 | River | 3,262 | 0 | 3,262 | 0 | 0 |
| Holdout 2 | Turn | 4,647 | 25 | 3,358 | 1,070 | 194 |
| Holdout 2 | River | 3,301 | 0 | 3,301 | 0 | 0 |
| Pooled holdout | Turn | 9,376 | 58 | 6,793 | 2,161 | 364 |
| Pooled holdout | River | 6,563 | 0 | 6,563 | 0 | 0 |

All primary observations reconciled. No query was invalid, off-tree, forced or undefined-average. In pooled holdout, 13,356 (84.10%) of the 15,881 deep fallback attempts first diverged at a public edge. The following matrix counts the first absent street by queried street.

| First absent street | Discovery turn | Discovery river | Holdout turn | Holdout river |
|---|---:|---:|---:|---:|
| Preflop | 0 | 0 | 0 | 0 |
| Flop | 3,266 | 1,569 | 1,655 | 919 |
| Turn | 10,518 | 11,019 | 5,138 | 5,644 |
| River | 0 | 0 | 0 | 0 |

The independent sequential decoder scanned all 4,728,411 primary rows for each audit. It checked 316 discovery, 317 first-batch and 315 second-batch queries, retaining exact parent witnesses and absent-child proofs. The selection audit retained 346 requests including all 32 frozen branches. Full path bytes, legal actions, actors, forced transitions, bucket assignment, sibling decisions and collision checks are retained. An absent export path establishes a stored decision gap. Trainer traversal frequency, the cause of an absent path and action quality remain separate research questions.

### Descriptive comparisons

| Snapshot | Discovery turn exact / missing edge / decision / bucket | Holdout 1 turn | Holdout 2 turn |
|---|---|---|---|
| 100,032 | 1 / 18,981 / 22 / 0 | 0 / 4,719 / 10 / 0 | 0 / 4,637 / 9 / 1 |
| 1,042,560 | 10 / 15,128 / 3,784 / 82 | 2 / 3,739 / 973 / 15 | 1 / 3,719 / 909 / 18 |
| 10,042,368 | 108 / 13,784 / 4,348 / 764 | 33 / 3,435 / 1,091 / 170 | 25 / 3,358 / 1,070 / 194 |

All river queries in all compatible snapshots first miss a public edge (12,588 / 3,262 / 3,301 respectively by batch). This pertains to the supplemental legal-history corpus. The separate Phase 23 actual-play R3/R1 focal river rates remain 4.00% / 6.06% at 100K. All ten previously blocked checkpoint comparisons remain open.

## Frozen ranking and independent held-out exposure

Discovery yielded 280 qualifying distinct branches. Ranking used distinct hands, then affected attempts, then canonical path bytes. Candidate top 32 and 256 equal-size control lists were published and audited before either held-out corpus was generated. Selection SHA-256 `050ca0b16d818723840fbd3c4875b4f6b41d3fbbd331f6dbf51c5a21b4f41924`. Holdouts used seeds 25001/25002 and 256 hands per stratum each. Control and bootstrap used separate SplitMix64 streams 25003/25004. Every eligible query, including newly encountered branches, remained in the denominator.

| Population | E | M | H top32 | Mean H control32 | H/M | Ranking advantage (pp) | Optimistic exact ceiling |
|---|---:|---:|---:|---:|---:|---:|---:|
| Discovery | 31,592 | 31,484 | 22,649 | 3,174.49 | 71.94% | +61.64 | 72.03% |
| Holdout 1 | 7,991 | 7,958 | 5,857 | 772.10 | 73.60% | +63.63 | 73.71% |
| Holdout 2 | 7,948 | 7,923 | 5,654 | 769.81 | 71.36% | +61.45 | 71.45% |
| Pooled holdout | 15,939 | 15,881 | 11,511 | 1,541.91 | 72.48% | +62.55 | 72.58% |

Paired 95% percentile interval **[+61.1091, +63.9710] pp**, all 10,000 replicates defined. Independent streaming counts, rejection-bounded random draws and fraction-based paired bootstrap verification agreed. Raw replicate counts and draw digests are retained. Actual pooled deep exact coverage was 58 of 15,939 (0.36%). The 72.58% optimistic ceiling assumes every affected downstream decision and queried bucket is learned exactly. It is an opportunity bound.

| Held-out stratum | Batch 1 advantage (pp) | Batch 2 advantage (pp) |
|---|---:|---:|
| Limped | +48.85 | +45.66 |
| Single-raised | +52.24 | +49.98 |
| Multi-raised | +72.87 | +68.07 |
| Leave passive out | +57.83 | +54.23 |

The passive check-down pooled advantage was +72.92 pp. Pooled leave-passive-out advantage was +56.04 pp. Pooled river H was 5,842 of 6,563 eligible attempts (89.01%), with +77.27 pp advantage. Turn H was 5,669 of 9,376 (60.46% exposed), with +52.24 pp advantage. Every seat had selected-branch exposure in both batches. Exact deep hits covered SB, BB, UTG and HJ. Repeated/new distinct semantic keys were 888/1,248 (turn), 365/1,120 (river) in batch 1 and 893/1,282, 382/1,199 in batch 2. New branches numbered 33 in each holdout.

Sensitivity (descriptive) gave 6,348 / 9,601 / 10,329 / 11,511 / 11,887 / 12,334 held-out deep hits at top 1 / 8 / 16 / 32 / 64 / 128.

The full ranked legal histories, exact path bytes, edge witnesses, discovery and holdout counts, distinct decisions and costs are in the final report's `ranked_branches`. The five highest-priority branches illustrate the recurrence.

| Rank | First absent edge | Discovery hands | Discovery deep attempts | Pooled held-out deep hits |
|---|---|---:|---:|---:|
| 1 | Turn BB check | 1,257 | 12,778 | 6,348 |
| 2 | Turn SB check | 273 | 3,017 | 1,651 |
| 3 | Turn HJ check | 167 | 1,656 | 891 |
| 4 | Flop BTN call | 37 | 372 | 192 |
| 5 | Turn SB raise-to 9,100 | 35 | 175 | 85 |

For branch 1, the verified legal history is preflop calls by UTG, HJ, CO, BTN, SB and BB check, followed by six flop checks, SB turn check and then the absent BB check. Its canonical path in namespace `exact-public-path-v1` is `0001000100010001000100000101000000000000000000000000010200000000`.

## Cost and resources

The selected branches' observed sampled continuations were deduplicated across discovery and holdout. The all-legal-bucket case expands only those sampled public decisions. A complete unseen game tree is unmeasured.

| Quantity | Observed support | All legal buckets |
|---|---:|---:|
| Absent continuations | 5,501 | 5,501 |
| Public decisions | 5,290 | 5,290 |
| Bucket rows | 10,985 | 63,480 |
| Action slots | 27,311 | 150,660 |
| f64 regret bytes | 218,488 | 1,205,280 |
| Index capacity bytes | 251,088 | 1,450,976 |
| Exact history bytes | 150,888 | 150,888 |
| Occupied action layout bytes | 109,850 | 634,800 |
| Estimated resident addition | 730,314 | 3,441,944 |
| f32 export bytes | 967,615 | 5,711,436 |
| Reader index bytes | 439,400 | 2,539,200 |
| Durable row/history/regret bytes | 987,591 | 5,176,578 |
| Estimated staging copies | 1,955,206 | 10,888,014 |
| Two-generation incremental recovery bytes | 1,975,182 | 10,353,156 |

The f64 slot width is eight bytes, index cell 16 bytes, occupied layout ten bytes per row, prefix node 16 bytes and prefix index cell eight bytes. The marginal estimate uses the 70% occupancy warning threshold. Durable history and row widths are 18 and 61 bytes, plus eight per regret. f32 export width is eight + twice path depth + 13 times action width, including the undefined-average marker. Reader index width is 40 bytes per row. Fixed headers, slab and shard rounding, worker/card/merge budgets and full generation copies require separate measured admission. These sample-conditioned estimates give observed/all-legal scenarios and uncertainty from unobserved support.

Equal-branch control lists have unequal row costs. Mean observed control resident addition is 131,062 bytes and mean public decision count 1,067.76. Mean all-legal resident addition is 698,965 bytes. Selected branches cost about 5.57 times as much as mean observed control, with 16,527 versus 9,464 held-out exposed attempts per estimated resident MiB (1.75 times), 2.176 versus 1.133 per missing decision and 2.257 versus 0.302 exposure points per branch.

The study admitted one blueprint at a time under a 448 MiB Windows Job Object with a 64 MiB orchestration reserve. Disk admission retained the 50 GiB floor plus 10 GiB staging/spill reserve. The primary reader index was 189,136,440 bytes, model 19,428 bytes, maximum query scratch 77,152 bytes, analysis reserve 100,663,296 bytes and audit sample 2,874,580 bytes.

| Resource measurement, completed initial diagnostic stages | Bytes / time |
|---|---:|
| Peak sampled job working set | 226,787,328 B (216.3 MiB) |
| Conservative sampled job plus driver bound | 261,705,728 B (249.6 MiB) |
| Peak job commit | 208,617,472 B (199.0 MiB) |
| Minimum free disk | 774,733,729,792 B |
| Retained diagnostic logical evidence (before platform/finalization) | 1,081,045,833 B |
| Completed-command logical reads / writes | 93,256,115,532 / 1,846,200,761 B |
| Summed command time / study wall | 442.4 / 476.4 s |
| Primary process cold-open / warm lookup | 9.35 / 38.94 s |
| Primary same-reader throughput | 2,234.94 queries/s |

The final, separately scored and independently verified report, including platform evidence and final release verification, raised the retained evidence inventory to 426 files and 2,262,936,781 logical and unique bytes. The 28 completed study and finalization commands recorded 165,639,573,718 logical read bytes and 2,445,127,396 write bytes over 546.631 command seconds. Finalization took 106.054 seconds. Minimum free disk was 771,678,281,728 bytes and the conservative aggregate sampled high-water mark remained 261,705,728 bytes. The enclosing hard memory guard remained enforced. These command totals account for completed instrumented commands. Platform logs and incomplete attempts remain separately retained.

The cold-open measure denotes a new process and reader. OS caches were retained. Logical I/O includes cached reads. Two 120-second host command-wrapper interruptions triggered exact-input resume. All 21 completed receipt-resume checks succeeded. Interrupted attempts and failure receipts remain preserved, and their I/O is only partially observed. The isolated Windows replay with one non-first shard saved reproduced canonical output, validating that shard in 0.4281 seconds and completing in 30.19 seconds versus 41.03 fresh. The main diagnostic's lookup timings exclude statistical reduction.

## Verification and release

All required acceptance commands passed on the measured revision.

| Gate | Native Windows | Pinned Linux |
|---|---|---|
| Locked Rust release workspace | 260 passed, 1 ignored, 0 failed (68 suites) | 260 passed, 1 ignored, 0 failed (68 suites) |
| Strict Clippy and format | Pass | Pass |
| Arena dependency boundary | Pass | Pass |
| Phase 23, 24 and 25 suites | Pass | Pass |
| Python verification | 100 passed | — |

The Python independent verification suite ran on Windows. The locked toolchain was Rust 1.99.1, with pinned Linux image `rust:1.99.1-bookworm@sha256:4715c3ad743951a3cea90e8b432f2a17e0ef5f3f3c3abf75108879e783b396f0`. Windows, Linux and nonroot restricted Docker at two CPUs and a 512 MiB cap produced identical corpus and complete classification shards from the fixed 100K descriptive fixture. Docker used read-only runtime, dropped capabilities, no network and no-new-privileges. The engine returned to its original stopped state. Digest parity and interrupted-shard parity are sealed in `platform/summary.json`.

| Shard | Matching SHA-256 on all three platforms |
|---|---|
| Limped | `94a04a749c5c4071491bdd62ec1a1d895ce5f80cdaf136856422c154c5ebc1e9` |
| Single-raised | `adb0acb8b218b84df629258e2be832fa0f85ac1518a2c80a9b206757d600491f` |
| Multi-raised | `80ee345b1b78f0eb6c031257758f158314fed71f29ca0b5b1e1a67a96981ac23` |
| Passive check-down | `d84257f9d246f708058dfb7fef301ca83b5e3df08192ddb2760e7631b34be079` |

### Phase 25 scenarios

- `model_change` rejected a changed 24-bucket model and exact checkpoint namespace before mutation. A separate compatible capacity-expanded copy retained the logical digest `a693ac05f64e807a633ddbf9171dc9524e4d6161ac94580469595fd930dc98ef`, 238 rows, exact regret bits and 96-pass boundary.
- `io_floor` verified 204,800,000 read bytes/s before writeback and latency with overflow checks.
- `no_trigger` exercised the diagnostic gate and specific reopen condition, preserving the qualified local12 profile and exact contract.

Independent review first identified the one-byte f32 row estimate omission. The correction and focused test preceded primary discovery. A separate final reviewer approved the inspected changes and evidence at the measured revision, with focused Rust and Python tests passing. Review evidence is retained in `.agent/reviews/p18-final-independent/`.

The published bundle `local12-r1-17-ed3e1e3a40e5e33f` was verified through its bundled independent verifier before and after the study. Manifest SHA-256 `f9a2af33e0a1714706978678d065bd4035e8de552d8efeb76bf9d98c46e6adc4`, BLAKE3 `628d51c99887a6ff9a5b1a30c36f87e37b35fd631e36f2a1140ab502425a3a6f`. The detached approval SHA-256 is `9c1cfe1e0b21a3fffe922af8daf47572852a87371ae679409e492747f01fe4e7`. Protected predecessor and generations 79 and 80 (highest boundary 1,000,032) matched the sealed inventory and qualification. All three archived research source receipts matched before and after, including the final post-scoring verification. The final rollback receipt SHA-256 is `d6151f8204e24127dc76cec33f818ef46475eb1439d06575b9affffac6aa0719`.

## Recommendation and reversal

The predeclared threshold was satisfied in both validation batches, the lower ranking advantage bound exceeded +2 points, non-passive strata were positive, and the independent, resource, cost and reproducibility checks passed. The next research question is whether bounded targeted-branch exploration can improve **actual exact deep coverage per equal R1 work**.

Propose a separate estimator/support/importance-weight bias review and approved new experiment identity first. Reconcile frozen paths against the actual starting policy and verify their represented parents and absent children. If that trigger cannot be reproduced, retain the release and reopen through a new registered diagnostic. Use two isolated copies of the qualified generation 79/80 pair at 1,000,032. The proposed treatment targets the frozen paths, and the control continues R1 with identical model, menu, schedule, seed and deals. A changed estimator requires distinct identity and reviewed recovery.

Cap each arm at 12,000 passes (125 × 96-pass epochs, final boundary at most 1,012,032), match measured traverser/action evaluation work and prefreeze the work comparison. The last qualified 12,000-pass segment measured 14.04 seconds, 110.8 MB generation output and 3.21 GB peak enclosing job. With the prior 20% growth margin the reference projection is 16.85 seconds, 133.0 MB and 3.85 GB per segment, before separately charging restore/export. Proposed hard aggregate training/recovery/export limits per arm are 120 seconds and 2 GiB writes, sequential certified 48 GiB job / 40 GiB internal / 3 GiB availability guard / 50 GiB disk floor. Admit full allocation and durable recovery costs before execution, since sampled branch costs cover only marginal rows.

Before any pilot, freeze two new 1,024-hand diagnostic batches and a separate bounded 256-deck-group paired safety evaluation. Discard the treatment if any identity, estimator, exact recovery, resource or equal-work check fails. Other reversal triggers include a pooled paired 95% lower bound of actual deep exact-coverage gain at or below +2 points, nonpositive gain outside passive play in either batch, turn or river coverage deterioration, or paired utility loss with upper interval below zero. Keep the prior release available through the exact verified rollback identity. Separate powered paired evaluation and approval would be required for a learning change or promotion.

No training was launched for the proposed pilot. This diagnostic establishes reproducible exposure concentration, conditional cost and feasibility of investigating one research branch. The current policy's measured quality and the earlier nonpromotion decisions retain their existing evidence.

## Reproduction and scoped commits

Run from a clean checkout of the measured revision using the original archives and pinned toolchain.

```sh
cargo build --release --locked -p rinnegan-arena
python -B scripts/verification/branch_occupancy_study.py --arena target/release/rinnegan-arena.exe --out target/verification/m18/<fresh-study-id> --revision 7582556824c12aa2d3423a8d75d67d0f90b6fb88
python -B scripts/verification/branch_occupancy_platform.py --out target/verification/m18/<fresh-study-id>/platform --revision 7582556824c12aa2d3423a8d75d67d0f90b6fb88
```

The study driver binds exact inputs and resumes only matching completed receipts. Its preliminary decision deliberately keeps final independent qualification, cost and reversal attestations pending. The study-local `finalize-study.py` retained with the evidence binds final acceptance, reruns the score and independent verifier with the same frozen selection and observations, evaluates the Rust gate, and rechecks the release and sources.

| Commit | Scope |
|---|---|
| `0ae9888` | Study contract and frozen protocol |
| `6b7d159` | Exact arena attribution, corpus generation, prefix audit and resumable shards |
| `a92bfc3` | Phase 25 compatibility, I/O floor and no-trigger integration tests |
| `fe0bff7` | Frozen ranking, independent statistics, row costs and focused tests |
| `7582556` | Source/release and resource verification, platform and study drivers |

The final study handoff is sealed in `final-complete.json`, with SHA-256 `7c9805914d51834264883fba385027596861a886e8da00f7f1a089a778a62a74`. The independently verified `final-report.json` SHA-256 is `543508019f4481a943c0473cf5c320e8e366176acb717994673c683706b0eb6a`. Measured counts, costs and bootstrap fields exactly match the original score. The final Rust decision approves one bounded pilot recommendation. The final decision SHA-256 is `279034ac7e2b967d20f256d42ad6c2128f80744b5e2ef3752f75acc87109b71b`. The platform summary SHA-256 is `6e100a148b7aa44fe0cae2eb95096e6f5b98bfd0ab49b54b78896acf1a73dfbb`.

The complete inventory `evidence-index.json` has SHA-256 `3903ec8a91c59a412a02f022f0e39c2b61d9f7ef1eecefbc32fa8f5809f9cecf` and binds all 426 evidence files including both score reports, review copy, platform logs, failure attempts, rollback and runtime restoration. The final evidence and handoff are recorded in the subsequent scoped commit.
