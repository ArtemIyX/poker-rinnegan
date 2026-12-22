# Milestone 18.6 — High-performance blueprint inference

The approved baseline is `256b2317850108bfb31a9800978710e4bc78882a` on `P-18-runtime`. The [frozen protocol](../decisions/runtime-inference-v1.md) and its machine-readable companion were committed before timing in `dc032c4`. The existing legacy general default, prior qualified release and Milestone 18.5 workload recommendations remain authoritative until fresh paired gates establish a qualified alternative.

## Implementation

- Relative16 supports all six block sizes (8, 16, 32, 64, 128 and 256), preserving offset-overflow splits and complete block checksums. A bounded ordinal directory supports worker-local and sharded shared FIFO caches. The original linear FIFO path remains available as a control.
- Sessions share the validated immutable index. Unix file sessions use positional reads. Windows sessions independently reopen and verify descriptor identity and the envelope. Cache miss reads and verification occur outside shard locks. Invalidations prevent stale fills.
- Resident snapshots reserve and load a single owned payload, validate the same bytes queried by workers, and retain snapshot semantics after source replacement. The guarded Windows mapped backend admits verified local NTFS files only under a live read-only sharing lease. Ordinary Linux mappings refuse explicitly. Strict source audit streams verification.
- Row and visible-query batches retain ordered per-item results, duplicate requests and exact action probabilities. Reuse shared validated public history while validating individual private cards. Persistent workers have synchronized starts, stable request IDs, bounded windows and aggregate live memory reservations.
- Production action-distribution lookup is measured separately from historical coverage. The legacy blueprint format, policies and trainer behavior are preserved.

## Candidate and commit identities

| Commit | Scope |
|---|---|
| `dc032c4` | Freeze runtime inference protocol |
| `245db36` | Bounded reader configuration |
| `aeeddfb` | Compact block lookup and cache optimization |
| `dbf0fd8` | Resident and guarded mapped payloads |
| `4ee56ee` | Independent worker reads and payload integration |
| `5fd9585` | Batched and parallel inference, acceptance fixtures |
| `e306d36` | Qualification tooling and independent checks |
| `6b0abf3` | Aggregate concurrent query-memory reservation correction |

The payload module preceded worker integration to keep the interdependent implementation scoped. The measured candidate is `6b0abf3ecdadc80d073c59169a785df187a4f0f9`.

## Independent review

The core review and native release build passed. Integrated review identified a high-severity static-headroom race allowing concurrent replays to exceed the aggregate query memory budget. The correction introduced checked atomic RAII reservations, reused across the internal replay operations. A deterministic test demonstrates refusal with otherwise spare worker slots and successful reuse after completion and cancellation. A fresh independent correction review passed with no actionable findings.

Reports and build/test evidence are retained in `.agent/reviews/m18-6-core2/`, `.agent/reviews/m18-6-integration/` and `.agent/reviews/m18-6-correction/`.

## Platform verification

The sealed [platform summary](../../target/verification/m18-6/platform-6b0abf3/summary.json) binds candidate `6b0abf3` and the locked Rust 1.99.1 toolchain. The Linux image was pinned to `rust:1.99.1-bookworm@sha256:4715c3ad743951a3cea90e8b432f2a17e0ef5f3f3c3abf75108879e783b396f0`.

| Gate | Native Windows | Pinned Linux |
|---|---|---|
| Locked release workspace | 291 passed, 1 ignored, 0 failed (71 suites) | 291 passed, 1 ignored, 0 failed (71 suites) |
| Strict Clippy and formatting | Pass | Pass |
| Arena dependency boundary | Pass | Pass |
| Runtime acceptance | Eight named scenarios plus concurrent reservation regression | Same nine scenarios |
| Focused milestone suites | Pass | Pass |
| Independent Python checks | 117 passed | — |

The exact f32 and u8 blueprint SHA-256 values were reproduced bidirectionally (`c233e84621baa7c60e2d1407086ec47cd4487b47a4c47d52f6bf71195efbe8a6` and `5dd69e44439a33ba7d2360500ccbe7e2d867d99c10283eb03f39644b70051184`) alongside coverage over 141 frozen queries, four fixed visible queries and detached simulation seeds 29 and 43. The restricted two-CPU, 512 MiB Linux Docker replay passed eight additional runtime comparisons across both encodings, file and resident backends, and one and four workers. Each reproduced the 766-row canonical stream digest.

