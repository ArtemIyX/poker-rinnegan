# Milestone 8 verification

Accepted 2026-12-19. Phase 14 Exact Keys and Phase 15 Resident Arena passed independent review, native Windows, pinned Linux, CPU Docker, and cross-platform evidence comparison. Committed implementation revision `2c3d36007149e94599c5a5f8e76b148228d486e9` (P-8). Both native toolchains were Rust 1.99.1, commit `58cf8f9c35b355199727627d07ae34a4e2846d67`.

The micro R0 store uses bounded slabs and exact packed decisions. Every resident traversal reads its own committed rows. The live comparison expands those rows and compares them with the accepted serial full-path map after every commit. See [resident store v1](../decisions/resident-store-v1.md) for identity, encoding, probes, limits and commit semantics.

## Reproduce

From the repository root:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --locked -p rinnegan-store --test phase_14 -- --list
cargo test --release --locked -p rinnegan-store --test phase_14 -- --nocapture
cargo test --locked -p rinnegan-store --test phase_15 -- --list
cargo test --release --locked -p rinnegan-store --test phase_15 -- --nocapture
cargo test --release --locked -p rinnegan-trainer --test resident_parity -- --nocapture
cargo test --workspace --locked
cargo build --release --locked -p rinnegan-cli
```

The [verification harness](../../scripts/verification/README.md) runs these checks and Milestones 1–7, the CLI resident comparison, isolated measurements, payload and worker scratch refusal, mutation/restore, two clean release builds and platform comparison. Native Windows also repeats the full local12 card artifact and restricted sizing regression.

| Gate | Native Windows | Pinned Linux |
|---|---|---|
| Format and strict locked Clippy | Pass | Pass |
| Phase 14 named release tests | 3 pass | 3 pass |
| Phase 15 named release tests | 3 pass | 3 pass |
| Independent resident parity | 1 pass | 1 pass |
| Full locked workspace regressions | 111 pass | 111 pass |
| Restored workspace regressions | 111 pass | 111 pass |
| Two clean locked release builds | Pass | Pass |
| Prior milestone gates | Pass | Pass |
| 120 commits and checkpoint import at 48 | Pass | Pass |
| Payload and worker scratch refusals | Exit 3 / 3 | Exit 3 / 3 |

CPU Docker passed read-only, non-root, 2 GiB constrained admission verification. Both isolated policy-reader deals and the standalone 120-pass resident run also passed with read-only inputs, disabled network and matching native outputs.

Independent review confirmed the final repairs to the single outstanding merge reservation, exact metadata category admission and scaling of the diagnostics reservation. No unresolved findings remained.

## Exact keys and bounded resident commits

The three Phase 14 tests passed. `collision` retains two distinct paths with the same pot, stacks and action menu under a constant hash, yielding history IDs 14 and 15 and one/two row probes. `worker_remap` checks deterministic aliasing across temporary dictionaries and reversed input. `field_limit` checks the complete packed field constraints, including 48-bit history maximum, invalid actors, buckets, streets, reserved bits and root-ID rules. The literal key `0x03a8000000000001` encodes as little-endian bytes `[1,0,0,0,0,0,168,3]`.

The three Phase 15 tests passed. `map_parity` replays the versioned six-pass target trace derived from accepted Milestone 7 evidence. `last_slot` accepts a five-slot boundary, refuses six, preserves physical state and reproduces the clean control on retry. `shard_skew` warns at seven entries, admits eight and rejects nine in one ten-slot shard while overall occupancy is 8/40. Focused negative tests exercise prefix exhaustion, competing probes, stale/foreign and dropped preparations, incomplete or incompatible spans, nonfinite updates and category pressure.

| Live R0 boundary | Passes per seat | Rows | Payload slots | Terminals |
|---:|---:|---:|---:|---:|
| 6 | 1 | 10 | 24 | 20 |
| 12 | 2 | 19 | 45 | 38 |
| 48 | 8 | 111 | 282 | 222 |
| 120 | 20 | 277 | 705 | 552 |

All expanded rows, ordered actions, signed f64 regret bits, seat and traversal counters and next pass match after every one of the 120 commits. Fresh import from the accepted 48-pass checkpoint and 72 subsequent resident passes achieve the same final logical and policy bits. All 120 logical and traversal trace digests also match across platforms.

| Identity | Value |
|---|---|
| Boundary 48 reference checkpoint SHA-256 | `9b09fd28bbda055c919f14b91eebc11f92b7d8e83111ffe13c2dab6c432b4cb7` |
| Boundary 48 logical BLAKE3 | `d026a960dc47c553cdcc791bacfbb381195a24f2d29248cbac1ea03d45f510a4` |
| Boundary 120 logical BLAKE3 | `9393318721663fac9772592d187b8c41c23ec028e191a56f53614ac19e987645` |
| Current policy BLAKE3 digest | `0cf29fe757572c6f4c4677308260200e129ef3b52d46a1df9162d1037a5a772d` |
| Fresh resident physical BLAKE3 | `555614ee875e488920fcc49ca78023e81fd58bd7942c72e1d9262d279ac0bc1e` |
| Imported resident physical BLAKE3 | `a1a47ee6cad32eaccc14b51d9f72419a70377f8318d66f7ee89bfcb95f3abfff` |

Both resident modes return the same next deal for pass 120 as the serial reference: `[13,7,38,22,6,3,19,47,42,34,24,44,2,8,31,15,25]`. Physical digests differ between import and fresh run because the import assigns compact IDs from the boundary-48 logical snapshot. Each mode's physical digest matches across platforms.

A live payload refusal before pass 48 completion requires 284 slots against 282 available. The retained boundary-48 logical digest is unchanged and the physical digest remains `8e84a9045214b5b015736e0031f45f0169f435f551674201ae19e04c37dcbdf4` with a successful fitting retry matching its control (full receipt in archive). Standalone CLI payload pressure requires two slots against one; worker scratch pressure requires 4,809,728 bytes against 1,048,576. Both CLI probes retain committed pass zero and root-only state, exit 3 and write no checkpoint.

## Resource evidence

The fixture retains eight 8 MiB independent categories (64 MiB total) and a 128 MiB environment. Standalone `--measure-only` excludes reference-map and policy expansion; import temporarily overlaps with decoding the legacy reference.

Final store allocations and live charges in bytes are identical for fresh/imported mode. Peak charges include the wider execution scope.

| Category | Allocated store | Live store | Fresh peak charge | Import peak charge |
|---|---:|---:|---:|---:|
| Payload | 16,384 | 5,640 | 16,384 | 16,384 |
| Index/action layouts | 98,400 | 26,688 | 98,400 | 98,400 |
| History | 65,608 | 15,136 | 65,608 | 65,608 |
| Average | 0 | 0 | 0 | 0 |
| Cards | 0 | 0 | 1,128,432 | 1,128,432 |
| Workers | 0 | 0 | 4,818,062 | 4,817,966 |
| Merge | 0 | 0 | 5,088 | 65,890 |
| Other | 1,232 | 1,232 | 68,816 | 1,295,854 |

The 16-byte row descriptors consume 4,432 occupied bytes. With regret payload they account for 10,072 bytes. Including action layouts, prefix/index control and store metadata gives 48,696 live charged bytes and 181,624 allocated store bytes. The accepted reference map reported 92,284 accounted bytes. These are logical category charges, with different unused-capacity and metadata costs. The observed process working sets include executable, allocator, cards, workers and other resident pages. Category peaks are separate upper charges and need not coincide. The restore overlap charge is 1,227,038 bytes, including 37,642 reference map bytes and a 1 MiB decoder allowance. Normal endpoint comparison adds a separate 2,314,240-byte transient allowance.

Fresh occupancy is [69,77,77,54] in four 256-slot shards (277/1024 overall). None reaches the warning threshold. There are 628 prefix nodes, 302 row probe collisions, and a maximum five probes. The 0–16+ probe histogram is [1678,1057,155,50,13,2,0,0,0,0,0,0,0,0,0,0,0]. Restored occupancy is [67,79,76,55], with 299 collisions and maximum ten probes.

| Standalone command | Windows sampled working set | Linux lifetime RSS | Windows / Linux elapsed |
|---|---:|---:|---:|
| 120-pass fresh | 7,364,608 B | 11,272,192 B | 0.090 / 0.054 s |
| 48-pass import + 72 passes | 7,454,720 B | 11,210,752 B | 0.058 / 0.037 s |

Windows uses the native 100 ms sampler and peak working-set field. The short Linux native runs (0.048/0.031 s) only sampled 176,128/184,320 bytes at launch, so the separate kernel `wait4` process-lifetime measurement of the accepted CPU image executable is reported above. This measurement can include spawn/exec overhead. Both additional runs match the native logical execution fingerprints and were constrained to 2 GiB with read-only inputs; import uses a bounded temporary mount. The prior 7.24 MiB Windows reference observation provides context. These micro experiments do not establish production RSS, throughput or playing strength.

Windows independently rebuilt and verified the full local12 card artifact twice within its 2 GiB card-stage allowance. Highest sampled build working set was 10,940,416 bytes. Effective available host memory across those operations was 45,994,274,816–46,235,688,960 bytes (42.83–43.06 GiB). The full-profile 48 GiB admission gate refused all four operations as expected. CPU Docker also retained the 48 GiB refusal under its 2 GiB constraint. No local12 training run was part of this milestone.

## Evidence and handoff

The full archive is `C:\Users\xeuse\Documents\poker-rinnegan\CorePlan\Verification\Evidence\Milestone-08-2026-12-19\attempt-1`. It includes native command and source/toolchain receipts, literal keys, prefix replay, collision logs, pass parity, failure digests, process and category measurements, isolated execution, independent review and passing Windows/Linux/Docker comparison.

Phase 14 and 15 CorePlan gates are accepted. P5 remains open until Phase 16 proves durable recovery. The handoff consists of the exact key/descriptor specification, versioned reference trace, validated generation/pass boundary, compatibility adapter, capacity ledger and fault-injection results. The accepted serial checkpoint/export codecs are preserved.
