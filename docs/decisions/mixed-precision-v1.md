# Mixed-precision regrets v1

Frozen before calibration. Control source: `3d1838c2278e9dd6c08f396af4b74b457439410c`. Keep f64 as the qualified default. Record control and candidate release executable SHA-256, source revisions, toolchain, lockfile SHA-256 and execution environment in the immutable qualification input receipt before dispatch. Build with locked dependencies, ordinary release profile, no fast-math, floating-point reassociation, or target-dependent numerical contraction. Verify native Windows x86_64 and pinned Linux x86_64. Retain the six chance identifiers, menu and verified local12 seed-17 model digest `9b7043eec5f501dd5b9892bfdd734b776f77848dd4fe4890e130af654653276c`.

The pinned Windows control build from the detached source completed with Rust 1.99.1 (`58cf8f9c35b355199727627d07ae34a4e2846d67`, LLVM 23.1.1, x86_64-pc-windows-msvc). Revision-tagged executable SHA-256 `da1a6a88601b4597b6bd8572e9d8fb0d5d841125b933c34f077d0572527cb529`; preliminary untagged executable SHA-256 `139b8a80bef12452e88857295d267631a026dbc44e146293e0a6ea66494f0a01`; control lockfile SHA-256 `e710bc774458eb24892d340ee6dbc1e4872ed592c2204cbe4cc05f805f39c104`.

Candidate runtime source `540ae5bc78d75de385bc2ee78665ea2864cb1bc5` uses the same toolchain and a lockfile adding the platform crate and its already locked operating-system dependencies. Candidate Windows release SHA-256 `51a7eaad002d8f5f0d7864ce4a1c64be89ca0aa6880edd8ad769413544095eac`; candidate lockfile SHA-256 `5ca03d24f32d5d939364f642b0725e6435f8cc4d399c2d0171aa39a2243773e6`. The unforced equity and placement defaults are used for A–E.

Frozen chance identifiers are `rand_chacha-0.9.0/chacha12-rand_core-0.9.3-u64-le`, `rinnegan-stream-v1/blake3-u64le-u64le-u32le-label`, `card-v1/rank-deuce-to-ace-suit-cdhs`, `fisher-yates-descending-v1`, `u64-rejection-low-threshold-v1`, and `sixmax-sb-first-two-rounds-board-no-burn-v1`. The per-pass `DEAL` and `OPPONENT` streams and 53-bit half-open sampling remain unchanged.

## Arithmetic and identity

Opt in with R1 `regret = "f32"`, six-pass chunks and epoch length 96 or 384. Integer scale, rounding and quantizer configuration fields are forbidden. The immutable update contract is `f32-epoch-add-v1`, nearest-even at the final balance, with adjacent-pair-v1 reduction. Experiment fingerprint schema 6 and learning domain `rinnegan-learning-r1-f32` v1 bind the format and schedule. Preserve f64 and i32 identities. Store four little-endian IEEE binary32 bytes per slot, including signed zeros and gradual subnormals. Use distinct checkpoint format v3, explicit regret segment kind and rounding metadata. Logical digests bind raw bits; policy inference remains current-v1 f32 with storage provenance.

Terminal utilities are exact integer chips. Widen old stored values exactly to binary64, add the deterministic binary64 aggregate and reject nonfinite inputs, nonfinite sums and sums whose absolute value exceeds exactly widened f32::MAX. Convert the final balance once using nearest ties to even. For new rows the old balance is +0. IEEE addition determines candidate zero sign; narrowing preserves that sign, including -2^-150 becoming -0. Probe gradual underflow and rounding compatibility. Stage all actions and reservations before committing the epoch. Numeric refusal returns exit 5 with generation, key, action, prior bits, delta bits and candidate bits, retaining the last committed state and durable recovery. Fitting retry must agree with clean control.

Normalize positive regrets in binary64, using the existing uniform fallback when positive mass vanishes. Preserve exact ordered actions, sampler and draw schedule. Exclude stochastic rounding, compensation arrays, clipping, discounting, averaging, pruning and automatic rescaling. A diagnostic fork must use an immutable verified parent manifest digest and report conversion drift independently; independent qualification starts empty.

## Inputs and protocol

