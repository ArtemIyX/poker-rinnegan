# Card and chance contract v1

The deterministic chance contract is frozen for Phase 02. The workspace pins rand_chacha 0.9.0 and rand_core 0.9.3 exactly. Each stream uses ChaCha12Rng seeded with 32 bytes produced by BLAKE3. Stream seed derivation concatenates the following byte fields in order.

| Field | Encoding |
|---|---|
| Domain tag | ASCII `rinnegan-stream-v1\0` including trailing zero |
| Master seed | unsigned 64-bit little endian |
| Absolute pass ID | unsigned 64-bit little endian |
| Label length | unsigned 32-bit little endian |
| Label | ASCII `DEAL`, `OPPONENT`, `PRUNE`, or `ARENA` |

Read generator bytes in consecutive groups of eight using `fill_bytes`; interpret each group as an unsigned little-endian 64-bit word. Each stream has its own cursor. Future `AVERAGING` and `ABSTRACTION` labels are reserved for later consumers.

For a nonzero bound `b`, compute `b.wrapping_neg() % b`, reject words below that threshold, and take the remainder of an accepted word modulo `b`. Shuffle IDs 0 through 51 with descending Fisher–Yates for i = 51 through 1, drawing a uniform index j from 0 through i inclusive.

Encode rank from deuce through ace as 0 through 12, suits C/D/H/S as 0 through 3, physical card ID as four times rank plus suit. Deal two rounds in SB, BB, UTG, HJ, CO, BTN order; the next five IDs form the runout, without burn cards. Canonical deal bytes use seat order BTN, SB, BB, UTG, HJ, CO, two hole IDs per seat, followed by five ordered board IDs.

The public `CHANCE_IDENTITY` constant is the sole source of versioned identifiers for the resolved experiment manifest. A semantic change to any algorithm or byte convention requires a new version and experimental fingerprint. Prior golden vectors remain historical evidence.

