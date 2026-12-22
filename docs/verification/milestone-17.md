# Milestone 17 — Release qualification

P-17 baseline `45fff64c4c7fd26aeecd4cbd2e41af41eca59202`. The [release contract](../decisions/release-qualification-v1.md) was committed before qualification, with machine protocol SHA-256 `2bd1060c87936bebd29f6ace6d97142a01af644b63a570c9d5c53945a551f155`.

## Frozen identity and admission

The verified Phase 21 model identity is `af42bcdf47a3716efd75a81d0cda42479ef14e779386d0e6fcf4987ecb4a0bd4`. R1 local12 uses seed 17, sixmax-v1, M-small-v1, f64 regrets, f32 inference and current-v1. The occupied geometry is the archived certified geometry. Six-pass chunks, 96-pass epochs, 16 workers and 250-epoch checkpoints remain frozen.

The 200,000,064-pass schedule has learning fingerprint `be936d982011a12dbb341768666df69a792121f864e26640efa8fd1946711070` and experiment fingerprint `1e295996cdf2114054645f5362858695bf21d30459668a7ee9a724b62aeca9d2`. The archived 100K policy has learning fingerprint `ad27c3452e2b0922151124ff1810a5f95ab133240cbf910d6d69bf6bb18c1eaf`. Evaluation inheritance requires complete semantic row, action order and f32 bit parity across these different identities.

The first candidate build at `e2377802e466cd4f0e03533ea9b700b7ee4ed431`, executable SHA-256 `a7ebc6350023e9f700c45a84b76d8cc3836f17c8e621729fb65b85a87ba3b1e2`, ran certified doctor inside an enforced 48 GiB Windows Job Object. It exited 3 with HOST_LIMIT. Evidence is in `target/verification/m17/candidate/commands/control-doctor.receipt.json`.

| Measurement | Bytes |
|---|---:|
| Internal requirement | 42,949,672,960 |
| Certified remaining guarded headroom | 41,645,391,872 |
| Shortfall | 1,304,281,088 |
| Physical availability after preflight | 44,877,447,168 |
| Enforced environment cap | 51,539,607,552 |
| Doctor process peak | 11,051,008 |
| Enclosing job peak | 13,336,576 |
| Application writes during doctor | 0 |

No sustained training or local12 restoration was launched during that refused attempt. The 40 GiB internal, 48 GiB environment, 3 GiB guard and 50 GiB free disk floor were retained.

Following final platform replay and restoration of the stopped Docker environment, measured physical availability improved to 47,184,670,720 bytes, providing 43,963,445,248 guarded bytes. This permitted a new certified attempt under the exact final platform-native candidate executable. Revision `caac56c3c2c70f936da5ffa519b5698968509afc`, trainer SHA-256 `a116bdbfea6b7608ea3882a8bd536c6bd3669ffa12a8607a12cead99bd3e1983`. The new doctor admitted the frozen profile inside the verified 48 GiB Job Object. The first refusal remains sealed against its original build. Evidence is `target/verification/m17/final-headroom.json` and `candidate-final/commands/control-doctor.receipt.json`.

## Sustained training and scale assessment

The uninterrupted 100,032-pass control completed in 17.2873 wall seconds (5,786 passes/s, 14,361 active passes/s), with 3,203,895,296 bytes peak enclosing Job charge and 66,642,528 bytes measured process writes. It published all five expected immutable checkpoint receipts before retention rotated them.

| Durable passes | Checkpoint seconds | Bytes written |
|---:|---:|---:|
| 24,000 | 1.1360 | 5,256,304 |
| 48,000 | 1.3532 | 9,501,535 |
| 72,000 | 1.5483 | 13,413,037 |
| 96,000 | 1.7090 | 17,059,058 |
| 100,032 | 1.7561 | 17,634,570 |

After successful independent recovery drills, segmented training reached 1,000,032 committed and durable passes in 38 measured extension invocations, each at most 250 epochs. The candidate retained storage generations 79 and 80. The initial final pair remains separately protected. All 80 generation receipts, per-street width and prefix measurements, shard occupancy, one-second resource telemetry, counters and capacity forecasts are recorded.

| Measurement | 100,032 control | 1,000,032 highest |
|---|---:|---:|
| Rows | 186,945 | 1,244,103 |
| Peak enclosing Job bytes | 3,203,895,296 | 3,210,215,424 |
| Preflop rows | 103,292 | 510,598 |
| Flop rows | 35,883 | 227,563 |
| Turn rows | 26,153 | 240,481 |
| River rows | 21,617 | 265,461 |

