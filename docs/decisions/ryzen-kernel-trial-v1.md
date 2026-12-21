# Ryzen F4 kernel selection and frozen trial

F1 release runtime 3ddd96b completed four native W2 profiles from the 10M archive. All four ended with digest `2cffdc365344fc0229da02488f1672ee14277af1abe46cceb672ad155005c899` at pass 10,003,968. Profile receipts are in `target/verification/m125-ryzen-profile-attempt2`.

| W2 workers | Feature share of summed chunk elapsed | Nearest-center share | Lookup share |
|---:|---:|---:|---:|
| 1 | 73.81% | 0.094% | 2.85% |
| 8 | 74.26% | 0.084% | 2.15% |
| 16 | 73.33% | 0.088% | 2.05% |
| 32 | 69.85% | 0.087% | 2.14% |

The center scan has a worker-time Amdahl ceiling under 0.1%. Feature evaluation is the larger observed cost, although the feature share is an upper bound on gains from a single subkernel. Opponent hands on a shared board are independent. The experiment selects their rank-occurrence mask update and scalar classification, with one holding per lane, preserving draw order, exact rank and equity counts, and original f64 feature accumulation.

Candidate paths are opt-in and leave scalar direct evaluation as the default. Prepare common board masks once, batch up to 16 holdings in fixed stack arrays, initialize unused tail lanes with valid holdings and ignore padded ranks. Compare compiler-vectorized portable masks, AVX2 eight lanes twice, and AVX-512 sixteen lanes. Select a checked backend function pointer once per process; no forced backend can issue instructions before checking CPU and OS support. Artifact format and learning contracts retain their original identities.

Benchmark the same deterministic captured corpus keys with actual model seed and identical feature draws for all paths. Measure feature wall nanos including preparation, RNG, packing, validation, dispatch and scalar classification. Three interleaved repetitions in forward/reverse/forward order. Require exact feature-bit digest. Record release assembly and PMU availability separately. At 10M measure unpinned clean W2 16 and 32 workers with original 1 MiB per-worker cache, 10 warmup and 100 timed epochs per baseline and each supported kernel. Check exact final learning state and separately use 384-pass diagnostic checkpoint interruption, retry, zero-work restore and policy-byte parity. Carry only candidates satisfying the parent matrix preliminary gate into combined trials.

The F2/F3 screen, before those timings, uses the frozen 3% margin to prefer the portable kernel when its throughput is within 3% of the fastest screened kernel. Distinct best speed and memory candidates are retained if each meets its own preliminary gate. Recheck each selected configuration with one change removed at 10M, before paired confirmation. Use the same 3% margin to favor the smaller worker count in confirmed restart and sustained recommendations. Exact parity, process peak and resource ceilings remain mandatory.

Supplemental F1 uses a separate build with the `worker-software-profile` compile-time feature and `RINNEGAN_WORKER_PROFILE=1`. Profile 1/8/16/32 unpinned W2 workers on the same 10M archive for ten epochs. Require the exact F1 endpoint and match each component receipt to its chunk ID and actual worker. Split showdown settlement and terminal accounting, delta emission excluding the independently measured second regret lookup, and chunk conversion. Collect explicit capacity-growth requests and returned capacity bytes from path, action values/tokens, delta rows, chunk prefixes and chunk visits. These are tracked requests and capacity changes, with full heap allocation traffic unavailable after the ETW permission refusal. Use no supplemental binary for clean throughput timing or A–E qualification.
