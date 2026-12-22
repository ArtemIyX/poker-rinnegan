# Milestone 16.5 — Coverage and learning efficiency

Supplement to Phase 23 on P-16-fix, baseline `6b40ee4`. The [coverage progression contract](../decisions/coverage-progression-v1.md) and its [machine protocol](../decisions/coverage-progression-v1.json) froze the approved study before supplemental play. Protocol SHA-256 `813559eaa6e119c5ee9ea5683ba4045ba48baabc97506ed567f11eda2ec25069`. All new evidence is under `target/verification/m16-5/`.

The [Phase 23 verdict](milestone-16.md) remains in force. The primary comparison was inconclusive and both arms failed the actual postflop coverage gate. R1, f64 training, f32 inference and current-v1 remain the defaults. The original 20 completed studies and statistical decisions are preserved.

## Frozen checkpoint comparisons

The archive inventory verified nine sealed 96,000-pass earlier generations and the separate 9,216-pass R1 calibration. The certified doctor preflight ran within a verified 48 GiB Windows Job Object. It returned HOST_LIMIT with 41,668,370,432 bytes of certified remaining allocation headroom against the 42,949,672,960-byte internal requirement. The deficit was 1,281,302,528 bytes (1.19 GiB). Physical available memory was 44,897,857,536 bytes. The admission process peaked at 11,046,912 bytes and enclosing job at 13,291,520 bytes.

The first refusal stopped further restores. All ten studies remained open, with zero new groups and zero new hands. No training or archive mutation was performed. A single additional certified preflight can be admitted after measured headroom improves sufficiently under the original 3 GiB availability guard. The original group cap is 1,280 groups and 15,360 hands.

Evidence includes `progression/inventory.json`, `progression/host-stop-1.json`, `progression/attempt-*/inputs.json` and `comparisons/`. Recovery identity, archive preservation, interrupted publication and resumable source and blueprint receipts were tested.

## Original coverage reproduced

All 20 Phase 22 coverage reports and eight matched comparisons reproduced exactly. The Phase 23 corpus retained 1,024 hands, 16,540 visible queries and its original shared coverage result. The independently implemented Python focal audit read every saved group envelope and reconciled actual and shadow classifications, strata, matched keys, represented seats and both gates.

| Street | Phase 22 common keys / seats | Combined common keys / seats | Actual R3 exact | Actual R1 exact |
|---|---:|---:|---:|---:|
| Preflop | 168 / 6 | 1,989 / 6 | 43,447 / 57,082 (76.11%) | 43,828 / 57,199 (76.62%) |
| Flop | 9 / 4 | 155 / 6 | 740 / 2,114 (35.00%) | 811 / 2,092 (38.77%) |
| Turn | 0 / 0 | 23 / 6 | 33 / 310 (10.65%) | 53 / 340 (15.59%) |
| River | 0 / 0 | 5 / 3 | 2 / 50 (4.00%) | 4 / 66 (6.06%) |

Evidence: `coverage/original-replay.json`, `focal-audit.json`. Both original coverage gates fail. River observations have limited actual-play exposure and most misses are unseen public histories. Diagnostic coverage has its own denominator and claim boundary.

## Supplemental coverage

Two independent generations matched byte for byte. The supplemental corpus contains 4,096 hands and 87,038 queries, with SHA-256 `2533e12134cb02883485f681859a232691cd83e9fbf340f0b5942b8a7cf787b3`, 139,000,053 bytes. All intended pot categories were achieved. The legal minimum raise in the protocol is interpreted as the smallest compatible action in M-small-v1, which offers the 250-chip opening action and an appropriate pot-sized second raise. This keeps the observations within the archived policy menu.

The four strata each retained 1,024 hands. All-in hands numbered 829 limped, 858 single-raised, 912 multi-raised and zero passive check-down. No hand terminated before river in this particular corpus. Preflop, flop, turn and river queries numbered 25,600, 29,846, 19,004 and 12,588.

All nine qualified 100K f32 policies replayed the identical supplemental queries sequentially. Every row below reconciles to 87,038 eligible observations. There were no invalid, off-tree, forced or undefined-average classifications in this corpus.

| Policy | Exact | Missing edge | Missing decision | Unseen bucket | Exact rate | History rate | Conditional bucket rate |
|---|---:|---:|---:|---:|---:|---:|---:|
| R1-17 | 17,704 | 41,830 | 7,518 | 19,986 | 20.34% | 43.30% | 46.97% |
| R1-29 | 17,233 | 36,541 | 14,004 | 19,260 | 19.80% | 41.93% | 47.22% |
| R1-43 | 17,691 | 38,127 | 11,035 | 20,185 | 20.33% | 43.52% | 46.71% |
| R2-17 | 18,520 | 38,830 | 8,581 | 21,107 | 21.28% | 45.53% | 46.74% |
| R2-29 | 17,052 | 40,075 | 8,845 | 21,066 | 19.59% | 43.79% | 44.73% |
| R2-43 | 16,759 | 43,154 | 8,645 | 18,480 | 19.25% | 40.49% | 47.56% |
| R3-17 | 16,813 | 42,724 | 8,409 | 19,092 | 19.32% | 41.25% | 46.83% |
| R3-29 | 16,364 | 42,747 | 8,889 | 19,038 | 18.80% | 40.67% | 46.22% |
| R3-43 | 17,366 | 42,058 | 7,891 | 19,723 | 19.95% | 42.61% | 46.82% |

