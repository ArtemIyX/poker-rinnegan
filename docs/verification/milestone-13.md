# Milestone 13 — Policy averaging

Candidate source `1576a8a` on `P-13`, based on `737afb5`. The [decision contract](../decisions/policy-averages-v1.md) defines the opt-in estimators, immutable schedules and bounded qualification. F64 regret matching and `current-v1` remain the defaults.

## Implementation and correctness

- Preflop own-reach sampling uses 1,014 deterministic seat/class walks, independent RNG, exact public paths, checked integer arrivals and f64 sums.
- Postflop uses sorted f64 snapshots and a bounded chronological merge with explicit missing-uniform contributions.
- The native manifest commits the window schedule before learning advances and binds complete sidecars by content digest. Resume verifies the referenced files, schedule and namespace. Interrupted publication can replay from the previous complete generation.
- Versioned inference exports carry source IDs by street and support undefined-average, unseen and forced lookup categories. The legacy current-policy encoder is preserved.
- All three named Phase 20 tests passed in release (`own_reach`, `late_row`, `balanced_sweep`). The independent estimator, alternate sweep order and missing-row oracle, bounded merge and corruption tests passed. The full three-sweep test also passed with two serialized accumulator restores.
- Independent review found a schedule durability gap before first publication. The fix publishes a versioned zero-contribution generation at opening, and the fresh-process failure/retry probe verifies that the window survives even when the first contribution fails.

## Three-boundary demonstration

Seed 17, M-small-v1, 96-pass R1 epochs, 16 workers. The micro fixture retains the original training grants and uses the separately admitted 2 GiB averaging reservation.

| Committed pass | Walks | Visited nodes | Retained preflop rows | Peak average bytes | Sweep CPU seconds |
|---:|---:|---:|---:|---:|---:|
| 96 | 1,014 | 11,942,031 | 1,152,676 | 459,234,742 | 3.141 |
| 192 | 1,014 | 11,897,916 | 1,983,161 | 821,308,820 | 4.109 |
| 288 | 1,014 | 11,970,829 | 2,634,063 | 1,424,680,732 | 4.203 |

The third sample retains 814,515,296 charged bytes (approximately 309 bytes per row including metadata and spare capacity). The final preflop payload is 191,443,887 encoded bytes. The three postflop snapshot files are 5,120, 8,246 and 17,716 bytes, and the final postflop aggregate is 19,740 bytes. These measurements describe the micro fixture, where most preflop rows arise exclusively from averaging.

All four modes and the restarted combined run matched the canonical learning digests at 96, 192 and 288. The shifted-cadence run matched at its two saved boundaries. All four modes matched final learning digest `e3e12f028560ab7eed8a20e5a9f81270a9d83f73436aefed94864a25630b3a20` and current-policy SHA-256 `56e77d61e72e8d23564d5895bb2e7000392bd0e5a3d6898bdf1fc7c4b6d4d3ac`.

| Policy | Final SHA-256 |
|---|---|
| pf-sampled-v1 | `0a04d30d3f98bd18f7c71518079f4bb7e53341ab707f529dd2c7bde1a69059a5` |
| snapshot-v1 | `0104dfc6d23b2dd1f1e56d854ec6898f227d4f43a7e318dc4fffc4a3403f67ea` |
| combined-v1 | `211bf1f80e2d198ef736e752a6c45ba28bde2f684bdf2a98a1fedfc008e9a1` |

The combined fixture's single-mode exports exactly match the corresponding independent arms. Fresh process resumes at 96 and 192, read-only zero-work resumes, an injected publication refusal before the 192 manifest, and an alternative save cadence all reproduced the combined export. The legacy-window probe opened at 96, failed before the first sample's blob sync, restored the durable schedule with zero contributions, and completed the two planned samples without repeating the request. Standalone play loaded the isolated model and combined export and verified the expected street policy IDs, 60,000 final chips and zero-sum utility.

Evidence: `target/verification/m13-micro-final/summary.json` and its command logs and continuation receipts. Micro measurements were produced before the final telemetry-only changes. The final candidate performs the same codec and estimator operations.

## Local12 qualification

The final Windows executable SHA-256 is `e18d843b9ef2bf04f798de1589bb569ff4d05da5bce3131d93617c38a4fbf371`. The workspace and lock digests, verified model component hashes, source archive inventories, job grants and exact command arguments are retained in `target/verification/m13-scale-detached/`. The immutable local12 artifact manifest SHA-256 is `9b7043eec5f501dd5b9892bfdd734b776f77848dd4fe4890e130af654653276c`. Verified model identity is `af42bcdf47a3716efd75a81d0cda42479ef14e779386d0e6fcf4987ecb4a0bd4` and M-small-v1 menu identity is `b39c8db4ccf6f4bbd42a30a4d178a4709f206137d7814aed825918200ac811d1`. The locked Rust toolchain is 1.99.1.

