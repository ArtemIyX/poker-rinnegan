# Frozen workers v1

Phase 17 introduces deterministic R1 external-sampling MCCFR within the resident micro trainer. The fixture is `configs/micro-r1-96.toml`, using the verified micro card model, seed 17, and current-v1 policy. The existing R0 per-pass commit schedule and checkpoint contract remain supported.

## Logical identity and schedule

The R1 learning fingerprint uses the versioned domain `rinnegan-learning-r1` and the R1 contract string. It includes the rules, card model, menu, buckets, recall, seed, chance-stream identifiers, estimator, policy, regret representation, pruning convention, stop boundary, fixed logical schedule and reduction version. The experiment fingerprint remains available for full configuration identity, including execution and storage settings. Checkpoint restore checks storage limits separately. Physical worker count is an execution parameter and does not alter the learning fingerprint.

Every epoch consists of 96 consecutive absolute pass IDs, partitioned into 16 consecutive six-pass chunks. Chunk `c` of epoch `e` owns passes `96e + 6c` through `96e + 6c + 5`, inclusive. The traverser is the pass ID modulo six. Deal and opponent random streams derive from the root seed, absolute pass ID and domain, using the existing chance contract. All passes see the committed policy from the beginning of the epoch.

## Ownership and memory

The coordinator owns the resident store. Scoped workers borrow an immutable view of the committed prefix dictionary, exact index, action layouts and f64 regret slabs. Worker-local probe statistics do not mutate that view. Misses use uniform probabilities without allocating committed entries.

The scheduler spawns at most 16 workers with explicit 2 MiB stacks. Workers claim fixed chunks from an atomic cursor and send results through a bounded channel. A worker retains compact local prefix IDs and ordered raw visit contributions. Traversal scratch is limited to 8 MiB per active worker and retained chunk output is limited to 1 MiB per chunk. Worker-local assignment caches share the verified immutable card model.

| Category | Reservation (MiB) |
|---|---:|
| Payload | 8 |
| Index | 8 |
| History | 8 |
| Average | 8 |
| Cards | 32 |
| Workers | 192 |
| Merge | 48 |
| Other | 16 |
| Internal total | 320 |
| Environment | 512 |

The fixture admits 32,768 payload slots, four 2,048-slot index shards, 16,384 prefix nodes and 32,768 prefix lookup slots. The existing R0 limits and 48 GiB full-profile admission gate are preserved.

## Reduction and publication

The coordinator drains and joins all producers. Worker error or panic cancels further work. Every complete result must match the frozen generation, logical chunk and exact absolute pass range. Invalid, stale, overlapping and missing results reject the epoch.

The coordinator remaps chunk-local public histories through the canonical prefix preparation contract. It orders all raw contributions by exact row key, action, logical chunk, absolute pass and event ordinal. Each action uses a fixed adjacent-pair tree. At each level sum successive pairs and carry an odd final element to the next level. A single element retains its bits. Add the reduced result once to each existing regret, checking all operands, intermediate sums and final values for finiteness. For new rows the previous regret is +0.

The store prepares all writes, prefix placements, index reservations, counter arithmetic and capacity checks before publication. On success it commits under exclusive ownership without allocation or external I/O. Generation and committed epoch advance by one, next pass advances by 96 and each seat advances by 16. A failed epoch leaves committed rows, prefixes, counters and the durable checkpoint available for a full retry with the same pass IDs.

## Checkpoint and policy

R1 extends the versioned resident metadata contract while retaining the existing segment encoding and R0 decoder. The metadata binds the committed epoch, trainer generation, next pass, schedule and reduction version. An R1 state must satisfy generation = committed epoch and next pass = committed epoch × 96. Checkpoint directory generation sequence remains a separate publication identity.

The native R1 fixture requires checkpoint publication, epoch-aligned stop boundaries and one checkpoint per committed epoch. Zero-work restore verifies the selected generation read-only. Mutable resume accepts a physical worker-count override after renewed admission. One additional epoch advances 96 passes. The immutable snapshot's configured worker count remains the default.

The R1 canonical state digest binds semantic identity, committed epoch, next pass, seat and traversal counters, expanded ordered exact keys, action lists and f64 regret bits. It excludes execution telemetry, physical worker count and arrival order. Export uses the existing current-v1 f32 policy encoding with the matching R1 learning identity.

Within a pinned platform the deterministic contract requires exact bit equality across schedules, interruption/retry and checkpoints. Cross-platform verification compares the ordered semantic boundaries, traces and exported policy, records numeric deviations if any, and retains host-specific timing and memory measurements independently.
