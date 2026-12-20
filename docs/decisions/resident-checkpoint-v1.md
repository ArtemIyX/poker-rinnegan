# Resident checkpoint v1

Phase 16 persists a committed [resident store v1](resident-store-v1.md). The native checkpoint is independent of the legacy serial micro checkpoint and current policy formats. The same verified card model, rules, menu, exact key namespace, estimator, absolute schedule and capacities must be available on resume.

## Ownership and identities

A run owns a stable `writer.lock` file. Exclusive OS file locking establishes mutation ownership. The PID stored in the file is diagnostic metadata and remains after process termination. Lock release follows handle lifetime; the file is never removed during normal release. Read-only native restore and policy export use a shared lock without modifying the file, and reject concurrent mutation.

The CLI writes a `checkpoint-format` marker containing `resident-v1\n`, a resolved configuration, environment and event receipts, and a relocatable verified config/model snapshot. Format selection is explicit. The store owns binary and filesystem validation. The trainer owns semantics, legal action replay, counters and logical hashing. The CLI owns identity resolution, available disk/host capacity, command lifecycle and receipts.

The storage generation number is independent of training progress. Its directory uses `gen-{:06}` (minimum six digits) with a positive decimal identifier. The next publication uses one greater than the highest completed identifier, even when a previous unreferenced generation survived. The R0 fixture uses one pass per epoch, so committed trainer generation, committed epoch and next pass are numerically equal. Pass IDs covered are `0..next_pass`. This relationship is verified on restore.

## Generation layout

```text
runs/<run-id>/
  checkpoint-format
  writer.lock
  resolved.toml
  environment.json
  events.jsonl
  config/
  cards/
  checkpoints/
    CURRENT
    gen-000001/
      manifest.json
      history-0000.bin
      rows-0000.bin
      regrets-0000.bin
  diagnostics/
  traces/
  exports/
```

Staging directories and temporary pointer files have distinct dot-prefixed names and are ignored during recovery. The format has one part per segment kind. Part zero stores the complete occupied logical content, regardless of the number of hash shards in the resident index. No reserved but unused slots are serialized.

`CURRENT` is bounded to 512 bytes. Its UTF-8 bytes contain exactly three newline-terminated lines:

```text
resident-current-v1
gen-000001
<64 lowercase hex BLAKE3 manifest digest>
```

The digest covers every byte of the immutable manifest, including its terminating newline. The generation name is validated before opening a file. Generation directory and file names are fixed and canonical. Recovery pins directory handles and opens regular files without following links. Linux uses handle-relative lookup, rename and deletion. Windows rejects reparse points and holds directory ancestors open against rename/delete while resolving descendants. Publication locks coordinate all participating writers. Files inside the run directory must remain under the user's control; external modification is treated as corruption.

## Segment header

Encode the header fields separately from Rust memory layout. All multibyte numeric fields are little-endian. Header size is always 64 bytes.

| Offset | Bytes | Field |
|---:|---:|---|
| 0 | 8 | ASCII `RINRES01` |
| 8 | 2 | Major version 1 |
| 10 | 2 | Minor version 0 |
| 12 | 2 | Kind (1 history, 2 rows, 3 regrets) |
| 14 | 2 | Flags (zero) |
| 16 | 8 | Positive storage generation |
| 24 | 4 | Part number (zero in v1) |
| 28 | 4 | Fixed record width |
| 32 | 8 | Record count |
| 40 | 8 | Payload byte count |
| 48 | 16 | Reserved zero bytes |

Check `count × width = payload_bytes` and `64 + payload_bytes = file_bytes` with checked arithmetic. The exact widths are 18, 61 and 8. Unsupported versions, flags, widths, kinds, trailing bytes and unrepresentable counts are invalid. The segment checksum is BLAKE3 over the full header and payload. The manifest binds the checksum to its exact filename, kind, part number, geometry and generation.

### Records

| Segment | Offset and representation | Order |
|---|---|---|
| History | 8-byte ID, 8-byte parent ID, one-byte edge tag, one-byte edge value | Consecutive IDs, parent first |
| Rows | 8-byte packed key, 8-byte packed descriptor, five action tokens (one-byte tag and 8-byte total each) | Monotone contiguous payload span offset |
| Regrets | 8-byte finite IEEE-754 binary64 bit pattern | Initialized payload offset |

The history root uses ID 1, parent 0 and street edge 0. Edge tags are 0 for action ordinal and 1 for street. All remaining parent IDs must precede the child, and prefix tuples must be unique. Root and typed edge sequences follow [resident store v1](resident-store-v1.md).

