# Milestone 15 — Blueprint Export

Baseline `68be506`, branch `P-15`. The [decision contract](../decisions/blueprint-export-v1.md) defines immutable blueprint export, supported compatibility identities, public query semantics, coverage diagnostics and experimental compression. Qualification reuses Phase 20 and Phase 21 archives.

## Implementation and regression checks

The standalone `rinnegan-arena` executable and library depend on shared immutable policy decoding in `rinnegan-store`, the public game, cards and abstraction crates. They have no direct or transitive trainer or CLI dependency. The legacy trainer export and readers preserve the existing source formats. Blueprint loading validates metadata and row checksums, canonical key ordering, reconstructed actions, limits and per-row checksums on indexed access.

The exporter streams source rows, validates complete source correspondence through the staged independent reader and publishes using an atomic, non-replacing destination. F32 retains the original raw bits; decoding widens and normalizes in canonical order. U8 uses largest-remainder quantization. It remains experimental.

Visible query replay applies authoritative public game transitions with only acting-seat hole cards, visible board and ordered events. Coverage classifies exact, forced, missing history, missing bucket and explicit undefined average. An off-menu legal raise is refused. Incompatible input and illegal histories fail validation.

Windows locked release workspace, Phase 20/21 focused regression and strict workspace Clippy passed during implementation. The Phase 22 named scenarios support, coverage and detached passed. Independent review recorded one publication-contract concern, resolved by documenting immutable non-replacing destinations consistently with legacy policy export. Review receipts: `.agent/reviews/m15-independent/report.md`, `target/verification/m15/independent-review.md` and `target/verification/m15/platform-complete/independent-review.md`.

## Archived sources and corpus

All 15 accepted Phase 21 observations and their restored policies match their archive receipts. The inventory includes nine distinct 100K policies at seeds 17, 29 and 43 and four Phase 20 micro sources (current, preflop-only, postflop-only, combined). The combined micro row digests match the independent single-mode street policies. Archive inventory is under `target/verification/m15/`.

The legal replay corpus was frozen before qualification with seed 1722, 64 hands, 1,303 queries and SHA-256 `58761ee4933e89dc0f5d3e931c33977f8bd42306e361b89059cdad4c2d31835c`. Coverage gates require at least 32 common distinct exact keys and six seats per street. Sparse coverage remains inconclusive, independent of codec correctness.

## Qualification results

Candidate `c6b4a3adc8ec535f2a0191aac08d11427286d489` completed all 20 encoding qualifications. Thirteen f32 sources were fully compared (6,824,721 rows) and seven matched u8 fixtures were fully audited (5,788,398 rows). All repeated independent exports reproduced both canonical content digest and whole-file SHA-256 using 64 KiB and 1 MiB write buffers. Every f32 row matched its source key, ordered actions, undefined marker and raw probability bits, with maximum normalized absolute error 0. No fresh 1M or 10M training was performed.

Seed-17 local12 compression:

| Variant | Rows | F32 file bytes | U8 file bytes | Saved | Rows losing support | Maximum TV |
|---|---:|---:|---:|---:|---:|---:|
| R1 | 186,945 | 11,036,640 | 9,658,409 | 12.49% | 198 | 0.00379054 |
| R2 | 187,661 | 11,055,251 | 9,673,984 | 12.49% | 298 | 0.00378958 |
| R3 | 143,316 | 8,477,480 | 7,409,665 | 12.60% | 177 | 0.00365219 |

All byte rows met the sum-255 and action-count TV bound. The inventory includes per-street support losses, removed mass, mean TV, p95/p99 upper histogram edges and worst examples. The largest micro source held 2,634,472 rows and charged 105,378,880 index bytes, with peak sampled working set 114,167,808 bytes. Local12's largest index was 7,735,240 bytes and peak sampled working set 16,515,072 bytes across 100K exports and audits. The local12 disk-floor checks admitted conversion, with minimum observed disk free space 790,687,662,080 bytes against maximum required 53,741,022,388 bytes including the 50 GiB floor and staging forecast. These observations refer to blueprint conversion and reading, with no mutable trainer allocation.

### Coverage

Each seed-17 100K source was queried with the same 1,303 valid observations. R1/R2/R3 respectively matched 282/291/266 exact query attempts. U8 and f32 classified every query identically. The distinct common key and seat counts by street are:

| Matched source pair | Preflop | Flop | Turn | River |
|---|---:|---:|---:|---:|
| R1/R2 seed 17 | 169 / 6 | 8 / 4 | 0 / 0 | 0 / 0 |
| R1/R3 seed 17 | 168 / 6 | 9 / 4 | 0 / 0 | 0 / 0 |
| R1/R2 seed 29 | 173 / 6 | 8 / 4 | 0 / 0 | 0 / 0 |
| R1/R3 seed 29 | 171 / 6 | 6 / 4 | 0 / 0 | 0 / 0 |
| R1/R2 seed 43 | 175 / 6 | 7 / 2 | 0 / 0 | 0 / 0 |
| R1/R3 seed 43 | 185 / 6 | 12 / 3 | 0 / 0 | 0 / 0 |

