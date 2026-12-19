# Milestone 6 verification

Accepted 2026-12-19. Phase 10 card artifacts and Phase 11 bounded betting-tree sizing passed the named gates, independent source review, all previous regressions and host-independent Windows/Linux parity. The pinned CPU Docker admission/refusal checks passed. The full local12 **card-stage** experiment passed on Windows within its separate 2 GiB reservation. The complete training profile still requires the 48 GiB environment gate, which this host did not pass.

## Reproduce

From the repository root, use isolated receipt directories. The frozen contracts are [card artifacts v1](../decisions/card-artifacts-v1.md) and [tree sizing v1](../decisions/tree-sizing-v1.md).

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --locked -p rinnegan-abstraction --test phase_10 -- --list
cargo test --release --locked -p rinnegan-abstraction --test phase_10 -- --nocapture
cargo test --locked -p rinnegan-cli --test phase_11 -- --list
cargo test --release --locked -p rinnegan-cli --test phase_11 -- --nocapture
cargo test --workspace --locked
cargo build --release --locked -p rinnegan-cli
```

The [verification harness](../../scripts/verification/README.md) runs all these checks, two clean release builds, the earlier evidence and fault probes, two isolated micro builds and fresh-process verification on each native target. On the Windows host, `--local12 --restricted-reference PATH` additionally runs two full local12 builds and reloads, both real-menu sizing experiments and the independent Node reference. The cross-platform comparison independently checks archived component bytes, deterministic assignments, named test vectors and sizing arithmetic.

## Observed gates

| Gate | Native Windows | Pinned Linux builder |
|---|---|---|
| Rust formatting and strict locked Clippy | Pass | Pass |
| Phase 10 named release tests | 3 pass | 3 pass |
| Phase 11 named release tests | 3 pass | 3 pass |
| Locked workspace regressions | 85 pass | 85 pass |
| Clean locked release builds | 2 pass | 2 pass |
| Prior fault probes and restoration | Pass | Pass |
| Fitted-center corruption / restoration | Exit 2 / 0 | Exit 2 / 0 |
| Shared-suffix undercount / restoration | Exit 101 / 0 | Exit 101 / 0 |
| Micro build/reload and rebuild | Pass | Pass |
| Full local12 build/reload and rebuild | Pass | — |

The final independent reviewer examined the information boundary, direct evaluator, artifact schema and publication, cache accounting, suffix state, partial counts, overflow and harness. No actionable findings remained. The review and all actual receipts are archived.

## Phase 10 — Card artifacts

Seed 17. Training and held-out canonical IDs have empty intersection, and feature digest mismatch is rejected. Both micro builds contain 128 train and 32 held-out observations per street. Both local12 builds contain 10,000 train and 2,000 held out per street. Physical local12 draws are 12,048 flop, 12,002 turn and 12,000 river, with repeated suit-orbit draws included in recorded multiplicities.

| Profile | Manifest BLAKE3 identity |
|---|---|
| Micro | `4b389f854d201be83b17490def1ca99010519d45d4dd075fcccd9a5a64e80d04` |
| Local12 | `af42bcdf47a3716efd75a81d0cda42479ef14e779386d0e6fcf4987ecb4a0bd4` |

Micro component bytes and ordered held-out bucket assignments match across Windows and Linux. Each local12 build matches its independent rebuild and fresh-process reload. Center corruption leaves the manifest unchanged and fails the component hash check. The royal-flush-board oracle independently enumerates 990 distinct legal pairs, with 0 wins, 990 ties, 0 losses and equity 0.5. All 24 suit renamings preserve its assignment. The fixed corpus additionally checks 312 suit-orbit cases and the Phase 09 hidden-opponent/future-river swap across cache modes. The cache scenario exercises 13 warm hits, 13 misses per disabled/cold/evict mode and 10 evictions, plus deal-local reuse.

### Held-out quality

Squared Euclidean mean distortion, mean gap to the second nearest center, occupancy range and mean squared feature deviation against the larger-sample reference are shown below. Eight fixed held-out observations per street are compared against the larger sample. No empty training or held-out buckets were observed.

| Profile | Street | Held-out distortion | Mean gap | Occupancy min–max | Larger-sample deviation |
|---|---|---:|---:|---:|---:|
| Micro | Flop | 0.041243 | 0.048823 | 1–12 | 0.022449 |
| Micro | Turn | 0.063444 | 0.097019 | 5–13 | 0.043833 |
| Micro | River | 0.004528 | 0.039437 | 6–9 | 0 |
| Local12 | Flop | 0.021624 | 0.021312 | 29–326 | 0.028080 |
| Local12 | Turn | 0.029538 | 0.047403 | 41–263 | 0.041942 |
| Local12 | River | 0.000562 | 0.004214 | 143–190 | 0 |

All three local12 flop and turn restarts reached the 50-iteration limit. The saved quality components retain every restart objective, selected seed, full occupancy quantiles and larger-sample deviations. The finite cap is part of the frozen fitting protocol. The river feature is exhaustive and has zero larger-sample deviation. Feature variation on earlier streets and the one-random-opponent proxy limit conclusions about multiway playing strength.

### Memory and online assignment

Windows local12 builds completed in 0.979 and 0.985 seconds, and reload diagnostics in 0.149 and 0.154 seconds. Observed peak process working set across builds was 10,821,632 bytes (10.32 MiB), below 2 GiB. Sampling uses OS high-water observations at 100 ms intervals and does not impose a separate OS-enforced cap. The conservative build allocation bound, bounded worker scratch and cache allocation limits are separate checks. Model and feature scratch reservations are 19,428 and 65,536 bytes for local12, 14,416 and 65,536 for micro. The 16-entry warm/cold cache uses 2,560 bytes and the forced-eviction cache uses 160 bytes.

Windows local12 build 1 timing measurements, 16 samples per street and mode (microseconds):

| Street | Cache off p50 / p95 / p99 | Cold p50 / p95 / p99 | Warm p50 / p95 / p99 | Evict p50 / p95 / p99 | Feature p50 | Lookup p50 | Deal-to-assignment p50 |
|---|---|---|---|---|---:|---:|---:|
| Flop | 212 / 224.7 / 224.7 | 211.1 / 228.3 / 228.3 | 0.2 / 0.3 / 0.3 | 211.6 / 249 / 249 | 209.8 | 0.2 | 208.7 |
| Turn | 148.3 / 156.9 / 156.9 | 148.4 / 162.9 / 162.9 | 0.3 / 0.3 / 0.3 | 147.2 / 151.8 / 151.8 | 150.4 | 0.2 | 146.6 |
| River | 20.4 / 22.8 / 22.8 | 20 / 21.8 / 21.8 | 0.3 / 0.5 / 0.5 | 19.2 / 21.3 / 21.3 | 21.4 | 0.1 | 21 |

Each warm sequence achieved 100% hit rate. Cold/off/evict modes missed every observation and forced eviction exercised 15 evictions per street. Cold assignments ran at approximately 4,769/s flop, 6,778/s turn and 49,659/s river. The independent timings are short samples on a shared host and include clock granularity effects. They establish the cost gap between feature computation and center lookup. Real trainer hit rates, traversals per second and multiway policy quality require later pilots.

Windows admitted the full card stage with effective host environment availability ranging from 49,044,975,616 to 49,194,246,144 bytes (45.68–45.82 GiB). Full-profile admission refused all four local12 card commands because its environment gate remains 51,539,607,552 bytes. The local12 experiment never reserves the full 40 GiB training ledger.

## Phase 11 — Betting-tree sizing

The two tiny fixtures verify brute force vs memoization for every counter. The shared two-path all-in suffix fixture visits 40 brute-force expansions vs 29 memo expansions with four memo hits. The second fixture uses the wide menu with 130 brute expansions vs 77 memo expansions and 19 memo hits. Different reopening and raise-cap states remain distinct. Synthetic addition/product overflow is rejected and the one-node deterministic interruption reports an incomplete frontier of two.

The independent design script and Rust restricted fixture match exactly:

| Restricted postflop case | Action pairs | 12 buckets, 4B GiB | 50 buckets, 4B GiB |
|---|---:|---:|---:|
| No three-bet | 119,287,532 | 5.33 | 22.22 |
| Optional pot-sized three-bet | 151,554,500 | 6.78 | 28.23 |

Production sizing uses real menus and exact transitions. The cross-platform deterministic comparison uses 10,000-node, 120-second and 16 MiB memo budgets per menu. Both menus stop at the memo budget, with 2,190 completed entries and 39 frontier paths on each. Micro and local12 share rules, counts and limits. The artifact verification and sizing receipts are independent from the training budget.

| Profile | Menu | Visited | Dense row lower bound | Dense slot lower bound | 4B GiB | 8B GiB |
|---|---|---:|---:|---:|---:|---:|
| Micro | Small | 4,419 | 20,468 | 53,728 | 0.000200 | 0.000400 |
| Micro | Wide | 4,744 | 55,324 | 150,175 | 0.000559 | 0.001119 |
| Local12 | Small | 4,419 | 53,292 | 136,848 | 0.000510 | 0.001020 |
| Local12 | Wide | 4,744 | 148,396 | 394,079 | 0.001468 | 0.002936 |

A supplemental Windows experiment uses identical limits for both profiles: one million nodes, 120 seconds and 1 GiB memo per menu. The small and wide traversals stop at the memo budget with 140,199 entries each, 35/38 frontier paths and 261,437/270,226 visited states. The observed process peak is 1,003,470,848 bytes or 0.9346 GiB across both profile commands.

| Profile | Menu | Dense row lower bound | Dense slot lower bound | 4B GiB | 8B GiB |
|---|---|---:|---:|---:|---:|
| Micro | Small | 3,108,423 | 7,050,113 | 0.026264 | 0.052527 |
| Micro | Wide | 2,916,250 | 6,870,105 | 0.025593 | 0.051186 |
| Local12 | Small | 8,906,487 | 20,181,969 | 0.075184 | 0.150367 |
| Local12 | Wide | 8,116,690 | 19,036,249 | 0.070916 | 0.141831 |

Every production row is **incomplete, memo budget**. Partial traversal order differs by menu, so the numbers cannot rank total menu size. No extrapolation was attempted. The archived worksheet checks exact byte products, category reservations and record-width assumptions. Sparse occupancy, sparse resident cost, padding and training worker/merge scratch remain unknown until the pilot. Partial costs below a reservation cannot establish full fit.

## Source and platform identity

- Verified source revision `f9c242d7de3bbae3934855511d5c4daa112e1674`.
- Workspace SHA-256 `7b02d1f251d49e0271c2fad8eba03e17b6b3c44678988bc1997b6e61d6bb25b9`.
- Cargo.lock SHA-256 `495b92c49bf0f95d71ffe5363bd5f0422250f7a84cc4942e85cd814d44e6dbea`.
- Verification script SHA-256 `30ac13e4fb666807995c657c68baecfe9a44e7db5ca8ef0602e28789d1974e34`.

Both native target triples are x86_64-pc-windows-msvc and x86_64-unknown-linux-gnu, Rust 1.99.1. Linux used the pinned Rust builder with installed rustfmt and Clippy, and two Cargo build jobs. The foreground Docker command wrapper timed out at 120 seconds while its Linux container continued. The container completed all probes and wrote its success receipt, verified by the final platform comparison. CPU Docker used the pinned runtime image and 2 GiB memory/swap limits, non-root and read-only. Micro preflight succeeded and both local12 full-profile preflights refused with exit 3 and HOST_LIMIT before run creation.

## Evidence and handoff

The CorePlan design directory contains immutable model manifests and all referenced components, corpus hashes, assignment vectors, quality and latency reports, both variants of the production sizing JSON, restricted integer outputs, source review, mutation failure/restoration logs and platform parity at `Verification/Evidence/Milestone-06-2026-12-19/attempt-1`. Its `compare/platform-parity.json` reports success.

Phases 10 and 11 are accepted. Proceed to Phase 12 — Serial Trainer using the verified micro model loader and bytes, reference assignments and exact menu identities. The local12 full-profile gate and complete production tree sizes remain open capacity constraints for later work.
