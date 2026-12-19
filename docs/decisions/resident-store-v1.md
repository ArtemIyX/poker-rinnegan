# Resident store v1

Milestone 8 replaces the full-path map with compact exact keys and fixed resident slabs for the serial micro R0 experiment. The full-path map and the Milestone 7 checkpoint/current-policy codecs remain reference and interchange formats. The shared traversal reads each backend's own frozen committed regrets and independently produces the same unweighted ordered deltas. Resident execution only expands full paths at explicit compatibility boundaries.

## Exact identity

The table namespace binds validated rules, canonical seat order, M-small-v1 menu identity, verified card artifact, current-street recall and exact key codec. The namespace BLAKE3 domain is `resident-namespace-v1/BTN-SB-BB-UTG-HJ-CO/current-street/packed-key-v1` followed by a zero byte, the three 32-byte digests and four little-endian u16 bucket counts. Within the namespace a decision's public history consists only of ordered typed action ordinals and street delimiter edges from posted blinds. Hidden cards, physical board IDs, prior private buckets and deal, pass and worker IDs are excluded. The initial root history identifier is 1. History ID zero is reserved for invalid/empty slots.

The row key is one unsigned 64-bit integer.

| Bits | Field |
|---|---|
| 0–47 | Exact history identifier, [1, 2^48 − 1] |
| 48–55 | Class or bucket, validated against the street cardinality before narrowing |
| 56–58 | Actor, canonical seat 0–5 |
| 59–60 | Street, preflop 0, flop 1, turn 2, river 3 |
| 61–63 | Reserved, always zero |

Micro uses 169/4/4/4 classes. Unsupported cardinalities above 256 fail validation. Literal vector for preflop UTG (seat 3), AA class 168, root 1 is `0x03A8_0000_0000_0001`. Packed field validation and dictionary membership are independent checks. Physical IDs and shard locations have meaning only within the owning dictionary. Expanded exact paths are the comparison format.

## Public prefix dictionary and probes

Intern each typed edge by exact (parent identifier, edge tag, edge value) equality. The ID-to-node table reconstructs the complete path and validates its terminating parent walk and declared street. Trainer-side replay validates actual actor, street, ordered menu and every action ordinal against exact engine transitions under the bound rules. Prefix and row hashes are placement aids. The fixed lookup tables resolve collisions by exact tuple or full-key equality, including when a forced mixer produces identical hashes.

Reads walk the committed prefix dictionary without publishing new paths. Missing opponents receive the unchanged uniform reference policy. For a batch, collect only pending written paths and missing ancestors, process depths in ascending order, resolve parents and sort by canonical resolved parent and typed edge. Deduplicate against committed nodes and other staged paths, allocate consecutive IDs in tentative storage, and resolve all temporary aliases before row packing. A rejected or dropped plan consumes no permanent identifiers. A store grants one outstanding complete preparation reservation at a time; the private RAII guard releases it after commit, failure or drop. This prevents retained plans from multiplying the merge budget.

Use a fixed SplitMix64 finalizer: xor-shift by 30, multiply by `0xbf58476d1ce4e5b9`, xor-shift by 27, multiply by `0x94d049bb133111eb`, then xor-shift by 31, with wrapping u64 multiplication. Prefix placement mixes `parent | tag<<48 | value<<56` and uses modulo table capacity. Row shard selection uses the low mixed bits and a power-of-two shard count; initial slot uses the remaining mixed bits modulo per-shard capacity. Both tables probe linearly with wraparound. Every probe is bounded by the assigned shard's slot capacity. An exact match, an empty slot and a fully exhausted probe cycle are distinct results. Tentative placements participate in probes during preparation. Warn when projected occupancy reaches 70% and refuse if it exceeds 80% in any shard, using checked integer arithmetic.

## Row index, payload and commit

The index record is exactly 16 bytes, a packed 64-bit key and 64-bit descriptor. Descriptor offset counts regret elements, not bytes. Bits 0–47 encode the first element, 48–55 the action span width, and 56–63 versioned flags. Validate nonzero legal width, flags, checked end offset and initialized extent. Existing rows reuse their spans. New spans can end exactly at capacity. Contiguous regret storage preserves signed binary64 values and exact ordered action correspondence. Exact action totals are validated independently of width. A separately charged fixed action-token array alongside each row index slot stores ordered fold/check/call/raise-to tags 0/1/2/3 and totals (zero for non-raises). Descriptor flags are zero in v1.

The resident store owns the only mutable table. Frozen readers cannot observe staged changes. Preparation binds the owning store instance, committed generation and pass boundary, resolves all prefix and row reservations, reduces repeated raw delta contributions in visit order, and checks every finite result, action layout, descriptor, shard placement, category budget and metadata counter. Distinct writes are ordered deterministically by shard and exact key. It returns a complete write set. Publication rechecks freshness before the first write and uses only preallocated index, node and payload capacity. Allocation, resizing, sorting, I/O and fallible arithmetic are outside the mutation boundary. Dropped, stale, reused or rejected preparations cannot consume IDs, payload spans or pass counters.

## Resource accounting and verification

Retain the micro R0 64 MiB internal and 128 MiB environment ledger with eight independent 8 MiB reservations. The default experiment allocates 2,048 regret elements, four shards of 256 row slots, 2,048 prefix nodes and 4,096 prefix lookup slots. Maximum history depth is 244. The fixed row-probe histogram records exact lengths 0–15 and a 16+ bin, along with maximum observed length. Logical counters and prepared probe statistics publish only on success; frozen-read diagnostics may record attempted lookups during a refused traversal. These observations are excluded from physical and logical state digests. The store reports reserved ceilings, allocated capacity and live usage per category, plus preparation scratch high-water. Include fixed prefix and tuple lookup capacity, index empty slots and metadata, payload spare capacity, exact action metadata, transient pending writes and restore overlap. Averaging is inactive and separately reserved. The CLI accounts for verified card model/cache/scratch, worker traversal and codec/diagnostic buffers separately. Report/serialization scratch is charged as 64 KiB plus 512 bytes per configured shard using checked arithmetic before any report allocation. The coordinator's inline metadata is charged independently from the store's prefix and shard structures. Sample process working set independently from accounting; do not sum it with container working memory.

The store tests force both collision layers, deterministic temporary remapping, pack/decode field limits, exact replay, last legal span, competing reservations, shard skew, stale generation and refusal integrity. The versioned `serial-micro-target-trace-v1.json` fixture extracts all target updates and original before/delta/after binary64 bits from Milestone 7's accepted first six Windows passes independently of trainer types. The live trainer differential walks both backends independently through every one of 120 passes; compares expanded sorted keys, exact action totals, raw f64 regret bits and logical counters after every commit; and imports the accepted boundary-48 reference checkpoint to a fresh resident store before continuing.

The standalone measurement command omits final reference expansion and runs in an independent process. The compatibility receipt expands only at the endpoint and reports the accepted reference-format digest and policy digest. No resident checkpoint format or durable recovery contract is established by this milestone. The future Phase 16 work will implement durable publication and bounded resident restore.
