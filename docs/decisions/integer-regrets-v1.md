# Integer regrets v1

Phase 19 numerical and qualification contract. Frozen against the accepted
f64 baseline `3e67fdc` before examining held-out outcomes. The repository
default remains f64.

## Configuration and representation

Opt in with the following training fields.

```toml
[training]
regret = "i32"
units_per_chip = 16
rounding = "ties-even"
quantizer = "epoch-sum-v1"
```

All three quantization fields are required for i32 and forbidden for f64.
Supported scales are 1, 4, 16, 64 and 256 units/chip. Scale 256 is a
range-stress fixture. R1 supports integer regrets only at 96 or 384 passes
per epoch with six-pass logical chunks. Scale is immutable for a learning
identity. Existing f64 identities and serialized configs retain their
original representation. A diagnostic fork supplies `diagnostic_source`
as the lowercase 64-digit hexadecimal verified source manifest digest.
The source is bound to the diagnostic learning and experiment identities.
Conversion is restricted to a newly rooted run and records its initial
drift separately from independently trained drift.

A signed i32 regret stores one unit per 1/S chip. Segment encoding uses
four signed little-endian bytes per value, with explicit format, scale,
width, signedness, rounding, quantizer and reduction metadata.
Integer experiment fingerprint schema 5 and learning domain
`rinnegan-learning-r1-i32` v1 bind the numerical contract.
Use raw stored units for integer logical digests. Cross-format analyses
decode to chips. The original f64 checkpoint contract and digests remain
valid.

Terminal chip utilities remain exact. Strategy probabilities, sampled
utilities, advantages, contributions and reductions remain f64. The
current-v1 inference export remains f32 and records numeric provenance.
Policy averaging, pruning, clipping, discounting, automatic rescaling
and residual accumulators are excluded.

## Checked arithmetic

Group repeated contributions by exact semantic key and ordered action,
preserving the canonical visit order. Reduce them using the existing
adjacent-pair-v1 tree in f64. Quantize once, after reduction.

```text
delta = adjacent_pair_tree(contributions)
scaled = delta * S
increment = round_ties_even(scaled)
require finite(delta, scaled, increment)
lower = i64(MIN) - i64(old)
upper = i64(MAX) - i64(old)
require f64(lower) <= increment <= f64(upper)
result = checked_i32(checked_i64(old + checked_i64(increment)))
```

The bounds are exact binary64 integers, so validation precedes the cast.
A widened increment can fit even when its magnitude exceeds i32, provided
opposite-sign prior units keep the sum within the signed range. Positive
and negative halfway ties round to the nearest even integer. The prior
balance is never rounded again. New rows start at zero and persist even
when nonzero contributions quantize to zero.

Stage all final values and required index, prefix and layout reservations
before publication. Numeric refusal discards the entire failed epoch,
preserving committed rows, counters, cursors and durable recovery.
The refusal identifies the semantic key, action, scale, prior units,
aggregate binary64 bits, rounded increment bits and attempted generation.
Return native exit 5. Checkpoint the preceding generation if necessary
and preserve the prior recovery pointer if publication fails.

Regret matching sums integer positive parts with checked widened
arithmetic and divides in f64. A shared scale cancels. Zero positive sum
uses the existing uniform fallback. Preserve order and half-open sampling.

## Range and quantization bounds

A terminal utility lies between -10,000 and +50,000 chips. Each action
advantage is bounded by 60,000 chips in magnitude. For m contributions
the conservative aggregate bound is 60,000 × m chips. Measure actual
multiplicity. The following limits illustrate the range at 384 contributions.

| Units/chip | Maximum rounding error in chips | Positive stored capacity in chips | Conservative increment in units |
|---:|---:|---:|---:|
| 1 | 0.5 | 2,147,483,647 | 23,040,000 |
| 4 | 0.125 | 536,870,911.75 | 92,160,000 |
| 16 | 0.03125 | 134,217,727.9375 | 368,640,000 |
| 64 | 0.0078125 | 33,554,431.984375 | 1,474,560,000 |
| 256 | 0.001953125 | 8,388,607.99609375 | 5,898,240,000 |

