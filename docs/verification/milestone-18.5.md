# Milestone 18.5 — Persistence and blueprint memory optimization

The [frozen protocol](../decisions/persistence-and-blueprint-memory-v1.md) was committed from baseline `5eddc27` before timing in `7c9d706`. Persistence and reader qualification are independent. Legacy storage and reader defaults and the locally qualified Phase 24 release remain authoritative.

## Implementation and compatibility

Schema 2 permits periodic, interval, on-exit and memory-only saves, explicit single-generation retention, lossless compressed f64 format v5 and optional immutable f32 blueprint publication. Resident workers and learning state persist across committed observation boundaries. Checkpoint and exported passes are recorded independently. The independent standalone reader verifies staged blueprints before publication. Storage-only import verifies a protected source and establishes a fresh experiment.

The checkpoint publisher verifies staged segments and manifest before updating CURRENT, reopens through the existing reader and seals the receipt before pruning owned predecessors. Latest-only recovery fails closed. Zstandard 0.13.3 is locked and uses independent 1 MiB frames with bounded native contexts and encoded and decoded lengths and checksums. Legacy v1–v4 remain readable. The compact indexes share block checksums and support checked 32-bit and 16-bit offsets. Lookups decode complete verified blocks, with an optional bounded synchronized cache. Strict scans revalidate disk bytes.

## Trainer admission

Candidate `25d3241` was built with Rust 1.99.1 and bound to the exact frozen protocol, lockfile and immutable source inputs. The measured study attempted the legacy control doctor using the 48 GiB Windows Job Object. It refused with exit 3 before training.

| Quantity | Bytes |
|---|---:|
| Required internal memory | 42,949,672,960 |
| Guarded remaining headroom | 41,997,242,368 |
| Shortfall | 952,430,592 |
| Enclosing Job peak | 13,467,648 |
| Application writes | 222 |

This admission refusal prevents the 100,032-pass control, all persistence timings, and the 1M continuation in this study. Those cells have no measured throughput, disk-write or compression-size verdict. Micro fixtures establish semantics and compatibility. The existing qualified default remains the only qualified durable local12 profile.

| Mode or codec | Experimental behavior verified | Local12 qualification |
|---|---|---|
| Continuous periodic vs segmented periodic | Exact committed-boundary state | Unmeasured |
| On-exit | Final checkpoint and exact continuation | Unmeasured |
| Interval | Injectable monotonic clock and coalesced triggers | Real two-second interval unmeasured |
| Keep-one | Atomic publication and fail-closed recovery | Retained disk saving unmeasured |
| Zstandard 1 and 3 | Lossless bounded frames and restore | Size, restore and elapsed gates unmeasured |
| Memory-only | No checkpoint | Unmeasured |
| Blueprint-only | Independent exact f32 policy | Unmeasured |
| Checkpoint and blueprint | Independent publication | Unmeasured |
| 1M continuation | Storage-only import on bounded fixtures | No admission or launch |

Evidence is retained at `target/verification/m18-5/study-25d3241/commands/legacy-control-doctor/` and `training-stopped.json`.

## Reader screening

The micro f32/u8 and immutable 100K f32/u8 stream digests matched across all layouts. The 1,042,560-pass snapshot has 1,279,062 rows. The primary snapshot's 4,728,411 canonical rows produced identical digest `6f7f7ba9376fac5a4f7a01fcbb4218ae492eceecbd355dc1508975274f3575b2` across legacy and the three compact layouts. The selected configurations use 256-row blocks and 16 MiB cache.

| Layout | Index allocated bytes | Reduction | Screen Job peak bytes |
|---|---:|---:|---:|
| Legacy | 189,136,440 | — | 203,747,328 |
| Shared checksum | 38,861,664 | 79.45% | 70,746,112 |
| Relative32 | 19,948,020 | 89.45% | 51,474,432 |
| Relative16 | 10,491,198 | 94.45% | 41,967,616 |

Screen evidence is under `target/verification/m18-5/study-25d3241/`, including canonical streaming hashes, measured block reads, opening time, strict scan and workload timings, actual index capacity and memory receipts. The controlling tool wrapper interrupted the first paired launch at its 120-second limit. The complete screen receipts and partial launch evidence were preserved.

## Paired qualification

The initial wrapper interruption was recovered by verifying the exact original candidate binary hashes and screen receipts and carrying the interrupted attempt's resource charges into a new study. A subsequent compact full-query replay refused the conservative default category reservations. Tightening the matched index reservation to 224 MiB allowed the measured indexes plus the 16 MiB cache within the unchanged 512 MiB aggregate ceiling. Both stopped studies remain intact.

