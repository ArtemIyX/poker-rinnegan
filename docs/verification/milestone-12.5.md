# Milestone 12.5 — Mixed-precision regrets and Ryzen worker experiments

## Regret format decision

**Retain f32 for bounded experiments only.** F64 remains the qualified default for the intended mature R1 workload.

Binary32 delivered the exact 50% allocated regret-payload saving and passed checked arithmetic, deterministic recovery and the frozen seed-17 and three-seed 100,032-pass tests on adequately sampled streets. The first failing qualification stage was the independent 1,000,032-pass held-out workload. All three seeds exceeded the frozen weighted TV limits on preflop, flop and turn, and the paired utility lower confidence bound also failed. All resource admissions passed and there were zero numeric refusals. The raw qualification summary classifies the mature target as rejected. The opt-in implementation remains available for explicitly bounded numerical experiments. Turn and river sampling remained open at the earlier horizon, so the early result does not support default promotion.

The frozen stage gates closed the 10,000,032-pass held-out run, the optional E performance matrix and the conditional f32 Ryzen finalist repeats. The mature conversions and separate diagnostic continuation quantify local precision and recovery independently. The independent Ryzen placement and kernel experiment completed with the existing qualified f64 format.

## Runtime and qualification inputs

The frozen contracts are [mixed-precision-v1.md](../decisions/mixed-precision-v1.md), [ryzen-workers-v1.md](../decisions/ryzen-workers-v1.md), and the post-profile [ryzen-kernel-trial-v1.md](../decisions/ryzen-kernel-trial-v1.md). The format default remains f64. The worker experiment uses f64 regardless of the binary32 qualification outcome.

| Input | Identity |
|---|---|
| Pinned control source | `3d1838c2278e9dd6c08f396af4b74b457439410c` |
| Candidate runtime source | `540ae5bc78d75de385bc2ee78665ea2864cb1bc5` |
| Candidate workspace SHA-256 | `a3e69e5ad0b4d77efaa762ed1826bf0dbd1c7a6e373bd0dd8c9aa18f10a3119e` |
| Revision-tagged Windows control SHA-256 | `da1a6a88601b4597b6bd8572e9d8fb0d5d841125b933c34f077d0572527cb529` |
| Revision-tagged Windows qualification executable SHA-256 | `51a7eaad002d8f5f0d7864ce4a1c64be89ca0aa6880edd8ad769413544095eac` |
| Clean Windows native acceptance executable SHA-256 | `13e69246935955ed941bd1c3682b71fac59e49cb2eef6bcdf74493b5a2999225` |
| Clean pinned Linux native executable SHA-256 | `355a54b42e4a4f36941f7ee44f5e53e53975eed6d446493f6a4507bbc10e9450` |
| Candidate Cargo.lock SHA-256 | `5ca03d24f32d5d939364f642b0725e6435f8cc4d399c2d0171aa39a2243773e6` |
| Verified local12 model manifest SHA-256 | `9b7043eec5f501dd5b9892bfdd734b776f77848dd4fe4890e130af654653276c` |
| Archived 1,000,320-pass manifest | `aabec7c5b7a17b564a9e5c432071a76bf63b47404f309a120595774066df69ff` |
| Archived 10,000,128-pass manifest | `a090789aadbe60d9c3cc1e18ade5db2dfbb7251c30b01ae603f85fc869bc0826` |

Rust 1.99.1, LLVM 23.1.1 and locked release builds were used. Native acceptance rebuilt the committed workspace in clean directories. The archived runs and card model remain immutable. The geometry is 256 shards, 262,400 index slots per shard, 45,105,152 prefix nodes, 90,210,304 prefix lookup slots and 79,421,440 regret slots, with occupied action layouts. R1 retains the six-pass chunk, adjacent-pair tree, exact chip utilities, canonical reduction and the separate 96- and 384-pass contracts. Certified runs retain the 40 GiB internal ledger, enforced 48 GiB Windows Job Object, 3 GiB available-memory guard, 50 GiB free disk floor and 20% growth margin. Small diagnostic recovery fixtures use their own bounded reservations.

## Implementation and compatibility

Explicit R1 `regret = "f32"` stores four-byte IEEE binary32 balances. Each update widens the prior exactly, adds the reduced binary64 contribution and checks range and finiteness before narrowing once to nearest ties-to-even. The typed preparation stages the complete epoch before publication. Numeric refusal includes raw prior, delta and candidate bits, action, semantic key and attempted generation. The codec uses a distinct resident-v3 marker and binary32 segment kind. F64 and i32 readers, fingerprints and policy exports remain compatible. F32 checkpoint and policy metadata bind the update contract and storage provenance. The diagnostic conversion requires a verified immutable f64 parent manifest. Normal traversal retains f64 regret matching and sampling.

Bounded optional aggregate traces include individual contribution bits in canonical visit/action order. The independent replay and oracle verify native f64 and f32 bits from identical aggregates. Bounded sampled-choice traces capture actual opponent decisions, policy bits, action ordinals and 53-bit draws. Both traces are disabled in ordinary training.

| Acceptance | Result | Receipt under `target/verification/` |
|---|---|---|
| Formatting and strict locked Clippy | Pass, Windows and Linux | `m125-windows`, `m125-linux` |
| Locked workspace regressions | 191 passed on each native target, including 169 pre-existing regressions | Both `workspace-tests.log` |
| Windows native verified local12 and micro | Pass | `m125-windows/completed.json` |
| Pinned Linux x86_64 | Pass | `m125-linux/completed.json` |
| Read-only CPU Docker, forced portable R1 path and capacity refusal | Pass | `m125-docker/completed.json` |
| Native interruption, recovery, retry and format refusal | Pass | Both native `resident-recovery.json` and `mixed-precision-acceptance` |
| Bidirectional R0 and R1 f64/i32/f32 checkpoint interchange | Pass | `m125-windows-peer`, `m125-linux-peer` |
| Native / Docker / shared-source conversion comparison | Pass | `m125-platform-parity/platform-parity.json` |

F32 micro worker parity at 96, 192 and 288 passes reproduced the exact policy SHA-256 `30742fbe4a69bb1a2483171420277d53d0b593a43f5068fbaba3011c02fe17ef` on native Windows, pinned Linux and CPU Docker. Native workers 1, 8, 16 and 32 reproduced the ordered raw regret segment bytes. The 384-pass scheduler integration also exercised all 32 active workers. Tests cover signed zero, gradual subnormals, midpoint rounding, within-epoch accumulation, premature aggregate narrowing, late multirow refusal, fitting retry, equal-width type swaps, recomputed-checksum malformed data, and sampler boundary parity.

