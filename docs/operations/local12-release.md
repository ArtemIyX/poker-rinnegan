# Local12 release operations

Phase 24 uses the frozen contract in [release-qualification-v1](../decisions/release-qualification-v1.md). Build the trainer and detached arena from the same locked source revision.

```powershell
cargo build --release --locked -p rinnegan-cli -p rinnegan-arena
python scripts/verification/release_qualification.py --out target/verification/m17/candidate --trainer target/release/rinnegan.exe --stage-only
python scripts/verification/release_qualification.py --out target/verification/m17/candidate --trainer target/release/rinnegan.exe
```

The driver stages the verified Phase 21 artifact and occupied geometry, creates a protected predecessor and runs certified doctor admission in a Windows 48 GiB Job Object or an inherited certified Linux cgroup. The driver requires 40 GiB internal capacity after a 3 GiB host availability guard. Check the command receipt for its enforced environment and measured peak. HOST_LIMIT halts new trainer launches. Archive the refusal. Only retry after an independently measured improvement gives guarded headroom of at least 40 GiB. For a refusal before any budgeted work, use a distinct attempt directory and pass `--retry-from <previous-attempt>`. After budgeted work, preserve the highest verified boundary and cumulative usage. Automatic fresh retries are refused to prevent resetting the shared resource budget.

The uninterrupted control runs to 100,032 passes under the 200,000,064-pass schedule fingerprint. Durable generation receipts are published before retention and include checksums, storage measurement and bounded per-street row, prefix and action-width measurements. Resource telemetry is journaled at one-second intervals in the command-specific telemetry file. Preserve the final pair independently. Keep the 50 GiB free disk floor and the contract's cumulative time, write and evidence limits. At an exact scale stop, project measured segment wall time and application writes to the next target with the frozen growth margin. Preserve a refusal when that target exceeds remaining budgets. For legacy receipts lacking aggregate Job I/O counters, retain raw process counters and output-size evidence. New Windows launches use the Job basic-and-I/O accounting counters.

After a completed scale attempt, independently preserve and restore the highest measured pair, then export and audit it using the same candidate executable.
 
```powershell
python scripts/verification/release_qualification.py --out <candidate> --trainer <candidate-executable> --finalize-highest
```

This does not extend the schedule. It verifies the durable boundary and exact restored state. A higher-boundary policy has its own identity and needs separate evaluation.

## Cooperative shutdown

For a resident invocation using native checkpoints, supply an absolute, initially absent stop-file path.

```powershell
rinnegan resident --config <config> --checkpoint --until-pass 100032 --stop-file <stop-path>
rinnegan resume --run <run> --additional-epochs 250 --stop-file <stop-path>
```

Create the stop file to request shutdown. The executor finishes the active epoch, publishes the durable checkpoint and reports the exact stopped boundary. Confirm the committed and durable pass counters agree, inspect the generation receipt, and remove the request file before starting a new invocation. Run certified doctor before restoring. Never calculate continuation from the requested target. Use the actual durable boundary.

## Recovery

Use independent verified copies of the final checkpoint pair. Preserve CURRENT and both native generation directories in the original protected copy. Verify a zero-work restore, replay 96,000 to 100,032, corrupt CURRENT, corrupt the newest generation, exercise the cooperative stop and corrupt both generations. Record the recovery receipt with the exact selected generation, fallback, lost-pass range and final counters. Both invalid generations must fail closed.

The predecessor contains the Phase 21 executable, model, config, final checkpoint pair, source export and Phase 22 blueprint. Reconstruct rollback in a fresh directory, run certified admission for the archived configuration, restore with zero work and export independently. Compare the source SHA-256 to the frozen archive. A copied predecessor alone establishes package integrity. Verified rollback requires executing this drill.

## Offline evaluation and release evidence

```powershell
python scripts/verification/release_offline.py --arena target/release/rinnegan-arena.exe --out target/verification/m17/offline
python scripts/verification/release_platform.py --out target/verification/m17/platform --revision <source-revision>
python scripts/verification/release_package.py --trainer target/release/rinnegan.exe --candidate <candidate> --offline <offline> --platform <platform> --bundle <bundle>
rinnegan verify --bundle <bundle>
rinnegan qualify --bundle <bundle> --review <detached-review.json>
```

Archived evaluation can proceed after a trainer refusal. The candidate must demonstrate semantic row, action order and exact f32 probability parity with the archived R1 reference before inheriting those evaluation results. The schedule fingerprint is distinct. Retain all original paired decisions and open progression studies.

A sealed bundle is immutable. Use a new directory for changed inputs and results. If a separate verifier is needed to validate previously measured candidate evidence, pass `--verifier <verification-executable>` while retaining the exact measured trainer identity. Use `--previous-attempt <refused-attempt>` to preserve historical admission evidence without crediting it to a different build. The qualification command independently assesses measured claims and enumerates blockers. A reviewer personally attests to the precise manifest digest, all accepted feasibility claims and excluded claims in a detached decision. Publish locally only if qualification reports publication eligibility. A pending candidate remains available for evidence inspection and future qualification.
