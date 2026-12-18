# Milestone 3 verification

Accepted 2026-12-18. Phase 04 exact betting and Phase 05 settlement and replay pass on native Windows and Linux with Rust 1.99.1, and the pinned CPU-only Docker runtime. The P1 exact-game gate is complete.

## Reproduce

From the repository root:

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo test --locked -p rinnegan-game --test phase_04 -- --nocapture
cargo test --locked -p rinnegan-game --test phase_05 -- --nocapture
cargo test --locked -p rinnegan-game --test complete_hand -- --nocapture
cargo test --locked -p rinnegan-game --test replay_v2
cargo run --locked -p rinnegan-cli -- doctor --config configs/micro.toml
```

[Local verification instructions](../../scripts/verification/README.md) include native clean builds, CPU Docker and canonical receipt comparison.

## Observed results

| Gate | Native Windows | Linux |
|---|---|---|
| Rust formatting and locked Clippy | Pass | Pass |
| Accepted Milestone 1 and 2 tests | 21 pass | 21 pass |
| Phase 04 exact betting | 3 pass | 3 pass |
| Phase 05 settlement | 3 pass | 3 pass |
| Replay v2 corruption and compatibility | 2 pass | 2 pass |
| Complete-hand corpus and branch tests | 4 pass | 4 pass |
| Additional bound-board visibility | 2 pass | 2 pass |
| Total workspace tests | 35 pass | 35 pass |
| Two clean locked release builds | Pass | Pass |
| Deliberate failure and restored pass | 101 then 0 | 101 then 0 |

The fixed seed 17/pass 0 complete hand limps through the blinds, checks on every street, and reaches the BTN ace-high flush. The pot of 600 is awarded once, with final stacks [10500, 9900, 9900, 9900, 9900, 9900] and utilities [500, -100, -100, -100, -100, -100]. The all-in runout and contribution-tier fixtures preserve 60,000 chips. The side-pot fixture refunds 200 and awards the main pot 400 and side pot 600 to different winners.

The seeded corpus contains 128 complete legal hands, with 382 folds, 12 checks, 408 calls and 272 raises. Every state and terminal ledger matches replay from genesis. Alternate immutable branches preserve the original state and observation. Schema-one walk fixture SHA-256 `84f33e4cce6a71a2b9fdc9ace697e917e54fc8264be081165426c5ebf9eb7abe` is the exact prior archived bytes. Schema-two replay rejects invalid actor, contribution, reveal, settlement, digest, incomplete and post-terminal events.

## Source and platform identity

- Verified source revision `6f8a500992d02d1d30729381e746f46761fdeced`.
- Workspace SHA-256 `325c0402975dd569545200baf4f1ca2c272dcdf1a35942f169994e0c3a3f1e98`.
- Cargo.lock SHA-256 `f640c82927200d035b146b33a7f579b3b3dedd5b118d6f27869974bf785fd9fb` remained identical across four clean release builds and matches Milestone 2.
- Verification script SHA-256 `638550b7e99b1a17648e3d54ad7bce53e94154f4f04b608bd446df238d6e29b6`.

New game vectors (exact legal descriptors, board reveals, tier ledgers, seeded traces, observations and branch digests) matched across Windows/Linux. Prior Milestone 2 chance vectors and manifest fingerprint identity are unchanged. Docker ran without root under the 2 GiB cap, accepted micro and returned code 3 for local12 before run creation.

## Handoff

The [exact game and replay contract](../decisions/exact-game-v1.md) documents the immutable reference and schema compatibility. Raw receipts, named test listings, private fixture separated from public replay, complete-hand and all-in traces, tier payouts, randomized corpus, review and checksums are archived in the CorePlan design directory under `Verification/Evidence/Milestone-03-2026-12-18/attempt-1`. Its Phase 04 and 05 checklist entries are accepted. Phase 06 tiny-game oracle is next; later training and storage phases remain open.
