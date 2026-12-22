# Milestone 16 — Paired Arena

Phase 23, branch P-16, baseline `a3cab63`. The [decision contract](../decisions/paired-arena-v1.md) and [machine protocol](../decisions/paired-arena-v1.json) froze the approved comparisons before evaluation. Their SHA-256 digests, exact RNG derivation receipt, verified archive inventory and raw evidence are under `target/verification/m16/`.

## Decision

R3 seed 17 versus R1 seed 17 at 100,032 passes is statistically inconclusive for the prespecified +5 mBB/hand improvement margin. The deployed-policy estimate includes every legal fallback. Learned-strength promotion also fails both the shared-corpus and actual focal coverage requirements. Retain the incumbent R1, f64 training, f32 inference and current-v1 defaults. Compression noninferiority is inconclusive for all three variants, and u8 remains experimental.

## Input and execution correctness

The original Phase 22 receipts were verified for all 20 blueprints and 13 distinct sources, including generation, source and file hashes, full audited rows, variant, model and compatibility metadata. The qualified 1,303-query corpus retained SHA-256 `58761ee4933e89dc0f5d3e931c33977f8bd42306e361b89059cdad4c2d31835c`. New archived deployment evaluations used groups of 12 hands, a single full deck shared across six physical rotations and both arms, per-seat decision streams, authoritative game settlement and forced-action RNG isolation. Each terminal hand conserved 60,000 chips and zero-sum utility. Team layouts evaluate all three designated focal seats in complementary arms.

The primary local12 lineup, ordered clockwise after the focal position, was R1-29, R1-43, R2-29, R2-43 and R1-17. This R1-heavy lineup includes the incumbent. Micro studies used five copies of the compatible micro current policy. Copies share immutable readers with independent seat streams.

Group envelopes use schema v2 with a study/model/reader binding, complete status, full per-seat utility arrays, rotation and focal layout, coverage, deck and transcript digests and atomic no-clobber publication. Trace sampling retains group IDs divisible by 256. The release executable used for the held-out matrix had SHA-256 `2cafd95657b00e7f333b379c26e4e8f1821a69d76a36e8ac0ba3a1d7ef7aa7c5`.

The first primary run reached the external command-wrapper timeout. The identical frozen comparison resumed at the next uncommitted group. All 8,192 primary groups and timing receipts were recovered with no exclusions. The remaining matrix ran in a detached qualification process with a persistent status receipt.

## Pilot and statistics

The 256 independent pilot groups (3,072 hands) produced group SD 32.897809 BB/hand. The target half-width of 0.010 BB/hand requires 41,576,324 groups by the frozen formula. The admission receipt clamped this to 8,192, projected half-width 0.712407 BB/hand, recorded 98,304 held-out hands and admitted the projected memory and disk cost. Pilot deals were excluded from evaluation.

The held-out primary estimate was −0.018275553 BB/hand (−1.827555 BB/100, −18.275553 mBB/hand). Candidate and incumbent raw utilities were −0.381078491 and −0.362802938 BB/hand. Paired net chips summed to −89,828. Group SD was 30.795005 BB/hand, SE 0.340240 BB/hand, and the 95% group-bootstrap interval was [−0.699393016, +0.655736664] BB/hand. The precision shortfall is substantial. The interval neither establishes superiority nor a loss.

| Position | Paired net chips | Contribution (BB/hand) |
|---|---:|---:|
| BTN | −385,261 | −0.078382 |
| SB | +772,432 | +0.157152 |
| BB | +224,826 | +0.045741 |
| UTG | +217,257 | +0.044201 |
| HJ | −1,140,708 | −0.232078 |
| CO | +221,626 | +0.045090 |

All intervals used 10,000 whole-group bootstrap replicates, versioned SplitMix64, rejection-based bounded indices and linear interpolation at (B−1)p. The independent Python fraction-based verifier reproduced chip sums, unit conversions, group means, standard errors, percentile endpoints and labels for all 20 completed held-out studies and the pilot admission. Six golden fixtures included constant, negative, asymmetric, reversed-arm, inconclusive and balanced-team utilities. Results conditional on frozen policies and opponents do not estimate training-seed variability.

## Comparison verdicts

Estimates and 95% intervals in BB/hand. Only the primary was a prespecified superiority test. Compression verdicts refer to the −0.005 BB/hand noninferiority boundary. Self-play results are correctness diagnostics. Secondary results are descriptive.

