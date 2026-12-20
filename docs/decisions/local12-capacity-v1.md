# Local12 capacity and qualification v1

Phase 18 extends resident R1 training to the verified seed-17 local12 card artifact, 169 preflop buckets and 12/12/12 postflop buckets. The learning schedule, menu, rules, artifact, chance streams, f64 representation and deterministic adjacent-pair tree remain fixed within an experiment.

## Identity and schedule

The 96-pass pilot has 16 logical chunks of six. The separate 384-pass worker experiment has 64 logical chunks of six. Each uses absolute pass IDs, the existing independent per-pass streams, and an immutable committed policy per epoch. Epoch width is part of the learning identity. Physical workers, exact layout choice and geometry are execution metadata.

The new native profiles bind explicit `resident_geometry` and the certification flag to the immutable experiment snapshot and to the durable manifest. The pilot horizon is 10,000,032 passes, with a default first stop of 100,032. The benchmark horizon is 10,042,368 to accommodate both common checkpoints and timed cohorts. This keeps the original stop-boundary field and canonical digest stable throughout admitted continuation. The existing micro fingerprints and local12 doctor configuration retain their accepted meanings. Mutable local12 resume accepts a positive checkpoint cadence override, recorded with the actual invocation while preserving the original snapshot default.

## Exact storage

The store offers three representations at equal fixed index geometry:

- Wide uses a 16-byte index slot and five 16-byte action tokens per physical slot.
- Compact uses the same slot and a separate array of five `u16` codes, totaling 26 bytes per physical slot.
- Occupied uses the same slot and bounded code slabs associated with initialized payload offsets. Empty index cells consume zero action codes.

The compact conversion represents fold/check/call with codes 0/1/2 and positive raise-to totals as total + 2. Conversion validates supported totals, action order and width and never truncates the original integer. Durable segments retain expanded action records and validate exact reconstruction. Same-geometry physical hashing uses the expanded action representation, enabling direct parity comparison across encodings. Manifest capacity equality and layout selection govern direct restore. A geometry or representation change requires a separately verified out-of-place experiment rather than changing the stored snapshot.

Preparation reserves index placements, prefix additions, layout storage and payload writes before commit; refused epochs preserve the committed state. Prefix plans bind the dictionary instance and append-only committed count, eliminating the full-table scan previously used for staleness checks. Deep state hashing remains at durable verification boundaries. Ordinary local12 epochs use bounded interval counters and scan-free occupancy reporting.

## Resource envelope

| Category | GiB |
|---|---:|
| Regret payload | 16 |
| Index and action layouts | 10 |
| Exact history | 4 |
| Average policy reservation | 2 |
| Card model and assignment caches | 2 |
| Worker stacks and traversal scratch | 2 |
| Merge and persistence | 2 |
| Other | 2 |
| Internal total | 40 |
| Hard environment cap | 48 |

The launcher establishes an independently enforced 48 GiB Windows Job Object commit cap before executing a certified child. The Linux reader uses the effective inherited cgroup limit with visible ancestor checks. Host physical availability, process charges, environment charges, and peak observations are distinct measurements; unsupported counters are recorded as unknown. Windows Job Object commit charges and physical working-set measurements are not additive. The available physical memory guard is 3 GiB; the storage floor is 50 GiB. Certified admission checks the actual enforced cap separately from remaining allocation headroom. The legacy doctor profile retains its original available-memory check.

The production geometry is chosen from measured bounded discovery and priced against each independent category. Shards retain the 70% warning and 80% refusal thresholds. No live table migration occurs during an epoch. The worker count is bounded by the fixed logical schedule and resource reservations.

## Growth and qualification

Capacity observations are recorded each 25 epochs and at durable boundaries. The production promoter compares current occupied units plus 1.2 times the maximum recent positive slope over four complete intervals against each independent resource limit. Exact checked rational arithmetic rounds needed capacity up and safe spans down to complete epochs. Each shard is tested independently. A flat shard inherits the largest positive measured sibling slope when available. Insufficient independent logical growth evidence calls for a bounded diagnostic interval and a fresh projection. Occupied action storage is priced from payload growth with a slab-rounding reserve. Transient worker/card/merge/environment peaks are priced at observed maximum charges. The latest disk headroom includes current free bytes above the floor plus verified retained generation allocations counted once.

The complete pilot consists of 1,042 epochs and five durable saves at 24,000, 48,000, 72,000, 96,000 and 100,032 passes. Exact zero-work restore and isolated continuation are part of certification. Extensions to 1,000,032 and 10,000,032 passes require renewed admission. A distinct 384-pass run supplies common starting checkpoints near 1M and 10M for the 1/8/16/32-worker matrix, with identical warmup and timed pass ranges and at least three repeats.

The qualification harness first compares action layouts across every epoch of a bounded real local12 run, then measures three warmup-separated timing repeats at equal geometry, chooses a qualified layout and uses measured growth to size toward the production horizon. Measurements under diagnostic reservations are explicitly noncertified. The final Phase 18 gate requires the actual certified pilot, both admitted extensions and both mature benchmark cohorts. Refusal receipts retain the resource, projected need, available capacity, last durable pass and safe whole-epoch span.