| Shared-source diagnostic f32 conversion | Exact digest (Windows and Linux) |
|---|---|
| Source manifest | `dc578cd87b0c33da14397ae954db15d369d5a21e7b344776008e4a9c01fdf0a0` |
| Logical digest | `383470846d66e70fd4e1af35bd5da1eb2a11e2b6c10121099815d343ac558912` |
| Native state digest | `ce468c9e1ffb0cc3633319b7047853d601bd109c87bc013de91eca05be16187d` |

Both platforms restored the diagnostic checkpoint with zero further work and matched the initial conversion error receipt. Raw shared receipts are in `m125-shared-conversion`. Locally created diagnostic source manifests bind local build provenance, so shared-source comparison fixes the identical parent. Independent reviews examined precision, typed storage and codec, source binding, memory accounting, affinity and SIMD recurrence. Review findings about replay scratch admission, raw reduction evidence, platform source binding and worker-cache accounting were addressed before qualification.

## Floating controls and common-delta calibration

Both revision-tagged control and candidate executables reproduced the archived f64 policy bytes under 16-worker W2, 1 MiB per worker, 10 warmup and 100 measured 384-pass epochs.

| Archived start | Timed endpoint | Exact policy SHA-256 on both builds |
|---:|---:|---|
| 1,000,320 | 1,042,560 | `4cc58d96d7de6c5db345eddf1e9697484dd1486508b8de177155907e242e9af5` |
| 10,000,128 | 10,042,368 | `f93602bb11d8dc5d08df56bea61ed8d30d7734aa137642a2d50c05f68d9125c9` |

The immutable seed-17 9,600-pass trace was admitted with the original inventory hash and manifest pointer. Native f64 and f32 replay from zero matched the independent exact-dyadic IEEE oracle on every one of 71,361 updates over 59,115 distinct actions. The fresh f64 contribution trace also reproduced the original aggregate bits and order. The independent adjacent-pair tree checked 71,906 raw contributions and 545 tree nodes. There were 84 rounded nodes and zero wholly lost operands. Absolute reduction rounding error totalled 7.72e-11 chips.

| Common-trace metric | Measured result |
|---|---:|
| F32 nonzero candidate changes absorbed | 0 |
| F32 underflow to zero | 0 |
| F64 addition loss in either replay | 0 |
| F32 sign crossings | 1,825 |
| Positive support lost / changed uniform fallbacks | 0 / 0 |
| Final mean signed error vs f64 | 1.09e-7 chips |
| Final RMS error vs f64 | 0.000174687 chips |
| Final p95 / p99 absolute error vs f64 | 0.000170191 / 0.000544679 chips |
| Maximum absolute local narrowing error | 0.0078125 chips |
| Maximum absolute cumulative error vs f64 | 0.0096978081 chips |
| Maximum absolute cumulative error vs exact aggregate sum | 0.0096978081 chips |

The two archived range-refusal fixtures reproduced their expected raw binary32 values.

| Source binary64 bits | Binary32 bits | Decoded chips | Adjacent spacing, chips |
|---|---|---:|---:|
| `0xc1826fd387b50df4` | `0xcc137e9c` | −38,664,816 | 4 |
| `0xc17f1ffe9dded87d` | `0xcbf8fff5` | −32,636,906 | 2 |

The synthetic stress starting from the two archived hot negative balances absorbed all 1,024 successive half-chip increments on each balance, accumulating −512 chips of error in each test. The negative mirror, cancellation, subnormal and overflow fixtures match the exact oracle. This stress measures absorption at those magnitudes independently of self-play. Policy quality at 100M or 1B passes remains unmeasured.

| Equal slots and identical aggregate work | f64 bytes | f32 bytes |
|---|---:|---:|
| Reserved regret payload | 635,371,520 | 317,685,760 |
| Live regret payload at replay boundary | 472,920 | 236,460 |
| Allocated history | 1,443,364,944 | 1,443,364,944 |
| Allocated index | 1,074,952,672 | 1,074,952,672 |
| Charged merge peak | 2,342,096 | 2,336,096 |
| OS process peak | 2,439,983,104 | 2,122,260,480 |
| Enforced environment peak | 3,175,280,640 | 2,856,980,480 |

The exact equal-slot saving is 317,685,760 bytes (302.97 MiB, 50%). The equal-work replay process peak fell about 13%. These measured peaks describe the replay workload. Dedicated per-payload touched-page residency and dirty-page counts were unavailable, so live payload, allocated capacity and OS peaks are reported separately. Receipts under `target/verification/m125-mixed` include `mixed-precision-inputs.json`, `experiments.json`, `common-delta-oracle.json`, `reduction-oracle.json`, `common-replay-resources.json` and raw per-action and per-tree-node JSONL evidence, with grouped metrics and worst cases.

## Diagnostic mature conversion

Both immutable f64 checkpoints converted to separately rooted binary32 diagnostics and restored at the same pass with zero additional work. Every source action was scanned.

| Source pass | Rows | Action slots | Rounded values | Max absolute error, chips | Conversion elapsed, s |
|---:|---:|---:|---:|---:|---:|
| 1,000,320 | 1,238,509 | 3,032,708 | 1,142,377 | 0.25 | 16.18 |
| 10,000,128 | 4,720,247 | 11,399,775 | 4,806,947 | 1.94231 | 45.79 |

Both conversions had zero underflow-to-zero events, positive-support gains, positive-support losses or uniform-fallback changes. The maximum all-row initial policy TV remained below 2.8e-8 on each source. These paired rows are unweighted because the archive lacks per-row reference visit weights. Full per-street and action-width metrics and raw worst keys are in the initial-conversion-drift receipts.

| Source pass | Live f64 regret bytes | Live f32 regret bytes | F32 conversion process peak bytes | Environment peak bytes |
|---:|---:|---:|---:|---:|
| 1,000,320 | 24,261,664 | 12,130,832 | 3,176,845,312 | 3,189,239,808 |
| 10,000,128 | 91,198,200 | 45,599,100 | 3,215,818,752 | 3,228,569,600 |

