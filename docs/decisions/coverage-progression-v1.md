# Coverage progression v1

Milestone 16.5 supplements Phase 23 on P-16-fix at baseline `6b40ee4`. The [machine protocol](coverage-progression-v1.json) fixes the study design. The original [paired arena protocol](paired-arena-v1.json), its completed comparisons and promotion decisions remain authoritative. Evidence belongs under `target/verification/m16-5/`.

## Progression recovery

Select the sealed 96,000-pass parent of each qualified 100,032-pass R1, R2 and R3 policy for seeds 17, 29 and 43. The separate 9,216-pass R1 seed-17 calibration uses its own archived identity. Verify manifest, generation, fingerprint, seed, model, menu, committed pass, physical and logical digests, ancestry and archive file hashes. Verify the archive again after zero-work recovery. Bind source policy and audited standalone f32 blueprint hashes to an immutable receipt; resume verified outputs and complete group receipts.

Use the original ten study IDs, opponents, deck, strategy and bootstrap streams from Phase 23. Each admits 128 paired groups, twelve hands per group, for at most 1,280 groups and 15,360 hands. Report intervals using the original group bootstrap and independent verifier. The calibration and 4,032-pass comparisons are descriptive.

Run certified doctor configuration preflight inside the 48 GiB job before restoring. Retain the 40 GiB internal budget, 3 GiB availability guard, 50 GiB free disk floor and original category budgets. Stop further restores on HOST_LIMIT. Permit one additional preflight after measured headroom improves. Leave refused studies open. No additional training or replacement checkpoints.

## Coverage diagnostics

First reproduce the Phase 22 corpus (1,303 queries), Phase 23 independent corpus (seed 23005, 1,024 hands, 16,540 queries) and audit the saved primary focal results independently. Match distinct keys and represented seats against the frozen Phase 23 results.

Freeze 4,096 supplemental hands, four strata of 1,024. The new domain is `coverage-progression-v1`, master seed 23505. Derive a stratum seed from the first eight BLAKE3 bytes interpreted little-endian over the domain bytes, master seed as little-endian u64 and stratum ordinal as u8. Use existing deal and arena strategy streams with the stratum seed and local hand index. Preflop check/call after zero, one or two smallest legal menu raises in strata 0–2. Postflop choose check/call with probability 3/4, otherwise uniformly sample the legal menu. Stratum 3 check/calls throughout. Forced actions consume no random draw. Preserve actual achieved pot categories, terminal outcomes and every legal early termination and all-in. No outcome-dependent selection.

Replay identical visible queries sequentially against all nine qualified f32 100K policies and compatible recovered sources. Separate missing public path edges from missing decision records. Enumerate sibling buckets and verify the model assignment; validate prefix searches independently against sequential row scans. Stream per-query classifications and stratify by street, seat, variant, seed, pot category and effective SPR. Count eligible observations, distinct semantic keys, common distinct exact keys, represented seats, forced, undefined average, off-tree and errors. Reject incompatible comparisons. For eligible = exact + unseen history + unseen bucket, exact rate = exact / eligible, history rate = (exact + unseen bucket) / eligible, conditional bucket rate = exact / (exact + unseen bucket). Zero denominators are undefined. Record fallback exposure separately. Match identical keys for exact→exact, miss→exact, exact→miss and miss→miss; retain gains and losses and reconcile totals.

## Learning and statistical efficiency

Use archived R1 seed-17 f32 exports at 100,032 (96-pass epoch), 1,042,560 and 10,042,368 passes (384-pass epochs). Verify endpoint ancestry, archive and export receipts, identity and compatibility before auditing standalone blueprints. Compare distinct newly covered keys, street and position coverage, row count, artifact bytes, lookup and load cost and peak memory. Compute gain per million additional passes only for common verified lineage and unchanged schedule. Cross-schedule snapshots remain descriptive. Training-hour gains require matched end-to-end training times.

Use 256 original pilot groups. Shuffle incumbent arms in whole-group Fisher-Yates permutations with rejection-bounded SplitMix64, seed 23165, for 10,000 replicates. Report original pairing and shuffled variance, covariance and standard deviation. Quantify extreme-group influence with all observations retained. Project groups and runtime at 95% normal precision half-widths of 0.005, 0.010, 0.025, 0.05, 0.1, 0.25 and 0.5 BB/hand using measured pilot cost. Record previously qualified Ryzen worker settings and prioritize one next experiment from measured evidence.

## Qualification and claims

Process policies sequentially within 512 MiB aggregate arena memory. Report trainer admission and actual headroom deficit, reader indexes, card model, query scratch, analysis reservations, process peak working set and trainer environment peak, artifact and evidence disk use, and export, lookup, coverage analysis and arena throughput. Use durable resumable receipts.

The Phase 23 requirements remain 32 common distinct exact keys and six seats per street, strictly over 50% actual nonforced focal exact coverage on every street in both arms, and the original statistical gates. Supplemental diagnostics cannot establish actual-play coverage or statistical superiority. Preserve R1, f64 training, f32 inference and current-v1 defaults.

Acceptance requires progression_identity, guarded_resume, coverage_replay, miss_decomposition, paired_transitions and claim_boundary, deterministic corpus generation, path-index agreement, forced actions, incompatible inputs, interrupted publication, bounded memory, locked release workspace tests, strict Clippy and formatting, Python and independent statistics checks, Windows/pinned Linux/restricted CPU Docker replay parity and independent review. Resource-blocked work remains open with measured receipts; inconclusive valid measurements complete their diagnostic study.