| Study ID | Groups | Mean | 95% interval | Verdict |
|---|---:|---:|---|---|
| primary | 8,192 | −0.0183 | [−0.6994, +0.6557] | Inconclusive |
| replication-29 | 512 | −0.4461 | [−3.1211, +2.2570] | Inconclusive |
| replication-43 | 512 | −1.0463 | [−3.5008, +1.4833] | Inconclusive |
| discounting-17 | 512 | −1.2484 | [−3.9364, +1.4133] | Inconclusive |
| discounting-29 | 512 | +0.8368 | [−2.0950, +3.6866] | Inconclusive |
| discounting-43 | 512 | −1.0914 | [−3.8169, +1.6146] | Inconclusive |
| compression-r1 | 512 | −0.0326 | [−0.0980, +0.0007] | Noninferiority inconclusive |
| compression-r2 | 512 | −0.0313 | [−0.0957, +0.0018] | Noninferiority inconclusive |
| compression-r3 | 512 | −0.0988 | [−0.2964, +0.0640] | Noninferiority inconclusive |
| averaging-preflop-only | 512 | −0.0535 | [−0.5439, +0.4411] | Inconclusive |
| averaging-postflop-only | 512 | 0 | [0, 0] | Evidence against practical improvement |
| averaging-combined | 512 | +0.2586 | [−0.2386, +0.8114] | Inconclusive |
| self-play-r1 | 128 | 0 | [0, 0] | Identical pair |
| self-play-r3 | 128 | 0 | [0, 0] | Identical pair |
| diagnostic-uniform | 128 | +1.7538 | [−4.1917, +7.5256] | Inconclusive |
| diagnostic-passive | 128 | −6.2188 | [−12.9322, +0.2638] | Inconclusive |
| diagnostic-heuristic | 128 | +0.9333 | [−4.6535, +6.5824] | Inconclusive |
| direct-substitution | 128 | −0.5019 | [−6.4350, +5.3325] | Inconclusive |
| balanced-teams | 128 | −0.3516 | [−4.5192, +3.8233] | Inconclusive, per-player team utility |
| attacker-challenge | 128 | −1.0285 | [−7.0768, +5.2659] | Inconclusive |
| progression-r1-17 | 0/128 | — | — | Open |
| progression-r1-29 | 0/128 | — | — | Open |
| progression-r1-43 | 0/128 | — | — | Open |
| progression-r2-17 | 0/128 | — | — | Open |
| progression-r2-29 | 0/128 | — | — | Open |
| progression-r2-43 | 0/128 | — | — | Open |
| progression-r3-17 | 0/128 | — | — | Open |
| progression-r3-29 | 0/128 | — | — | Open |
| progression-r3-43 | 0/128 | — | — | Open |
| calibration-r1-17 | 0/128 | — | — | Open |

The three compression candidates save 12.49%, 12.49%, and 12.60% file bytes respectively. Their source audit found 198, 298, and 177 rows losing action support. Every statistical lower bound lies below −0.005 BB/hand. The resource and support receipts are retained in the Phase 22 inputs and study summary. The full qualification uses the existing 100K archived policies without additional large MCCFR work.

## Coverage and probes

The frozen diagnostic seed 23005 generated 1,024 legal hands and 16,540 visible queries independently of either candidate. All 11 requested legal strategy scenarios were found. Phase 22 and diagnostic matched keys were deduplicated.

| Street | Phase 22 distinct exact keys / seats | Combined distinct exact keys / seats | Actual R3 exact | Actual R1 exact |
|---|---:|---:|---:|---:|
| Preflop | 168 / 6 | 1,989 / 6 | 76.11% | 76.62% |
| Flop | 9 / 4 | 155 / 6 | 35.00% | 38.77% |
| Turn | 0 / 0 | 23 / 6 | 10.65% | 15.59% |
| River | 0 / 0 | 5 / 3 | 4.00% | 6.06% |

Turn and river miss the shared-corpus threshold of 32 distinct matched exact keys and six seats. Both arms fail the actual >50% nonforced exact threshold on every postflop street. Primary river fallback exposure is 96.0% and 93.94%. River misses are dominated by unseen histories (38 of 48 R3 misses, 51 of 62 R1 misses), while preflop misses are dominated by unseen buckets. Retain the Phase 22 sparse-coverage verdict. A follow-up data collection plan should deliberately broaden legal postflop histories and stratify bucket exposure across all six seats before attempting a learned-strength confirmation.

The restricted attacker fit used 2,048 independent hands against R1 seed 17, with four common background policies. Each of the 18 position/rule cells received 113 or 114 fitting hands. Mean chip utility selected a frozen rule per position with deterministic tie breaking. The 128 fresh challenge groups are reported separately. This restricted challenge provides no equilibrium or unrestricted best-response estimate.

## Resource qualification

