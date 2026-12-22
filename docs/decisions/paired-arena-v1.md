# Paired arena v1

Approved Phase 23 protocol, based on a3cab63 on P-16. The immutable [study matrix](paired-arena-v1.json) specifies all study IDs, policies, sample counts, seed domains and gates. A SHA-256 receipt binds both documents before the pilot. The arena also binds the machine protocol by BLAKE3 in group receipts.

## Inputs and comparison

Use only the 20 qualified Phase 22 blueprints from the 13 archived sources, with source, manifest, model, blueprint and generation identity checked before play. Earlier checkpoint exports require compatible, verified zero-work recovery and the existing trainer admission limits. Missing input keeps its study open. The primary comparison is R3 versus R1 seed 17 at 100,032 passes, f32 current. Fixed clockwise opponents are R1-29, R1-43, R2-29, R2-43 and R1-17. This R1-heavy lineup includes the incumbent. Each copy has its own seat stream. Micro comparisons use five micro current copies.

Each independent deck group comprises six focal seat rotations and two arms with the same full shuffled deck and fixed button, stacks and posted blinds. Each arm starts from a clean state. Direct substitutions swap the two focal policies within four common opponents. Team comparisons use three versus three complementary assignments and report per-player team utilities separately. Use the authoritative public transition and payout APIs. Every hand must reconcile 60,000 chips and zero net utility. Visible queries contain the acting player's cards, public history and revealed board.

## Determinism and persistence

Separate pilot, final deck, strategy, bootstrap, probes, attacker fitting and challenge domains using the master seeds in the JSON protocol and the study ID. Deck and strategy streams are derived with versioned labels. Strategy uniforms use the top 53 bits of a BLAKE3-derived value indexed by study, group, rotation, acting seat and nonforced decision ordinal. Both arms share the draw. Select the first canonical action whose cumulative probability exceeds the uniform, with rounding residue assigned to the final action. Forced actions consume no draw.

Persist complete checksummed groups atomically, keyed by manifest and group ID. Sort by ID for reduction. Reject duplicates, incomplete records, digest failures and inconsistent seat rotations. Resume at the first uncommitted group. Replay fixtures, failures and the first group of each comparison. Preserve full compact action transcript digests for every hand.

## Statistics and gates

Pilot 256 groups, excluded from final scoring. Admit N = min(8192, max(1024, ceil((1.96 s / 0.010)^2))) before opening held-out results, where s is the pilot sample standard deviation in BB/hand. Record the requested and admitted sizes, precision projection, memory, disk and elapsed projection before evaluation. The primary cap is 98,304 hands. Secondary comparisons use 512 groups each and diagnostics 128 each. No outcome-based stopping.

Subtract incumbent from candidate net chips for each paired position. Keep integer sums through group reduction. Divide each group sum by 600 chips to obtain BB/hand. Report arm means, paired mean, per-position contributions, sample SD, SE, BB/100 and mBB/hand. Resample N whole groups 10,000 times with deterministic rejection-based bounded indices and linear interpolation at (B − 1)p. The primary lower 95% bound must be strictly above +5 mBB/hand. An upper bound below +5 rules out the practical margin. A loss requires the upper bound below zero. Compression lower bound must be strictly above −5 mBB/hand, with resource benefit and support review. Secondary and diagnostic comparisons are descriptive. Uncertainty is conditional on the frozen policies and opponents.

## Coverage and diagnostics

Reuse the frozen 1,303 observations. Add 1,024 independent diagnostic hands using seed 23005, and shadow both policies on actual focal observations without draws. Record exact, unseen history, unseen bucket, undefined average, forced, off-tree and incompatible counts by arm, seat, street, preflop pot category and effective stack-to-pot ratio. Pot categories are unopened, limped, single-raised and multi-raised. SPR bands use boundaries 1, 3, 6, 12. Count distinct matched full semantic keys and seats separately from attempts. Exact/(exact + unseen history + unseen bucket) is undefined when the denominator is zero. Undefined averages also contribute to fallback exposure. Learned strength requires 32 distinct matched exact keys and six seats per street plus strictly greater than 50% actual nonforced focal exact coverage per street in each arm. Include every fallback in deployed utility.

Freeze legal probes for premium opens, weak early-position offsuit, blind defense, squeeze, limped pots, heads-up and five-way flops, nut draws, paired boards, dominated rivers and short all-ins. Save action distributions, total variation, support, bucket and coverage. Evaluate homogeneous, uniform, passive, position-aware, direct, team and earlier-checkpoint diagnostics. Compare latest earlier checkpoints per variant and seed when available and the calibration horizon separately. For the restricted attacker, allocate 2,048 fitting hands deterministically across position and the passive, uniform and aggressive rules, select highest mean utility per position with ties in that order, freeze before challenge on independent deals. Keep attacker results separate.

## Admission

Run one group at a time under the 512 MiB aggregate working-memory budget, with the 50 GiB free disk floor and restricted Docker 2 GiB ceiling. Share immutable indexes and card models. Stop at complete group boundaries on admission failure, recording resumable evidence. Report measured peak working set, retained reader and model bytes, scratch, bootstrap memory, disk, elapsed time and throughput. Preserve existing training and inference defaults. A valid inconclusive interval completes its measurement; any missing input or required evidence stays open.