The final study `target/verification/m18-5/study-7250868-resumed/` uses the original candidate `25d3241` (trainer SHA-256 `f8f8955389aed254ddba8c06dbe967d1ad69af1103f0ed934b7ab932ca9cefcb`, arena SHA-256 `af44fd8362ce65ff4fb38e6102c38c48eafc647a701a8ace2c5ddcce746c5884`) and driver revision `7250868`. All 18 paired launches streamed the primary rows, returned exact frozen classification SHA-256 `e591c0906cbe2f487fe73b843ea467bf030c56bdab2715b6048364a1082206aa`, and reproduced all 87,038 queries and 38,885 exact results. The three independent ranking reconstructions matched the original selection file byte-for-byte, SHA-256 `050ca0b16d818723840fbd3c4875b4f6b41d3fbbd331f6dbf51c5a21b4f41924`.

| Layout | Median retained reader bytes | Reduction | Full-query throughput gain | Full-query p95 reduction |
|---|---:|---:|---:|---:|
| Legacy | 189,194,600 | — | — | — |
| Shared checksum | 55,719,368 | 70.55% | 57.04% | 17.62% |
| Relative32 | 36,805,724 | 80.55% | 58.79% | 20.11% |
| Relative16 | 27,348,902 | 85.54% | 60.13% | 21.29% |

Relative16 median full-query Job peak was 35.50 MB compared with 211.18 MB in the matched legacy launches. Exact per-launch Job, process and sampled working-set measurements are in the raw receipts.

Median changes from the matched controls (positive values indicate improvements in throughput; positive latency values indicate increases).

| Workload | Shared throughput / p95 | Relative32 throughput / p95 | Relative16 throughput / p95 |
|---|---:|---:|---:|
| Random | −77.23% / +262.71% | −77.13% / +249.15% | −76.62% / +238.98% |
| Concurrent | −67.37% / −71.24% | −68.11% / −69.30% | −67.57% / −71.25% |
| Repeated | +258.62% / −73.33% | +209.14% / −61.54% | +249.77% / −68.75% |
| Sequential | +198.13% / −64.29% | +224.76% / −77.78% | +203.91% / −64.29% |
| Full frozen query | +57.04% / −17.62% | +58.79% / −20.11% | +60.13% / −21.29% |

| Layout | Opening control → candidate (s) | Strict scan control → candidate (s) | Full-query throughput range control → candidate (queries/s) | Full-query p95 range control → candidate (µs) |
|---|---:|---:|---:|---:|
| Shared checksum | 8.297 → 8.353 | 4.488 → 1.913 | 2,299–2,380 → 3,668–3,813 | 619.1–658.7 → 486.0–537.7 |
| Relative32 | 8.487 → 8.207 | 4.483 → 1.905 | 2,377–2,390 → 3,776–3,821 | 616.3–624.8 → 485.7–494.4 |
| Relative16 | 8.400 → 8.157 | 4.471 → 1.875 | 2,366–2,389 → 3,776–3,824 | 616.1–632.3 → 485.0–497.8 |

Median full-query p99 fell from 695.9 to 590.9 µs, 682.2 to 555.1 µs and 682.2 to 553.8 µs respectively. On the fixed random workload, each compact reader averaged roughly 16,506 file bytes per query versus 67.8 legacy (243.4× read amplification), with 9,493 block checks/misses, 507 hits and 8,527 evictions per 10,000 queries. Repeated reads recorded 9,999 cache hits. Raw benchmark and coverage receipts preserve the remaining p50, p95 and p99 measurements and exact read statistics.

All three layouts meet the index-size and total retained-memory thresholds, and qualify for the measured repeated, sequential and full-query workloads. The random and concurrent throughput gates fail for all three. Retain the incumbent generally and in those failing workloads. Reader launches used a 448 MiB Job Object plus a 64 MiB orchestration reserve. The measurement did not establish cold OS cache behavior.

Cumulative experiment accounting across the three attempts (including conservative interrupted-command reserves and recovery delay) is 1,967.253 seconds, 3,040,265,204 application-write bytes, 2,412,079,906 peak staging bytes and 2,248,277,180 retained evidence bytes, with 767,890,894,848 bytes free at finalization. The 104 command requests include 103 measured and 101 completed commands. Exact known Job writes totaled 2,738,352,535 bytes. Peak arena Job commit was 211,415,040 bytes, and the highest sampled working set plus the 64 MiB orchestration reserve was 293,752,832 bytes. All remain within the frozen envelope. The released package was reverified at the beginning and end of the final attempt, including the immutable model, corpus and research blueprint inventories. The release manifest SHA-256 remains `f9a2af33e0a1714706978678d065bd4035e8de552d8efeb76bf9d98c46e6adc4`, BLAKE3 `628d51c99887a6ff9a5b1a30c36f87e37b35fd631e36f2a1140ab502425a3a6f`; detached approval SHA-256 `9c1cfe1e0b21a3fffe922af8daf47572852a87371ae679409e492747f01fe4e7`. Protected predecessor and highest verified generations 79 and 80 remain sealed. The original rollback receipt SHA-256 is `d6151f8204e24127dc76cec33f818ef46475eb1439d06575b9affffac6aa0719`.

