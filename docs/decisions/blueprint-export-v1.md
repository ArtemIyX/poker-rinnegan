# Blueprint export v1

Phase 22 introduces an immutable inference artifact and a standalone arena reader. The source is a sealed legacy policy export, interpreted with its original policy namespace, learning identity and averaging provenance. The source bytes and training arithmetic retain their existing formats. R1 continues to use f64 regret storage and current-v1 remains the default policy.

## Container contract

The versioned blueprint binds the immutable source digest and source run identity, committed pass, generation, explicit variant and learning fingerprint, rules identity, canonical seat order BTN/SB/BB/UTG/HJ/CO, menu fingerprint, card artifact identity, bucket geometry, averaging provenance, per-street policy IDs and row counts. Codec identity and fallback contract are part of the artifact contract. Any change in interpretation requires a new version. Unknown or invalid provenance must fail validation.

The canonical row order is the strictly ordered legacy logical decision key, including street, actor, exact public path and bucket. Ordered actions carry their actual raise-to totals. Duplicate keys, inconsistent action layout, invalid offsets or lengths, unsupported versions, malformed probability rows and failed section checksums invalidate the artifact. The reader checks configured cardinality, file, index and scratch limits before proportional allocation. The independent index points to immutable on-disk records. The wire order is eight-byte magic `RNGBPL01`, canonical rows, canonical JSON metadata, and a 72-byte footer. The footer stores metadata length as little-endian u64, the 32-byte BLAKE3 row hash and the 32-byte BLAKE3 metadata hash. Artifact identity is BLAKE3 over magic, row hash, metadata hash and metadata length (little-endian), in that order. Each retained index entry occupies 40 bytes for an offset and independent row checksum, which also detects mutation after opening. The artifact digest identifies its contents independently of destination, buffer size or process. Legacy format distinguishes R2 discounted storage from R1/R3 f64 storage. The learning fingerprint and generation are supplied explicitly from the verified external source receipt because the legacy header lacks them.

The exporter streams validated source rows into a staged file in the destination directory. It verifies the staged file and its source correspondence before atomic publication. Publication accepts an existing identical verified artifact, and refuses a different destination artifact. Failed export preserves any previously published verified artifact. The source remains read-only. Source SHA-256 values are validated independently against the archived milestone receipts before export.

## Probability contract

The reference codec copies the original IEEE 754 f32 little-endian probability bits. The reader widens each value to f64, sums in canonical action order and divides each value by that same finite positive sum. Negative, nonfinite and zero-total rows are invalid. The independent audit compares every key, action, marker and raw probability bit, and requires maximum normalized per-action error of 1e-12.

Averaged sources preserve each street's identity and explicit UndefinedAverage marker. The labeled undefined-average uniform distribution remains a distinct lookup outcome, including in the byte codec.

The experimental u8 codec uses largest-remainder quantization of nonnegative weights. Scale each weight by 255 over the common sum, take floors and distribute the remaining units in descending fractional remainder order with ascending action index for ties. Integer weights 5:3:2 produce [128, 76, 51]. Encoded rows sum to 255. Originally zero actions remain zero. Decode by division by 255 in f64. Against the normalized input, total variation is bounded by action count / 510 plus a numerical rounding allowance of 1e-12. Audit records probability support lost, removed mass, mean/p95/p99/max TV and actual file sizes. The bounded TV histogram reports upper bin edges for nearest-rank percentiles, with resolution 1e-5. f32 remains the reference for Phase 23 until paired evaluation establishes whether compression is suitable.

## Public lookup contract

Queries own only the acting seat, two hole cards, visible board, street and ordered public events. Compatible rule and card model inputs are verified against blueprint identity. Replay from initial public state uses the existing exact game transitions, checking the visible cards, actor, street, ordered actions and action menu. A legal raise outside the menu produces OffTree refusal. Impossible public histories or incompatible inputs produce errors.

| Outcome | Distribution |
|---|---|
| Exact | Stored normalized row |
| Forced | Probability one on single legal action |
| UnseenHistory | Uniform over reconstructed menu |
| UnseenBucket | Uniform over reconstructed menu |
| UndefinedAverage | Explicit labeled uniform fallback |
| OffTree | No distribution |

Coverage is Exact divided by Exact + UnseenHistory + UnseenBucket when the denominator is nonzero. Forced, undefined and refused outcomes remain in the attempt counts. Coverage is reported by street and seat for each policy, with 32 common exact matches and all six seats per street required for a conclusive comparison. Synthetic fixtures verify individual branches independently of empirical coverage.

## Qualification contract

Use archived Phase 20 micro sources and all distinct available Phase 21 100K policies at seeds 17, 29 and 43. Run micro first, with repeated independent exports using different buffer sizes and output paths. Require identical canonical digests and complete source parity for f32. Audit experimental u8 on micro and all three seed-17 100K variants. The shared legal replay corpus is generated from rules and deterministic seed 1722, 64 hands, without sampling source rows. Even hands use passive action selection, odd hands mix passive and uniform action selection. The frozen corpus contains 1,303 queries with SHA-256 `58761ee4933e89dc0f5d3e931c33977f8bd42306e361b89059cdad4c2d31835c`. Regeneration must reproduce those bytes before policy comparison. Keep synthetic correctness fixtures separate.

Archive conversion proceeds one blueprint at a time with bounded buffers and index. Trainer-side export retains the existing local12 ledger (2 GiB merge/persistence, 40 GiB internal, 48 GiB environment, 3 GiB availability guard, 50 GiB free disk floor and growth margin). The default independent reader limits are 2 GiB artifact length, 20 million rows, 100 million action slots, 244 path events, 16 MiB scratch, 256 MiB index and 2 GiB card model. The actual row limit is also constrained by the charged index capacity. The reader permits smaller caller budgets. Record reader startup, retained index/model bytes and query scratch alongside artifact sizes.

Benchmark R1 seed 17 f32 and u8 with three interleaved standalone process launches each, using the same ordered corpus, one warmup replay and 10,000 timed queries per launch. Record full lookup and indexed access separately, with p50/p95/p99 latency, throughput, and cache state. Keep negative fixtures outside timed queries.

Acceptance requires identical repeated export digests, full f32 parity, detached six-seat chip conservation and zero-sum settlement, reader dependency isolation, corruption and budget failure tests and bidirectional Windows/pinned Linux interchange. CPU-only restricted Docker inference uses the same inputs. Sparse coverage stays inconclusive. The retained inventory, compression fixtures and receipts constitute the Phase 23 handoff.