Unseen histories account for 69.19–73.70% of misses across the nine policies. Missing public edges are the largest missing-history component in each. Preflop exact counts range from 14,192 to 15,063, flop from 2,151 to 3,746 and turn from zero to 166. All nine policies miss every supplemental river query. The full reports preserve street and seat, pot category, SPR, sibling bucket lists, artifact assignment validation, first missing edge and distinct semantic key counts. The prefix search is independently compared with a deterministic bounded sequential-scan sample of 58 supplemental queries per policy.

Twenty-four matched comparison receipts cover eight policy pairs across the three corpora. For example, R1-17 to R3-17 on supplemental queries has 14,231 exact→exact, 2,582 miss→exact, 3,473 exact→miss and 66,752 miss→miss observations. Newly exact distinct keys number 192 (161 preflop, 31 flop), while 249 prior exact keys disappear. The two policies share 1,039 preflop and 23 flop exact keys and no later exact keys. These are matched diagnostic changes across independently trained policies. Earlier-checkpoint transitions remain open with their unavailable artifacts.

Evidence: `coverage/corpus/`, `coverage/policies/`, `coverage/transitions/` and `coverage/summary-1797930475990845100.json`. The persistent resumed coverage stage completed in 321.15 seconds. Each supplemental replay took approximately 32.7–38.3 seconds and sampled peak working set was at most 20.60 MB.

## Learning efficiency

All three existing R1 seed-17 f32 sources and exact endpoint receipts passed identity checks. The archived mature snapshots begin from distinct 1,000,320- and 10,000,128-pass checkpoints. The 100K snapshot uses a 96-pass epoch; the mature snapshots use 384. Direct endpoint ancestry between the measured horizons was unavailable. Comparisons are descriptive. No eligible per-million-pass or end-to-end training-hour efficiency slope is available.

| Passes | Epoch | Rows | Blueprint bytes | Reader index bytes | Audit sampled peak bytes |
|---:|---:|---:|---:|---:|---:|
| 100,032 | 96 | 186,945 | 11,036,640 | 7,477,800 | 16,195,584 |
| 1,042,560 | 384 | 1,279,062 | 80,873,699 | 51,162,480 | 59,973,632 |
| 10,042,368 | 384 | 4,728,411 | 320,606,559 | 189,136,440 | 198,012,928 |

All rows passed the independent standalone export audit with zero normalized absolute error. The 100K blueprint was byte-identical to the originally qualified artifact. The largest export took 33.279 seconds, audited in 23.948 seconds and sampled peak export working set was 198,119,424 bytes. No trainer was needed because the archived policy sources were already available.

The matched supplemental corpus gives the following exact rates.

| Query population | 100,032 passes | 1,042,560 passes | 10,042,368 passes |
|---|---:|---:|---:|
| All (87,038) | 20.34% | 33.89% | 44.68% |
| Preflop (25,600) | 57.18% | 77.99% | 90.19% |
| Flop (29,846) | 10.27% | 31.91% | 52.56% |
| Turn (19,004) | 0.01% | 0.05% | 0.57% |
| River (12,588) | 0.00% | 0.00% | 0.00% |
| BTN | 13.81% | 31.27% | 33.74% |
| SB | 11.55% | 37.80% | 49.34% |
| BB | 6.50% | 24.25% | 40.91% |
| UTG | 33.08% | 40.84% | 55.57% |
| HJ | 30.18% | 34.08% | 45.73% |
| CO | 27.81% | 34.49% | 40.34% |

Overall history coverage rises from 43.30% to 54.39% and 58.31%. Conditional bucket coverage rises from 46.97% to 62.31% and 76.62%. The largest snapshot has 38,885 exact results, 28,924 missing public edges, 7,366 missing decisions and 11,863 unseen buckets. Fallback remains 55.32%.

| Snapshot comparison | Exact gain (percentage points) | Query gains / losses | Distinct gains (P/F/T/R) | Distinct losses (P/F/T/R) |
|---|---:|---:|---|---|
| 100K → 1M | +13.55 | 12,688 / 893 | 683 / 279 / 5 / 0 | 66 / 34 / 1 / 0 |
| 100K → 10M | +24.34 | 21,389 / 208 | 1,047 / 741 / 15 / 0 | 22 / 15 / 1 / 0 |
| 1M → 10M | +10.78 | 9,386 / 0 | 408 / 481 / 10 / 0 | 0 / 0 / 0 / 0 |

