# Milestone 12 — Phase 19 integer regret qualification

## Format decision

Retain **f64 for the qualified trainer**. The optional checked i32 implementation reduces allocated regret payload by exactly 50% at equal slots. Every scale failed a frozen promotion gate in the prescribed staged qualification.

| Units/chip | Common-delta bound | Mature range prescreen | Independent 100,032-pass policy gate | Decision for target workload |
|---:|---|---|---|---|
| 1 | Pass | Pass at both occupancies | Fail | Rejected |
| 4 | Pass | Pass at both occupancies | Fail | Rejected |
| 16 | Pass | Pass at both occupancies | Fail | Rejected |
| 64 | Pass | Numeric refusal at 10M | Stage closed | Rejected |
| 256 (stress) | Pass | Numeric refusal at 10M | Stress fixture | Rejected |

The 100,032-pass gate rejected scales 1, 4 and 16 on both adequately sampled streets (preflop and flop). Turn and river remain open for insufficient reference visits and matched rows. No scale advanced to held-out training at 100,032, 1,000,032 or 10,000,032 passes. Held-out utility intervals and the final-candidate 384-pass interleaved throughput matrix remain unmeasured. The approved preceding-stage gates prevented their dispatch.

The frozen contract is [integer-regrets-v1.md](../decisions/integer-regrets-v1.md). No change to the default format was made. Phase 18 and Milestone 11.5 retain their accepted results.

## Reproducible implementation and inputs

The qualified f64 baseline was rebuilt from detached `3e67fdc9c37f3d1b2eaf6b3eeab467782de0e639`. The candidate runtime was built from `3dbca2d081efd157ac5107d3b50aa6a30ef8ff8b`. Both used the locked release configuration, Rust 1.99.1 and the same dependency lockfile. Windows and Linux platform verification used this identical candidate runtime source. Subsequent commits refine evidence comparison, restartable qualification and the public arithmetic fixtures.

| Input | SHA-256 or verified manifest digest |
|---|---|
| Pinned Windows baseline executable | `88f3a727e02e6547519403b9413a74fbbb35061af181bbe084653bce6310f6ce` |
| Candidate Windows executable | `55806da21ad134c30da69b332370772df3a7184ab0c09c0d6df7f0f5be011da6` |
| Verified local12 model manifest SHA-256 | `9b7043eec5f501dd5b9892bfdd734b776f77848dd4fe4890e130af654653276c` |
| Archived 1,000,320-pass checkpoint manifest digest | `aabec7c5b7a17b564a9e5c432071a76bf63b47404f309a120595774066df69ff` |
| Archived 10,000,128-pass checkpoint manifest digest | `a090789aadbe60d9c3cc1e18ade5db2dfbb7251c30b01ae603f85fc869bc0826` |

The immutable inputs and every component/file SHA-256 are in `target/verification/m12-integer/integer-inputs.json`. The production archive remains under `Documents/poker-rinnegan/CorePlan/Verification/Evidence/Milestone-11-2026-12-20/attempt-2/production` on the qualification host. The original model is in `target/verification/p11-production-final/production-benchmark/data/cards/local12`.

The certified geometry used throughout the independent equal-slot and archived comparisons was 256 shards, 262,400 index slots per shard, 45,105,152 prefix nodes, 90,210,304 prefix lookup slots and 79,421,440 regret slots, with occupied action layouts. The 40 GiB internal ledger, enforced 48 GiB Windows Job Object, 3 GiB available-memory guard, 50 GiB free disk floor and 20% growth margin remained in force. Training used R1 with six-pass chunks. Common calibration and independent learning used 96-pass epochs. Mature reference, conversion and aggregate probes used 384-pass epochs. Mutable continuation used W2 with the accepted 1 MiB per-worker grant.

The opt-in config requires a supported scale, ties-even rounding and epoch-sum-v1 quantization. It keeps binary64 contribution reduction and checked signed integer publication. Integer checkpoints and inference files contain explicit numeric provenance. Native numeric refusals return exit 5 and include the offending semantic key, action, prior units, raw aggregate and rounded increment bits. Diagnostic conversion is a newly rooted checkpoint bound to an immutable source manifest.

## Compatibility and correctness

