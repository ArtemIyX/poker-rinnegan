# Experimental persistence and blueprint reader operations

The Phase 24 local12 release remains the qualified default. These Milestone 18.5 options require an explicit experimental run and the applicable workload verdict in the [qualification report](../verification/milestone-18.5.md). Existing schema 1 configurations retain their original fingerprint and two-generation periodic save behavior.

## Configure a run

Copy the existing local12 configuration into a separate experiment directory with a distinct run ID and run root. Keep the model, schedule, rules, menu, seed, workers and epoch geometry fixed for comparisons. Change the configuration schema to 2 and select the storage policy.

```toml
schema = 2
# Retain the other existing top-level and training settings.

[storage]
mode = "resident"
run_root = "../experimental-runs"
min_free_gib = 50
checkpoint_every_epochs = 250
keep_generations = 2
save_policy = "periodic"
checkpoint_codec = "uncompressed"
export_blueprint = "on-success"
```

Set `save_policy = "interval"` and `save_interval_seconds = 1800` for an elapsed-time schedule. The first committed epoch at or after the interval deadline is eligible. The next interval starts after the successful save. Choose `checkpoint_codec = "zstd"` with `zstd_level = 1` or `3` for lossless f64 checkpoint format v5. Omit the interval and Zstandard level when their corresponding selections do not apply. Schema 2 supports the frozen unpruned f64 R1 96-pass schedule. Use the existing configuration and doctor admission checks, including codec and export scratch reservations.

```sh
rinnegan resident --config path/to/experiment.toml --checkpoint --until-pass 100032
rinnegan resume --run path/to/run --additional-epochs 1
```

The optional `--stop-file` requests cooperative stop at a committed epoch. A hard kill or power loss can discard unsaved progress. Observe the reported last committed, durable and exported passes independently.

| Save policy | Routine checkpoints | Final checkpoint | Unexpected termination |
|---|---|---|---|
| periodic | At configured absolute epoch boundaries | Unsaved committed state | Resume latest verified checkpoint |
| interval | First committed epoch after each timer | Unsaved committed state | Lose work since latest durable save |
| on-exit | None | Last committed state | Earlier verified checkpoint, if any |
| memory-only | None | None | Unsaved learning progress lost |

Set `export_blueprint = "none"` to omit the immutable inference artifact, or `"on-success"` to publish a verified final f32 blueprint. Optional `observation_every_epochs` records independent learning and policy digests on committed absolute boundaries without forcing saves. With memory-only and on-success the result is blueprint-only. With memory-only and none there is no durable learning or inference artifact. A blueprint cannot resume training.

## Recover and import

For periodic, interval and on-exit runs, resume from the verified checkpoint selected by the normal store reader. Inspect the recovery receipt for rejected generations and the exact durable boundary. With `keep_generations = 1` a separately staged generation is verified, published through CURRENT and reopened before owned predecessors can be pruned. Later corruption of the sole retained generation fails closed. Keep protected recovery copies outside the experimental run. An interrupted cleanup may leave extra files. Preserve them until the authoritative pointer and receipt are verified.

To continue a protected checkpoint with different storage semantics, explicitly import into a fresh experimental run.

```sh
rinnegan resident --config path/to/experiment.toml --checkpoint \
  --import-run path/to/verified-source-run --until-pass 1012032
```

Use a verified isolated source copy and the original learning fingerprint, namespace, schedule and geometry. Import verifies the source state before accepting it. The original source and release are immutable. Resource and continuation admission remains mandatory.

Run-local blueprint files live under `blueprints/` with the committed pass in the name. `BLUEPRINT_CURRENT` identifies the authoritative verified immutable file and its learning and export digests. If export fails, any independently durable checkpoint remains available. Check the publication receipt before using a new blueprint. Use the existing arena audit on the source policy when an independent source is available.

## Select reader options

Existing blueprint formats and the default legacy index remain supported. Reader options apply only to in-memory indexing and caches. Available layouts are legacy, shared checksum, Relative32 and Relative16. Compact layouts support 64 or 256 rows per verified block, and cache sizes of zero, 4 MiB or 16 MiB. Relative offsets use checked arithmetic and split at overflow.

```sh
rinnegan-arena compact-index-benchmark --blueprint path/to/policy.bp \
  --index-layout relative16 --block-rows 256 --cache-mib 16 --queries 10000
```

The measured primary blueprint qualified the three compact layouts at 256-row blocks and 16 MiB cache for repeated and sequential reads and the frozen full-query workload. Retain the legacy layout for random, concurrent and general workloads. Persistence settings remain experimental for local12 because certified trainer admission was refused.

Compare retained index, cache and scratch memory separately from process peak. A cache miss reads and verifies the entire block before decoding any row. Cached immutable verified bytes can mask later media mutation until eviction or strict revalidation. Strict scans and audits reread and verify the underlying blocks. A checksum error fails the lookup. Reopen the reader to discard the cached snapshot. Use a single immutable blueprint identity per reader.

## Budgets

The experimental protocol retains 40 GiB internal trainer memory, 48 GiB enforced environment, 3 GiB availability guard, 50 GiB free disk floor and 512 MiB aggregate arena limit. Training and finalization must fit the remaining admitted budget. The matrix has a four-hour wall limit, 150 GiB cumulative application writes and 200 GiB new staging/evidence. Retention reduces retained space. Save frequency and codec determine cumulative write traffic. Inspect the measured qualification receipts before selecting a mode for an operational workload.