All scales are powers of two, so scaling ordinary in-range binary64
values is exact. Against an exact dyadic sum of the same reduced epoch
aggregates, an initially exact balance accumulates at most 1/(2S) chips
of quantization error per applied aggregate. The f64 cumulative addition
can itself round, so bound its error separately for comparisons. This
common-delta bound applies only while both states receive identical
aggregates and no numeric refusal occurs.

Measure extrema, signed headroom, multiplicity, maximum increment and
counts at 50%, 75%, 90% and 95% of the corresponding signed range by
street. Inspect the identified keys before admitting later horizons.

## Frozen protocol and quality gates

Use the accepted seed-17 card artifact for certified local12 training.
Calibration training seed is 17. Held-out training seeds are 29, 43 and
71. Keep schedules distinct and pair independent from-empty runs at
100,032, 1,000,032 and 10,000,032 passes. Calibrate at 9,600 local12 passes
on a common trace and 100,032 independent passes before held-out testing.
Run micro arithmetic controls at 96, 192 and 288 passes.

Use fixed independent probe seed 19100017 for calibration and 19100029,
19100043 and 19100071 for held-out training seeds respectively. For utility
evaluation use seeds 19200029, 19200043 and 19200071 respectively, 20,000
independent duplicate-deal blocks per held-out seed, six balanced focal
seat rotations per block, shared decks and deterministic seat-specific
action draws. Pair each focal arm against the same immutable five-opponent
10M f64 lineup. Construct the paired 95% confidence interval from 10,000
hierarchical bootstrap replicates, seed 19300000. Resample complete blocks
within training seeds and preserve seed grouping. Validate legal play,
chip conservation and coverage.

Assess common-delta quantization, fixed-policy sampling, independent
learning feedback and paired utility separately. Compare expanded
semantic keys and ordered action lists. Report equal-row and
reference-visit-weighted scores, signed bias, absolute tails, support,
uniform fallback, TV, action-probability error, sampled action divergence,
coverage and utility. Report count, mean, p50, p95, p99 and maximum by
street, action width and visit-frequency group (1, 2–7, 8–31 and at least 32 reference focal visits per key). Use full-precision
probabilities. The independently generated probe corpus includes legal
unseen-row fallback, with separate unseen-history and unseen-bucket
counts. Forced decisions are excluded. Freeze weights from the f64
reference.

A street is adequately sampled when it has at least 1,000 distinct
matched nonforced rows and 10,000 reference visits.

| Gate | Frozen criterion |
|---|---|
| Safety | Zero unintended overflow, saturation, wrapping, clipping or nonfinite commits. No refusal in the intended workload. Deliberate failure fixtures refuse atomically. |
| Reproducibility | Exact f64 controls and exact i32 scheduler, restart, retry and platform parity within each format. |
| Common trace | Integral equality at scale one and independently verified fractional cumulative quantization-error bounds. |
| Policy quality | Reference-visit-weighted mean TV ≤ 0.005 and p99 TV ≤ 0.05 on adequately sampled streets. Review support and coverage shifts against ordinary seed variation. Sparse streets remain open. |
| Utility | Paired 95% lower confidence bound exceeds -5 mbb/hand. |
| Resources | Exactly 50% allocated regret payload saving at equal slots, fully charged memory and capacity forecasts. |
| Performance | Investigate repeatable median slowdown above 5%. |

Retain 40 GiB internal, 48 GiB enforced environment, 3 GiB availability
guard, 50 GiB free disk floor and 20% growth margin. Keep W2, 1 MiB per
worker cache and original 250-epoch cadence for mature timed comparisons.
Separate conversion cost, initial conversion drift and independent
learning drift. Measure equal-slot and equal-byte scenarios with all
other resource categories accounted for. Run production workloads
sequentially and keep diagnostic collection disabled during timing.

Prefer the smallest scale clearing relevant gates with adequate signed
headroom. Report rejected, suitable for bounded experiments, or
recommended for a specified workload. Keep inconclusive or unmeasured
gates visible. Default-format promotion requires a separate explicit
decision.