| Verification | Result | Receipt under `target/verification/` |
|---|---|---|
| Locked formatting and strict Clippy | Pass, Windows and Linux | `m12-windows-final`, `m12-linux` |
| Locked workspace tests | 169 passed on each native target, preserving 153 baseline tests | Both `workspace-tests.log` |
| Native Windows with verified local12 artifacts | Pass | `m12-windows-final/completed.json` |
| Pinned Linux x86_64 | Pass | `m12-linux/completed.json` |
| CPU Docker, read-only and capacity refusal | Pass | `m12-docker/completed.json` |
| Legacy native recovery matrices | 43 cases on each native target | Both `resident-recovery.json` |
| Integer micro at 96, 192, 288; 1, 8, 16, 32 workers; interrupted publication and retry; wrong scale/format | Pass | Both `integer-acceptance/frozen-workers.json` |
| Bidirectional R0 and R1 f64/i32 checkpoint interchange | Pass | `m12-windows-peer`, `m12-linux-peer` |
| Native/Docker/platform comparison | Pass | `m12-platform-parity-final/platform-parity.json` |
| Checked arithmetic, widened cancellation, malformed-checkpoint and typed-memory fixtures | Pass | Native workspace tests and Phase 19 vectors |

The integer micro export SHA-256 was `a1a971d88beca8619dd96fd1e90d30d4acb1b3071b6ffa3c31dece726ea25153` across Windows, pinned Linux and CPU Docker. Native interchange restored and continued both archive boundaries by the same-format digest and policy bytes.

Local diagnostic-fork identities differ because they bind the locally published source manifest, including host provenance. A separate shared-source conversion used Windows boundary 96 manifest `532e445c711669368de499b8261bdd066bb799aefd0f5b7b55586d62f0260901`. Both platforms produced logical digest `ea5a2966f1d7cac9e88874a39d59e0c4c56566258638574ea7ce81b693651eed` and native state digest `2a993e99216cfcaf0ca78353070b94ab767c66d6a77fc0bd011fce19033df166`. Zero-work restore and initial conversion drift matched exactly. Raw receipts are in `m12-shared-conversion`.

The initial native attempt found that a failed R1 publication left an immutable diagnostic with timing fields, causing a replay to fail when timings differed. The fix verifies logical state and ordered visit digests and archives the retry timing receipt separately while preserving the original. The next run exposed an R0 inventory regression; the correction retained its existing idempotent path. Both failed attempts are preserved in `m12-windows` and `m12-windows-retry`. Final native and cross-read runs passed. The strengthened public round-once and late multirow overflow fixtures were rerun with strict Clippy after the platform runs. The final checkout locked workspace run passed all 169 tests again (`target/phase19-final-workspace-tests.log`). The Python integer qualification harness passed 18 focused tests in its final version.

### Exact floating controls

Both independently rebuilt Windows binaries reproduced the archived f64 policy bytes.

| Timed endpoint | Baseline SHA-256 | Candidate SHA-256 |
|---:|---|---|
| 1,042,560 | `4cc58d96d7de6c5db345eddf1e9697484dd1486508b8de177155907e242e9af5` | Identical |
| 10,042,368 | `f93602bb11d8dc5d08df56bea61ed8d30d7734aa137642a2d50c05f68d9125c9` | Identical |

The controls restored the immutable archived states, ran 10 warmup and 100 timed 384-pass epochs with W2 and 16 workers, and independently exported current-v1 f32 policies. All four observations passed. These are compatibility controls.

## Numerical calibration

The seed-17 9,600-pass f64 trace contains 71,361 reduced semantic action updates over 59,115 distinct actions. The independent SQLite-backed exact dyadic oracle verified all per-action cumulative bounds for every scale. All 37,615 integral aggregates are exactly representable at scale one. Maximum measured multiplicity in this trace was three. The public fixtures demonstrate signed ties-even, repeated contributions in one epoch, zero-rounded row creation, widened cancellation, NaN and infinity refusal, and a late overflowing row after a valid staged write.

| Scale | Mean signed error (chips) | RMS (chips) | p95 absolute | p99 absolute | Max intermediate absolute | Nonzero updates rounded to zero | Lost absolute update mass (chips) |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 0.00673341 | 0.246253 | 0.500000 | 0.636199 | 3.107058 | 16 | 1.369158 |
| 4 | 0.00000923 | 0.049495 | 0.111111 | 0.132033 | 0.753282 | 13 | 0.092251 |
| 16 | 0.00001769 | 0.011722 | 0.024949 | 0.033433 | 0.167771 | 12 | 6.45e-12 |
| 64 | 0.00000104 | 0.002953 | 0.005787 | 0.008073 | 0.063854 | 12 | 6.45e-12 |
| 256 | -0.00000068 | 0.000714 | 0.001443 | 0.001929 | 0.012836 | 12 | 6.45e-12 |