| Executable | SHA-256 |
|---|---|
| Windows | `735e313bb38ec2a8923765f3c331abeacf442d45322bed1f89e93dc2c04ca9c1` |
| Pinned Linux | `7060b283ac40af157b04062bc6295deb565c94c03b4ce1649663933db20071c0` |

Platform verification elapsed 199.101 seconds, retaining 16,303,421 evidence bytes. Free disk before and after was 745,966,071,808 and 744,063,819,776 bytes respectively. Platform build and test measurements are separate from clean timing. The measured study uses the exact sealed Windows executable.

## Measured qualification

The persistent study resides at `target/verification/m18-6/study-6b0abf3/`. It binds the frozen protocol, exact platform-tested Windows executable, source and verification-tool hashes and immutable input inventories. The legacy and 18.5 controls run from the same executable.

### Primary screening

Micro f32/u8, matched 100,032-pass f32/u8 and 1,042,560-pass snapshot screens completed before the primary snapshot. Every primary screen reproduced the same 4,728,411-row canonical stream digest `6f7f7ba9376fac5a4f7a01fcbb4218ae492eceecbd355dc1508975274f3575b2`. The legacy index allocated 189,136,440 bytes.

| Relative16 block rows | Index bytes | Index reduction | Linear FIFO screening score (row lookups/s) |
|---:|---:|---:|---:|
| 8 | 42,555,734 | 77.50% | 115,953 |
| 16 | 26,006,278 | 86.25% | 97,068 |
| 32 | 17,731,550 | 90.62% | 94,193 |
| 64 | 13,594,214 | 92.81% | 92,771 |
| 128 | 11,525,518 | 93.91% | 80,377 |
| 256 | 10,491,198 | 94.45% | 66,844 |

The screening score is the geometric mean of the original random and concurrent row throughput. It selects finalists and does not establish a general recommendation. The eight-row configuration fails the index gate.

| Frozen finalist | Index bytes | Screen reader allocation and reservations (bytes) | Screening score (row lookups/s) |
|---|---:|---:|---:|
| File, 128 rows, 16 MiB sharded cache | 11,525,518 | 38,034,842 | 155,245 |
| File, 256 rows, 16 MiB sharded cache | 10,491,198 | 37,532,478 | 114,975 |
| Owned resident, 256 rows, zero cache | 10,491,198 | 341,366,213 | 3,785,519 |
| Guarded mapped, 256 rows, zero cache | 10,491,198 | 341,366,213 | 4,029,775 |

The snapshot payload is exactly 320,606,559 bytes. Mapped bytes are conservatively charged even when actual OS residency differs. The final candidate list was sealed before held-out timing in `finalists.json`. All screen configurations and their admission status are recorded in `screens/`. Combinations outside those screen and finalist cells remain unmeasured.

### Paired results

The seven-pair Milestone 18.5 Relative16 256-row/16-MiB control reproduced its random-row regression. The fresh median retained reader allocation was 27,348,902 bytes at 94.45% index reduction. Random throughput was 22.56% of matched legacy (p95 351.72%). Four-thread row throughput was 32.72% (p95 28.41%). Production full-query throughput was 121.29% with one worker and 167.75% with four workers (p95 90.61% and 64.60%). Repeated and sequential throughput were 352.59% and 310.26%. The four-primary geometric-mean score was 0.622565. The frozen seven-pair noise rule leaves the general verdict inconclusive, with random throughput and latency gates also missed. The prior workload-specific recommendation remains valid.

