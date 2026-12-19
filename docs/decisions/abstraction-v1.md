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
