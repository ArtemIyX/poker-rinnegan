# Tiny-game reference contracts v1

Milestone 04 adds a standalone Rust reference crate, `rinnegan-cfr`. The conventions below bind the exact and sampled checks. Changes to a rule, profile, stream domain, action order or tolerance require an explicit revision and regenerated fixture evidence. The six-seat game and its replay identities are independent of these fixtures.

## Games

| Fixture | Rules |
|---|---|
| Kuhn | Two seats, distinct J/Q/K private cards, one chip ante each. Seat 0 opens, with at most one one-chip bet. Fold loses the folding seat's ante. Checked showdown transfers one chip and called showdown transfers two. |
| Leduc | Two physical copies of each J/Q/K rank. One private card per seat, one latent public card from the four remaining physical copies. One-chip antes. Seat 0 opens both rounds. Each round permits an opening bet and up to two raises, with bet size two on round one and four on round two. A call or check-check ends the round. Fold settles immediately. The public rank is visible only in round two. A pair with the public card beats a high-card hand, higher private rank wins otherwise, and ties split the pot equally. |
| Three-seat ante | J/Q/K dealt without replacement, one-chip antes, seat 0 opens clockwise. Players check or bet one chip until the first bet. Both other seats then respond clockwise, including previous checkers. They call or fold. Raises are unavailable. All checks or completed responses lead to settlement. Highest live rank wins. |

Kuhn and three-seat each enumerate six equiprobable ordered private deals. Leduc enumerates 120 equiprobable ordered realizations consisting of two distinct physical private copy IDs and a third distinct latent public copy ID. These correspond to 30 ordered private deals and four remaining public choices per private deal, preserving physical rank multiplicities when observations alias by rank. Enumerate physical IDs in lexicographic order, with Leduc cards `0,1` = J, `2,3` = Q, and `4,5` = K. The ordered three-seat deal assigns the sole remaining private rank to seat 2. Two-seat realizations leave the third private-rank slot unused. Kuhn's unused physical copy slot uses `u8::MAX`.

The terminal value of each seat is its winnings less its complete contribution, in chips. Utilities conserve the total pot and unused seat slots equal zero. Fixtures use finite `f64` utilities and exact, bounded integer chip counts.

## Observation keys and action order

The acting seat's information-set key consists of its seat index, its visible private rank, the revealed public rank if any, and the complete ordered public action history. Rank order is J, Q, K. Keys sort lexicographically by seat, private rank, optional public rank (absent first), then action history with enum order Check, Bet, Call, Fold, Raise. No opponent card, hidden board, physical copy ID, or seed appears in a key.

The fixed legal action order is:

- No open bet, `[Check, Bet]`.
- Facing a bet without raising, `[Fold, Call]`.
- Facing a bet and within the Leduc raise cap, `[Fold, Call, Raise]`.

Kuhn has 12 information sets and 24 valid action entries. A fixture history tree holds the full hidden chance realization and child nodes. A decision identifies its canonical shared information-set row and its next nodes in legal action order. Rows with a shared key require identical legal actions and an identical sequence of the acting player's own preceding information sets/actions. The ordered graph is validated once before algorithms operate on it. Child nodes precede their parents and all rows and nodes are reachable. Public/custom graph construction rejects inconsistent visibility and public action histories. Validation is bounded to 32 actions and one million unfolded history visits for these tiny games.

## Literal strategy fixtures

The vectors below are probabilities of bet or call in J/Q/K order. The other legal action receives the complement.

| Kuhn decision | Analytic equilibrium | Frozen sampled profile |
|---|---|---|
| Seat 0 bets first | [1/3, 0, 1] | [0, 0.47, 1] |
| Seat 0 calls after check-bet | [0, 2/3, 1] | [0.2, 0.7, 0.9] |
| Seat 1 bets after check | [1/3, 0, 1] | [0.15, 0.6, 1] |
| Seat 1 calls an opening bet | [0, 1/3, 1] | [0, 0.3, 0.85] |

For the three-seat game, every seat uses bet probabilities [0.1, 0.4, 0.9] before a bet and call probabilities [0, 0.5, 1] when facing a bet. The exact convergence and external-sampling expectation tests use independently specified profiles. Leduc acceptance verifies its rules, observations, payouts and generic exact-oracle compatibility.

## Updates and average strategy

Each exact iteration freezes its entire profile, visits every action, and accumulates the target's regret with chance reach times the product of all other seats' reach probabilities times action advantage. Apply all seats' deltas together after successful validation. Preserve negative cumulative regret and use uniform regret matching when no cumulative regret is positive.

Update exact average strategy once per information set per iteration with own reach times the frozen strategy. A zero denominator marks a row undefined; uniform evaluation fallback is explicit. Information-set best response chooses one action only after aggregating hidden histories weighted by chance and opponents' reach. In two-seat zero-sum games exploitability is half NashConv. Report three-seat gains separately.

External sampling samples the complete latent chance deal once for the target's entire pass. All traverser actions remain enumerated even if their policy probability is zero. At each opponent node, choose one action using its frozen row. Accumulate conditional action advantage directly; sampling accounts for opponent/chance reach already. The scripted source enumerates complete conditional draw sequences including sibling branches. Exhaustive enumeration is a verification operation with a fixed 262,144-unit graph, row/action and prefix work budget. Exceeding the budget returns an error without partial expectations or traces. The expected-delta comparison includes zero for every unvisited legal entry. The full-tree and sampled weighting implementations remain separate.

R0 rotates traversers by pass ID modulo seat count, starting with seat 0. Freeze one profile, traverse, validate and commit only after the whole pass succeeds. R0 stores sampled utility, deltas and replay data. Exact average-strategy accounting belongs to Phase 06.

## Streams and numerical validation

Use the existing cards crate's distinct `StreamDomain::Deal` and `StreamDomain::Opponent` streams, separately derived from seed and pass ID. Uniform physical deal selection uses the unbiased bounded draw. Traversal uses a fixed legal action order and a separate opponent draw for every visited opponent node (including deterministic policies). The live policy sampler converts the top 53 bits of the stream's next `u64` to a half-open `[0,1)` variate and selects positive-mass actions in canonical row order. Any final rounding fallback is limited to the last positive-mass action when the normalization error falls within tolerance.

Validate finite individual probabilities in `[0,1]`, row sum within 1e-12 of one, exact ordered key/action domain, and finite regret/average updates before state changes. Probability-zero opponent actions are never selected. Compare discrete identities, action orders and draws exactly across platforms. Compare floating-point values under declared tolerances.

| Acceptance | Tolerance |
|---|---|
| Probability row and chance mass | absolute error ≤ 1e-12 |
| Analytic Kuhn value and independent pure best-response gains | absolute error ≤ 1e-12 |
| Kuhn own-reach-weighted average exploitability at iteration 100,000 | < 0.01 chip per hand |
| Kuhn and three-seat frozen expected regret vs. exact | maximum absolute error ≤ 1e-10 |

Archive compact per-iteration traces and convergence checkpoints at 10, 100, 1,000, 10,000 and 100,000 iterations. Include sampled branch masses, complete action comparisons and seeded pass replays with first divergence diagnostics. Gate native Windows and Linux test evidence; retain the existing CPU Docker CLI regressions.
