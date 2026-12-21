# Phase 20 policy averaging contract

Baseline revision `737afb574df818c827d21018fc79815d9862d657`. Averaging is opt-in and limited to the f64 resident R1 trainer. Training identity, regret matching, six-pass chunks, adjacent-pair reduction, deal and opponent streams retain their existing conventions. The default export remains `current-v1`.

## Estimators and selection

| Export ID | Preflop | Flop, turn, river |
|---|---|---|
| current-v1 | current-v1 | current-v1 |
| pf-sampled-v1 | sampled own reach | current-v1 |
| snapshot-v1 | current-v1 | committed snapshot mean |
| combined-v1 | sampled own reach | committed snapshot mean |

The independent `reach-oracle-v1` full-tree estimator weights action probabilities by the acting player's own reach alone. The sampled estimator covers the six seats in BTN–SB–BB–UTG–HJ–CO order and the 169 preflop class IDs in ascending order. Each target decision contributes its complete f64 probability vector and one checked integer arrival. Opponents enumerate all legal actions, including zero-probability branches. A target samples one action from its frozen policy using a versioned independent stream keyed by seed, absolute committed pass, seat and class. Rows are keyed by exact public path, street, actor and class. Forced actions keep history but do not allocate rows. Undefined known rows use uniform fallback and are counted separately.

Postflop snapshots use f64 probabilities at the declared committed pass and carry source generation, namespace, ordered rows, counts and checksums. Merge in chronological order with a checked present count. At finalization a row missing from N-k snapshots receives (N-k)/m for every action before the sum is divided by N. Conversion to f32 happens only for inference export. Estimator differences do not establish playing strength.

## Windows and recovery

A window declares the start pass, warmup end, first included pass, interval and finite sample count. Every sample is a distinct R1 epoch boundary strictly after the start and warmup. Legacy checkpoints can begin a new window with the parent manifest digest. Schedules are independent of checkpoint cadence. An enabled window is immutable once committed.

Publish a versioned native generation at the window start before advancing training, even when it contains zero samples. This records the new schedule and parent durably. Account for the opening publication in wall time. At each due boundary, freeze the committed training state, stage all requested contributions and verify before allowing further epochs or averaged export. Immutable content-addressed sidecars carry completed state and provenance. The native checkpoint manifest references every required blob. A failed stage leaves the previous complete durable generation authoritative. Replay from a durable boundary reproduces the same next sample. The current policy digest excludes averaging metadata. Retain all dependencies until no retained generation references them.

## Qualification

Use seed 17, M-small-v1, W2, 16 workers, 1 MiB per worker, 384-pass epochs, ten warmup and 100 measured epochs. Clear experimental placement and equity overrides. Archived controls must end at 1,042,560 and 10,042,368 with SHA-256 `4cc58d96d7de6c5db345eddf1e9697484dd1486508b8de177155907e242e9af5` and `f93602bb11d8dc5d08df56bea61ed8d30d7734aa137642a2d50c05f68d9125c9`. Archive inputs remain read-only.

Micro R1 uses 96, 192, 288 as its three sample boundaries. Scale qualification uses five samples at measured epochs 20, 40, 60, 80 and 100. Interleave three paired repetitions of each enabled mode against disabled with matching checkpoint cadence. Measure wall overhead, active throughput, export and publication times, average and merge memory, retained and new disk, coverage and policy distance.

Use the local12 ledger (2 GiB average, 2 GiB merge/persistence, 40 GiB internal, 48 GiB environment, 50 GiB free disk floor and 20% growth margin). A completed sweep and correct micro recovery precede 1M qualification. Run the mature 10M averaging comparison only if the 1M correctness, mature resource forecast and median wall overhead at most 10% all pass. Both disabled controls are required. No fresh 10M training is scheduled.

Record actual toolchain, binaries, model/menu hashes, receipts and per-window qualification in the verification report.