| Source pass | Active f64 generation bytes | Active f32 generation bytes | F64 / f32 regret segment bytes | F32 zero-work restore, s |
|---:|---:|---:|---:|---:|
| 1,000,320 | 110,248,021 | 98,118,888 | 24,261,728 / 12,130,896 | 10.96 |
| 10,000,128 | 407,585,578 | 361,988,201 | 91,198,264 / 45,599,164 | 21.07 |

The regret segment includes a 64-byte header. Complete checkpoint savings include history, row and manifest storage, so they are substantially smaller than the 50% payload saving.

Conversion checks establish the stored representation at the mature boundaries. Independent from-empty training is required for cumulative policy qualification. Receipts under `m125-mixed/attempt-0001` are the two `prescreen-*` conversions, their zero-work verification and `initial-conversion-drift-*` analyses.

The separately rooted C2 diagnostic then advanced each f64 archive and its f32 conversion by exactly one 384-pass epoch with 16-worker W2 and the original cache grant. All four advanced states matched their independent zero-work restorations. Each format pair retained entirely matched row coverage, with no support or uniform-fallback changes.

| Boundary | Matched rows after epoch | Initial → continued equal-row mean TV | Continued max TV | F32 absorbed updates / widened-f64 addition losses |
|---|---:|---:|---:|---:|
| 1,000,320 → 1,000,704 | 1,238,884 | 8.2610e-10 → 8.2729e-10 | 6.4297e-8 | 0 / 5 |
| 10,000,128 → 10,000,512 | 4,720,353 | 8.5029e-10 → 8.5061e-10 | 3.3338e-8 | 2 / 15 |

The two absorbed changes at 10M totalled 2.0464e-12 chips. Widened binary64 addition lost 7.9581e-13 and 3.2117e-12 chips respectively. Underflow was zero at both boundaries. This separately measures immediate continuation drift alongside initial conversion drift, outside gated E timing. A wrapper timeout interrupted the original diagnostic invocation after successful operations had been journaled. The restarted invocation reused the immutable successful records, verified all endpoints and completed both drift analyses. Raw receipts, final immutable-source recheck and telemetry are in `target/verification/m125-continuation/continuation-summary.json` and its attempt directories.

A second synthetic stress selected the ten actual hottest semantic rows in the archived common trace by reference contribution visits (19–23 visits), with deterministic tie order and final native replay bits. It executed 163,840 synthetic updates over 40 actions and four sequences. Repeated tiny updates absorbed all 40,960 increments, totalling 31.75 chips of absolute absorbed mass and reaching a 2.0058-chip maximum error against f64. Alternating tiny updates absorbed the same absolute mass but had 0.007759-chip maximum error. Cancellation absorbed zero, with 0.005806-chip maximum error. Movement toward zero reached 1.305664-chip maximum error, 12 support losses, 13 gains and two uniform-fallback changes. These synthetic quantities describe the selected rows and sequences. Raw keys, per-action bits and exact calculations are in `synthetic-hot-row-stress.json` and `synthetic-hot-row-stress-summary.json` in the continuation evidence. Both focused diagnostic tests passed.

## Independent calibration resources

Seed-17 from-empty 96-pass training reached 100,032 passes with 186,945 rows and 459,410 live action slots in each format. The separate diagnostic runs matched all 1,810,817 actual opponent choices in canonical pass/event order through the complete horizon, including semantic keys, action order, 53-bit draws and chosen ordinals. No first sampled-choice divergence was observed in `training-choice-divergence.json`. The measured equal-slot and expanded equal-byte runs had the following costs.

| Resource | F64 equal slots | F32 equal slots | F32 equal payload bytes |
|---|---:|---:|---:|
| Reserved regret slots | 79,421,440 | 79,421,440 | 158,842,880 |
| Reserved regret bytes | 635,371,520 | 317,685,760 | 635,371,520 |
| Allocated history bytes | 1,443,364,944 | 1,443,364,944 | 1,443,364,944 |
| Allocated index/layout bytes | 1,075,870,176 | 1,075,870,176 | 1,075,899,264 |
| Peak prepared/merge category bytes | 1,889,516 | 1,889,516 | 1,889,516 |
| Peak worker category bytes | 111,259,072 | 111,259,072 | 111,259,072 |
| Peak card category bytes | 17,845,220 | 17,845,220 | 17,845,220 |
| OS process peak bytes | 2,471,739,392 | 2,153,938,944 | 2,471,227,392 |
| Enforced environment peak bytes | 3,204,255,744 | 2,886,209,536 | 3,203,944,448 |
| Active checkpoint generation bytes | 17,634,469 | 15,797,026 | 15,797,028 |

The expanded f32 geometry matched the equal-slot f32 learning boundary exactly. All three admission forecasts identified shard 131 row capacity as the first binding resource and reported 14,940,000 safe passes at the sampled state, under the frozen growth margin. Halving the regret stride therefore did not extend this projected binding-resource horizon. These forecasts are conditional on measured growth and separate from workload qualification. Raw per-category forecasts include all shard, prefix, layout, payload, scratch and disk limits.

The f32 continuation from 96 to 100,032 passes recorded 21 nonzero candidate changes absorbed in storage, with total absorbed mass about 3.02e-11 chips. Binary64 addition itself lost 17 updates, with total mass about 1.19e-11 chips. No underflow or nonfinite balance occurred. Per-street counts, process/environment peaks, equal-byte parity and forecasts are preserved in `memory-f32-equal-slot.json`, `memory-f32-equal-byte.json`, `equal-byte-forecast-gate.json` and the training receipts under `m125-mixed`.

## Independent seed-17 policy calibration

The frozen independent legal-probe corpus used seed 19100017. All 186,945 resident rows were shared across the two training runs, with no unique rows in either arm. Full-precision TV was measured before inference narrowing.

| Street | Distinct matched nonforced probe rows | Reference visits | Weighted mean TV | Weighted p99 TV | Gate |
|---|---:|---:|---:|---:|---|
| Preflop | 10,522 | 100,447 | 2.0151e-8 | 1.4877e-7 | Pass |
| Flop | 2,500 | 18,163 | 7.0727e-9 | 4.7247e-8 | Pass |
| Turn | 846 | 3,052 | 3.3694e-9 | 2.1242e-8 | Open, sparse |
| River | 196 | 317 | 8.9193e-10 | 1.6033e-8 | Open, sparse |

The independent probe/evaluation coverage was exactly equal in both calibration arms:

| Street | Focal exact / unseen-history / unseen-bucket | Opponent exact / unseen-history / unseen-bucket |
|---|---:|---:|
| Preflop | 100,447 / 362 / 32,378 | 646,981 / 10 / 2,820 |
| Flop | 18,163 / 1,067 / 6,403 | 92,307 / 72 / 510 |
| Turn | 3,052 / 1,850 / 4,291 | 38,499 / 90 / 285 |
| River | 317 / 1,728 / 1,444 | 20,072 / 50 / 171 |

Forced decisions are excluded from those coverage counts. The paired descriptive calibration evaluation matched all 120,000 hands across 20,000 duplicate-deal blocks and six focal-seat rotations per block. It matched 973,369 nonforced draw ordinals, including 171,502 focal draws, with no different ordinals and no divergent hand. The paired block result bytes were identical and descriptive mean utility difference was 0 mbb/hand. This is calibration seed evidence. The hierarchical utility gate requires the held-out training seeds.

The arithmetic, resource, recovery, platform and adequately sampled preflop/flop policy gates admitted held-out testing. Turn and river remain open by the frozen sampling thresholds. The detailed policy and sampling receipts are `calibration-gate.json`, `calibration-f32-sampling.json` and the retained `drift-*` / `reference-probes-*` evidence under `m125-mixed`.

## Held-out qualification

### 100,032 passes

All three frozen held-out seeds passed both adequately sampled streets. Every resident row was common within each format pair.

| Seed | Matched resident rows | Preflop weighted mean / p99 TV | Flop weighted mean / p99 TV | Street coverage |
|---:|---:|---:|---:|---|
| 29 | 187,528 | 1.958e-8 / 2.016e-7 | 6.447e-9 / 5.368e-8 | Preflop/flop pass, turn/river sparse |
| 43 | 189,606 | 1.725e-8 / 1.369e-7 | 6.363e-9 / 5.636e-8 | Preflop/flop pass, turn/river sparse |
| 71 | 185,243 | 1.690e-8 / 1.266e-7 | 7.730e-9 / 1.145e-7 | Preflop/flop pass, turn/river sparse |

The ordinary f64 cross-seed reference comparison had weighted mean TV 0.524–0.537 on preflop and 0.560–0.609 on flop, with p99 of 1 in both adequately sampled streets. These cross-seed differences provide context for the much smaller same-seed precision differences.

Each held-out arm was evaluated against the fixed 10M f64 lineup using the frozen duplicate-deal protocol. All 360,000 paired hands were identical across the three held-out seeds, with zero different ordinals among 2,923,948 matched nonforced draws. The paired hierarchical bootstrap produced mean 0.0 mbb/hand and a 95% interval [0.0, 0.0], clearing the lower-bound threshold of −5. The 10,000 replicates retained seed grouping and whole duplicate blocks. The stage admitted the 1,000,032-pass horizon. Full scorecards, coverage and sensitivity are in `held-out-100032.json` and the per-seed `drift-*` / `seed-variation-*` receipts.

### 1,000,032 passes

All three f64/f32 pairs reached the requested durable boundary under the frozen 96-pass schedule. Independent learning feedback had diverged substantially. The first failing seed was 29. Each adequately sampled street failed on all three seeds.

| Seed | Preflop weighted mean / p99 TV | Flop weighted mean / p99 TV | Turn weighted mean / p99 TV | River mean / p99 (sparse) |
|---:|---:|---:|---:|---:|
| 29 | 0.169607 / 0.941133 | 0.250157 / 1.000000 | 0.291802 / 1.000000 | 0.258457 / 1.000000 |
| 43 | 0.066797 / 0.496675 | 0.116101 / 0.633639 | 0.131115 / 0.775574 | 0.103348 / 0.855524 |
| 71 | 0.248648 / 1.000000 | 0.368371 / 1.000000 | 0.399605 / 1.000000 | 0.337620 / 1.000000 |

Preflop, flop and turn each had more than 1,000 distinct matched probe rows and 10,000 reference visits on each seed. River had 6,229–6,531 reference visits and remains sparse. The frozen limits are weighted mean TV 0.005 and p99 TV 0.05. Ordinary f64 cross-seed mean TV ranges were 0.384–0.386 preflop, 0.428–0.449 flop and 0.444–0.476 turn with p99 1 across these streets. This ordinary seed variation provides context, with the original same-seed gate unchanged.

| Seed | Matched resident rows | F64-only rows | F32-only rows | Divergent paired evaluation hands / 120,000 |
|---:|---:|---:|---:|---:|
| 29 | 1,001,010 | 240,261 | 242,949 | 30,349 |
| 43 | 1,150,515 | 63,839 | 63,207 | 14,510 |
| 71 | 845,256 | 404,379 | 411,017 | 40,765 |

First divergent paired choices are retained with semantic keys, action order, actor draw and policy probabilities. For example, seed 29 block 0, SB focal seat, actor draw 1 selected raise-to-250 in f64 and raise-to-10,000 in f32 from the same preflop key. The paired evaluation compared 360,000 hands, with 85,624 diverging. The paired hierarchical bootstrap produced mean +53.08 mbb/hand with 95% interval [−101.73, +186.98]. The required lower bound is strictly greater than −5 mbb/hand, so the utility gate failed as well. A positive point estimate with this interval cannot establish noninferiority.

| Seed | F64 process peak bytes | F32 process peak bytes | F64 / f32 live action slots |
|---:|---:|---:|---:|
| 29 | 2,495,705,088 | 2,178,686,976 | 3,038,497 / 3,045,156 |
| 43 | 2,496,602,112 | 2,177,093,632 | 2,971,808 / 2,970,416 |
| 71 | 2,496,901,120 | 2,178,502,656 | 3,059,256 / 3,074,233 |

All six runs met certified resource admission and their forecasts. The three f32 continuations recorded 7,394 absorbed storage updates with about 0.15365 chips total absorbed candidate-change mass, and 12,145 separate binary64 addition losses with about 4.66e-9 chips total lost mass. No underflow, nonfinite commit or numeric refusal occurred in the intended workload. Reserved regret bytes remained exactly 317,685,760 versus 635,371,520 for f64. The f32 process peaks were roughly 303 MiB lower, even though row trajectories had diverged.

Held-out evaluation fallback coverage was aggregated independently from all immutable block records. The 100K focal counts (exact, unseen-history, unseen-bucket) were 365,791 / 15,951 / 133,668 and opponent counts 2,396,508 / 649 / 11,381 in each format, identical seed by seed. At 1M the focal coverage differed as follows:

| Street | F64 exact / unseen-history / unseen-bucket | F32 exact / unseen-history / unseen-bucket |
|---|---:|---:|
| Preflop | 384,033 / 61 / 11,305 | 384,249 / 68 / 11,245 |
| Flop | 81,102 / 419 / 1,812 | 80,911 / 413 / 1,843 |
| Turn | 41,170 / 638 / 2,175 | 41,021 / 643 / 2,233 |
| River | 19,850 / 735 / 2,324 | 19,874 / 769 / 2,359 |

At 1M the aggregate opponent counts were 2,534,058 / 621 / 10,792 (f64) and 2,533,358 / 642 / 10,863 (f32). All per-seed, per-role and per-street counts, with source checksums verified while aggregating, are in `held-out-coverage.json`. Forced decisions are excluded.

The decisive failure concerns cumulative learning feedback. The initial mature conversion TV was below 2.8e-8. At 100K the seed-17 diagnostic traced identical training choices, and the held-out pairs matched resident rows and evaluation draws. At 1M the independently trained policies and visited semantic rows diverged. The exact raw receipts distinguish this progression from instantaneous narrowing and synthetic absorption.

The first held-out horizon passed, the second failed, and the third is unmeasured. No 10M from-empty held-out run, E benchmark or f32 Ryzen finalist repeat was dispatched. All declared seeds at the failing horizon and their paired utility evaluation were completed before closing the stage. The final gate and source identities are in `m125-mixed/summary.json`, `held-out-1000032.json` and the detailed per-seed `drift-*`, `seed-variation-*`, `utility-arm-*` and resource receipts. The pilot summary was retained separately before the held-out continuation. The continued driver binds the actual executed native verification scripts and source identity, and its conditional sustained timing uses the specified 32 workers. The frozen numerical and statistical gates were unchanged.

## Ryzen experiment — profile and isolated kernels

Native inventory observed Ryzen 9 9950X3D, 16 physical cores, 32 logical processors in one Windows processor group, a 96 MiB L3 domain with mask `0xffff`, a 32 MiB L3 domain with mask `0xffff0000`, full permitted mask `0xffffffff`, two SMT siblings per core, DDR5-6000 and High performance power plan. The harness derives placement from observed sharing masks and verifies actual affinity before work. Placement is experimental and restores prior masks. No changes were made to the normal scheduler selection.

F1 separately profiled W2 at 10M for ten 384-pass epochs. Component percentages describe summed worker time. All configurations reached the exact logical digest `2cffdc365344fc0229da02488f1672ee14277af1abe46cceb672ad155005c899` at 10,003,968 passes.

| Workers | Instrumented active seconds | Feature share | Nearest-centre share | Store lookup share | p50 / p95 chunk µs | Sampled migration lower bound |
|---:|---:|---:|---:|---:|---:|---:|
| 1 | 4.376 | 73.81% | 0.094% | 2.85% | 6,724 / 8,921 | 16 |
| 8 | 0.798 | 74.26% | 0.084% | 2.15% | 8,836 / 11,344 | 100 |
| 16 | 0.451 | 73.33% | 0.088% | 2.05% | 9,110 / 11,448 | 272 |
| 32 | 0.289 | 69.85% | 0.087% | 2.14% | 9,554 / 12,235 | 749 |

| Workers | Dispatch ms | Reduction ms | Prepare ms | Commit ms | Checkpoint seconds | Queue wait ms | Worker imbalance proxy ms |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 4,333.037 | 5.053 | 35.005 | 1.298 | 14.538 | 0 | 0 |
| 8 | 760.075 | 5.145 | 29.883 | 1.025 | 8.624 | 0 | 16.485 |
| 16 | 418.415 | 5.243 | 24.047 | 1.181 | 7.811 | 0 | 10.689 |
| 32 | 252.927 | 5.345 | 27.152 | 1.030 | 8.168 | 3.873 | 15.258 |

The slowest-worker cumulative chunk times were 4,266.599, 720.243, 372.718 and 205.350 ms respectively. Sampled cumulative worker CPU seconds were 4.219, 5.688, 5.563 and 6.031, with per-worker ranges 4.219–4.219, 0.656–0.750, 0.313–0.375 and 0.156–0.219 seconds. These coarse Windows CPU-time samples and the imbalance proxy are retained per worker. Direct barrier wait was unavailable.

| Workers | Table hits | Recomputations | Deal-local hits | Max occupied slots per worker | Logical reset bytes, MB |
|---:|---:|---:|---:|---:|---:|
| 1 | 118,636 | 25,388 | 36,822 | 2,621 | 9.4 |
| 8 | 110,195 | 33,829 | 36,822 | 519 | 75.5 |
| 16 | 105,757 | 38,267 | 36,822 | 295 | 151 |
| 32 | 102,231 | 41,793 | 36,822 | 181 | 302 |

The 1 MiB grant reserves 1,048,480 actual table bytes and 6,553 logical entries per cache. The maximum charged traversal scratch was 4,878,552 bytes per chunk and maximum output capacity was 22,928 bytes. The table reset charge is logical software-cleared capacity. Hardware traffic remains unavailable.

A supplemental compile-time diagnostic feature split direct evaluation, delta emission and chunk conversion using a separate release executable, SHA-256 `748813e09213b894d627e384184d155ad1b7ca3feb2c285eb4ef3a57bc8ebc47` from source `b2164601f7feac2b7505c5d3f6195c90dfee7685`. It reproduced the same F1 endpoint on all four worker counts and matched all 640 chunk component records per run. Feature-disabled builds retain the original normal path. Strict feature Clippy, the focused timing/request accounting test, Python parser tests and default CLI check passed.

| Workers | Direct evaluation | Delta emission | Chunk conversion | Lookup including second read | Residual worker time |
|---:|---:|---:|---:|---:|---:|
| 1 | 2.80% | 1.54% | 3.94% | 2.94% | 12.55% |
| 8 | 2.73% | 1.54% | 4.41% | 2.34% | 12.89% |
| 16 | 2.80% | 1.56% | 4.59% | 2.26% | 13.43% |
| 32 | 3.12% | 1.69% | 5.28% | 2.38% | 15.72% |

Exact tracked allocation requests across 3,840 passes per profile included 3,840 path requests, 36,656 action-value requests, 217,502 action-token collections, 8,673 delta-row capacity growths, 106,894 prefix growths and 36,656 visit growths. These are explicit software allocation requests. Full allocator events remain unavailable. Raw request sizes, capacity growth, worker CPU and barrier-tail observations are saved in `m125-ryzen-components/derived-components-summary.json` with the driver snapshot and source identity. The direct component shares do not establish a candidate capable of eliminating 5% of active time or 20% of measured worker/table allocation by restructuring one allocation site.