The Relative16 128-row sharded cache completed seven pairs with 93.91% index reduction and a median reader memory total (including reservations) of 38,034,171 bytes. Median paired four-thread row throughput recovered to 136.85% of legacy, but single-thread random throughput remains 29.77%. The random and concurrent comparisons remained noisy at seven pairs. The single- and four-worker production query gates passed without residual threshold noise, at 122.19% and 173.15% of legacy respectively. Repeated and sequential throughput were 736.8% and 498.2%. The four-primary geometric-mean score was 0.963543. The general verdict is inconclusive, and the random gate fails. Both held-out visible corpora, the byte-identical classification and top-32 reconstruction, all five worker-count cells and all four private range batches passed exactness. The measured scaling selection is 16 row workers and 32 full-query workers.

The Relative16 256-row sharded cache also completed seven pairs with 94.45% index reduction and a median reader memory total (including reservations) of 37,534,008 bytes. Median paired four-thread row throughput was 119.48% of legacy, while single-thread random throughput was 24.14%. Median p95 ratios were 326.6% and 38.8% respectively. Both production full-query gates passed steadily at 123.55% and 177.79% throughput (p95 87.9% and 61.0%). Repeated and sequential throughput were 779.9% and 560.7%. The general verdict is inconclusive, and the random gate fails. Both held-out corpora, historical diagnostics, top-32 reconstruction, all worker-count cells and private range batches passed exactness. The measured scaling selection is 16 row workers and 32 full-query workers.

The owned resident finalist completed seven pairs with 94.45% index reduction and a median reader memory total (including aggregate reservations) of 341,451,177 bytes. Random throughput reached 677.5% and four-thread random throughput 3,558.7% of matched legacy (p95 11.67% and 0.833%). Production full-query throughput reached 123.48% and 177.88% (p95 88.2% and 60.0%). Repeated and sequential throughput were 838.5% and 693.7%. All four median throughput and p95 gates passed, and the geometric-mean score was 4.7971. Nevertheless all four primary comparisons retained ratio spreads above the frozen 10% limit after seven pairs. The general verdict is inconclusive. Canonical rows, historical classifications, top-32 ranking, both held-out corpora, all worker-count cells and private range batches reproduced exactly. The smallest measured worker choices within 3% of best sustained throughput were 32 for row and full-query work.

The guarded Windows mapped finalist completed seven primary pairs and matched the full canonical and production lookup digests. It achieved 94.45% index reduction, with a conservative median reader memory total (including the mapped view and reservations) of 341,451,177 bytes and descriptive four-primary geometric-mean score 4.929750. Independently reconstructed medians from the 42 sealed primary row and visible-query logs show random throughput at 709.5% and four-thread random throughput at 3,808.8% of matched legacy (p95 11.67% and 0.794%). Production full-query throughput was 122.94% and 177.77% (p95 86.28% and 61.68%). The historical classification file was byte-identical. All median gates pass, but ratio noise remains and the frozen wall-time reserve precluded mapped ranking reconstruction, held-out visible queries, worker scaling and private range batches. The sealed verdict is **incomplete**, with reason `wall time reserve would exceed budget`. These primary observations remain descriptive and cannot establish a recommendation. Ordinary Linux mapping remains explicitly unsupported.

### Matched primary ratios

Each cell gives the median paired throughput ratio / p95 latency ratio against matched legacy. Ratios above 1 increase the measured quantity. All candidates used seven pairs under the frozen extension rule.

| Configuration | Random | Concurrent random | Full query 1 worker | Full query 4 workers | General verdict |
|---|---:|---:|---:|---:|---|
| 18.5 Relative16 256 / 16 MiB | 0.226 / 3.517 | 0.327 / 0.284 | 1.213 / 0.906 | 1.678 / 0.646 | Inconclusive |
| File 128 / 16 MiB sharded | 0.298 / 2.651 | 1.368 / 0.359 | 1.222 / 0.884 | 1.732 / 0.622 | Inconclusive |
| File 256 / 16 MiB sharded | 0.241 / 3.266 | 1.195 / 0.388 | 1.235 / 0.879 | 1.778 / 0.610 | Inconclusive |
| Resident 256 / zero cache | 6.775 / 0.117 | 35.587 / 0.00833 | 1.235 / 0.882 | 1.779 / 0.600 | Inconclusive |
| Mapped 256 / zero cache | 7.095 / 0.117 | 38.088 / 0.00794 | 1.229 / 0.863 | 1.778 / 0.617 | Incomplete |