Use M-small-v1, 12/12/12 buckets, occupied action layouts, 256 shards, 262,400 slots/shard, 45,105,152 prefix nodes, 90,210,304 prefix lookup slots and 79,421,440 regret slots. Retain 40 GiB internal reservations, 48 GiB enforced environment, 3 GiB availability guard, 50 GiB free disk floor and 20% growth margin. Use W2 with 1 MiB cache/worker. Mature f64 controls use 16 workers, 384-pass epochs, 10 warmup and 100 measured epochs; verify hashes exactly:

| Archived start | Endpoint | Trainer policy SHA-256 |
|---:|---:|---|
| 1,000,320 | 1,042,560 | `4cc58d96d7de6c5db345eddf1e9697484dd1486508b8de177155907e242e9af5` |
| 10,000,128 | 10,042,368 | `f93602bb11d8dc5d08df56bea61ed8d30d7734aa137642a2d50c05f68d9125c9` |

Archived manifest digests are `aabec7c5b7a17b564a9e5c432071a76bf63b47404f309a120595774066df69ff` and `a090789aadbe60d9c3cc1e18ade5db2dfbb7251c30b01ae603f85fc869bc0826`. Common trace uses immutable seed-17 9,600-pass input, 71,361 aggregates and 59,115 distinct actions; manifest pointer `8a847d951373cdee95123496117dd52100e83c18aa9349574bcb9f942311214d`, inventory digest `0b37f3a342dc356a154e1fbfd0efbd20129fac8adb1008e566b5e71e888b54be`. Compare native f64 and f32 against exact dyadic oracle with explicit binary64 then binary32 rounding. Classify absorbed updates, underflow, subnormals, prior exponent, delta/spacing, signs, multiplicity, reduction and addition loss, and cumulative errors separately. Report worst cases and synthetic stress separately.

Follow [Phase 19 frozen quality protocol](integer-regrets-v1.md#frozen-protocol-and-quality-gates). Micro 96/192/288, 1/8/16/32 workers. Independent 96-pass schedule: calibration seed 17 at 100,032; held-out 29, 43, 71 at 100,032, then 1,000,032, then 10,000,032 only after preceding gates pass. Probe seeds 19100017, 19100029, 19100043, 19100071. Require common ordered actions, fixed-policy sample ordinals and draw counts exactly. Use full-precision probabilities, matched nonforced rows, independent legal probes, reference visit weights, TV, p50/p95/p99/max by street, width and visits (1, 2–7, 8–31, ≥32); preserve first mismatch, support and unseen-history/bucket coverage. Compare ordinary f64 seed variation.

| Gate | Frozen requirement |
|---|---|
| Safety | Zero unintended numeric refusal, clipping, nonfinite commit or partial publication |
| Arithmetic | Exact oracle bits, classified absorbed updates |
| Reproducibility | Exact per-format bits, ordered actions, digest, policy, counters and RNG across worker counts, retries, restarts and native platforms |
| Sampling | 1,000 matched nonforced rows and 10,000 reference visits per street; sparse streets open |
| Policy | Reference-visit-weighted mean TV ≤ 0.005 and p99 ≤ 0.05 on each adequately sampled street; review support and coverage |
| Utility | Paired 95% lower confidence bound strictly above −5 mbb/hand |
| Resources | Exactly 50% allocated regret saving at equal slots; charge all categories and measure peaks; valid 20% growth forecasts |
| Performance | Investigate repeatable median slowdown above 5% |

If eligible, use the same five frozen 10M f64 opponents, 20,000 independent duplicate-deal blocks per held-out seed, six focal-seat rotations, paired deals and seat-specific draws, evaluation seeds 19200029, 19200043, 19200071 and 10,000 hierarchical bootstrap replicates at seed 19300000. Resample whole blocks within training seeds; require legal actions, chip conservation and coverage.

For eligible formats, three interleaved repeats per cell at 1M and 10M boundaries, original 250-epoch cadence, 32 workers sustained. Distinguish active, restart-inclusive and sustained throughput, decisions and action slots per second, cache and memory, conversion, save/restore, exported bytes and equal-work replay. Use sequential runs with diagnostics disabled during timing. Report first failing gate and unmeasured stages. Retain f64 pending explicit promotion. The Ryzen placement experiment has its own independent frozen protocol and uses f64 even if f32 fails quality.