The error bounds compare against exact sums of the *same* binary64 reduced aggregates. Independent-training policy metrics cannot use these bounds once their trajectories diverge.

### Mature range and initial conversion drift

Both archived f64 boundaries were additionally traced on isolated copies for one 384-pass epoch. The conservative per-street positive/negative increment extrema, contribution multiplicities and signed headroom comparison are archived as `mature-aggregate-prescreen` observations. The six successful conversions for scales 1, 4 and 16 passed both headroom checks. Scale 64 and scale 256 converted at 1M but refused at 10M, before publishing any integer destination generation.

| Scale | Min/max units at 1M | Min/max units at 10M | Max single conversion error at 10M (chips) | Positive support lost at 10M | Uniform-fallback changes at 10M |
|---:|---:|---:|---:|---:|---:|
| 1 | -6,869,427 / 352,797 | -43,075,325 / 785,131 | 0.5 | 3,208 | 844 |
| 4 | -27,477,708 / 1,411,189 | -172,301,300 / 3,140,524 | 0.125 | 2,879 | 720 |
| 16 | -109,910,830 / 5,644,756 | -689,205,201 / 12,562,094 | 0.03125 | 2,822 | 718 |
| 64 | -439,643,321 / 22,579,023 | Refused | — | — | — |
| 256 | -1,758,573,286 / 90,316,091 | Refused | — | — | — |

The mature aggregate probes showed maximum multiplicity three at 1M and seven at 10M. The largest measured increment magnitude at 10M for scale 16 was 572,000 units. Its most negative prior value left 1,458,278,447 units of headroom; including the measured preflop increment left 1,457,790,447 units of conservative negative headroom. The first 10M scale-64 failure was preflop, empty public path, actor 3, bucket 3, raise-to 10,000, attempted generation 26,042, prior units zero, aggregate bits `0xc1826fd387b50df4`, rounded increment bits `0xc1e26fd387c00000`. Scale 256 refused at the same generation, actor and action on bucket 61, aggregate bits `0xc17f1ffe9dded87d`, rounded increment bits `0xc1ff1ffe9de00000`. These deliberate range refusals are retained separately from successful training.

The conversion scan measures initial changes in the same frozen state. It preserves all row keys and action layouts. Conversion wall time at 1M was 16.3–17.4 s for scales 1/4/16, and 41.0–42.2 s at 10M. Conversion time is separate from recurrent training or restart throughput.

## Independent learning and policy scorecard

All four seed-17 runs started empty and committed 1,042 epochs (100,032 passes) with the fixed 96-pass learning schedule. The candidate runs completed without numeric refusal and no stored values reached 50%, 75%, 90% or 95% of signed range.

| Scale | Minimum units | Maximum units | Maximum absolute increment (units) | Maximum multiplicity |
|---:|---:|---:|---:|---:|
| 1 | -726,581 | 169,631 | 80,050 | 4 |
| 4 | -3,295,849 | 640,894 | 320,200 | 4 |
| 16 | -13,183,397 | 2,563,564 | 1,280,800 | 4 |

Probe weights were collected from the independent frozen reference on seed 19100017, using 20,000 physical duplicate-deal blocks and six focal-seat rotations against five identical verified 10M f64 opponents. The probe digest was verified against independently reconstructed reference policy bytes.

| Scale | Exact semantic-row intersection | f64-only | i32-only | Union |
|---:|---:|---:|---:|---:|
| 1 | 117,150 | 69,795 | 69,532 | 256,477 |
| 4 | 133,282 | 53,663 | 53,148 | 240,093 |
| 16 | 133,282 | 53,663 | 53,148 | 240,093 |

The following matched-row total-variation (TV) scorecard preserves the predeclared adequacy rule of at least 1,000 distinct matched nonforced rows and 10,000 reference visits. The frozen limits are weighted mean TV ≤ 0.005 and weighted p99 TV ≤ 0.05.

