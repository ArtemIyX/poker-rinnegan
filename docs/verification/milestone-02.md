# Milestone 2 verification

Accepted 2026-12-18. Phase 02 reproducible cards and chance and Phase 03 reference evaluator passed using Rust 1.99.1 on native Windows and Linux inside the pinned Rust builder, with the CPU-only Docker runtime. The local verification harness also confirmed cross-platform identity.

## Reproduce

From the repository root:

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --locked -p rinnegan-cli -- doctor --config configs/micro.toml
cargo test --locked -p rinnegan-cards --test phase_02 -- --nocapture
cargo test --locked -p rinnegan-cards --test phase_03 -- --nocapture
cargo test --locked -p rinnegan-game --test seeded_showdown -- --nocapture
```

For clean build, Docker and cross-platform comparison receipts, follow the [local verification harness](../../scripts/verification/README.md).

## Observed results

| Gate | Native Windows | Linux |
|---|---|---|
| Rust formatting and locked Clippy | Pass | Pass |
| Phase 00, 01 and legacy walk | 9 pass | 9 pass |
| Phase 02, stream invariant tests | 5 pass | 5 pass |
| Phase 03 evaluator | 3 pass | 3 pass |
| Card visibility, seeded showdown | 4 pass | 4 pass |
| Total workspace tests | 21 pass | 21 pass |
| Two clean locked release builds | Pass | Pass |
| Deliberate failure and restored pass | 101 then 0 | 101 then 0 |

All native chance vectors, visibility observations, resolved fixtures and showdown ranks matched. Docker admitted micro, rejected local12 under its non-swapping 2 GiB limit with exit 3 and identical schema-two semantic identity across all three environments.

The full exact five-card category census matched on both native platforms.

| Category | Observed |
|---|---:|
| High card | 1,302,540 |
| One pair | 1,098,240 |
| Two pair | 123,552 |
| Three of a kind | 54,912 |
| Straight | 10,200 |
| Flush | 5,108 |
| Full house | 3,744 |
| Four of a kind | 624 |
| Straight flush | 40 |
| Total | 2,598,960 |

The [frozen chance contract](../decisions/card-chance-v1.md) uses exactly pinned ChaCha12, versioned BLAKE3 stream derivation, unbiased bounded draws and canonical seat-ordered deal bytes. The seed 17/pass 0 golden deal was `[18,51,3,11,12,21,39,23,29,17,31,33,26,42,34,19,50]`. The public seeded test verifies all six ranks and every authorized board prefix.

## Identity and handoff

- Verified source revision `9c55e91c88d556130cfb9bc05d928cdda688df01`.
- Workspace SHA-256 `994ad107ea4fa903d7b6f0189ea29357afafd53e84cec603ce73c6fc6285b97a`.
- Cargo.lock SHA-256 `f640c82927200d035b146b33a7f579b3b3dedd5b118d6f27869974bf785fd9fb` remained identical across four clean release builds.
- Verification script SHA-256 `7c98c7d2ea76d3bef70aa3a6f75391d188ed4349fbf56aff8eddbb29bd17b75a`.
- Micro schema-two fingerprint `30e35426673f8866b8fff2b5a63ad1e7a40a0d2c9a3cee264109839d6abd1862`; local12 schema-two fingerprint `08aa010c371e4789c6d95114df9a3e30b12bafe9cc076abbc0f2ef7ac9ef51e4`. Schema-one vectors remain historical, and original input digests retain their meaning.

Raw receipts, independent reference fixtures, fingerprint migration, exhaustive census and review are archived in the CorePlan design directory under `Verification/Evidence/Milestone-02-2026-12-18/attempt-1`. Its Phase 02 and 03 checklist entries are accepted. Phase 01 regression evidence has been refreshed for fingerprint schema 2. Phase 04 (exact betting) and Phase 05 (settlement and replay) remain open.
