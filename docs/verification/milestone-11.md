# Milestone 11 verification

Implementation and the certified 100,032-pass pilot passed on 2026-12-20. Qualification of the longer targets is in progress. Tested implementation revision `bcc2bdc11c4f6bcb6b865eedb8deb51784ab55b1` on P-11, pinned Rust 1.99.1.

The [capacity decision](../decisions/local12-capacity-v1.md) defines the exact representations, 96/384 schedules, verified environment reservation, interval forecasting, and native recovery contract.

## Regression acceptance

| Gate | Native Windows | Pinned Linux |
|---|---|---|
| Strict formatting and Clippy | Pass | Pass |
| Phase 18 required scenarios | 3 pass | 3 pass |
| All workspace tests | 147 pass | 147 pass |
| Prior Milestones 1–10 acceptance | Pass | Pass |
| 43 legacy process interruptions | Pass | Pass |
| R0/R1 micro checkpoint interchange | Pass | Pass |
| Real local12 diagnostic checkpoint interchange | Pass | Pass |

CPU Docker passed the read-only, non-root, network-disabled runtime checks and refused the certified local12 pilot under its 2 GiB environment. The platform comparison and copied archive comparison passed. The supplemental real local12 interchange restores Windows pass 960 on pinned Linux, continues to 1,920 with identical policy bytes, then restores that Linux checkpoint on Windows and matches the control through 2,880. This interchange uses explicitly noncertified diagnostic reservations. The initial peer attempt was refused because the 2 GiB Linux VM could not admit the larger diagnostic ledger; the smaller diagnostic fixture passed without changing the certified production requirements.

## Measured layout and persistence choices

The exact layout comparison runs ten real local12 epochs against wide, compact and occupied-only action storage. Every boundary matches. The warmup-separated three-repeat comparison uses 524,288 physical index cells for each layout.

| Layout | Median index allocated bytes | Reduction vs wide | Median effective passes/s |
|---|---:|---:|---:|
| Wide | 50,333,760 | — | 3,371 |
| Compact | 13,633,600 | 72.91% | 3,391 |
| Occupied | 8,521,888 | 83.07% | 3,416 |

Occupied-only storage was selected. At 50% occupancy, the controlled store benchmark also measured 79.1% lower index allocation against wide. All three representations retain exact action order, f64 regret state and original checkpoint segment contents.

A certified, equal-geometry one-epoch experiment exposed full-capacity physical hashing during checkpoint verification. Batching zero records and streaming exact little-endian words reduced checkpoint time from 26.175 seconds to 1.718 seconds (15.2×), with the same logical digest, physical digest and 34,891 bytes written. The optimized save and verify functions retain the original digest byte contract.

Discovery projected toward 10M with a 20% growth margin and selected this fixed production geometry.

| Resource | Capacity |
|---|---:|
| Payload slots | 79,421,440 |
| Index physical slots per shard | 262,400 |
| Shards | 256 |
| Prefix nodes | 45,105,152 |
| Prefix lookup slots | 90,210,304 |

The separate, noncertified 384-pass early diagnostic matrix recorded median effective throughput of 1,581, 2,842, 3,157 and 3,184 passes/s at 1, 8, 16 and 32 configured workers respectively. Every timed repetition matched its common starting checkpoint and equivalent logical state. These early measurements are distinct from mature production benchmarks.

## Certified pilot

The 48 GiB Windows Job Object cap was verified by both the gated launcher and the resident process. The 40 GiB internal ledger, 3 GiB host availability guard and 50 GiB free disk floor were enforced.

| Boundary | Epochs | Passes per seat | Rows | Payload slots | Prefixes |
|---:|---:|---:|---:|---:|---:|
| 96,000 | 1,000 | 16,000 | 180,647 | 443,949 | 137,934 |
| 100,032 | 1,042 | 16,672 | 186,945 | 459,410 | 141,692 |

All five verified save events occurred at 24,000, 48,000, 72,000, 96,000 and 100,032 passes. Fresh zero-work restore and isolated continuation from 96,000 matched the live final state. Both invocations reported no missing or duplicate passes or dropped contributions.

| Identity | Value |
|---|---|
| Learning fingerprint | `f337a9abff02537eb5e2b2e46995da3725136181857580df468eaa04bc736694` |
| 96,000 logical digest | `589ce1537ab9360dca1c3d37266e96314197ad96dc9a4d3aa1dd81c6d93c925c` |
| 100,032 logical digest | `40376c051822e5f4135dd8c512e45706c6a2488387deef419a2fd1e956775da2` |
| 100,032 policy SHA-256 | `50c9404b4cf07434fafbe4c800acdf660de7ae19f11c973a6a8e3f525d120323` |

Peak observed environment charge was 3,203,719,168 bytes and peak OS process working set was 2,470,440,960 bytes across the two training invocations. Total trainer elapsed time was 44.13 seconds, of which checkpoint publication accounted for 14.16 seconds. Storage, restoration and policy export retain separate raw timing and peak receipts.

## Capacity-gated extension and handoff

The certified 1,000,032-pass extension passed at 10,417 committed epochs, 166,672 passes per seat, 1,244,103 rows, 3,047,393 payload slots and 586,055 prefix nodes. Canonical digest `8c0b8c07dc48962cbdb11c035c1081f0adfe5ec8943375809c709b8e6d180f29`. Fresh zero-work restore passed. Generation 43 and its parent were preserved as an isolated checkpoint archive.

The extension took 503.09 seconds, including 239.04 seconds of checkpoint publication. The 47.5% persistence fraction motivated an execution-only cadence change to 937 epochs for the 10M extension, limiting lost-work exposure to 89,952 passes. The 10,000,032-pass extension was initially admitted and later stopped at a verified durable boundary of 4,677,600 passes. Shard 237 held 13,201 rows against a 209,920-row ceiling. The newest conservative slope was 3 rows/96 passes, yielding a projected 212,793 rows for the remaining 5,322,432 passes. The largest admitted whole-epoch span was 5,245,824 additional passes. The untouched refusal and retained generation are archived.

The separate certified 384-pass schedule reached its 1,000,320-pass common checkpoint. Twelve measured repetitions (three per worker count, 10 warmup and 100 timed epochs apiece) matched exact learning state.

| Workers | Median effective passes/s | Speedup | Parallel efficiency |
|---:|---:|---:|---:|
| 1 | 749 | 1.00 | 100.0% |
| 8 | 1,219 | 1.63 | 20.4% |
| 16 | 1,287 | 1.72 | 10.7% |
| 32 | 1,293 | 1.73 | 5.4% |

The 10,000,128-pass common checkpoint was admitted and is running. A separate retained-refusal reassessment can take up to four forecast-admitted regular measurement intervals and re-evaluate the original pilot target without editing the geometry or bypassing the margin. It will run after the independent benchmark. Phase 18.04, 18.05 and P6 remain open.

Evidence archive: `C:\Users\xeuse\Documents\poker-rinnegan\CorePlan\Verification\Evidence\Milestone-11-2026-12-20\attempt-2`.
