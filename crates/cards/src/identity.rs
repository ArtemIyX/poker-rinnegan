use serde::Serialize;

/// Frozen physical card and chance algorithms included in experiment identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ChanceIdentity {
    pub generator: &'static str,
    pub seed_derivation: &'static str,
    pub card_encoding: &'static str,
    pub shuffle: &'static str,
    pub bounded_sampler: &'static str,
    pub deal_order: &'static str,
}

pub const CHANCE_IDENTITY: ChanceIdentity = ChanceIdentity {
    generator: "rand_chacha-0.9.0/chacha12-rand_core-0.9.3-u64-le",
    seed_derivation: "rinnegan-stream-v1/blake3-u64le-u64le-u32le-label",
    card_encoding: "card-v1/rank-deuce-to-ace-suit-cdhs",
    shuffle: "fisher-yates-descending-v1",
    bounded_sampler: "u64-rejection-low-threshold-v1",
    deal_order: "sixmax-sb-first-two-rounds-board-no-burn-v1",
};
