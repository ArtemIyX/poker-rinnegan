# Runtime inference v1

Approved Milestone 18.6 starts at `256b231` on `P-18-runtime`. The [machine protocol](runtime-inference-v1.json) fixes the study settings before timing. The previous [Milestone 18.5 results](../verification/milestone-18.5.md) are historical context. Fresh matched legacy and Relative16 controls from the candidate revision determine recommendation eligibility.

## Resource envelope and identity

Measure one reader process at a time under a 448 MiB Job Object with a 64 MiB orchestration reserve. Stop before cumulative elapsed time exceeds two hours, new evidence or application writes exceed 10 GiB, or free disk falls below 50 GiB. Keep interruption evidence and charge it against the original deadline and resource ledger. Persist command request, result, measurement and SHA-256 inventories before progressing. Authenticate prior completed records on recovery. Bind source, executable, protocol, input and hardware identities before timing; verify immutable release and research inputs again at completion. No trainer launches.

## Screening

Use previous micro and matched 100K f32/u8 inputs, then 1M and 10M snapshots. Screen the six block sizes at 16 MiB with other settings fixed; vary cache strategy, per-reader total budget and cursor isolation separately before selecting combinations. Retain the old 256-row control. Evaluate resident with compact index and no cache; evaluate mapping only with enforceable immutable backing, explicitly record refusals. Select at most two disk, one resident and one mapped finalist by original random/concurrent geometric mean among admitted exact candidates. Freeze this selection before any held-out timing.

## Workloads and exactness

Reproduce the original 10,000 row traces using SplitMix64 and original lane seeds. The independent 100,000-request uniform trace uses seed 186001, and the 80/20 hot/random trace uses seed 186002 and the first 64 rows. Match total request counts at each worker count. Use the complete frozen 87,038-observation corpus (38,885 exact results), Phase 25 batches from seeds 25001/25002, and ordered scalar comparisons for legal private-card batches. Measure production distributions separately from diagnostics. Compare ordered results, full canonical row stream, binary probability bits, classifications and top-32 ranking. Establish exactness before performance claims.

## Decision procedure

Run three interleaved pairs alternating control/candidate order. Extend to five then seven if any gate is straddled or paired throughput or p95 ratio max/min exceeds 1.10. Remaining noisy results are inconclusive. Use median paired ratios, index reduction ≥85%, random and concurrent throughput ≥95%, both full-query throughputs ≥100%, p95 ≤110% and zero integrity mismatches. Rank generally qualified options by geometric mean of the four primary throughput ratios, favor lower p95 then lower retained memory when within 3%. Select the fewest workers within 3% of best sustained throughput. Report the lowest-memory qualified disk backend separately. Preserve prior faster workload-specific recommendations.

Capture actual retained payload, index, cache, stack, scratch and model bytes separately, startup, clean timing distributions, resource peak, CPU and instrumented cost profile, including read amplification and lock/cache behavior. Verify processor topology before affinity comparisons. SIMD only if probability decode accounts for at least 10% of full-query CPU and exact parity is demonstrated. Mark missing observations and unsupported backends explicitly.

## Verification

Run the eight named scenarios, native and pinned Linux locked workspace tests, strict Clippy and formatting, arena dependency isolation, bidirectional f32/u8 interchange, restricted CPU Docker replay and independent Python checks. Reverify release, predecessor and research inputs after testing. Record raw evidence under `target/verification/m18-6/<study-id>/`, measured verdicts and artifact identities. The legacy runtime remains the general default; hand off qualified options to Milestone 19.
