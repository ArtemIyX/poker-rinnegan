# Release qualification v1 (Phase 24)

The machine contract `release-qualification-v1.json` freezes P-17 at baseline `45fff64`. Its adjacent SHA-256 receipt binds the approved inputs before qualification starts.

## Training and resource gates

Local12, seed 17, sixmax-v1, M-small-v1, R1, f64 regrets, f32 inference and current-v1 use W0, sixteen workers, six-pass chunks, 96-pass epochs and checkpoints every 250 epochs. The certified occupied geometry and model component hashes come from the Phase 21 seed-17 R1 archive.

The schedule ceiling is 200,000,064 passes. The uninterrupted control stops at 100,032 passes, with durable receipts at 24,000, 48,000, 72,000, 96,000 and 100,032. Record the new schedule fingerprint independently of the archived schedule. Later stops require successful recovery, segments of at most 250 epochs, measured capacity forecasts with 20% margin and budget reserved for recovery/export.

Certified doctor admission in the enforced 48 GiB environment is mandatory before training and restoration. Internal capacity is 40 GiB, host availability guard 3 GiB and disk floor 50 GiB. Training, recovery and export share four hours and 150 GiB application writes. Evidence and staging have 200 GiB additional allowance. Preserve the refusal and suspend trainer launches on HOST_LIMIT until measured conditions improve.

## Recovery and evaluation

Retain immutable generation receipts before rotation, preserve the final pair independently and drill on independent copies. Zero-work restore, deterministic continuation, corrupt CURRENT, corrupt newest generation, cooperative shutdown and both-invalid failure must establish exact recovered boundaries and lost work. A separately protected Phase 21 predecessor must reproduce rollback from a fresh directory.

Audit candidate f32 blueprints before and after restoration. Compare every semantic row, ordered action and raw probability bit against the archived 100K R1 policy before inheriting evaluation. Validate archived group checksums with Rust and independently recompute the primary 8,192 groups in Python. Preserve all 20 Phase 23 completed comparisons, ten open progression studies and promotion decisions. Archived evaluation proceeds independently of host admission.

## Claims and publication

Manifest identities bind the executable, configuration, model, schedule, generation, artifacts and measured evidence. Missing, stale, forged, duplicated, cross-run or escaping evidence blocks its dependent claim. Feasibility claims require actual measured gates. The 100K control and higher scale claims remain pending when their run is resource-blocked. Playing strength and larger-scale extrapolation are unsupported. Phase 23 postflop coverage and progression limitations remain open.

Publication requires an immutable candidate, protected predecessor, clean-directory verification and an independent reviewer personally attesting to the manifest digest, accepted claims and exclusions. Windows, pinned Linux and restricted CPU Docker fixture evidence is distinguished from full local12 training.