The [sealed recommendation](../../target/verification/m18-6/study-6b0abf3/recommendation.json) retains legacy as the general default, with no generally qualified backend and no generally qualified low-memory disk option. The two sharded file finalists passed both production full-query gates steadily. Among those newly measured disk options the 256-row sharded cache requires less reader memory, 37,534,008 bytes versus 38,034,171 bytes for 128 rows. Both miss the single-thread random gate. Preserve the existing 18.5 repeated, sequential and full-query guidance. The cleanly measured large row-lookup gains of resident and mapped demonstrate recovered performance, with general qualification pending the frozen noise and exactness gates.

### Absolute performance and resource attribution

The following absolute medians summarize the sealed clean launches. Legacy aggregates the 35 matched control launches across the five candidate arms, while other configurations use seven launches each. Recommendation gates above use per-pair ratios.

| Configuration | Random rows/s | Concurrent rows/s | Full queries/s (1) | Full queries/s (4) | Opening / strict scan (s) |
|---|---:|---:|---:|---:|---:|
| Legacy | 314,280 | 186,672 | 5,962 | 11,009 | 8.93 / 4.56 |
| 18.5 Relative16 | 72,729 | 61,901 | 7,280 | 18,523 | 8.66 / 1.94 |
| Sharded 128 | 91,535 | 251,026 | 7,337 | 19,252 | 8.87 / 2.07 |
| Sharded 256 | 74,274 | 202,328 | 7,295 | 19,201 | 8.79 / 1.98 |
| Resident | 2,161,368 | 6,936,737 | 7,460 | 19,739 | 8.75 / 2.14 |
| Mapped | 2,145,324 | 6,925,687 | 7,330 | 19,073 | 8.74 / 2.11 |

Median p50 / p95 / p99 latency (microseconds).

| Configuration | Random | Concurrent | Full query (1) | Full query (4) |
|---|---:|---:|---:|---:|
| Legacy | 2.6 / 6.0 / 8.7 | 5.1 / 87.6 / 162.7 | 191 / 292.3 / 357.4 | 303.1 / 528.3 / 651.3 |
| 18.5 Relative16 | 13.3 / 21.0 / 26.3 | 15.7 / 24.4 / 33.7 | 165.6 / 260.4 / 331.4 | 215.3 / 338.3 / 489.8 |
| Sharded 128 | 10.5 / 16.4 / 22.1 | 12.5 / 32.2 / 47.5 | 164.9 / 255.4 / 334.7 | 212.2 / 327.2 / 486.2 |
| Sharded 256 | 12.8 / 20.8 / 26.5 | 16.0 / 39.0 / 55.5 | 165 / 260 / 320.4 | 216.4 / 326.1 / 485.0 |
| Resident | 0.4 / 0.7 / 0.9 | 0.4 / 0.7 / 0.9 | 163.4 / 248.1 / 311.4 | 208.9 / 318.7 / 469.4 |
| Mapped | 0.4 / 0.7 / 0.9 | 0.4 / 0.7 / 0.9 | 164.8 / 256.5 / 317.2 | 217.9 / 328.5 / 488.6 |

Additional clean row workload medians (rows/s).

| Configuration | Held-out uniform | 80/20 hot/random | Repeated | Sequential |
|---|---:|---:|---:|---:|
| Legacy | 312,243 | 582,802 | 782,558 | 711,916 |
| 18.5 Relative16 | 72,958 | 335,475 | 2,734,407 | 2,224,249 |
| Sharded 128 | 96,457 | 443,870 | 5,766,015 | 3,647,771 |
| Sharded 256 | 74,616 | 348,943 | 5,999,160 | 3,878,224 |
| Resident | 2,716,786 | 4,655,190 | 6,652,032 | 4,941,444 |
| Mapped | 2,638,961 | 4,573,038 | 6,495,194 | 5,058,425 |

All 35 pairs reproduced exact legacy row-result digests for the independent 100,000-request uniform trace and the 100,000-request 80/20 hot/random trace, including mapped. Median paired throughput / p95 ratios for these supplementary row workloads follow.

