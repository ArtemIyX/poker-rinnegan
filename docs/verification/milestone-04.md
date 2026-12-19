# Milestone 4 verification

Accepted 2026-12-19. Phase 06 tiny-game oracle and Phase 07 external sampling pass on native Windows and the pinned Linux builder with Rust 1.99.1. The existing CPU Docker CLI regression suite and cross-platform parity comparison also pass.

## Reproduce

From the repository root:

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --release --locked -p rinnegan-cfr --test phase_06 -- --nocapture
cargo test --release --locked -p rinnegan-cfr --test phase_07 -- --nocapture
cargo test --workspace --locked
cargo build --release --locked -p rinnegan-cli
cargo run --locked -p rinnegan-cli -- doctor --config configs/micro.toml
```

[Verification harness](../../scripts/verification/README.md) describes the named test listing checks, native clean builds, CPU Docker and receipt comparison. The independent CorePlan JavaScript checker also passed. Rust acceptance requires only repository sources.

## Observed results

| Gate | Native Windows | Linux builder |
|---|---|---|
| Rust formatting and locked Clippy | Pass | Pass |
| Milestone 1–3 regression tests | 35 pass | 35 pass |
| Phase 06 named tests | 3 pass | 3 pass |
| Phase 07 named tests | 3 pass | 3 pass |
| Fixtures, exact oracle, sampling and enumeration regressions | 17 pass | 17 pass |
| Total workspace tests | 58 pass | 58 pass |
| Two clean locked release builds | Pass | Pass |
| Deliberate failing assertion and restored suite | 101 then 0 | 101 then 0 |
| Deliberate double weighting and restored estimator | 101 then 0 | 101 then 0 |

## Exact full-tree CFR

The six-deal Kuhn fixture has 12 information sets and 24 legal action entries. The analytical equilibrium gives seat 0 value −1/18 chip per hand and individual best-response gains of approximately 2.78e-17 chips, within the 1e-12 tolerance. Each seat's independent 64-plan enumeration agrees with the grouped information-set best response.

| Iterations | Reach-average exploitability (chips/hand) |
|---:|---:|
| 10 | 0.09620850020140505 |
| 100 | 0.02567473584694803 |
| 1,000 | 0.00726910640856436 |
| 10,000 | 0.002317786314974299 |
| 100,000 | 0.0006762196803393045 |

At 100,000 simultaneous iterations seat 0 has value −0.05555470109817845. Gains are 0.0007849060532252039 and 0.000567533307453405, below the agreed exploitability gate of 0.01. The 100,000 ordered state digests, including cumulative regret and own-reach average state, are identical across Windows and Linux.

Leduc passes independent physical deal multiplicity, visibility, raise cap, fold, pair, high-card and tie checks, plus generic full-tree oracle compatibility.

The frozen three-seat profile has individual best-response gains of 0.25766666666666682, 0.20766666666666675 and 0.17466666666666683 chips per hand for seats 0, 1 and 2, respectively. A supplemental call to the oracle's public report API yielded identical values on both platforms. It returns individual gains without a two-seat exploitability metric.

## External sampling and R0 replay

| Fixture | Action entries | Complete traces by traverser | Maximum absolute error |
|---|---:|---|---:|
| Kuhn | 24 | 16 / 12 | 3.8163916471489756e-17 |
| Three-seat ante | 72 | 46 / 36 / 30 | 1.8279648628105605e-16 |

Every traverser's enumerated mass is within 2.3e-16 of one. Zero-probability own actions are updated and zero-probability opponent actions are excluded. The independent two-opponent arithmetic check gives [−0.25, 0.75]. The disposable double-weight mutation fails the named test and the restored calculation passes, demonstrating sensitivity to the reach-weighting bug.

Seed 17 replays passes 0–3 for Kuhn and 0–5 for the three-seat fixture, with exact draw and action identity. Full sampling traces and R0 evidence have identical SHA-256 digests on Windows and Linux. R0 stores sampled utility, regret deltas and replay data. Phase 06 owns exact average-strategy accounting.

The independent reviewer found and the implementer corrected invalid draw input acceptance and unbounded exhaustive enumeration. A second reviewer verified both corrections and passed the targeted strict Rust gates. The crate forbids unsafe code, validates bounded immutable game trees and uses ordered dense rows, reusable scratch buffers and finite checked updates. The Phase 06 release test suite including all trace digests ran in 0.20 seconds on Windows and 0.15 seconds on Linux, and Phase 07 completed in 0.01 seconds on each.

## Source and platform identity

- Verified source revision `448c7698646c73da03e0274344542cf9ee00a8d6`.
- Workspace SHA-256 `2e8b0ad07681b7a31c0ef95eb6d6a50322aa9f836ea680ba02b4904759adb64d`.
- Cargo.lock SHA-256 `ce959e04f75bfc40bc210a32167d34e2abf5d0cc73de4ec8de2a61523a62b2fb`. Only the new CFR workspace package and its existing workspace dependencies were added.
- Verification script SHA-256 `4077d4a63ed73558db8ea49b87cccc82f887aee4b8504433977eac655b7a22ad`.

Native targets were x86_64-pc-windows-msvc and x86_64-unknown-linux-gnu. The latter used the pinned Rust 1.99.1 Linux builder with rustfmt and Clippy installed. The separate CPU Docker runtime ran as a non-root user with the 2 GiB cap, admitted micro and refused local12 with exit 3 before creating a run. Prior card, game and experiment identity evidence matched across platforms.

## Evidence and handoff

The [tiny-game reference contract](../decisions/tiny-games-v1.md) freezes the fixture rules, observation keys, action order, profiles, update timing, stream domains and tolerances.

Raw receipts, ordered iteration digests, keyed action expectation tables, complete trace masses, seeded R0 passes, reviewer reports and mutation failure/restoration diagnostics are stored in the CorePlan design directory at `Verification/Evidence/Milestone-04-2026-12-19/attempt-1`. Its `compare/platform-parity.json` confirms all receipts passed. Phase 06 and 07 checklist entries are accepted. Proceed to Phase 08 — Action Menu.
