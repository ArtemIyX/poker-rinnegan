# Runtime inference

Milestone 18.6 adds explicit inference controls to the standalone arena reader. The general default remains the legacy index and file reader. Consult the [qualification report](../verification/milestone-18.6.md) for measured recommendations and the [frozen protocol](../decisions/runtime-inference-v1.md) for the applicable limits and gates.

## Reader selection

Applications using `Blueprint::open` or `Blueprint::open_with_options` retain their existing reader configuration. New applications can call `Blueprint::open_runtime` with `ReaderLimits` and `RuntimeOptions`. Independently select the index layout, block size (8, 16, 32, 64, 128 or 256 rows), total cache budget (0, 4 or 16 MiB), worker count, backend and maximum runtime allocation.

| Backend | Behavior |
|---|---|
| File | Verify bounded file reads against the validated index. Worker-local and sharded shared caches use independent I/O sessions. |
| Resident | Own one validated immutable payload and share it with all worker sessions. Reserve payload, index and worker resources before admission. |
| Mapped | Use a read-only guarded mapping on supported local Windows files. A live read-only sharing lease rejects incompatible writable handles and existing writable mappings. Ordinary Linux files explicitly refuse mapping. |

Use an immutable, verified deployment artifact and bind its expected digest from the approved release receipt. Keep the card model and rules matched to the blueprint metadata. Check `Blueprint::digest` and `Blueprint::check_environment` before serving queries. A resident snapshot can continue serving its validated bytes after the source changes. Use `Blueprint::audit_source` for a fresh streaming audit of backing bytes.

## Benchmarks

Build the locked release executable.

```sh
cargo build --release --locked -p rinnegan-arena
```

Reproduce the legacy and Milestone 18.5 controls from the same executable.

```sh
rinnegan-arena compact-index-benchmark --blueprint <file> --queries 10000
rinnegan-arena compact-index-benchmark --blueprint <file> --queries 10000 --index-layout relative16 --block-rows 256 --cache-mib 16
```

Evaluate the lower-memory sharded disk finalist under the same aggregate budget.

```sh
rinnegan-arena compact-index-benchmark --blueprint <file> --queries 10000 --runtime-backend file --cache-strategy sharded-shared --index-layout relative16 --block-rows 256 --cache-mib 16 --workers 4 --runtime-memory-bytes 469762048
```

Evaluate a resident snapshot with no block cache.

```sh
rinnegan-arena compact-index-benchmark --blueprint <file> --queries 10000 --runtime-backend resident --cache-strategy worker-local --index-layout relative16 --block-rows 256 --cache-mib 0 --workers 4 --runtime-memory-bytes 469762048
```

Substitute `mapped` for `resident` only where the reader admits a guarded mapping. A refusal is explicit. Select another backend only through an operator decision. The driver records the requested and effective configurations.

Measure production visible-query lookups separately from coverage diagnostics, with the same corpus and environment.

```sh
rinnegan-arena runtime-query-benchmark --blueprint <file> --model <model> --rules configs/rules/sixmax-v1.toml --format supplemental --corpus <corpus.jsonl> --workers 4 --batch-size 8 --runtime-backend file --cache-strategy sharded-shared --index-layout relative16 --block-rows 256 --cache-mib 16 --runtime-memory-bytes 469762048
```

The benchmark commands are examples for experimental comparison. Run the authenticated qualification driver for recommendation evidence from the exact committed candidate. Pass the full commit hash and use a unique evidence directory.

```sh
python scripts/verification/runtime_inference.py --preflight --out target/verification/m18-6/study-<id> --arena target/release/rinnegan-arena.exe --revision <commit>
python scripts/verification/runtime_inference.py --launch --out target/verification/m18-6/study-<id> --arena target/release/rinnegan-arena.exe --revision <commit>
python scripts/verification/runtime_inference_platform.py --out target/verification/m18-6/platform-<id> --revision <commit>
```

The measured process continues independently of its launcher. Monitor `driver.log` and `study-summary.json`. If interrupted before finalization, resume the same study directory, revision and executable. Completed receipt identities must match and interrupted attempts retain their resource charges. Run platform tests separately from clean timing.

## Memory and concurrency

Reserve headroom for the resident or mapped payload, actual allocated indexes, aggregate cache, worker stacks and scratch, card model, query batches, timing records and orchestration. The study limits one reader process to 448 MiB, with a separate 64 MiB orchestration reserve. In-process reader accounting is supplemented by the enclosing process memory limit.

Hold a worker session across successive independent lookups. Use ordered batches of up to 128 requests and preserve each error and duplicate. Use the same immutable blueprint and model across persistent workers. Concurrent scalar and batch operations reserve from the reader's aggregate query headroom for the duration of their work. Handle capacity refusal when active operations consume available headroom. A cache invalidation prevents late fills from restoring invalidated blocks.

## Measured workload choices

The sealed study at candidate `6b0abf3` retains legacy as the general default. Neither sharded file finalist met the single-worker random throughput and p95 gates. Both passed the single- and four-worker production query gates steadily.

| Configuration | Measured reader memory total | Verdict |
|---|---:|---|
| 18.5 Relative16 256 / 16 MiB | 27,348,902 B | Existing workload-specific guidance retained |
| File Relative16 256 / 16 MiB sharded cache | 37,534,008 B | Lowest-memory new disk finalist passing both production full-query gates. General verdict inconclusive. |
| File Relative16 128 / 16 MiB sharded cache | 38,034,171 B | Higher observed four-worker random throughput. General verdict inconclusive. |
| Resident Relative16 256 / zero cache | 341,451,177 B | All median primary gates pass, but seven-pair variation exceeded the frozen noise limit. Experimental. |
| Mapped Relative16 256 / zero cache | 341,451,177 B including full virtual payload and reservations | All median primary gates pass. Additional mapped exactness and scaling cells unmeasured at the wall-time limit. Experimental. |

The resident payload alone is 320,606,559 bytes. Its measured peak sampled Job working set was 372,293,632 bytes at 32 workers. Retain the certified 448 MiB Job ceiling plus 64 MiB orchestration reserve for identical qualification conditions. The mapped view is independently charged at full virtual length because validation can touch every page. The lowest-memory generally qualified disk and general backend fields are both null in the sealed recommendation.

The disk finalists' measured throughput scaling selected 16 row workers and 32 full-query workers. Resident scaling selected 32 for both workloads. The mapped scaling screen remains unmeasured. Use these measured counts only for their corresponding experimental workload and admitted resources.

## Rollback and handoff

For general deployment use the existing legacy default. Apply workload-specific alternatives subject to their measured gates and exactness receipts. Existing Milestone 18.5 recommendations for repeated and sequential access and full queries remain valid.

For rollback, reopen the approved blueprint with the default `ReaderOptions`. Verify the original release manifest, detached approval, rollback receipt, rule/model identities and generation from the qualified release evidence. No blueprint conversion or checkpoint change is required. Milestone 19 consumes validated inference choices independently of training configuration and learning quality.