Feature computation had a material Amdahl upper bound. Nearest-centre scanning had an upper bound below 0.1% of measured worker time. The prototype therefore prepares the common five-card board and batches independent opponent-hand rank masks. Canonical f64 feature arithmetic, draw order and artifact bytes are preserved. The portable, AVX2 and AVX-512 paths select a checked function pointer once. The existing scalar feature path remains the unforced default. The release assembly contained 128-bit XMM operations in the portable loop, 256-bit YMM operations in AVX2 and 512-bit ZMM operations in AVX-512. The portable and AVX2 ABI frames were 88 and 72 bytes respectively, preserving XMM6–10 and XMM6–9, with no rank-mask spills within their bodies. AVX-512 had no frame or spills. Fixed batches pad valid tail lanes and ignore those outputs, so the mask kernel has no scalar tail. Intermediate rank classification remains scalar.

| Kernel | Median ns/feature flop | Turn | River | 10M active passes/s, 16 workers | 32 workers |
|---|---:|---:|---:|---:|---:|
| Existing scalar | 220,396 | 152,323 | 23,113 | 8,482 | 13,056 |
| Prepared portable | 194,265 | 137,471 | 19,454 | 9,664 | 15,111 |
| Prepared AVX2 | 194,240 | 139,065 | 19,448 | 9,673 | 15,064 |
| Prepared AVX-512 | 194,123 | 136,429 | 19,508 | 9,728 | 14,285 |

The corpus used the same deterministic inputs and produced one exact feature digest across twelve microbenchmarks. All eight clean screen trials reached the same exact 10M endpoint. Four forced-kernel diagnostic cases passed mid-epoch cancellation, durable checkpoint preservation, retry, independent zero-work restore and policy-byte comparison. These isolated clean observations screen candidates for the later paired confirmation.

PMU source enumeration succeeded, but the actual ETW capture failed with `NT Kernel Logger: Access is denied. (0x5).` AMD uProf CLI was unavailable. Consequently IPC, hardware miss levels, DRAM bandwidth, actual effective frequency per item and complete heap-allocation/touched-byte counters remain unavailable. Logical reset and allocation bytes are tracked separately and cannot establish cache residency. Queue wait was zero at 1, 8 and 16 workers and 3.873 ms at 32 workers (1.34% of instrumented active time). The measured queue contribution and component shares did not justify local-first queue or scratch-layout changes.

F1 receipts are in `m125-ryzen-profile-attempt2`, with the derived per-worker and cache summary in `derived-profile-summary.json`. Initial runtime source `3ddd96b` had executable SHA-256 `4a54184c1f6e119c285499b6849e63ee1176f4c386c07b6fa7f5461fb4c586ba`. F4 used the tagged candidate release in `m125-ryzen-kernels` and final assembly in `m125-ryzen-kernel-assembly-final`. PMU refusal receipts are in `m125-ryzen-pmu`. The F1 and F4 launch-time driver snapshots were not retained, although their runtime source/build identities and raw command receipts are preserved. The final screen and confirmation driver includes a launch-time source snapshot and hash.

## Ryzen placement screen

All eleven 10M placement cells reproduced the exact timed endpoint. Every requested experimental affinity was verified against its effective CPU mask. These are isolated preliminary active rates measured on the tagged f64 candidate with 1 MiB per worker.

| Workers | Placement | Active passes/s | Gain vs matched unpinned |
|---:|---|---:|---:|
| 1 | Unpinned | 884 | — |
| 8 | Unpinned | 4,969 | — |
| 8 | One thread per core, 96 MiB L3 | 6,111 | 23.0% |
| 8 | One thread per core, 32 MiB L3 | 6,189 | 24.6% |
| 8 | Four physical cores per chiplet | 5,972 | 20.2% |
| 16 | Unpinned | 8,600 | — |
| 16 | One thread per physical core across both chiplets | 10,471 | 21.8% |
| 16 | Both siblings, 96 MiB L3 domain | 8,047 | −6.4% |
| 16 | Both siblings, 32 MiB L3 domain | 8,564 | −0.4% |
| 32 | Unpinned | 11,970 | — |
| 32 | Both siblings across both chiplets | 13,700 | 14.5% |

The best placements reached approximately 7.00×, 11.85× and 15.50× the one-worker control at 8, 16 and 32 workers. Incremental active gains for the best placements were about 69% from 8 to 16 and 31% from 16 to 32. The 32 MiB domain narrowly led the eight-worker screen. The unavailable IPC, miss and effective-frequency counters prevent attributing the result to a particular cache or clock effect. Unpinned baseline variation across the isolated kernel and placement screens reinforces the paired confirmation requirement.

## Ryzen assignment-cache and interaction screen

The cache sweep used the verified fastest placement at each count. For enabled table sizes, W2 retained four deal-local entries and reset semantics. Review found that the original zero-grant control invokes the older fully uncached oracle and bypasses the deal-local entries as well. That row is an additional diagnostic. The native slot-size fixture measured 160 bytes per logical assignment slot, including its table storage.

| Cache grant per worker | Actual table bytes per worker | Entries | 16 physical-core workers passes/s | 32 pinned SMT workers passes/s |
|---:|---:|---:|---:|---:|
| Fully uncached legacy diagnostic | 0 | 0 | 3,311 | 4,202 |
| 64 KiB | 65,440 | 409 | 10,304 | 13,856 |
| 256 KiB | 262,080 | 1,638 | 10,437 | 13,714 |
| 512 KiB | 524,160 | 3,276 | 10,448 | 13,738 |
| 1 MiB | 1,048,480 | 6,553 | 10,405 | 13,691 |

Bypassing both caches reduced active throughput by about 68% at 16 workers and 69% at 32 workers. All enabled grants were within 1.4% of the 1 MiB observations at each count. Removing the full table can reduce charged aggregate worker scratch and table allocation by only about 13%, below the frozen 20% memory gate. A separate experimental zero-table path retains the deal-local entries for the prescribed comparison. It is explicitly enabled for a zero-table W2 executor and preserves the legacy fully uncached control. The corrected default-feature binary SHA-256 `f1ec5a3c6eee7c58ce0884be3340163c603bc392cea3e154df168c5e7da62ece` was built from source `295ad6bcc5ecdaed3acab2ffc56f357cb8f2bd23` in the isolated diagnostic checkout.