All matched variant preflop comparisons meet the minimum. Flop, turn and river comparisons remain inconclusive. The separate Phase 21 river coverage shortfall stays open. Detailed per-policy, per-street and per-seat category counts, unseen-path and unseen-bucket counts and matched cross-seed comparisons are retained in `coverage.json` and `matched-coverage.json`.

Receipts: `target/verification/m15/qualification/blueprint-inventory.json`, `compression-pairs.json`, `source-inventory.json`, `coverage.json`, `matched-coverage.json` and `target/verification/m15/qualification-summary-verified/summary.json`.

### Performance

R1 seed-17 paired benchmarks ran after Docker stopped, using the exact qualified executable, immutable f32/u8 pair and frozen 1,303-query corpus. Each encoding used three independent interleaved process launches, one warmup replay and 10,000 timed queries per launch. OS file-cache state was uncontrolled.

Median measurements across the three launches per encoding:

| Metric | F32 | U8 |
|---|---:|---:|
| Startup and verification (ms) | 443.646 | 424.128 |
| Full lookup queries/s | 7,812 | 8,185 |
| Full lookup p50/p95/p99 (µs) | 62.5 / 249.5 / 257.0 | 54.7 / 244.5 / 253.1 |
| Indexed queries/s | 33,050 | 41,618 |
| Indexed p50/p95/p99 (µs) | 29.9 / 32.4 / 37.0 | 22.2 / 31.3 / 34.5 |
| Retained index bytes | 7,477,800 | 7,477,800 |
| Card model bytes | 19,428 | 19,428 |
| Card feature scratch bytes | 65,536 | 65,536 |
| Maximum query scratch bytes | 75,648 | 75,648 |
| Peak sampled benchmark working set bytes | 16,248,832 | 16,343,040 |

No playing-strength conclusion follows from throughput or codec error. The timing gate establishes the requested bounded comparison on the frozen workload. Evidence: `target/verification/m15/benchmark-final/` and `target/verification/m15/qualification-final/summary.json`.

## Platform verification

Windows and pinned Linux x86_64 passed the locked release workspace, each with 230 tests passed, zero failed, one ignored, across 65 suites. Both platforms passed formatting, strict Clippy, dependency isolation, Phase 20/21 regressions and Phase 22 named scenario discovery. Windows passed all 53 existing Python verification tests during the pinned platform run. Three additional driver regression tests for distinct matched keys, all-six-seat admission and mismatched keys subsequently passed, bringing the Python total to 56. Candidate native receipt is under `target/verification/m15/platform-complete/`; Linux arena executable SHA-256 `176e1c17907eb1298ad97548e281223400248db5cdf3f88a8322ac93a5a40022`.

Bidirectional Windows/Linux interchange passed for f32 and u8. Each platform independently produced identical bytes from the same archived current micro source, with crossed complete source audits. The platform-specific fixed 141-query corpus reproduced SHA-256 `a48ae2e43aa904cd7288fe2dac3d9d3666c3364edbf4009ed110b21a4828a983`. Four fixed queries, one per street, and the complete coverage receipt matched across Windows, pinned Linux and restricted CPU Docker.

| Encoding | Bytes | Cross-OS blueprint SHA-256 |
|---|---:|---|
| F32 | 43,964 | `c233e84621baa7c60e2d1407086ec47cd4487b47a4c47d52f6bf71195efbe8a6` |
| U8 | 38,053 | `5dd69e44439a33ba7d2360500ccbe7e2d867d99c10283eb03f39644b70051184` |

The interchange harness retained the selected generation label from the source receipt. The qualification inventory uses its numeric generation value, so the two harnesses have different metadata bytes. Within each harness both repeated export and cross-platform digests are identical.

Detached processes on all three platforms replayed complete six-seat hands at seeds 29 and 43 with identical transcripts per encoding, valid legal actions, 60,000 conserved chips and zero-sum settlement. The CPU Docker runtime used the fixed nonroot UID 65532, 2 GiB cgroup memory, read-only filesystem, removed capabilities and no network. Docker Desktop was restored to its stopped pre-verification state before paired benchmarks.

Final platform receipt: `target/verification/m15/platform-complete/summary.json`.

## Phase 23 handoff

The correctness, deterministic export, detached inference, dependency isolation and cross-platform gates passed. F32 remains the reference encoding. The experimental u8 pairs have verified support-loss and total variation receipts; paired gameplay evaluation remains a Phase 23 task.

Use `target/verification/m15/qualification/blueprint-inventory.json` for the immutable blueprint paths, content digests and complete source audit. Use `compression-pairs.json` from the same directory for seven matched f32/u8 fixtures, actual size savings and street-level support diagnostics. The independent replay corpus, coverage receipts and final qualification summary are retained alongside them. No scale-training or playing-strength admission was performed during Phase 22.