| Scale | Street | Matched probe rows | Reference visits | Weighted mean TV | Weighted p99 TV | Equal-row mean TV | Gate |
|---:|---|---:|---:|---:|---:|---:|---|
| 1 | Preflop | 8,711 | 95,705 | 0.278236 | 1.000000 | 0.115723 | Fail |
| 1 | Flop | 1,977 | 16,135 | 0.432407 | 1.000000 | 0.111241 | Fail |
| 1 | Turn | 574 | 2,124 | 0.340737 | 1.000000 | 0.059182 | Sparse |
| 1 | River | 110 | 190 | 0.150942 | 1.000000 | 0.027582 | Sparse |
| 4 | Preflop | 9,057 | 96,542 | 0.242662 | 1.000000 | 0.081060 | Fail |
| 4 | Flop | 2,082 | 16,449 | 0.322335 | 1.000000 | 0.078088 | Fail |
| 4 | Turn | 648 | 2,465 | 0.276490 | 1.000000 | 0.042134 | Sparse |
| 4 | River | 128 | 199 | 0.111773 | 1.000000 | 0.018792 | Sparse |
| 16 | Preflop | 9,057 | 96,542 | 0.242663 | 1.000000 | 0.081060 | Fail |
| 16 | Flop | 2,082 | 16,449 | 0.322333 | 1.000000 | 0.078087 | Fail |
| 16 | Turn | 648 | 2,465 | 0.276491 | 1.000000 | 0.042132 | Sparse |
| 16 | River | 128 | 199 | 0.111774 | 1.000000 | 0.018792 | Sparse |

The all-probe weighted mean TV including actual unseen-history/unseen-bucket fallback was 0.238627/0.353971/0.176271/0.053327 for scale one across preflop through river, 0.207215/0.276420/0.154147/0.052688 for scale four and 0.207215/0.276419/0.154147/0.052688 for scale 16. The reference focal coverage for those streets was respectively 100,447/362/32,378, 18,163/1,067/6,403, 3,052/1,850/4,291 and 317/1,728/1,444 exact/unseen-history/unseen-bucket visits. Forced counts were zero for this focal probe.

The full precision scorecards with sign transitions, support gains/losses, absolute and signed regret errors, lost probability mass, fallback, maximum action error, top-action changes, worst semantic keys and p50/p95/p99/max by street, action width and visit-frequency group are preserved in `target/verification/m12-integer/attempt-0002/`.

- `drift-abd27e6750e152274f5d-try1.json` (scale 1).
- `drift-75936412574d921d8fb7-try1.json` (scale 4).
- `drift-ea4f16800dd9c45c71df-try1.json` (scale 16).

The equal-row preflop absolute regret-error p99 was 40,200 chips for scale one and about 34,924 chips for scales four and 16. Scale four and 16 share the same sets of visited rows despite their fourfold quantization difference. The comparison with the small exact common-trace errors demonstrates the scale of learning feedback and sampled-trajectory changes after divergence. The fixed-policy sampler fixtures require the same action ordinals for identical probability vectors and half-open boundary draws; these passed.

## Measured memory and checkpoints

### Equal slots

On the archived states, checked offline conversion held exact row and slot occupancy fixed. At 1,000,320 passes there were 1,238,509 rows and 3,032,708 live slots; at 10,000,128 there were 4,720,247 rows and 11,399,775 live slots. The allocated payload was exactly 635,371,520 bytes for f64 and 317,685,760 bytes for i32 at either occupancy. No parallel floating payload is retained.

| Boundary | f64 live regret bytes | i32 live regret bytes | f64 regret file (including 64-byte header) | i32 regret file (including 64-byte header) |
|---:|---:|---:|---:|---:|
| 1,000,320 | 24,261,664 | 12,130,832 | 24,261,728 | 12,130,896 |
| 10,000,128 | 91,198,200 | 45,599,100 | 91,198,264 | 45,599,164 |

History and row segment sizes were identical within each paired conversion. At 1M they were 10,432,234 and 75,549,113 bytes, and at 10M they were 28,447,192 and 287,935,131 bytes. Combined segment bytes fell from 110,243,075 to 98,112,243 at 1M, and from 407,580,587 to 361,981,487 at 10M. Manifests and pointers add separate format and provenance bytes.

The independent 100,032-pass equal-slot runs recorded the following measured working-set and Job Object peaks. Different learning trajectories changed actual live row counts.