| Configuration | Held-out random | Held-out concurrent | Mixed random | Mixed concurrent |
|---|---:|---:|---:|---:|
| 18.5 Relative16 | 0.236 / 3.234 | 0.332 / 0.288 | 0.579 / 4.412 | 0.845 / 0.379 |
| Sharded 128 | 0.307 / 2.541 | 1.395 / 0.351 | 0.762 / 3.424 | 3.755 / 0.354 |
| Sharded 256 | 0.243 / 3.284 | 1.135 / 0.432 | 0.594 / 4.343 | 3.006 / 0.462 |
| Resident | 8.869 / 0.0781 | 45.964 / 0.00649 | 7.988 / 0.1515 | 41.291 / 0.0107 |
| Mapped | 8.211 / 0.0847 | 43.919 / 0.00719 | 7.906 / 0.1563 | 42.022 / 0.0103 |

Memory attribution (bytes) uses median final allocated index/cache/reader scratch and configured four-worker reservations. The two incumbent APIs retain their original accounting; their worker stack and session reservations are unreported there, with actual process memory captured by the Job. Owned payload and mapped virtual bytes are independently identified.

| Configuration | Index | Cache | Primary scratch | Worker stacks | Worker scratch | Owned payload | Mapped view |
|---|---:|---:|---:|---:|---:|---:|---:|
| Legacy | 189,136,440 | 0 | 58,160 | — | — | 0 | 0 |
| 18.5 Relative16 | 10,491,198 | 16,767,872 | 80,488 | — | — | 0 | 0 |
| Sharded 128 | 11,525,518 | 16,760,610 | 69,564 | 8,388,608 | 1,275,072 | 0 | 0 |
| Sharded 256 | 10,491,198 | 16,739,607 | 80,488 | 8,388,608 | 1,799,360 | 0 | 0 |
| Resident | 10,491,198 | 0 | 80,488 | 8,388,608 | 1,799,360 | 320,606,559 | 0 |
| Mapped | 10,491,198 | 0 | 80,488 | 8,388,608 | 1,799,360 | 0 | 320,606,559 |

The four-worker full-query receipts separately report 19,428 bytes of model allocation, 65,536 bytes of card-feature scratch and 681,316 bytes of query reservation in each arm. The measured runtime guards charge the mapping's full virtual payload length, while the actual working set is sampled.

| Configuration | Pair Job peak commit (B) | Pair peak sampled working set (B) | Median row launch CPU (s)* | Median full4 launch CPU (s)* |
|---|---:|---:|---:|---:|
| Legacy | 209,879,040 | 227,106,816 | 13.78 | 31.23 |
| 18.5 Relative16 | 49,020,928 | 66,760,704 | 11.28 | 23.86 |
| Sharded 128 | 61,374,464 | 78,872,576 | 11.52 | 23.00 |
| Sharded 256 | 52,609,024 | 70,180,864 | 11.53 | 23.52 |
| Resident | 352,055,296 | 368,185,344 | 11.06 | 22.73 |
| Mapped | 31,428,608 | 368,128,000 | 11.02 | 23.06 |

* Sum of median Job user and kernel CPU components per whole process launch, including startup and validation. These are command CPU measurements and do not attribute CPU time to individual decoder components.

### Separate instrumented profile

| Configuration | Random bytes/request | Concurrent bytes/request | Concurrent lock ns/request | Visible bytes/query | Visible lock ns/query |
|---|---:|---:|---:|---:|---:|
| Legacy | 67.813 | 67.703 | 15,590 | 1,444.923 | 124,529 |
| 18.5 Relative16 | 16,506.398 | 16,425.204 | 43,478 | 33.849 | 11,978 |
| Sharded 128 | 8,266.750 | 8,242.615 | 163 | 24.764 | 825 |
| Sharded 256 | 16,500.123 | 16,442.582 | 195 | 40.890 | 831 |
| Resident | 0 | 0 | 0 | 0 | 0 |
| Mapped | 0 | 0 | 0 | 0 | 0 |