The 20 completed comparisons comprise 14,848 held-out groups and 178,176 hands. The pilot and attacker fitting cost are separate. Group records occupied 155,076,816 bytes. The sampled arena peak working set was 114,208,768 bytes, below the 512 MiB limit. The primary groups executed in 80.0204 seconds (102.37 groups/s, 1,228.49 hands/s) with sampled peak 50,499,584 bytes. Startup, validation, analysis and probes are measured separately in attempt receipts. The primary retained unique indexes charged 43,415,440 bytes, model 19,428 bytes, model scratch 65,536 bytes, bootstrap scratch 145,536 bytes, and conservative group/analysis and coverage-key reservations 33,554,432 and 18,344,448 bytes. The disk admission projected 70,934,069,248 bytes required free including the 50 GiB floor, against 790,761,623,552 free. The first independent-verification summary recorded 375.86 seconds of sampled command time and 789,674,057,728 bytes free.

Earlier progression inventory found nine 96,000-pass checkpoints and a separate 9,216-pass R1 calibration checkpoint. Certified zero-work exports remain subject to the original 40 GiB internal headroom and 48 GiB job guard. Four rounds of export attempts were refused, including after stopping Docker and completing platform qualification. The final round measured 42,016,694,272 to 42,243,395,584 bytes of certified remaining allocation headroom against 42,949,672,960 required. All ten return `HOST_LIMIT`, leaving progression open. Original archives were preserved and no new training was performed. The inventory and receipts are under `target/verification/m16/progression/`, including `attempt-20261222-081335/`. Independent result summary: `target/verification/m16/results-1797927070456027500.json`.

## Platform qualification

Windows and pinned Linux x86_64 each passed 243 workspace tests, zero failures, one ignored across 66 suites. Both platforms passed formatting, strict workspace Clippy, dependency isolation, Phase 22 regression and all four Phase 23 integration tests. The named `identical_pair`, `unit_conversion` and `inconclusive` scenarios passed. Windows passed all 56 Python verification tests and the independent bootstrap golden cross-check.

The pinned Linux and restricted CPU Docker runtimes independently ran two complete groups (24 hands each) and reproduced the Windows group bytes. Windows replayed Linux groups, and Linux and Docker replayed Windows groups. The final candidate executables also matched the first two official pilot group records. Docker used nonroot UID 65532, a read-only runtime, no network, dropped capabilities, and a 2 GiB cgroup memory ceiling. The receipt is `target/verification/m16/platform/summary.json`.

| Fixture | Cross-platform SHA-256 |
|---|---|
| Group 0 | `9742ae987b62ddeaf130243068f4ae0e1c784d8f0513363f5423688ae88d2c94` |
| Group 1 | `6cb9ecffdcb02e10e9309aa4786d5b1e97c9c7e32f790f7c44b759c69a2ec841` |

Independent review identified one manifest-binding concern, resolved by explicitly binding the verified card model identity to the study hash and checking the model/rules against each reader before dealing. A fresh reviewer build passed after an initial command-wrapper error. The review and resolution are retained in `target/verification/m16/independent-review.md`. The workspace digest for the qualified source was `c7bc23668cb442991e7905b39fea1d3d9e7d7c4c25ef584a455eba6d3d7f9fb8`.

## Reproduction and Phase 24 handoff

From the repository root with the archived Phase 22 inputs and pinned toolchain available:

```sh
cargo build --release --locked -p rinnegan-arena
python scripts/verification/paired_arena.py verify-inputs --exe target/release/rinnegan-arena.exe --out target/verification/m16
python scripts/verification/paired_arena.py run --exe target/release/rinnegan-arena.exe --out target/verification/m16
python scripts/verification/paired_arena.py verify-results --out target/verification/m16
python scripts/verification/paired_progression.py --trainer target/release/rinnegan.exe --arena target/release/rinnegan-arena.exe
python scripts/verification/paired_platform.py --out target/verification/m16/platform-new --revision 7639d4b3b1663466c9739ef0f44150a52f7805df
```

Use a fresh output directory to reverify the inventory or reuse the immutable successful `inputs.json` for resume. The run command accepts repeated `--study` selectors. Missing progression inputs keep affected comparisons open, with other complete studies preserved. The standalone arena exposes paired validation, execution, resume, replay, analysis, probes and attacker fitting. Complete group records and checksums, full sampled transcripts, validation/analysis, Python cross-checks, pilot and admission, probes, attacker fitting, resource and platform receipts are under `target/verification/m16/`.

Phase 24 can consume the paired arena and verified available comparison results. Preserve current defaults and the primary inconclusive verdict. Reopen progression only when the certified export guard admits recovery and do not substitute a different checkpoint. Promotion requires a separately approved qualifying result under the frozen statistical and coverage gates.