Total measured training command wall time was 618.946 seconds (1,615.7 aggregate passes/s), checkpoint pauses 263.001 seconds, checkpoint generation writes 5,239,340,381 bytes and minimum free disk 780,133,302,272 bytes. The entire admitted attempt including recovery and final export/audit took 835.647 wall seconds. The sealed verifier conservatively accounted 5,614,201,807 application-write bytes and 755.291 budgeted command seconds, including the bounded interrupted startup and retained log/journal allowances. The initial Windows Job extended-limit accounting returned zero despite nonzero raw process counters. An external guard used actual process telemetry and conservative ancillary output accounting. The launcher was corrected to use Job basic-and-I/O accounting, which was exercised on the independent highest-boundary restore/export. All original command receipts remain intact. The external guard recorded 4,634 observed writes during the interrupted next-segment startup.

The measured full-segment projection to 10,000,032 passes with the approved 20% growth margin required approximately 36,436 additional seconds and 515,723,505,264 bytes of additional writes. Both exceed the remaining 4-hour and 150-GiB budgets. The extension was stopped at the exact 1,000,032 boundary. The interrupted next-segment startup receipts were preserved separately. There is no verified 10M, 100M or 200M boundary.

Evidence: `target/verification/m17/candidate-final/measurements.json`, `target-forecast-1000032-10000032.json`, `external-budget-guard.jsonl`, `external-target-stop.json` and the sealed highest checkpoint pair. The peak category charges and detailed per-street action-width, prefix, fault and occupancy data are in the raw measurements. Windows swap counters were unavailable.

## Operator recovery

All six candidate recovery drills completed on independent verified copies. Zero-work restore preserved exact state and generation. Deterministic continuation from 96,000 to 100,032 matched control. Corrupt CURRENT selected the verified final generation. Corruption of the newest generation fell back to 96,000 and disclosed the exact 4,032-pass replay range. Cooperative shutdown published 96,096 and exact continuation reached 100,032. Both invalid generations failed closed.

The protected predecessor was reconstructed from independently archived hashes and copied to `candidate-final/protected-predecessor`. This includes the exact Phase 21 executable, model, 96,000 and 100,032-pass sealed generation pair, source export and Phase 22 f32 blueprint. Certified rollback from a fresh directory reproduced the frozen source SHA-256 `50df55c54d05a4f76321b1c598efa407a77f5a697ce1b0881a5f224927a5fa2a`.

At the highest boundary an independent fresh-directory zero-work restore verified the exact generation 80 state, and f32 source export and complete blueprint audit passed. Source SHA-256 `d537fabb4d8fb02bd3030c1bc0be32d99cbfd2c669c72b2c678a41049bdaa551`, blueprint SHA-256 `289108dfcccf66f63397b9f901891ea458fc31a1d8fcda6ad2bb221c35826e9e`. The higher-scale policy has its own identity and evaluation remains a separate future study.

## Offline archived evaluation

Independent archived evaluation completed in `target/verification/m17/offline-final/`. Rust verified 15,104 archived group envelopes including the pilot, of which 14,848 are held out. The frozen primary consists of 8,192 groups and 98,304 hands. Python independently reproduced the paired statistics with fraction arithmetic and 10,000 bootstrap resamples.

| Primary quantity | Result |
|---|---:|
| Paired chips | −89,828 |
| Mean BB/hand | −0.018275553385416667 |
| Bootstrap lower BB/hand | −0.6993930155436198 |
| Bootstrap upper BB/hand | 0.6557366638183594 |
| Statistical verdict | Inconclusive |
| Actual coverage gate | Failed |
| Shared-corpus coverage gate | Failed |

Actual R3/R1 exact coverage is respectively 76.11%/76.62% preflop, 35.00%/38.77% flop, 10.65%/15.59% turn and 4.00%/6.06% river. The independent focal audit reconciles exact, fallback and other categories. All 20 completed comparisons, ten open progression studies and original nonpromotion decisions remain in force. Detached hand settlements at seeds 17, 29 and 43 and frozen group replays at indices 0, 1 and 8191 passed. Archived R1 re-export reproduced the same f32 blueprint bytes. The 100,032-pass candidate and independently restored blueprint both passed full comparison of all 186,945 semantic rows, ordered actions and raw f32 bits against the archived R1 reference. The candidate's schedule and source digest are explicitly distinct. Inherited evaluation applies to the equivalent 100K policy only.

## Implementation and review

The CLI provides `verify --bundle`, `qualify --bundle` and evidence identity, digest and seal commands. Typed claim verdicts are derived from measured boundaries, actual group content, command receipts, package hashes and platform evidence. The driver preserves immutable receipts, refuses stale or interrupted inputs, and checks measured host improvement before a retry. Cooperative stop support, generation receipts and bounded street measurements are covered by native checkpoint tests.

The first independent review identified gaps in scale receipt packaging, persistent host refusal, platform evidence validation, cumulative resource accounting, identity provenance and recovery-copy verification. A follow-up review identified retry budget resets and scale doctor receipts being mistaken for training segments. Scoped fixes resolved these findings. The final independent reviewer examined the integrated corrections and approved the precise measured feasibility claims. Review reports are retained in `.agent/reviews/p17-independent/report.md`, `.agent/reviews/p17-final/report.md` and `.agent/reviews/p17-attest/report.md`.