| Corrected table-disabled mode | Matched unpinned | Placed 1 MiB control | Placed zero table + deal-local passes/s | Regression vs placed table |
|---|---:|---:|---:|---:|
| 16 physical-core workers | 8,622 | 10,460 | 4,316 | −58.73% |
| 32 pinned SMT workers | 13,191 | 13,544 | 5,603 | −58.63% |

Both corrected profiles measured exactly zero heap-table bytes, 36,822 deal-local hits and 144,024 recomputations. The actual table allocation fell by 15.998 MiB at 16 workers and 31.997 MiB at 32 workers. The measured aggregate worker/table reduction was 13.055% at each count. The corrected cells passed exact endpoint, cancellation, retry, independent restoration and policy parity. The original fully uncached observations are retained separately as diagnostics. Neither corrected cell qualified as a speed or memory finalist, so the existing frozen finalist selection proceeded unchanged. The corrected experiment, same-binary matched controls and all raw telemetry are in `m125-ryzen-zero-corrected`. The release parity test, formatting, strict default and supplemental-feature Clippy, and seven focused Python tests passed.

| Workers / cache KiB | Table hits | Recomputations | Reset + init ms | Recompute worker-ms/pass |
|---|---:|---:|---:|---:|
| 16 / 64 | 105,874 | 38,150 | 1.387 | 0.896843 |
| 16 / 256 | 105,798 | 38,226 | 5.757 | 0.892316 |
| 16 / 512 | 105,830 | 38,194 | 9.626 | 0.887639 |
| 16 / 1024 | 105,814 | 38,210 | 17.794 | 0.918734 |
| 32 / 64 | 102,184 | 41,840 | 8.795 | 1.162471 |
| 32 / 256 | 102,270 | 41,754 | 19.328 | 1.206763 |
| 32 / 512 | 102,277 | 41,747 | 27.196 | 1.164958 |
| 32 / 1024 | 102,198 | 41,826 | 55.692 | 1.162068 |
| 16 / corrected 0 | 0 | 144,024 | 0 | 2.884516 |
| 32 / corrected 0 | 0 | 144,024 | 0 | 3.583776 |

Each separate ten-epoch profile recorded 36,822 deal-local hits. All enabled table sizes had zero evictions. The legacy fully uncached oracle made 180,846 assignments and did not instrument their recomputation time, so that timer is unavailable for those diagnostic rows.

The equal-aggregate-table comparison had 16,775,680 bytes at 16 × 1 MiB and 16,773,120 bytes at 32 × 512 KiB, with clean rates 10,405 and 13,738 passes/s respectively (+32.0%). Worker scratch, card allocations and process/environment peaks remain separately charged. The retained cache grant does not double-count the table in the worker-plus-table comparison.

The preliminary 16-worker combined portable kernel, one thread per physical core and 1 MiB table achieved 10,975 active passes/s (+27.6% over its matched unpinned control). Removing placement yielded 9,658 passes/s and removing the prepared kernel yielded 10,364 passes/s. The AVX2 and AVX-512 placement interaction rates were within 1.1% of the portable path, which remained the simpler portable dispatch finalist.

| Provisional speed finalist | Kernel | Active passes/s | Matched unpinned passes/s | Preliminary gain |
|---|---|---:|---:|---:|
| 8 workers, CPUs 16,18,…,30 on the 32 MiB domain | Existing | 6,189 | 4,969 | 24.6% |
| 16 workers, CPUs 0,2,…,30 across domains | Prepared portable | 10,975 | 8,600 | 27.6% |
| 32 workers, CPUs 0–31 | Prepared AVX-512 | 15,334 | 11,970 | 28.1% |

All provisional finalists use the original 1 MiB grant per worker. The 32-worker placement interaction selected AVX-512 after the portable result at 14,866 passes/s missed the frozen 3% portable preference narrowly. Its ablations measured 15,092 without placement and 13,681 without the prepared kernel. The equal-aggregate-table comparison charged 122.546 MiB at 16 × 1 MiB and 229.090 MiB at 32 × 512 KiB for worker scratch plus table. No standalone memory-gate finalist emerged.

The screen completed all 32 clean observations, ten separate cache profiles and the final control/placement interruption, retry, independent restore and policy-byte comparisons. Raw timing receipts, capacity/reset/hit/eviction and recomputation measurements, ablations, final affinity receipts, original source inventories and launch-time driver snapshot are in `m125-ryzen-screen`. These provisional speed finalists advanced to paired confirmation at both archived boundaries and the sustained workload.

## Ryzen paired confirmation

All fifteen cells completed with exact learning-state and resource parity. Each began with three interleaved pairs. The 8- and 32-worker 10M restart cells expanded to seven pairs under the original noisy-comparison rule. The frozen driver records both active and whole-command rates, the raw pairs, maximum process-peak ratios, actual worker scratch and assignment-table charges.

| Workers | Start | Mode | Pairs | Median active gain (pair range) | Median command gain | Control → finalist passes/s | Max process peak growth |
|---:|---:|---|---:|---:|---:|---:|---:|
| 8 | 1M | Same process | 3 | 22.84% (17.04–23.00%) | 4.79% | 8,685 → 10,669 | 0.024% |
| 8 | 10M | Same process | 3 | 25.46% (19.67–26.92%) | 2.97% | 4,866 → 6,013 | 0.099% |
| 8 | 1M | Restart | 3 | 23.05% (18.65–23.54%) | 4.15% | 2,270 → 2,374 | 0.026% |
| 8 | 10M | Restart | 7 | 25.06% (23.85–25.49%) | 2.91% | 1,073 → 1,103 | 0.059% |
| 8 | 1M | Sustained | 3 | 22.86% (21.98–23.13%) | 10.53% | 4,379 → 4,843 | 0.013% |
| 16 | 1M | Same process | 3 | 28.72% (28.48–29.64%) | 6.01% | 14,418 → 18,567 | 0.056% |
| 16 | 10M | Same process | 3 | 31.15% (30.26–39.01%) | 4.09% | 8,529 → 11,167 | 0.219% |
| 16 | 1M | Restart | 3 | 27.62% (25.22–27.77%) | 5.79% | 2,496 → 2,641 | 0.065% |
| 16 | 10M | Restart | 3 | 30.86% (30.22–32.04%) | 4.12% | 1,180 → 1,212 | 0.140% |
| 16 | 1M | Sustained | 3 | 29.94% (27.79–30.00%) | 10.61% | 5,533 → 6,101 | 0.136% |
| 32 | 1M | Same process | 3 | 15.23% (14.61–16.81%) | 1.43% | 21,118 → 24,366 | 0.076% |
| 32 | 10M | Same process | 3 | 11.85% (11.25–12.32%) | 1.84% | 13,504 → 15,167 | 0.054% |
| 32 | 1M | Restart | 3 | 18.17% (11.87–20.19%) | 2.99% | 2,658 → 2,747 | 0.058% |
| 32 | 10M | Restart | 7 | 10.68% (−13.64–14.27%) | 0.03% | 1,243 → 1,241 | 0.258% |
| 32 | 1M | Sustained | 3 | 7.64% (5.50–10.03%) | 1.91% | 6,497 → 6,531 | 0.146% |