Sharding reduced concurrent cache lock wait substantially, while the full-block disk reads still amplify the random workload. The 128-row option halves typical bytes requested compared with the 256-row option. In the clean random trace, median hits/misses/evictions were 507/9,493/8,527 for incumbent, 479/9,521/7,609 for sharded 128 and 510/9,490/8,531 for sharded 256. Instrumented concurrent hits/misses/duplicate loads were 534/9,466/0, 486/9,514/1 and 524/9,476/2 respectively. Resident and mapped lookups avoid application disk reads following snapshot validation. Actual page faults and sampled working sets remain in the Job receipts, with OS cache state unknown.

Component CPU sampling for probability decode, cache search, key search, card assignment and scheduling was unmeasured. The 10% probability-decode threshold was therefore unestablished and SIMD variants deferred. The measured scaling comparisons are unpinned; a verified core/SMT/L3 affinity comparison remains unmeasured. No pinned performance claim is made.

### Exactness, limits and release recheck

The original 87,038 visible queries reproduced 38,885 exact results, 11,863 unseen buckets, 36,290 unseen histories, zero invalid/forced/off-tree/undefined results, and ordered production lookup digest `1793a2c99b55ce518bdea2b60488ccba28b03fe648cc10d9c828c99d046cace1`. Every tested primary diagnostic reproduced classification SHA-256 `e591c0906cbe2f487fe73b843ea467bf030c56bdab2715b6048364a1082206aa`. Both file finalists and resident reconstructed the frozen top-32 ranking byte-for-byte, SHA-256 `050ca0b16d818723840fbd3c4875b4f6b41d3fbbd331f6dbf51c5a21b4f41924`. Mapped ranking and its held-out visible, scaling and private-range cells remain unmeasured at the wall-time limit; no parity or qualification is claimed for those cells.

The [sealed study summary](../../target/verification/m18-6/study-6b0abf3/study-summary.json) records 527 completed command receipts from 527 launched commands, with zero failed commands. Independent post-study audit recomputed every command log and output SHA-256 inventory, verified measurement/request argument and working-directory identities, compared each request build binding to the study manifest, and rechecked the current compiled-workspace digest. All 527 receipts matched. The measured wall time was 7,104.400 seconds (1h 58m 24s); cumulative application writes were 1,595,827,296 bytes, observed peak staging 1,170,965,330 bytes, retained evidence 1,091,023,259 bytes and final free disk 742,394,253,312 bytes. Every launch verified the 469,762,048-byte Job ceiling and no launch timed out. The maximum measured Job commit was 355,532,800 bytes and maximum sampled Job working set 372,293,632 bytes, both during 32-worker resident scaling. Total Job user plus kernel CPU was 7,959.547 seconds and application-level reads were 1,053,666,746,454 bytes. Actual Job writes totaled 1,588,171,923 bytes. The study respected the 512 MiB aggregate/448 MiB reader Job, two-hour wall-time, 10 GiB new-evidence/write ceilings and 50 GiB free disk floor. The reserved wall-time gate refused further mapped verification while preserving finalization.

After all tests and timings, the immutable sources and model inventories, qualified release, predecessor inventory and highest verified generation manifests (79 and 80) were verified again. The bundled independent release verifier passed with exit 0 in 15.816 seconds under the certified 448 MiB Job, peak commit 101,130,240 bytes and 3,279 application write bytes. The protected release manifest SHA-256 remains `f9a2af33e0a1714706978678d065bd4035e8de552d8efeb76bf9d98c46e6adc4` (BLAKE3 `628d51c99887a6ff9a5b1a30c36f87e37b35fd631e36f2a1140ab502425a3a6f`), detached approval SHA-256 `9c1cfe1e0b21a3fffe922af8daf47572852a87371ae679409e492747f01fe4e7`, and rollback receipt SHA-256 `d6151f8204e24127dc76cec33f818ef46475eb1439d06575b9affffac6aa0719`. Release and research artifact bytes remain unchanged.

## Operator handoff

The [operator guide](../operations/runtime-inference.md) gives reader/session APIs, exact benchmark and study launch commands, admission semantics and rollback instructions. Milestone 19 consumes qualified runtime options separately from the training and persistence decisions.