All transitions use identical query and semantic key identities. The 1M-to-10M pair shows no observed losses, although verified direct endpoint ancestry is missing. Both plans' original statistical and actual-play gates still apply.

The largest diagnostic run charged 189,136,440 reader index bytes, 19,428 card-model bytes, 77,152 query scratch bytes and 100,663,296 analysis reservation bytes. Distinct key allocation was 3,153,920 bytes. It measured 202,035,200 bytes sampled working set, 35.105 seconds lookup time, 36.097 seconds coverage analysis and 2,411.22 queries/s. The learning stage reused the verified byte-identical 100K replay and finished in 94.066 seconds. Evidence: `learning/summary.json`, `learning/complete.json`, `learning/archive-inventory.json`, per-horizon export and coverage receipts, and per-pair transition receipts.

## Statistical efficiency

The 256 archived pilot groups, comprising 3,072 hands, were reduced independently from the six-rotation seat utilities. A deterministic 10,000 whole-group incumbent-arm Fisher–Yates permutation diagnostic used SplitMix64 seed 23165. Each permutation retains both sets of arm utilities and the full observations. Sample variance reconciled with independently computed covariance and direct variance. All permutations and indices are retained in `statistics-final/`.

| Quantity | Correct pairing | Mean shuffled-arm |
|---|---:|---:|
| Covariance (BB/hand)^2 | 353.911433 | −0.882573 |
| Difference variance (BB/hand)^2 | 1,082.265810 | 1,791.853820 |
| Difference SD (BB/hand) | 32.897809 | 42.309604 |

Pairing reduced variance to 60.40% of the shuffled average. The twelve largest centered influence groups (4.69% of groups) contributed 31.56% of the centered sum of squares. A sensitivity calculation excluding these twelve would yield SD 27.8505 BB/hand; every observation remains in the actual measurement and Phase 23 interval.

Using the recorded pilot execution cost of 0.009824767 seconds/group and normal 95% half-width, projected requirements are:

| Half-width (BB/hand) | Paired groups | Paired hands | Paired runtime | Shuffled groups |
|---:|---:|---:|---:|---:|
| 0.005 | 166,305,294 | 1,995,663,528 | 18.91 d | 275,343,426 |
| 0.010 | 41,576,324 | 498,915,888 | 4.73 d | 68,835,857 |
| 0.025 | 6,652,212 | 79,826,544 | 18.15 h | 11,013,738 |
| 0.050 | 1,663,053 | 19,956,636 | 4.54 h | 2,753,435 |
| 0.100 | 415,764 | 4,989,168 | 1.13 h | 688,359 |
| 0.250 | 66,523 | 798,276 | 10.89 min | 110,138 |
| 0.500 | 16,631 | 199,572 | 2.72 min | 27,535 |

Runtime projections reflect measured paired-group execution only. The sample requirements reinforce the original Phase 23 precision shortfall.

The previously qualified Ryzen settings are recorded for a future common-profile experiment. Prepared AVX-512, 32 pinned SMT workers and 1 MiB per-worker cache achieved 2,747 passes/s on the 1M restart and 6,531 passes/s sustained. Prepared portable, 16 pinned physical cores and 1 MiB per-worker cache achieved 1,212 passes/s on the 10M restart. These are workload-specific observations from [Milestone 12.5](milestone-12.5.md).

**Prioritized next experiment:** a bounded missing-public-branch occupancy study using the existing immutable 10M R1 snapshot, fixed menu and card artifact. Group the frozen postflop misses by their earliest absent legal prefix and the seat and pot type causing exposure. Measure the potential reachable coverage of the most frequently absent prefixes before authorizing a same-schedule continuation. The nine 100K policies lose most eligible coverage to unknown public histories, and even the 10M snapshot covers only 0.57% of turn and zero river queries. Addressing this exposure requires evidence about the reachable branches. A further large paired-play strength campaign would also face the measured precision requirement.

## Resource qualification, tests and review

All policy diagnostics ran sequentially under the 512 MiB aggregate arena limit. The largest measured diagnostic working set was 202,035,200 bytes. Its explicit reader/model/scratch/analysis reservations totaled 289,896,316 bytes. The separately measured trainer environment peak and admission deficit are reported above. The original 40 GiB internal, 48 GiB job, 3 GiB availability guard, 50 GiB free disk floor and category-specific limits remain unchanged.

Before qualification Docker was stopped and physical available memory was independently sampled again. The best post-export samples remained below the full 43 GiB internal-plus-floor requirement, including 44,968,435,712 bytes at the final pre-platform check. After the final platform qualification, Docker Desktop was restored to its original stopped state. Physical available memory measured 44,929,417,216 bytes, still below the 46,170,898,432-byte combined requirement. The single improved-headroom retry was conserved.