| Format | Rows | Live slots | Allocated payload (bytes) | Live payload (bytes) | Process peak (bytes) | Job peak (bytes) | Final checkpoint bytes |
|---|---:|---:|---:|---:|---:|---:|---:|
| f64 | 186,945 | 459,410 | 635,371,520 | 3,675,280 | 2,471,469,056 | 3,204,608,000 | 17,634,565 |
| i32 S=1 | 186,682 | 458,956 | 317,685,760 | 1,835,824 | 2,153,426,944 | 2,885,468,160 | 15,764,601 |
| i32 S=4 | 186,430 | 458,374 | 317,685,760 | 1,833,496 | 2,153,828,352 | 2,885,820,416 | 15,759,155 |
| i32 S=16 | 186,430 | 458,374 | 317,685,760 | 1,833,496 | 2,154,164,224 | 2,886,275,072 | 15,759,151 |

All category charges fit the same independent reservations. The process peak decreased by approximately 12.8–12.9% and the Job peak by approximately 10.0%. The smaller touched-page reduction compared with the payload ratio reflects the shared index, prefix and other categories. The limiting forecast resources at the final measured intervals were row capacities in shard 131 for f64, shard 121 for scale one and shard 123 for scales four and 16. Safe projected additional spans with the 20% margin were 14,940,000, 14,426,112, 11,010,432 and 11,010,432 passes respectively. Those resource projections were diagnostic evidence and did not authorize learning-quality promotion.

### Equal bytes

The scale-one resource-only experiment doubled the regret geometry from 79,421,440 to 158,842,880 slots, holding shard and prefix capacities, occupied layout, ledger, schedule and seed fixed. It committed 100,032 passes and preserved the exact equal-slot scale-one logical digest. Allocated payload matched the f64 control at 635,371,520 bytes. The process peak was 2,471,202,816 bytes and Job peak 3,204,329,472 bytes. Occupied index allocation was 1,075,899,264 bytes versus 1,075,870,176 for f64. The forecast remained limited by shard 121 at 14,426,112 safe additional passes. Increased regret-slot capacity alone did not increase the limiting shard capacity.

Width-aware geometry is independently tested beyond u32 with synthetic addressing and allocation arithmetic, including the occupied-layout slab directory and 48-bit descriptor range. Live geometry was increased only to the admitted 158,842,880 slots in this resource experiment. All allocated/live categories, peak grants and forecasts are preserved in `memory-s1-equal-byte.json`. The equal-byte experiment is resource evidence separate from the rejected learning candidate.

## Calibration sampling and utility

The seed-17 pilot policies were exported and evaluated as separate admitted arms on the independent calibration corpus (seed 19100017, 20,000 physical duplicate-deal blocks, six focal rotations). The same frozen five-opponent lineup and deterministic physical-seat draw streams were used for each arm. Every block passed legal play and chip conservation checks. The visit sidecars retain exact actions, semantic keys, lookup categories, ordered probability vectors and actor draw indices.

| Scale | First differing visit in calibration evaluation | f64 action | i32 action | Descriptive calibration difference (mbb/hand) |
|---:|---|---|---|---:|
| 1 | Block 0, BTN, preflop, bucket 8, visit 3 | Call | Raise-to 250 | +186.939 |
| 4 | Block 0, SB, preflop, bucket 9, visit 15 | Fold | Call | +170.546 |
| 16 | Block 0, SB, preflop, bucket 9, visit 15 | Fold | Call | +170.525 |

The reference scale-one visit used the unseen-bucket uniform fallback [0.25, 0.25, 0.25, 0.25]; the integer policy found the same exact key and generated [0, 0, 0.873767, 0.126233]. Both used the first draw of the focal physical seat. At the scale-four/16 first divergence both formats found the same key. The reference policy had [1, 0, 0, 0], while the integer policies had approximately [0.23359, 0.67610, 0.09031, 0]. The exact first divergent independent-training epoch remains unmeasured. These evaluation records establish generated-policy sampling differences with identical initial deck and draw streams, and the fixed-policy sampler tests establish ordinal parity for identical vectors.

The matched-prefix draw sensitivity analysis compared nonforced visits at identical keys, actor and draw index until the first divergent action in each rotation. It then drained the remaining visits independently, covering 120,000 rotations per arm.