The overall study is recorded as partial solely due to trainer host admission refusal. The inference sub-study completed.

## Acceptance

All nine named acceptance scenarios passed, including save_matrix, continuous_parity, graceful_stop, latest_only_atomic, compressed_resume, blueprint_only, compact_index, verified_cache and occupancy_parity. Focused integration targets and Phase 16, 22, 24 and 25 suites passed. Final platform verification binds driver revision `7250868` and the locked source and Rust toolchain, with evidence under `target/verification/m18-5/platform-7250868/summary.json`.

| Gate | Native Windows | Pinned Linux |
|---|---|---|
| Locked release workspace | 277 passed, 1 ignored, 0 failed (70 suites) | 277 passed, 1 ignored, 0 failed (70 suites) |
| Strict Clippy and formatting | Pass | Pass |
| Arena dependency boundary | Pass | Pass |
| Focused milestone and predecessor suites | Pass | Pass |
| Independent Python verification | 110 passed | — |

Bidirectional raw and Zstandard level 1 and 3 interchange restored each native platform's 96-pass checkpoint on its peer and continued to pass 192, producing identical logical digest `0c79dd5107896fb6fbc26e1cff7dd6d9825879a6a6ccb9d308c8f7c561156176` and exported current f32 source SHA-256 `ac82f7934cf8e8d040359593ff55d4ad3e73af7cf2d11594adf3403ef7cff464`. Blueprint interchange reproduced f32 SHA-256 `c233e84621baa7c60e2d1407086ec47cd4487b47a4c47d52f6bf71195efbe8a6` and u8 SHA-256 `5dd69e44439a33ba7d2360500ccbe7e2d867d99c10283eb03f39644b70051184`, including crossed audits and 141-query corpus. All four reader layouts matched all 766 canonical micro rows for each encoding on Windows, Linux and the restricted CPU Docker runtime. Docker replay used two CPUs and a 512 MiB memory cap for compact-reader verification, nonroot user, read-only root, removed capabilities, no network and no-new-privileges. The engine was returned to its original stopped state. These cross-platform trainer results are bounded micro fixtures. After all platform testing, the original bundled independent verifier requalified the published release again under the 448 MiB Job limit, matching the protected predecessor inventory, both highest-generation manifests, release manifest, detached approval and rollback receipt. The final recheck consumed 14.689 seconds, 3,279 Job write bytes and 101,195,776 peak enclosing Job bytes. Evidence is `target/verification/m18-5/post-platform-release/complete.json`.

Independent review identified a schema 2 launcher override that would reject the requested control. Its correction was independently re-reviewed and passed, with a further actual schema 2 micro driver smoke demonstrating W0 and committed, durable and exported pass 96. See the review reports in `.agent/reviews/m18-5-independent/` and `.agent/reviews/m18-5-fix-review/`. The resource-admission and command-wrapper corrections have their own focused Python tests and preserved attempt receipts.

## Commit identities

| Commit | Scope |
|---|---|
| `7c9d706` | Freeze persistence and blueprint memory protocol |
| `7160bf1` | Atomic latest-only retention |
| `2fa2905` | Bounded lossless compression |
| `efba584` | Compact verified blueprint indexes |
| `3d23522` | Continuous save and export policies |
| `2af476c` | Qualification tooling and publication hardening |
| `55b4abb` | Independent review launch-argument correction |
| `25d3241` | Exact command receipts and tooling identity; measured candidate |
| `9823ec9`, `1965a0c` | Verified recovery of interrupted evidence and elapsed accounting |
| `7250868` | Matched index reservation and chained attempt evidence |

Parallel implementation and store dependencies determined the order of the scoped commits. The final report and guide follow the measured and platform verification. The existing Milestone 18 evidence and Phase 24 package remain unchanged.

## Operator handoff

The [operator guide](../operations/persistence-and-blueprint-memory.md) documents experimental configuration and recovery. Storage improvements and reader changes do not establish learning quality or strategic superiority. Milestone 19 should continue to use explicitly admitted resources and preserve the original frozen learning and rollback identity.
