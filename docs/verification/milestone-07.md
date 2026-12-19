# Milestone 7 verification

Accepted 2026-12-19. Phase 12 Serial Trainer and Phase 13 Micro Round Trip passed native Windows, the pinned Linux builder, strict locked checks, independent review and CPU Docker. The complete six-seat micro R0 pipeline trains, checkpoints, resumes, exports and plays legally with identical learning state across processes and platforms.

This is a 120-pass reproducibility reference. Playing strength, convergence, compact keys, production resident storage and crash recovery remain later experiments.

## Reproduce

From the repository root:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --locked -p rinnegan-trainer --test phase_12 -- --list
cargo test --release --locked -p rinnegan-trainer --test phase_12 -- --nocapture
cargo test --locked -p rinnegan-trainer --test phase_13 -- --list
cargo test --release --locked -p rinnegan-trainer --test phase_13 -- --nocapture
cargo test --workspace --locked
cargo build --release --locked -p rinnegan-cli
```

The [verification harness](../../scripts/verification/README.md) runs these checks and Milestones 1–6, the two full subprocess branches, corrupt and restored checkpoint probes, export collision protection, two independent simulated hands and platform comparison. Run native Windows with `--local12 --restricted-reference PATH` for the previous full local12 card artifact and restricted sizing regression. Use new isolated receipt directories. The frozen experiment and codecs are documented in [serial micro v1](../decisions/serial-micro-v1.md).

## Observed gates

| Gate | Native Windows | Pinned Linux builder |
|---|---|---|
| Format and strict locked Clippy | Pass | Pass |
| Phase 12 named release suite | 3 pass | 3 pass |
| Phase 13 named release suite | 3 pass | 3 pass |
| Full locked workspace regressions | 95 pass | 95 pass |
| Two clean locked release builds | Pass | Pass |
| Earlier milestone mutation and restoration gates | Pass | Pass |
| Checkpoint read corruption / restoration | Exit 2 / 0 | Exit 2 / 0 |
| Identical export / export over checkpoint | Exit 0 / 2 | Exit 0 / 2 |
| Uninterrupted / split state equivalence | Pass | Pass |
| Isolated reader, both deals | Pass | Pass |

The independent reviewer found and confirmed repairs to pass prevalidation, logical counter feasibility, no-clobber policy publication, regular-file decoder input and integrity-probe precision. The final review found no open issues. All prior test targets and evidence comparisons passed, including micro card bytes, local12 full card-stage rebuild/reload, bounded size reports and constrained Docker admission checks.

## Phase 12 — Serial trainer

The R0 fixture uses seed 17, one worker, one pass per epoch, six target seats in rotation, the accepted micro artifact and M-small-v1. The fixed stop limit is 120 clock-independent committed passes. The three named tests passed.

- `rotation` verifies two target passes per seat at boundary 12 and terminal chip conservation.
- `read_miss` checks uniform absent opponent rows without committed allocation, independently calculated first target regret updates, late capacity and numeric failures, incompatible action order, invalid mutable state and deterministic retry.
- `replay_pass` compares exact traces and logical hashes with the cache disabled and enabled, hidden-card exchanges and different legal betting paths ending in equivalent chip states.

Ordered traces include all six passes of the first cycle, acting observation digests, exact path/action identities, sampled opponent draw indices and 53-bit values, action utilities, weighted node values, unweighted deltas and before/after regrets. Per-pass deterministic diagnostics preserve the trace digest through the full run. Private next-deal bytes are stored in the separate diagnostics for reproducibility.

The following committed boundary counts match exactly on both platforms.

| Committed passes | Per seat | Rows | Stored action slots | Terminals | Accounted map bytes |
|---:|---:|---:|---:|---:|---:|
| 6 | 1 | 10 | 24 | 20 | 4,246 |
| 12 | 2 | 19 | 45 | 38 | 7,132 |
| 48 | 8 | 111 | 282 | 222 | 37,642 |
| 120 | 20 | 277 | 705 | 552 | 92,284 |

The complete run records 1,387 reveals and 478 showdowns. Forced-menu decisions are absent in this legal production trace; a synthetic descriptor fixture independently exercises single-action handling.

| Street | New rows | Target visits | Opponent reads | Opponent misses | Assignments | Cumulative target action slots |
|---|---:|---:|---:|---:|---:|---:|
| Preflop | 224 | 226 | 1,822 | 1,806 | 2,048 | 577 |
| Flop | 31 | 31 | 211 | 211 | 242 | 81 |
| Turn | 14 | 14 | 60 | 60 | 74 | 34 |
| River | 8 | 8 | 25 | 25 | 33 | 19 |

The preflop class mapping and postflop verified current-street assignment retain the Phase 09/10 contracts. Repeated row updates preserve ordered action slots. The 277 rows remain a small sample of the production tree.

### Resource measurements

The dedicated fixture retained the 64 MiB internal and 128 MiB environment reservations. Its 24 MiB map allowance is split between payload, index and history. Actual final map accounting is 5,640 bytes payload, 83,216 bytes index/action metadata and 3,428 bytes full paths, totaling 92,284 bytes. Peak accounted pass scratch was 4,859,374 bytes, below its 8 MiB allowance. Heap cache capacity is separately bounded to 1 MiB.

| Full 120-pass train | Windows | Linux |
|---|---:|---:|
| End-to-end command duration | 0.520 s | 0.832 s |
| Observed peak working set | 7,589,888 B (7.24 MiB) | 5,562,368 B (5.30 MiB) |

The per-process high-water observation is sampled at 100 ms intervals. It is not a hard OS cap. BTreeMap insertion has no fallible allocation interface; conservative logical/category charges and semantic checks occur before publication. The micro row and memory evidence is intended as a correctness oracle for later storage design. It does not characterize production map occupancy or training throughput.

The previous local12 full card-stage regression rebuilt and verified the same artifact twice on Windows. The separate 2 GiB card reservation passed, with observed peak build working set 10,866,688 bytes. Its effective host environment availability was 47,933,915,136–48,116,957,184 bytes (44.64–44.81 GiB), so the full-profile 48 GiB gate refused all four local12 operations. The Milestone 7 trainer never reserves that production ledger.

## Phase 13 — Micro round trip

The named `split_run`, `bad_resume` and `independent_play` tests passed. The full CLI demonstration ran seed 17 uninterrupted through 120 passes, and separately 48 passes, exited, restored read-only with zero additional epochs, and exited again before restoring and running 72 additional epochs.

Every ordered pass report and all six initial public trace hashes match between branches and native platforms. At boundary 48, archive inventory and generation bytes remain exactly unchanged through the zero-work restore. The integrity probe flips a finite regret bit, refuses the bad checkpoint before state advancement, restores its exact bytes and verifies the recovered state. Export idempotence and checkpoint-overwrite refusal preserve all run bytes. Checksum-valid malformed fields, wrong experiment identities, wrong file kinds and invalid policy probability/action records are rejected by the named scenarios and focused codec tests.

| Identity | Value |
|---|---|
| Experiment fingerprint | `08cb4415b5401985c2c80d0ac8363811bf8845d279ef1b25a00fe8b5ddf565c7` |
| Micro card artifact | `4b389f854d201be83b17490def1ca99010519d45d4dd075fcccd9a5a64e80d04` |
| Boundary 48 logical BLAKE3 | `d026a960dc47c553cdcc791bacfbb381195a24f2d29248cbac1ea03d45f510a4` |
| Boundary 120 logical BLAKE3 | `9393318721663fac9772592d187b8c41c23ec028e191a56f53614ac19e987645` |
| Final checkpoint BLAKE3 checksum | `eddeb7daa3af8505725f686a3880c9f205e082f6ef7228233d8f25827f47cff2` |
| Final checkpoint SHA-256 | `7ef290ebd3433c09ff5bdf0eaecc420afee7b771a639ac3fbdccff2ecac07170` |
| Current policy BLAKE3 digest | `0cf29fe757572c6f4c4677308260200e129ef3b52d46a1df9162d1037a5a772d` |
| Current policy SHA-256 | `35a1a23dc361c399bc69f85ad998cc874add3b6f9896c78b6b472cae62af6f4d` |

Both final policy files have 277 ordered rows and exact matching f32 probability bits. The next unconsumed deal for ID 120 has canonical bytes `[13,7,38,22,6,3,19,47,42,34,24,44,2,8,31,15,25]` and does not advance the committed boundary.

### Independent inference

Both original trainer run paths were removed from the reader fixture before fresh play. The reader inputs contain only the immutable card components, policy, config and exact rules. Both hands additionally ran in a network-disabled, non-root CPU Docker container with read-only root and **only the reader inputs mounted read-only**, preventing access to the training run and checkpoints. Results match the Windows and Linux records and reader file inventory remains unchanged.

Seed 29, deal indices 0 and 1 are independent of the training seed. Index 0 exercises preflop and flop betting. Index 1 is the targeted learned-row fixture, reaching the exact nonuniform probability vector `[1.0,0.0,0.0,0.0]` and then an all-in runout. The test selection ensures a uniform-only reader cannot satisfy the gate; it provides no estimate of practical coverage or strength.

| Deal index | Legal actions | Final stacks in BTN/SB/BB/UTG/HJ/CO order |
|---:|---:|---|
| 0 | 14 | 20,450 / 9,750 / 9,900 / 0 / 9,900 / 10,000 |
| 1 | 6 | 10,000 / 9,950 / 0 / 10,000 / 30,050 / 0 |

Each settlement sums to 60,000 chips and zero total net utility. Exact coverage is 0/10 preflop and 0/4 flop on deal 0. Deal 1 has one exact preflop hit among six decisions (16.7%), with three unseen-bucket and two unseen-history fallbacks. Streets with no decisions have undefined coverage. The named test independently exercises exact, unseen-history, unseen-bucket, off-tree and incompatible lookup semantics. A focused synthetic descriptor unit test exercises the forced lookup.

## Source and platform identity

- Verified source revision `a86d31d7cb3adc662090bb37deb8d02d7b704a13`.
- Workspace SHA-256 `87627a51c2ea4c508ab5a1d7e5276926069205279ef9c6756072bf32f1d5cbe8`.
- Cargo.lock SHA-256 `fab1208602143fde3b34bdb6372050fc051639b43846c4e5b92e7bda5242752a`.
- Verification script SHA-256 `d8cd50cc44689ff74ad9c2755a075eaaf0193a64173b944e3bdb56e5c0e72945`.

Native triples x86_64-pc-windows-msvc and x86_64-unknown-linux-gnu, Rust 1.99.1. Linux used the pinned Rust builder with rustfmt/Clippy installed and two Cargo build jobs. Windows and Linux were launched asynchronously to avoid the command wrapper's 120-second limit; both success receipts were produced, and the Linux container exited 0. The pinned CPU Docker runtime retained its 2 GiB memory/swap limits, non-root and read-only checks, micro admission and local12 refusal before creating a run.

## Evidence and handoff

The CorePlan design directory archives all raw receipts, verified micro and local12 model artifacts, serial run snapshots and exact checkpoints, initial six traces, 120 ordered pass diagnostics, independent policy reader inputs and play traces, intentional corruption/restoration probes, final independently reviewed repairs and platform comparison at `Verification/Evidence/Milestone-07-2026-12-19/attempt-1`. Its `compare/platform-parity.json` reports success.

Phases 12 and 13 are accepted. Proceed to Phase 14 — Exact Keys using the full-path sorted map, immutable restart fixture and reference action/probability traces as the oracle for compact keys and the future resident store.