Same-process rates in the table are active rates. Restart and sustained rates include the command wall-time and corresponding persistence work. Paired ratio medians can differ from ratios of the two absolute medians. The 8-worker 10M restart inclusive pair range was −0.51% to +7.15%. The 32-worker range was −2.98% to +5.47%. An inclusive speed-gain claim for either expanded 10M restart cell remains inconclusive. The consistent same-process 32-worker active gains support its separate active-speed gate. No median throughput regression exceeded 3%, and every process-peak pair remained within 0.259%. Worker/table allocation was unchanged because each confirmed finalist retained the original cache grant.

All three finalists passed the frozen active-speed gate, throughput tolerance, exactness and process-peak gates. None met the separate 20% aggregate worker/table memory gate. The one-worker sustained baseline completed at 1,304.8 passes/s. The independent receipt audit confirmed 107 successful observations, 53 matched pairs and three exact shared learning endpoints.

### Worker decision

| Workload | Qualified experimental recommendation | Measured wall passes/s |
|---|---|---:|
| Short restart from the 1M archive | 32 pinned SMT workers, prepared AVX-512, 1 MiB table per worker | 2,747 |
| Short restart from the 10M archive | 16 pinned physical-core workers, prepared portable kernel, 1 MiB table per worker | 1,212 |
| Sustained from the 1M archive | 32 pinned SMT workers, prepared AVX-512, 1 MiB table per worker | 6,531 |

The 1M short finalist was about 10.03% faster than the preceding 16-worker control. The 10M 16-worker finalist was within 3% of the fastest measured restart-inclusive rate and about 2.74% faster than the previous 16-worker control by median absolute rate. The 32-worker sustained finalist was the smallest qualified count within 3% of the best observed sustained rate. Its absolute median gain over the previous 32-worker control was approximately 0.53%, and the matched paired median gain was 1.91%. The much larger active gains are diluted by persistence and restoration.

| Selected workload | Active action slots/s, control → finalist | Inclusive action slots/s, control → finalist | Worker + table bytes per worker | Finalist median process / environment peak bytes |
|---|---:|---:|---:|---:|
| 1M short, 32 workers | 288,671 → 341,115 | 37,520 → 38,780 | 8,012,448 | 2,521,911,296 / 3,247,894,528 |
| 10M short, 16 workers | 247,776 → 323,328 | 34,202 → 35,139 | 8,031,156 | 2,559,348,736 / 3,268,894,720 |
| 1M sustained, 32 workers | 315,396 → 339,496 | 95,476 → 95,984 | 8,014,088 | 2,532,950,016 / 3,258,036,224 |

All per-cell absolute active and inclusive rates, action-slot rates and memory charges are available in `derived-confirmation-summary.json`, with the command timings retained in the raw receipts.

For an eight-worker constrained workload, the verified one-thread-per-core placement on the 32 MiB L3 domain also meets the speed gate. These are explicit Ryzen-specific experiment recommendations. The portable scheduling and equity defaults remain unchanged.

Raw observations, every pair including the seven-pair expansions, the confirmation, decisions, worker recommendations, derived audit JSON and immutable source/driver receipts are in `target/verification/m125-ryzen-confirm`.

## Final integration and handoff

The isolated supplemental profiling and retained-deal-local diagnostics were integrated as `61b7ac2` and `b75500b` after completion of the pinned qualification and confirmation runs. The final environment-isolation change clears experimental worker and equity settings from the numerical and C2 drivers. Final tested source is `d2f118157f49949a955f170326d5162d59da8f64`. The final default-feature release was built separately in `target/m125-final-build/release/rinnegan.exe`, SHA-256 `dcfd2b7ff7b3aeb74f494e341dd3cc9e020a96dd53d635b841a5a4373590feb4`. The original qualification executable at `target/release/rinnegan.exe` retained its pinned SHA-256. The measured workload receipts remain associated with their original runtime tags.

Final merged Windows verification passed 192 locked workspace tests, formatting, strict default and supplemental-feature Clippy, one focused supplemental profile test and the locked release build. Pinned Linux passed the final strict feature Clippy, targeted supplemental profile and corrected-zero release tests. The full 191-test native Windows/Linux suites and CPU Docker/interchange matrix above apply to the pinned measured runtime. All 45 Python tests passed (11 mixed precision, 18 integer, 7 scalability, 7 Ryzen and 2 continuation). Raw final logs are `target/m125-final-*.log`, `target/m125-final-tests.exit`, and `target/verification/m125-final-linux/`.

| Checkpoint | Final status |
|---|---|
| A–C | Implemented and verified, including typed arithmetic, resource accounting, durable recovery and mature diagnostic conversion/continuation |
| D | Completed calibration and both admitted held-out horizons, with mature policy and utility gates failed at 1,000,032 |
| E | Gated off by D. Fresh 10M held-out training and the f32 mature performance comparison remain unmeasured |
| F | Completed native f64 profiling, placement, cache, portable/SIMD screening, corrected zero-table diagnostic and frozen paired confirmation |

The hardware counter/heap and direct touched-page limitations remain explicit. Native exact parity, measured throughput and resource ceilings were verified with the available counters. No fresh 10M held-out training was dispatched after the gate failure. The 10M hardware cells restored existing verified archives and advanced only their prescribed short intervals.

Milestone 13 receives the unchanged qualified f64 default, the two exact archived f64 policy controls and the independently qualified optional Ryzen execution configurations. Policy-averaging accumulators should retain an independent representation and resource budget. The binary32 experiment and its measured mature gate failure remain available for reproducing bounded precision studies.
