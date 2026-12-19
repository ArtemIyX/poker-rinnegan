# Milestone 5 verification

Accepted 2026-12-19. Deterministic action menus (Phase 08) and visible-card identity (Phase 09) pass on native Windows and the pinned Linux builder with Rust 1.99.1. The existing pinned CPU Docker CLI checks and cross-platform parity comparison pass.

## Reproduce

From the repository root:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --locked -p rinnegan-abstraction --test phase_08 -- --list
cargo test --locked -p rinnegan-abstraction --test phase_08 -- --nocapture
cargo test --locked -p rinnegan-abstraction --test phase_09 -- --list
cargo test --locked -p rinnegan-abstraction --test phase_09 -- --nocapture
cargo test --locked -p rinnegan-abstraction --test decision_replay -- --nocapture
cargo test --workspace --locked
cargo build --release --locked -p rinnegan-cli
cargo run --locked -p rinnegan-cli -- doctor --config configs/micro.toml
```

The [verification harness](../../scripts/verification/README.md) runs Phase 08 before Phase 09, then the replay demonstration. It retains the full earlier milestone regressions and records the commands, exit codes, exact vectors and source identities.

## Observed results

| Gate | Native Windows | Linux builder |
|---|---|---|
| Rust formatting and strict locked Clippy | Pass | Pass |
| Milestones 1–4 workspace regressions | 58 pass | 58 pass |
| Phase 08 integration and abstraction unit tests | 6 pass | 6 pass |
| Phase 09 named tests | 3 pass | 3 pass |
| Two-branch decision replay | 1 pass | 1 pass |
| Total workspace tests | 68 pass | 68 pass |
| Two clean locked release builds | Pass | Pass |
| Prior deliberate failure and double-weight probes | 101 then 0 | 101 then 0 |
| Half-up rounding mutation and restoration | 101 then 0 | 101 then 0 |
| Turn/river sorting mutation and restoration | 101 then 0 | 101 then 0 |

Both independent reviews found no actionable issues. The abstraction crate forbids unsafe code. The action list uses bounded fixed storage and the canonicalizer uses fixed byte arrays without allocating.

## Phase 08 — Action menu

All three required tests (`half_pot`, `jam_alias`, `cap`) and the additional fixture census passed. The half-pot arithmetic yields call 200, increment 475, total 725 and transfer 675. The wide menu's three-quarter-pot preflop re-raise rounds 487.5 up to 488, yielding total 738. Ordinary sizes obey exact full-raise bounds, duplicate jams occupy one slot, short jams consume a stage, and reopening restrictions suppress illegal raises.

The [frozen abstraction contract](../decisions/abstraction-v1.md) defines both semantic encodings and their BLAKE3 digests.

| Menu | Digest |
|---|---|
| M-small-v1 | `b39c8db4ccf6f4bbd42a30a4d178a4709f206137d7814aed825918200ac811d1` |
| M-wide-v1 | `b7a1be8f1fa066d93559e8145bffc62b55961540e502471e7110c114e6e25320` |

Observed fixture counters match exactly across Windows and Linux.

| Menu | Street | Decisions | Candidates | Below min | Above max | Duplicates | Max width |
|---|---|---:|---:|---:|---:|---:|---:|
| Small | Preflop | 6 | 4 | 0 | 1 | 1 | 4 |
| Small | Flop | 4 | 3 | 1 | 0 | 0 | 4 |
| Small | Turn | 1 | 1 | 0 | 0 | 0 | 3 |
| Small | River | 1 | 1 | 0 | 0 | 0 | 3 |
| Wide | Preflop | 6 | 9 | 0 | 3 | 1 | 5 |
| Wide | Flop | 4 | 5 | 1 | 0 | 0 | 4 |
| Wide | Turn | 1 | 2 | 0 | 0 | 0 | 4 |
| Wide | River | 1 | 2 | 0 | 0 | 0 | 4 |

There are zero forced decisions in the valid current engine fixtures. The engine advances a matched sole actionable seat automatically and an owing player has fold and call available. An isolated descriptor tests the one-action forced marker and ordinal resolution. Exact `Chips` stores a `u64`, so its conversion requires no narrowing. Checked intermediate arithmetic rejects invalid fractions and overflow. Menu width observations are fixture measurements. Tree sizing remains Phase 11.

## Phase 09 — Card identity

All three named tests (`class_census`, `suit_orbit`, `hidden_swap`) passed. The 1,326 physical hole pairs yield 169 classes with 13 classes of six, 78 of four and 78 of twelve combinations. Aces map to 168. The independent permutation reference checks 2,304 orbit cases, including all 24 suit renamings, hole and flop order, paired flops and repeated suits. Changing a visible rank or reversing differently ranked turn and river cards changes the grouped key.

The v1 canonical format is allocation-free and length-delimited. For hole IDs [47, 49] and board prefix [0, 1, 6, 18, 35], the literal bytes are:

| Street | Bytes (decimal) |
|---|---|
| Preflop | `[1,2,44,49,0,0,0]` |
| Flop | `[1,2,44,49,3,1,2,7,0,0]` |
| Turn | `[1,2,44,49,3,1,2,7,1,19,0]` |
| River | `[1,2,44,49,3,1,2,7,1,19,1,32]` |

Independent bound deals with an opponent/future-river exchange yield the same acting preflop class and canonical flop bytes through `observe_actor`. A mismatched bound deal is rejected. Two distinct legal histories with the same visible cards retain different public histories while their canonical bytes agree.

## Two-branch replay

Both menus reconstruct the prescribed decisions from genesis. Branch A contains three tagged action selections. Branch B contains eight tagged action/transition steps. Each candidate is checked against the exact legal descriptor and applied to the same immutable parent. Ordered action lists, transfers, reveal transitions and the resulting public histories match. A mismatched menu digest is rejected before resolving an ordinal. The alternate bound deal preserves BB's class 28, canonical flop bytes `[1,2,8,9,3,32,36,40,0,0]` and flop menu.

The disposable copy with half-up rounding removed fails the demonstration test. The copy that sorts turn and river together fails the suit-orbit test. Restoring each source byte sequence yields a passing rerun. Both platforms record Cargo exits 101 and 0 respectively.

## Experiment identity and platform receipt

Both profiles still select M-small-v1. Fingerprint schema 3 intentionally binds the menu definition digest in addition to the name. The prior schema 1 and 2 regression vectors and the exact replay wire contracts remain tested. The micro identity is `6115d7d6fd7aac2f6d66f8e9994ea88ea52d9ae8dd77f974d779b33583c85aeb`. The local12 schema-3 fixture is `cca3bd4531ece0cd1c584781920222c3db1bd831adbcbf034a7346384b9b1ce0`.

- Verified source revision `3a44f5776de8472b8f65e47bfd9caf5987d3aa59`.
- Workspace SHA-256 `0f3ea0aa3df347a620b516a3b84cf7f2f35766923d56e8cf7e68b0431613d7fe`.
- Cargo.lock SHA-256 `3458d53ca8b63afc2daf771d64fdf430fbb4f6708cb97ed5a4b8f356e6860287`.
- Verification script SHA-256 `baf4b58871be52cea96c9845fd73417fe5744b6118c894624ecb397f9eaa0bd1`.

Native triples are x86_64-pc-windows-msvc and x86_64-unknown-linux-gnu. The pinned Rust 1.99.1 Linux builder includes rustfmt and Clippy. The CPU Docker runtime admits micro under a 2 GiB limit and rejects local12 with exit 3 and HOST_LIMIT before creating a run. The same source, lockfile, workspace, script, micro identity and prior deterministic chance/game receipts match; new abstraction evidence matches exactly.

## Evidence and handoff

The CorePlan design directory stores raw command receipts, the full menu fixtures and counters, the 169-row class report, canonical observation corpus, negative controls, hidden-swap receipts, tagged ordered branch traces, both independent reviews and mutation failure/restoration logs at `Verification/Evidence/Milestone-05-2026-12-19/attempt-1`. Its `compare/platform-parity.json` reports success.

Phases 08 and 09 are accepted. Proceed to Phase 10 — Card Artifacts with the canonical corpus, class census and encoding identity. P3 remains open for later card artifacts and tree sizing.