Both entry controls were reproduced with the final candidate and unchanged seed-17, 16-worker W2 settings.

| Archived pass | Final pass | Wall seconds | Current-policy SHA-256 |
|---:|---:|---:|---|
| 1,000,320 | 1,042,560 | 17.972 | `4cc58d96d7de6c5db345eddf1e9697484dd1486508b8de177155907e242e9af5` |
| 10,000,128 | 10,042,368 | 38.924 | `f93602bb11d8dc5d08df56bea61ed8d30d7734aa137642a2d50c05f68d9125c9` |

Both archives remained unchanged. The two short controls consist of 10 warmup and 100 measured 384-pass epochs, never fresh 1M or 10M training.

### Five-sample 1M window

All 12 paired observations completed through pass 1,042,560. Averaging was scheduled at 1,011,840, 1,019,520, 1,027,200, 1,034,880 and 1,042,560. Each preflop arm completed 5,070 seat/class walks. All four modes matched the archived warmup and final learning identities, counters, next deal and opponent RNG vectors, final current-policy SHA-256, and the fresh-process restored learning state. Every repeated averaged policy was byte-identical. An independent stream decoder matched decoded keys, actions, and probability bits by street against the corresponding single-mode export.

| Mode | Median wall seconds | Wall passes/s | Active passes/s | Paired median overhead | Overhead range |
|---|---:|---:|---:|---:|---:|
| Disabled | 16.771 | 2,519 | 14,345 | — | — |
| Preflop-only | 62.604 | 675 | 14,503 | +269.58% | +266.03–274.99% |
| Postflop-only | 32.724 | 1,291 | 14,413 | +91.33% | +91.29–102.78% |
| Combined | 72.079 | 586 | 14,521 | +327.35% | +321.43–335.99% |

| Mode | Median average peak bytes | Median merge peak bytes | Median process peak bytes | Median sealed average bytes | Median final average export seconds |
|---|---:|---:|---:|---:|---:|---:|
| Disabled | 0 | 10,232,496 | 2,492,133,376 | 0 | — |
| Preflop-only | 1,449,999,368 | 10,232,496 | 3,535,417,344 | 620,745,610 | 27.139 |
| Postflop-only | 0 | 10,232,496 | 2,492,870,656 | 625,052,654 | 14.132 |
| Combined | 1,449,999,368 | 10,232,496 | 3,535,339,520 | 1,245,798,264 | 30.691 |

Combined median total sweep, snapshot and merge times were 38.721, 4.789 and 5.137 seconds. Median durable final checkpoint was 4.612 seconds and total retained disk was 1,482,159,068 bytes. The first combined cold zero-work restore took 19.952 seconds, compared with 10.889 seconds disabled. Existing immutable intermediate blobs are conservatively retained, including any that protect fallback generations. The inventory includes all sealed sidecars and any orphan staging data.

All three combined exports have SHA-256 `adf94fe94c2c08340b0ca47eafe7cdefc71399612395ed4abb4d0aab659bb0a8`. The combined export contained 2,632,996 preflop, 231,758 flop, 246,677 turn and 277,137 river rows. It explicitly marked 317,290 preflop rows undefined.

| Street | Defined matched probes | Mean TV, defined matched rows | Undefined matched fallback probes |
|---|---:|---:|---:|
| Preflop | 35 | 0.001010 | 80 |
| Flop | 53 | 0.009498 | 0 |
| Turn | 61 | 0.022010 | 0 |
| River | 70 | 0.005714 | 0 |

The 80 preflop undefined fallback probes had mean TV 0.462358, and 518 sampled candidate keys had no current-policy row. These counts are separate from the defined-row policy distance. The independent oracle used the preserved five snapshots and full-precision aggregate from repetition two. Eighteen deterministic probes covered each postflop street and present counts one through five, plus an absent key per street. Their chronological f64 sums and final f32 probability bits matched, including uniform contributions for missing snapshots. The captured manifest digest is `67f9e170768bec6e5ece8dc2a490286e517c91d18165128c489e9ca43e5c4e3f`. An independent preflop oracle streamed the 2,315,706 captured accumulator rows, normalized f64 numerators and integer arrival counts for 553 defined fixed probes spanning counts one through five, and matched their encoded f32 values. All 80 unmatched known rows encoded uniform undefined fallback. Raw capture and both oracle receipts reside in `combined-source-capture/`.

