# Abstraction v1

The abstraction crate depends on cards and the exact game. Its menu identity qualifies action ordinals. Actor, public state and action history remain separate from this identity, and future bucket artifacts have their own identity.

## Action menus

`M-small-v1` and `M-wide-v1` implement the fixed Milestone 5 stage table. At preflop stages 0, 1, 2, and 3 or later, the small menu has fixed 250 total, pot, none, and none. The wide menu has fixed 250 and 300 total, three quarters and pot, pot, and none. At flop, turn, and river stages 0, 1, and 2 or later, the small menu has half pot, pot, and none. The wide menu has half pot and pot, pot, and none.

Stages count every voluntary price increase on the street from public history. Short all-ins consume a stage. Blinds are represented in genesis payments and never consume a stage. Checks, calls and folds leave the stage unchanged, and the next street resets it. Isolated round fixtures support explicit stages.

Pot-relative candidates use reduced positive integer fractions and checked `u64` intermediates. For pot `P`, paid `C`, price `B`, and fraction `a/b`, the call is `B - C`, the rounded increment is `floor((2 * a * (P + B - C) + b) / (2 * b))`, and the target is `B + increment`. Exact `Chips` stores a `u64` value, so there is no narrower conversion. Any underflow or overflow aborts generation. Fixed opens specify total payment on the street.

Each decision emits legal passive actions in Fold, Check, Call order, then ascending unique legal `RaiseTo` totals. Nominal candidates below the full minimum or above the maximum are rejected, with below-minimum rejection taking precedence if both apply. The legal maximum is inserted separately, including a short jam, but never when exact legality excludes raising. Candidate totals, bounds rejections, duplicates and forced-node status are exposed for evidence. The upper widths are four and five actions. Every emitted action is checked against the exact legal descriptor. Empty menus are errors, and a one-action menu is marked forced. Under current exact six-seat betting invariants, a matched sole actionable seat is skipped, a responding seat can fold and call, and a matched pending seat with another actionable opponent can check and raise. Forced normalization and ordinal resolution are therefore exercised with an isolated descriptor, while valid decision fixtures have zero forced nodes.

### Menu fingerprints

The canonical bytes consist of these fields in order.

| Field | Bytes |
|---|---|
| Domain | ASCII `rinnegan-action-menu` followed by NUL |
| Encoding version | `01` |
| Menu name | Exact ASCII name followed by NUL |
| Stage policy | `01`: voluntary increases including shorts, per-street reset, blinds excluded |
| Cap policy | `01`: ordinary row lengths determine cap, reuse the final empty row |
| Jam and bounds policy | `01`: exact descriptor, full ordinary bounds, independent legal max |
| Rounding policy | `01`: positive reduced rational, checked integer half up after call |
| Order policy | `01`: Fold, Check, Call, ascending unique raises |
| Candidate rows | Seven rows, each prefixed by its one-byte candidate count. |

The row order is preflop stages 0, 1, 2, 3+, then all postflop streets stages 0, 1, 2+. Each candidate is either tag `00` and an eight-byte little-endian fixed total or tag `01` and two eight-byte little-endian reduced numerator and denominator values. No enum layout, platform-dependent integer encoding or floating point participates. A new interpretation must use a version or policy tag change, and a changed named menu definition must have a new name. Unknown names fail validation. Equivalent fraction inputs reduce to the same bytes. Hash these bytes with unkeyed BLAKE3, presented as lowercase hexadecimal.

| Menu | Digest |
|---|---|
| M-small-v1 | `b39c8db4ccf6f4bbd42a30a4d178a4709f206137d7814aed825918200ac811d1` |
| M-wide-v1 | `b7a1be8f1fa066d93559e8145bffc62b55961540e502471e7110c114e6e25320` |

Resolve an ordinal only after its expected menu identity matches the generated menu. Mismatch errors include the expected and actual digest and reconstructed actions. Ordered public history is replayed to reconstruct the specific decision. Menu names remain selected by the current `micro` and `local12` profiles. CLI fingerprint schema 3 intentionally changes the experiment fingerprint to bind the menu definition as well as its name. It appends the length-prefixed lowercase 64-character menu digest to the schema-2 canonical fields and changes the fingerprint schema from 2 to 3. Existing exact replay schemas and chip totals retain their own identity.

## Card identity v1

The preflop matrix uses ranks from deuce (0) through ace (12).
For unequal ranks, suited hands occupy the lower triangle (high row, low
column), and offsuit hands occupy the upper triangle (low row, high
column). Pairs occupy the diagonal. The class ID is `13 * row + column`.
It is independent of hole card order. Examples: 22 = 0, AKs = 167,
AKo = 155, AA = 168. The class population is 13 pairs of six
combinations, 78 suited classes of four and 78 offsuit classes of twelve.

`CardInput` owns the acting player's two cards and board prefix; its
constructor requires the legal length 0, 3, 4 or 5 for the specified street
and unique physical cards across the pair and board. The game observation
boundary validates the actor and bound deal before this copy. The card
encoder receives only the validated visible cards. Players, deal identity,
stacks, actions, previous bucket IDs and unrevealed cards stay outside it.

The encoding uses a version byte of 1 followed by groups in this order:
hole, flop, turn, river. Each group has a one-byte count followed by that
many card IDs. Absent groups have a zero count. IDs are `4 * rank + suit`
with suit indices 0 through 3. Apply each of the 24 suit permutations
globally and sort hole and flop independently by renamed ID. Keep the
singleton turn and river in reveal order. The lexicographically least
candidate is the canonical byte sequence. Key lengths are 7, 10, 11 and
12 bytes for preflop, flop, turn and river.

Literal vectors for the visible fixture hole [47, 49], board prefix of
[0, 1, 6, 18, 35]:

| Street | Canonical bytes (decimal) |
| --- | --- |
| Preflop | `[1,2,44,49,0,0,0]` |
| Flop | `[1,2,44,49,3,1,2,7,0,0]` |
| Turn | `[1,2,44,49,3,1,2,7,1,19,0]` |
| River | `[1,2,44,49,3,1,2,7,1,19,1,32]` |

Card encoding has its own version, independent of menu identity and future
bucket artifact identity. Changes to group order, lengths, card ID mapping,
suit semantics or class matrix semantics require a new version. Future
card-feature or bucket caches must pair the canonical observation with
their model/artifact identity. A card key alone cannot identify a decision;
actor and exact public betting history belong to the separate decision
context.