## Platform and package

Final candidate revision `caac56c` passed locked workspace tests on native Windows and pinned Linux with 253 tests passed, zero failed and one ignored across 67 suites, including Phases 16, 22, 23 and 24. Both passed format and strict Clippy. The pinned Windows run passed 82 Python checks and the independent bootstrap golden cross-check. Subsequent driver/accounting fixes passed 86 Python checks.

Bidirectional micro checkpoint interchange independently restored the peer's 48-pass pair and continued to 120 with exact logical state and current-policy digest `35a1a23dc361c399bc69f85ad998cc874add3b6f9896c78b6b472cae62af6f4d`. F32 and u8 blueprint interchange, crossed audits and 141-query corpus matched. Restricted CPU Docker replay matched native Windows and Linux with nonroot execution, read-only filesystem, removed capabilities, no network and the 2 GiB memory cap. The engine was returned to its original stopped state. These cross-platform trainer observations use bounded micro fixtures. Full local12 training is measured on Windows.

The first platform invocation's wrapper timed out during fixture startup. Its completed native and Linux stage receipts were retained and the same frozen request resumed successfully. Receipts under `target/verification/m17/platform-final/` bind the exact candidate native executable.

After the candidate's actual training, resource-accounting and verification fixes produced independent verifier revision `e22a2bff13144cb1be4668f6992a5a748b7eebfa`. Its complete separate platform qualification also passed. Windows and pinned Linux each passed 253 Rust tests, zero failures and one ignored. All 86 Python tests, strict Clippy, formatting and bounded checkpoint, blueprint and restricted Docker replay passed. Evidence is `target/verification/m17/verifier-platform/summary.json`. Docker was restored to its stopped state again.

The sealed candidate is `local12-r1-17-ed3e1e3a40e5e33f`. It retains the exact trained candidate executable, the separate independent verifier (SHA-256 `c68730ea9858ec2d7094f7a5f4bf9d09a047503bdf40eb99f8df9a9a87a86a3c`), candidate policies, both verified pairs, historical refused attempt, protected predecessor and platform and archived evidence. The manifest inventory verifies 10,493 files and 50 typed receipts. Manifest BLAKE3 `628d51c99887a6ff9a5b1a30c36f87e37b35fd631e36f2a1140ab502425a3a6f`, SHA-256 `f9a2af33e0a1714706978678d065bd4035e8de552d8efeb76bf9d98c46e6adc4`.

Clean-directory reproduction completed from the copied sealed package using its bundled independent verifier. Manifest identity, all files and derived claims matched. Evidence is `target/verification/m17/clean-reproduction-receipt.json`. The detached independent reviewer decision at `target/verification/m17/candidate-final/reviewer-decision.json` personally attests to the exact manifest digest and approves all 12 measured feasibility claims. It explicitly excludes 10M, 100M and 200M training, strategic superiority, production readiness, solver convergence and full-scale cross-platform training.

After independent approval, the qualifying copy was verified again with its detached decision and atomically published locally under `target/verification/m17/releases/local12-r1-17-ed3e1e3a40e5e33f/`. Its `qualification-after-review.json` reports `reviewer_approved: true`, `publication_eligible: true` and no blockers. The publication receipt binds the same manifest, the verifier and the detached reviewer decision SHA-256 `9c1cfe1e0b21a3fffe922af8daf47572852a87371ae679409e492747f01fe4e7`.

The published bundle's verified feasibility covers 100K and 1M on certified Windows local12, exact recovery and export, equivalent 100K archived evaluation and bounded cross-platform fixtures. The 10M projection was refused under the frozen resource budget. 100M and 200M remain pending. The published package keeps the measured trainer and independent verifier as separately identified executables.

## Commit report

| Commit | Scope and validation |
|---|---|
| `66effdf` | Frozen contract, SHA-256 and certified profile |
| `a33a0ce` | Cooperative stop, generation and telemetry receipts, focused checkpoint/store/launcher tests |
| `705b373` | CLI verification, evidence, typed claims and Phase 24 tests |
| `de96772` | Persistent driver, recovery staging, packaging and operations |
| `e237780` | Offline requalification and pinned platform driver |
| `caac56c` | Review fixes and exact bundled evidence validation |
| `28d60fb` | Retry-budget protection and scale receipt discovery, Python regression checks |
| `e22a2bf` | Job accounting, measured forecasts, highest pair recovery and real bundle verification |


## Phase 25 handoff

Preserve the Phase 24 contract, exact candidate, protected predecessor, 100K equivalent policy and independently verified 1M final checkpoint pair. Original Phase 23 promotion decisions still govern the defaults. Future scale work starts from the highest verified 1,000,032-pass boundary with the frozen schedule and explicitly reconciled cumulative resource budget. The present contract's 10M forecast exceeds its budgets. Any further scale or higher-boundary playing-strength claim requires new measured evidence.