| Scale | Differing actions / matched nonforced draws | Overall sensitivity | Focal differing / matched draws | Focal sensitivity | Rotations with divergence |
|---:|---:|---:|---:|---:|---:|
| 1 | 40,271 / 788,887 | 5.105% | 40,271 / 144,499 | 27.869% | 40,271 |
| 4 | 35,375 / 813,680 | 4.348% | 35,375 / 147,610 | 23.965% | 35,375 |
| 16 | 35,375 / 813,680 | 4.348% | 35,375 / 147,610 | 23.965% | 35,375 |

Frozen opponents selected identical actions for all matched draws (644,388 at scale one, 666,070 at scales four and 16). The denominator is the common trajectory prefix and the score is conditioned on matched draws. Per-street and role counts are in the derived matched-prefix-v1 scorecards.

The descriptive calibration differences are isolated from the frozen held-out utility gate. They were measured on one calibration training seed and do not supply a held-out hierarchical confidence interval. The policy-qualification refusal remains in force. Raw receipts `calibration-s1-sampling.json`, `calibration-s4-sampling.json` and `calibration-s16-sampling.json` include complete focal/opponent coverage, paired visit checksums and the exact first divergence.

The planned held-out evaluation uses independent seeds 29, 43 and 71, 20,000 duplicate-deal blocks per seed, six seat rotations, and 10,000 deterministic hierarchical bootstrap replicates. This gate was closed by calibration policy refusal. The held-out utility noninferiority lower-bound criterion of -5 mbb/hand remains unmeasured. No repeatable i32 mature throughput slowdown can be estimated without the final-candidate interleaved experiments. Dirty-page/memory-bandwidth counter observations were unavailable. The raw mature f64 controls and isolated conversion timings are retained.

## Evidence and continuation

The staged driver is [integer_regrets.py](../../scripts/verification/integer_regrets.py). Its journal, format decisions, raw admission/refusal receipts, exact trace databases, immutable inventories, model and executable hashes, per-command timings, and all scorecards are under `target/verification/m12-integer`. Each command was admitted separately through the existing Windows launcher. Early host refusals remain archived. The restart reused successful checkpoints and exact same-format observations, then retried unchanged durable inputs with bounded backoff when certified available-memory headroom recovered. The resource constraints were preserved.

The independent final evidence audit is `target/verification/m12-integer/completion-audit.json` (reproduce with its accompanying `completion-audit.py`). It passed, verifying the immutable source inventories, all four historical hashes, all six platform/interchange completions, 15 retained policy/probe/block/visit artifacts and same-format equal-byte digest. The journal includes 62 observations, including 54 successful stages, six archived stage refusals and two expected numeric refusals. The 65 dispatched native qualification commands returned 55 successes, eight resource refusals and two expected numeric refusals. Every command verified the 48 GiB job grant, and the maximum observed Job Object charge was 3,266,748,416 bytes.

The reproduction command takes the pinned baseline, candidate and immutable archive paths.

```powershell
python -B scripts/verification/integer_regrets.py `
  --out target/verification/m12-integer `
  --baseline C:/Users/xeuse/repos/poker-rinnegan-p12-reference/target/release/rinnegan.exe `
  --executable target/verification/m12-windows-final/native-executable/rinnegan.exe `
  --one-million <archived-1m-run> `
  --ten-million <archived-10m-run> `
  --model-directory target/verification/p11-production-final/production-benchmark/data/cards/local12 `
  --phase all
```

The same `--out` retains completed observations and refuses changed immutable input or executable hashes. The native, Docker and peer verification receipts use the established commands in [the verification harness](../../scripts/verification/README.md), with Phase 19 numerical and lifecycle markers. Platform comparison additionally requires `--shared-conversion` receipts from two conversions of the same Windows archived R1 boundary-96 manifest, followed by zero-work restores. The portable configs can be regenerated with [shared_conversion.py](../../scripts/verification/shared_conversion.py); raw results are under `target/verification/m12-shared-conversion`.

## Phase 20 handoff

The checked integer numerical contract, typed store, independent checkpoint format and diagnostic tooling are implemented and available for explicit opt-in experiments. The accepted f64 trainer and current-policy export remain the qualification reference for Phase 20. The measured strategy drift precludes recommending any tested scale for the intended independent training workload; the unmeasured held-out utility and mature integer performance gates remain visible. A future integer qualification must establish adequate policy quality and headroom under independently frozen gates before default promotion.
