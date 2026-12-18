# Exact game and replay contracts

Phase 04 and 05 extend the existing sixmax-v1 rules and frozen chance identity. The reference transition model is immutable. Production genesis posts 50/100 from six 10,000-chip stacks; card chance and ranking use the accepted cards crate.

## State and actions

PublicState owns public snapshots, including street payments, price, last full raise increment, per-seat last acted price, pending responders, original and net hand contributions, behind stacks, active status, board prefix, and public history. Action legality is reported by LegalActions, a descriptor of passive choices, call transfer, minimum full raise total, stack maximum and individual reopening. It represents the full legal integer interval and a permitted short all-in.

A short increase changes price but preserves the previous full increment. An already-acted player regains individual rights when cumulative faced price increase meets that increment. Checking at zero counts as acting; a short opening wager leaves the next full increment at 100. The pending mask expresses who must respond, separately from raising rights. Only Betting has an actor. Chance reveals one street at a time; the last completed street closes into Showdown. Terminal is completed settlement.

## Trusted context

HandContext owns the complete immutable Deal and stable opaque deal reference. Bound public states validate context at reveal and showdown. An uncontested walk can settle without private cards. Authoritative public observations own only the acting player's pair, the committed board prefix and public state; private context identity and undisclosed cards are not serialized into the observation. The legacy preflop observation remains available for unbound walk fixtures.

## Contribution ledger

Original contributions and behind stacks reconcile to initial stacks. Refund unique unmatched excess once, then construct tiers from positive net contribution levels. Include folded chips in tier size but exclude folded seats from eligibility. Compare the accepted seven-card reference rank per tier, split awards and distribute odd chips clockwise after BTN. The ledger reports original/net commitments, refunds, tiers, awards, final stacks and zero-sum utilities. Terminal transitions expose only a fully checked ledger.

## Replay compatibility

Preserve the historical schema-one WalkTrace wire format and digest with a projection of the same reference engine. Complete hands use a schema-two header and explicit public action, reveal and settlement events; a transition can atomically emit an action plus settlement. Each successor snapshot has a versioned digest of the complete public state. The trusted private deal is supplied separately to the recorder/replayer; an opaque deal reference is resolved by its trusted caller. The trace never serializes private seed, future board or opponent cards. Replay regenerates each transition and detects the first event/field divergence. Only Terminal is complete.

The previous rules and experiment fingerprint identities remain applicable because the existing frozen sixmax-v1 and card/chance semantics are implemented without changing their declared conventions.