### Qualification decision

The 1M five-sample window passed correctness and resource gates (including the 2 GiB average and merge limits, local12 job admission and free disk floor), and failed the 10% median wall overhead target in all three averaging modes. Consequently all averaging modes remain experimental.

The conservative mature forecast with a 20% growth margin permits approximately 1.740 GB average memory, 12.278 MB merge memory and 5.980 GB retained averaging files. Under the agreed bounded qualification, 10M averaging was **gated off due to 1M wall overhead**. The disabled 10M short control remains verified. No slower cadence or optional Ryzen averaging configuration was qualified.

The exact scale observations, medians and ranges, probe coverage and distance reports, source inventories, control reuse receipts and stop decision are archived in `target/verification/m13-scale-detached/summary.json` and its accompanying files. Playing strength remains unmeasured.

## Platform verification

The final Rust source passed formatting, strict workspace Clippy, locked release builds and the locked release workspace on Windows and pinned x86_64 Linux. Both workspace runs reported 207 passed tests, zero failures and one ignored release-only evidence test across 58 suites. The ignored three-committed-sweep test passed separately on Windows. The 48 Python verification tests passed after the final verification-helper changes. An initial Windows debug workspace invocation reached 189 passing tests before the shell wrapper's 120-second timeout. The complete release gate was rerun and passed.

The final Windows standalone current and combined re-exports matched the micro policy SHA-256 values above. The Windows verification executable SHA-256 is `fe8d8bc3c40c8c226f6f631b7e539a05ed4afcfa4cbab6ed8ea8cb7df830a3f9`; the pinned Linux executable SHA-256 is `49005da227f39bf9c60773ef8363db7f334787c2f1af314ebdd4bc59732e41cc` and embeds candidate source revision `1576a8a2a504f1057f9b50934cfec8a57c2c821c`. The timing run's Windows build is identified separately by its frozen workspace and executable digests.

The available Linux VM had approximately 1.91 GiB reported memory. Its original 3 GiB micro averaging fixture refused admission under that cap. The pinned Linux builder was used for the native Linux test suite because the host WSL distribution lacked Rust. The system VM memory setting remained unchanged.

An admitted bounded combined fixture used independent 896 MiB average, 1,208 MiB internal and 1,280 MiB environment grants with two samples at 96 and 192. Windows-to-Linux and Linux-to-Windows interchange matched at the 96 zero-work read, 192 sampled continuation and 288 continuation after the window completed. Exact learning and window metadata matched an independent uninterrupted Windows run of the same two-sample schedule. The current policy retained SHA-256 `56e77d61e72e8d23564d5895bb2e7000392bd0e5a3d6898bdf1fc7c4b6d4d3ac` and the bounded combined policy retained SHA-256 `3280ba96b8bec2598a2de655259e820cd0a5b00a6dfc75c61d1d34be65e9d748` in all three runs. Evidence is in `target/verification/m13-platform-bounded/summary.json`. Full three-sample interchange under a larger Linux memory grant remains unmeasured.

Full three-sample postflop-only Windows-to-Linux and Linux-to-Windows interchange also passed against uninterrupted Windows. All three produced snapshot SHA-256 `0104dfc6d23b2dd1f1e56d854ec6898f227d4f43a7e318dc4fffc4a3403f67ea`, matching the original micro arm.

Restricted CPU Docker passed both the two-sample combined and three-sample postflop schedules under the existing memory cap, using nonroot execution, a read-only container root filesystem and no network. Standalone inference from isolated configuration, model and policy conserved all 60,000 chips and produced zero-sum utility. The local12 grant was refused under the restricted container ceiling as expected. The successful bounded runtime receipts and original admission refusals are preserved in `target/verification/m13-platform-bounded/`, `m13-platform-linux-docker/`, `m13-platform-linux-native-retry/` and `m13-platform/`.

## Closeout

| Scope | Verdict |
|---|---|
| Phase 20 estimator, persistence and export correctness | Passed |
| 288-pass three-sample Windows micro demonstration | Passed |
| Bounded Linux/Windows combined and postflop interchange, CPU Docker | Passed |
| Three-sample combined micro on the existing Linux VM | Resource refusal; unqualified for that host grant |
| 1M five-sample local12 operating window | Correctness and resource gates passed; wall overhead failed |
| 10M five-sample averaging window | Gated off by the 1M overhead result |

The implementation is available for explicitly scheduled experimental averaging windows. The measured operating target is missed, so the existing f64/current-v1 default remains in effect. Phase 21 receives the verified f64 control and independently identified policy averaging contracts.
