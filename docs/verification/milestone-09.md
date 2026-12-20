# Milestone 9 verification

Accepted 2026-12-20. Phase 16 Durable Recovery passes its store, trainer, subprocess, native Windows, pinned Linux, CPU Docker, bidirectional checkpoint interchange and final platform comparison gates. Tested implementation revision `ae8dccb57c791f578d5f940aab87a4507fc4b5fb` (P-9). The native targets use Rust 1.99.1, commit `58cf8f9c35b355199727627d07ae34a4e2846d67` as recorded by the toolchain receipts.

The [resident checkpoint v1 decision](../decisions/resident-checkpoint-v1.md) defines the durable format, lock ownership, generation identities, bounded reconstruction, publication and recovery rules. The serial micro checkpoint reader, inference policy, resident measurement and legacy import remain operational.

## Reproduce

From the repository root, run:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --locked -p rinnegan-store --test phase_16 -- --list
cargo test --release --locked -p rinnegan-store --test phase_16 -- --nocapture
cargo test --release --locked -p rinnegan-trainer --test resident_recovery -- --nocapture
cargo test --locked -p rinnegan-cli --test resident_checkpoint
cargo test --workspace --locked
cargo build --release --locked -p rinnegan-cli
```

The [verification harness](../../scripts/verification/README.md) runs all earlier gates, the 120-pass serial comparison, resident restart and crash matrix, Windows/Linux policy and checkpoint interchange, CPU Docker and the independent hand simulation. It keeps both intermediate generation archives.

| Gate | Native Windows | Pinned Linux |
|---|---|---|
| Format and strict locked Clippy | Pass | Pass |
| Phase 16 named release scenarios | 3 pass | 3 pass |
| Live trainer recovery | Pass | Pass |
| Native CLI recovery integration | Pass | Pass |
| Full locked workspace regressions | 120 pass | 120 pass |
| Restored workspace regressions | 120 pass | 120 pass |
| Two clean locked release builds | Pass | Pass |
| Prior milestone gates and mutation probes | Pass | Pass |
| 43 external process interruptions | Pass | Pass |
| Peer generation restore, continuation and export | Pass | Pass |

CPU Docker passed the non-root, read-only, network-disabled runtime checks, constrained 48 GiB full-profile admission refusal, and both native restart boundaries. Windows independently rebuilt and verified the full local12 card artifact and reran the restricted sizing reference. The final platform comparison accepted all native, Docker and peer-read receipts.

## Exact continuation

The unchanged micro R0 fixture uses seed 17, one pass per epoch, 120 passes, checkpoints every 48 epochs, two retained generations and a 1 GiB free-space floor. The restarted run saves at 48, 96 and 120, with fresh zero-work restores at 48 and 96. Each zero-work restore preserves all run file bytes, including CURRENT.

| Committed next pass | Passes per seat | Rows | Payload slots |
|---:|---:|---:|---:|
| 48 | 8 | 111 | 282 |
| 96 | 16 | 230 | 588 |
| 120 | 20 | 277 | 705 |

The uninterrupted resident and restarted runs match the serial oracle across every pass, including exact action traces, signed regret bits, counters and next deal. At pass 120 the terminal count is 552. Each native reader also opens the actual peer platform's pass-48 generation, continues 72 passes and exports the same policy.

| Identity | Value |
|---|---|
| Pass 48 logical BLAKE3 | `d026a960dc47c553cdcc791bacfbb381195a24f2d29248cbac1ea03d45f510a4` |
| Pass 96 logical BLAKE3 | `f8c38ffd4f28c427ea1f934809ef6fb0bcacf03a0edabadc8deff5aa593f3214` |
| Pass 120 logical BLAKE3 | `9393318721663fac9772592d187b8c41c23ec028e191a56f53614ac19e987645` |
| Final resident physical BLAKE3 | `555614ee875e488920fcc49ca78023e81fd58bd7942c72e1d9262d279ac0bc1e` |
| Current policy BLAKE3 | `0cf29fe757572c6f4c4677308260200e129ef3b52d46a1df9162d1037a5a772d` |
| Policy file SHA-256 | `35a1a23dc361c399bc69f85ad998cc874add3b6f9896c78b6b472cae62af6f4d` |

The next unconsumed deal for pass 120 is `[13,7,38,22,6,3,19,47,42,34,24,44,2,8,31,15,25]`. The independent policy reader reproduces the accepted simulation and learned nonuniform exact row.

## Durability and recovery

The three named store scenarios pass. `torn_publish` exercises 40 publication boundaries, immutable generation retry, competing writer, disk floor and retention failure. `hostile_length` refuses overflow, a prefix cycle, path escape and linked directory, duplicate key, invalid span/packed fields, NaN, wrong parent and unsupported major with repaired outer digests where appropriate. `resume_peak` reconstructs within the admitted limits and continues a deterministic 12-pass fixture across two restarts.

Each native platform externally killed 43 child processes at announced durability boundaries. From verified A at 48, 40 interruptions during publication of B recovered exactly the expected A or B and matched every subsequent pass through 120. Additional first-save cases refused incomplete staging and recovered the complete unreferenced generation. Interrupting actual third-generation retention recovered the verified pass-120 generation.

| Selected durable pass | Windows cases | Linux cases |
|---:|---:|---:|
| 48 | 33 | 33 |
| 96 | 8 | 8 |
| 120 | 1 | 1 |
| No complete generation, explicit refusal | 1 | 1 |

Disk-floor refusal exits 3. Injected disk-full, short-write, denied-rename, failed-sync and pointer replacement failures exit 4, preserve A and report 96 committed passes, 48 durable passes and 48 potentially lost passes. Controlled interruption exits 6 with the same durable boundary. Competing writer refusal, abandoned lock reacquisition, missing/truncated/swapped and bit-flipped segment fallback, damaged CURRENT, all-invalid refusal, incompatible card/menu/schedule input and policy-file-as-checkpoint rejection pass. Normal retention preserves two eligible generations. Failed cleanup preserves accessible recovery points and unrelated evidence.

Independent review identified an ancestor-directory replacement race in early code. Pinned no-follow directory traversal and handle-relative Linux I/O now protect generation reads and cleanup; Windows retains ancestor handles against rename/delete and rejects reparse points. Follow-up review passed. Qualification also exposed a Windows long-path snapshot persistence failure, corrected by canonicalizing existing destination parents. The verified deep-path regression and independent review of the correction pass.

Windows tests ran on NTFS (Windows 11 build 26300); pinned Linux tests ran on the Linux container overlay filesystem (Linux 7.0.14-linuxkit, x86_64). Linux performed file and directory sync. Windows performed file sync and same-volume replacement, with directory sync support reported false. Explicit flush and sync propagate file data errors before RAII handle closure. Rust's file destructor supplies no separate close-error result. These experiments establish the tested process-crash behavior. Power-loss durability requires separate filesystem testing.

## Disk and memory evidence

Only occupied records are serialized. Generation sizes below include the manifest and CURRENT bytes written. The conservative forecast includes filesystem allocation overhead and the separate configured free-space floor. Both platforms retain two verified generations after the third publication. Canonical traversal uses bounded borrowed rows, and offset ordering uses compact scratch instead of copying a packed table or writing temporary sorted runs.

| Save boundary | Windows bytes | Linux bytes | Windows pause / sync / verify (ms) | Linux pause / sync / verify (ms) |
|---:|---:|---:|---|---|
| 48 | 19,061 | 19,063 | 21.35 / 15.96 / 0.80 | 4.12 / 2.46 / 0.30 |
| 96 | 33,474 | 33,476 | 21.48 / 15.89 / 0.86 | 3.94 / 2.38 / 0.33 |
| 120 | 38,524 | 38,526 | 21.42 / 14.39 / 0.89 | 4.03 / 2.27 / 0.34 |

The manifest host-target strings account for the two-byte native size difference. The final physical and logical digests agree. The micro fixture retains eight 8 MiB independent categories, 64 MiB total internal reservations and a 128 MiB environment. Category peaks include reserved final slabs and charged transient allowances, and need not coincide in time.

| Category | Control peak charge (bytes, both native) | Cold zero-work pass-48 charge (bytes, both native) |
|---|---:|---:|
| Payload | 16,384 | 16,384 |
| Index/action layouts | 98,400 | 98,400 |
| History | 65,608 | 65,608 |
| Average | 0 | 0 |
| Cards | 2,111,568 | 14,416 |
| Workers | 4,859,374 | 0 |
| Merge | 8,192 | 8,192 |
| Other | 2,231,504 | 2,231,504 |
| Sum of category peaks | 9,391,030 | 2,434,504 |

| Standalone invocation | Windows peak working set (bytes) | Linux lifetime VmHWM (bytes) |
|---|---:|---:|
| Uninterrupted 120, including saves | 8,241,152 | 7,135,232 |
| Fresh 48 + save A | 7,737,344 | 7,090,176 |
| Cold zero-work restore A | 6,393,856 | 4,939,776 |
| Resume A + 48 + save B | 7,852,032 | 7,221,248 |
| Cold zero-work restore B | 6,381,568 | 4,923,392 |
| Resume B + 24 + final save | 7,843,840 | 7,168,000 |

Cold verification at pass 48 took 4.30 ms on Windows and 2.68 ms on Linux in the restore scope. At pass 96 it took 6.41 ms and 5.07 ms. The CPU Docker restore/save sequence also remained within the micro ledger and environment, with maximum normal invocation VmHWM 7,303,168 bytes. These measurements include the live process and its runtime, allocator, model and checkpoint buffers. The acceptance results establish micro R0 recovery within the configured envelope.

## Evidence and handoff

The full artifact archive is `C:\Users\xeuse\Documents\poker-rinnegan\CorePlan\Verification\Evidence\Milestone-09-2026-12-20\attempt-3`. It includes source and toolchain receipts, complete generation manifests/segments and inventories, native executable checksums, both 43-case process-crash matrices, I/O and controlled-interruption receipts, memory/category peaks, Linux and Windows peer continuation, Docker receipts, all prior regressions, and the independent reviews. The passing comparison is `compare/platform-parity.json`. Attempts 1 and 2 retain the marker-framing and deep-path failures and their superseding fixes.

The tested lockfile SHA-256 is `b2f5651d775c519cf515d31f98bada7e15b72f1a1817c4b9373188a2ce415592`, and the tested workspace SHA-256 is `94de8e2f68dcef0fa3c0afeaf913f0a23b436edbae688f6294975fef6faa0342`.

Phase 16 and P5 are accepted. Phase 17 Frozen Workers receives verified generations across two checkpoint boundaries, the canonical and physical identity contracts, direct reconstruction and legal-action validation, fault and recovery matrices, and the measured micro memory envelope. The full-profile 48 GiB admission gate remains enforced.