Row descriptors retain the exact low-48-bit offset, eight-bit width and zero flags. Width is between two and five. Tokens are fold 0, check 1, call 2 and raise-to 3. Non-raise totals are zero and unused action slots are zero. Regrets retain signed bits, including negative zero, and must be finite. Every span starts at the preceding span's end and the final end equals the initialized extent. Reject duplicate keys, missing prefixes, invalid buckets, streets, actors and action layouts.

The prefix and row indexes are reconstructed with the same stable mixer, capacities and load limits. Rows written in original payload allocation order preserve insertion order. Physical identity hashes the actual compact resident IDs, index placement, committed boundary and spans. Probe telemetry, locks, caches and process-instance IDs are excluded.

## Manifest

A maximum 32 KiB JSON object declares format, major/minor codec, byte order, validation status, generation, parent identity, namespace and namespace digest, resident limits, store generation, next pass, logical and physical digests, trainer state and exactly three segment descriptors. Unknown fields in the typed manifest are refused.

Trainer state is bounded JSON owned by the caller. For the micro R0 fixture it contains the experiment, rules, menu and artifact identities, root seed, stop schedule, run limits, trainer/epoch/pass counters and seat rotation. A versioned contract binds external sampling, current-v1, finite f64, no pruning, one worker/chunk/pass/epoch and the ChaCha12 RNG and BLAKE3 pass derivation. Averaging is false and snapshots are empty. The CLI adds run ID, storage schedule, retention, disk floor, immutable card component identities, source revision when available, embedded toolchain, host target and lockfile BLAKE3.

The parent identity names the previous selected storage generation and its manifest digest. Each generation is self-contained, so pruning an old parent is permitted. If an intact parent remains, its digest must agree. A damaged parent does not invalidate an otherwise complete child.

The canonical logical digest uses the established trainer encoding/domain, including identity, run limits, next pass, per-seat and traversal counters, rows in full-path/street/actor/bucket order, ordered actions and exact regret bits. It excludes filenames, timestamps, physical IDs and hash placement. The trainer reuses the same logical representation for reference parity and verifies it before exposing a mutable recovered run.

## Bounded I/O

The codec uses 64 KiB stream buffers, a 32 KiB manifest cap, fixed records and checked aggregate lengths. Decoder allocations are admitted against the requested resident limits and the codec's bounded Other scratch allowance. Prefixes and index/payload slabs are allocated once. Restore writes directly into them, validates duplicate prefixes/rows, rebuilds indexes and checks the physical digest. Candidate allocations drop before another candidate is tried.

Canonical traversal visits borrowed rows in prefix dictionary order with bounded path scratch. Offset ordering sorts compact row references when they fit the Merge category. Larger stores use bounded offset windows within the admitted category, avoiding temporary sort files and table copies. Only the occupied extent is serialized. Save verification streams the exact just-written generation against the frozen resident store and checks the manifest/pointer. A fresh process separately exercises full reconstruction and trainer legal-action replay.

## Publication and recovery rules

1. Stop scheduling at a completed commit. Acquire exclusive run ownership. Forecast additional segment, manifest, pointer and filesystem space against the configured free-space floor. Existing bytes already reduce available space.
2. Write each segment to a unique same-filesystem staging directory, flush and sync it, close the handle, then write and sync the manifest last. Sync staging directory metadata where supported.
3. Rename staging to a previously unused generation name, sync its parent where supported, write and sync a separate temporary pointer, replace CURRENT atomically and sync the parent where supported.
4. Reopen the exact published generation and verify every record and digest against the frozen view. A fallback receipt never makes a publication successful.
5. Retain the newest verified generation and previous known-good generation, respecting configured retention. Prune only eligible owned, validated ancestors after successful verification. Preserve suspicious files, unrelated data and recovery points on cleanup failure.

A compatible, fully verified CURRENT target is authoritative, even if a newer unreferenced generation exists. If it is invalid, examine completed names in descending order. Corrupt candidates may be skipped. An incompatible request or resource refusal stops explicitly. Verify each candidate in isolation and never combine its files with another generation. A zero-work resume reports the selection, including fallback and known lost-pass range, without pointer repair, retention or event append.

On Linux, file and directory sync are performed. Windows file sync and same-volume replacement are supported; directory metadata sync is not claimed by this implementation. The actual filesystem, pause duration, separate sync and verification times, projected and written bytes, free space and potential lost-pass exposure are retained in verification receipts. CLI exit codes are 2 for invalid or incompatible inputs, 3 for resource refusal, 4 for I/O or corruption, 5 for invariant or numeric faults, and 6 for controlled interruption. Deterministic errorpoint injection exercises controlled interruption without terminating the process; externally terminated processes are classified by the supervisor. External termination proves process-crash behavior at the named durability boundaries. Power-loss durability requires separate filesystem testing.

Native policy export uses the same canonical ordered rows and existing current-v1 f32 encoding. It verifies the staged policy stream without retaining a second expanded model. The serial reader and legacy import remain supported.
