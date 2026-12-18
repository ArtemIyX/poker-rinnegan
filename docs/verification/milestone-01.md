# Milestone 1 verification

Accepted 2026-12-18 using Rust 1.99.1 on native Windows and Linux (inside the pinned Rust builder), plus the pinned CPU-only Docker runtime. The verification harness runs locally without a hosted workflow.

## Reproduce

From the repository root:

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --release --locked -p rinnegan-cli
cargo run --locked -p rinnegan-cli -- doctor --version
cargo run --locked -p rinnegan-cli -- doctor --config configs/micro.toml
cargo test --locked -p rinnegan-game --test walk
```

For clean build and container receipts, follow [the local verification harness instructions](../../scripts/verification/README.md).

## Observed results

| Gate | Native Windows | Linux |
|---|---|---|
| Rust formatting and locked Clippy | Pass | Pass |
| Phase 00 integration tests | 3 pass | 3 pass |
| Phase 01 integration tests | 3 pass | 3 pass |
| Walk integration tests | 3 pass | 3 pass |
| Repeated clean locked release builds | 2 pass | 2 pass |
| Deliberate failure and restored pass | 101 then 0 | 101 then 0 |

All four release builds retained the same Cargo.lock SHA-256 `4a175017ab2874171cc2ef0d1906db4a3db8bfc79fae4c24a5ad71a105c01f4d`. Verified Rust source revision `eee934b33f96972e925c41de0bfd743ed0e22de7`, workspace input SHA-256 `e127ee74b07daf3934ae9bd99ca62c424e4868fe7a30a0145d47bfcf9e9be351`. Timing-aware verification script SHA-256 `b971ca95e1c44336c8e5f765dca31100b6fb43315538ec7edf97a9b2cae53909`.

The Docker CLI ran under UID/GID 65532, with a read-only root filesystem, a mounted output directory, 2 GiB memory and no extra swap. Micro passed. local12 returned exit 3 with a HOST_LIMIT diagnostic from both the original and a writable-copy configuration without creating a run directory.

Resolved micro/local12 manifests, canonical hash vectors and the full passing walk trace matched between Windows and Linux. local12 resolves to 40 GiB internal, 48 GiB environment, 1,042 epochs and 16,672 passes per seat without allocating the training buffers. The big blind receives 150 chips gross and the terminal stacks are [10000, 9950, 10050, 10000, 10000, 10000].

## Handoff

Raw receipts, resolved fixture JSON, rejection table, hash vectors, standalone walk trace and review are archived in the CorePlan design directory under `Verification/Evidence/Milestone-01-2026-12-18/attempt-2`. Earlier successful attempt 1 is preserved in the same milestone evidence directory.

Phase 00 and 01 are accepted. The narrow walk preview is recorded separately. Phases 02–05 remain open; the next phase is reproducible card dealing. Card artifact verification and storage runtime checks belong to later phases.