Windows and pinned Linux each passed the locked release workspace suite, 246 tests passing, zero failures, one ignored across 66 suites. Formatting, strict workspace Clippy, dependency isolation, Phase 22 and Phase 23 checks and the bootstrap golden cross-check passed. The final Windows run passed 76 Python verification tests. Required acceptance scenarios were individually confirmed: progression_identity, guarded_resume, coverage_replay, miss_decomposition, paired_transitions and claim_boundary.

Independent static review and separate-target build passed. A follow-up review found the initial platform matcher could accept a skipped or expected-failure named Python case. The matcher now requires explicit pass status with buffered output and multiline docstrings, tests rejecting skipped, expected failure, missing and mixed outcomes. A dedicated regression passed. The first wrapper falsely rejected a successful guarded_resume case because the output spanned lines, and the original replay exposed cross-seed reference mapping, both corrected and rerun. Prior attempt evidence remains available.

The final corrected qualification completed in 188.41 seconds on source revision `9d70e053ee4a35c71b42293e84294059111b9599`, workspace SHA-256 `3946247b342333a289efb67f9b5a201f3e4ac9cab5895a121b20ce699ffece2b`. Windows, pinned Linux x86_64 and restricted CPU Docker independently generated the complete 4,096-hand corpus and replayed the same qualified R1-17 policy. Docker used nonroot UID 65532, a read-only runtime, dropped capabilities, no network, two CPUs and a 2 GiB cgroup memory ceiling.

| Deterministic output | SHA-256 on all three platforms |
|---|---|
| Corpus (139,000,053 bytes) | `2533e12134cb02883485f681859a232691cd83e9fbf340f0b5942b8a7cf787b3` |
| Classification stream (64,494,625 bytes) | `5b0a51072fffb70b7cb3fd4dbf72d1ea19a4c0413d1714eec08ff5965c102efc` |

Evidence: `platform-qualified/summary.json`, `platform-qualification-qualified/complete.json`, `independent-review/`, and retained initial platform attempts.

The evidence index records 652 files and SHA-256 digests, totaling 3,936,899,811 logical bytes and 2,872,611,483 unique file bytes after excluding hardlink duplicates. The three new standalone learning blueprints total 412,516,898 bytes. Coverage evidence accounts for 2,047,512,850 logical bytes and learning evidence for 639,079,991 logical bytes. Free disk after qualification was 784,588,824,576 bytes, above the 50 GiB floor. See `evidence-index.json` for the file-level inventory.

## Reproduction and Phase 24 handoff

From the repository root, with the original archives and pinned toolchain available:

```sh
cargo build --release --locked -p rinnegan-cli -p rinnegan-arena
python scripts/verification/coverage_focal_audit.py
python scripts/verification/paired_progression.py --trainer target/release/rinnegan.exe --arena target/release/rinnegan-arena.exe --out target/verification/m16-5/progression
python scripts/verification/coverage_qualification.py progression --arena target/release/rinnegan-arena.exe --progression-inputs <immutable-attempt-inputs.json>
python scripts/verification/coverage_replay.py --arena target/release/rinnegan-arena.exe --out target/verification/m16-5/coverage
python scripts/verification/coverage_efficiency.py statistics --out target/verification/m16-5/statistics-final
python scripts/verification/coverage_efficiency.py learning --arena target/release/rinnegan-arena.exe --corpus target/verification/m16-5/coverage/corpus/supplemental.jsonl --out target/verification/m16-5/learning
python scripts/verification/coverage_platform.py --out target/verification/m16-5/platform-qualified --revision 9d70e053ee4a35c71b42293e84294059111b9599
```

Use a fresh output directory for a different executable digest, input set or protocol. The existing immutable stage receipts permit reuse of matching completed work. For a long-running stage, use `coverage_qualification.py launch-stage --stage NAME -- COMMAND ...` with its evidence root. Exit 1 from an open progression study denotes a retained resource blocker. Do not retry under unchanged headroom. The optional learning `--reuse-coverage` flag can consume the verified 100K supplemental receipt.

Phase 24 may use the audited coverage and resource evidence for bounded feasibility claims. The original primary outcome and compression decisions remain inconclusive, and all ten progression studies remain open. No additional training occurred. The [Phase 24 release handoff](C:/Users/xeuse/Documents/poker-rinnegan/CorePlan/Phases/24-ReleaseQualification/README.md) records these limitations.

The five implementation commits are `4952440` (contract), `552eef1` (guarded checkpoint recovery), `d6780a7` (coverage diagnostics), `63347d1` (learning efficiency) and `9d70e05` (platform verification). Qualification and the handoff are recorded in the sixth scoped commit.
