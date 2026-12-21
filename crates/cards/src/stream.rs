use std::num::NonZeroU64;

use rand_chacha::ChaCha12Rng;
use rand_core::{RngCore, SeedableRng};

/// Independent domains for chance, opponent sampling, pruning, and arena work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamDomain {
    Deal,
    Opponent,
    Prune,
    Arena,
}

impl StreamDomain {
    fn label(self) -> &'static [u8] {
        match self {
            Self::Deal => b"DEAL",
            Self::Opponent => b"OPPONENT",
            Self::Prune => b"PRUNE",
            Self::Arena => b"ARENA",
        }
    }
}

/// A reproducible cursor owned by one seed, absolute pass ID, and domain.
pub struct Stream {
    rng: ChaCha12Rng,
}

impl Stream {
    pub fn new(seed: u64, pass: u64, domain: StreamDomain) -> Self {
        Self {
            rng: ChaCha12Rng::from_seed(derive_seed(seed, pass, domain)),
        }
    }

    /// Independent, versioned stream for one target seat/class preflop walk.
    /// No averaging draw advances an existing training stream.
    pub fn preflop_average(seed: u64, boundary: u64, seat: u8, class: u16) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"rinnegan-pf-average-stream-v1\0");
        hasher.update(&seed.to_le_bytes());
        hasher.update(&boundary.to_le_bytes());
        hasher.update(&[seat]);
        hasher.update(&class.to_le_bytes());
        Self {
            rng: ChaCha12Rng::from_seed(*hasher.finalize().as_bytes()),
        }
    }

    /// Draw eight consecutive generator bytes as one little-endian word.
    pub fn next_u64(&mut self) -> u64 {
        let mut bytes = [0; 8];
        self.rng.fill_bytes(&mut bytes);
        u64::from_le_bytes(bytes)
    }

    /// Uniform on `0..bound`. Reject the short, incomplete residue cycle.
    pub fn bounded(&mut self, bound: NonZeroU64) -> u64 {
        let bound = bound.get();
        let threshold = bound.wrapping_neg() % bound;
        loop {
            let word = self.next_u64();
            if let Some(value) = accepted(word, bound, threshold) {
                return value;
            }
        }
    }
}

fn derive_seed(seed: u64, pass: u64, domain: StreamDomain) -> [u8; 32] {
    let label = domain.label();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rinnegan-stream-v1\0");
    hasher.update(&seed.to_le_bytes());
    hasher.update(&pass.to_le_bytes());
    hasher.update(&(label.len() as u32).to_le_bytes());
    hasher.update(label);
    *hasher.finalize().as_bytes()
}

/// Accept a word only if it lies in the evenly divisible part of its domain.
fn accepted(word: u64, bound: u64, threshold: u64) -> Option<u64> {
    (word >= threshold).then(|| word % bound)
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    struct ChanceVector {
        master_seed: u64,
        pass_id: u64,
        domain: String,
        derivation_bytes_hex: String,
        derived_seed_hex: String,
        raw_words_le: [u64; 8],
    }

    #[test]
    fn preflop_average_uses_independent_seat_class_streams() {
        let first = |seed, boundary, seat, class| {
            Stream::preflop_average(seed, boundary, seat, class).next_u64()
        };
        let reference = first(17, 96, 0, 0);
        assert_eq!(reference, first(17, 96, 0, 0));
        for other in [
            first(18, 96, 0, 0),
            first(17, 192, 0, 0),
            first(17, 96, 1, 0),
            first(17, 96, 0, 1),
            Stream::new(17, 96, StreamDomain::Deal).next_u64(),
            Stream::new(17, 96, StreamDomain::Opponent).next_u64(),
        ] {
            assert_ne!(reference, other);
        }
    }

    #[test]
    fn independent_reference_vectors_match_seed_and_stream() {
        let vectors: Vec<ChanceVector> =
            serde_json::from_str(include_str!("../tests/fixtures/chance-v1.json")).unwrap();
        assert_eq!(vectors.len(), 12);
        for vector in vectors {
            let domain = match vector.domain.as_str() {
                "DEAL" => StreamDomain::Deal,
                "OPPONENT" => StreamDomain::Opponent,
                "PRUNE" => StreamDomain::Prune,
                "ARENA" => StreamDomain::Arena,
                _ => panic!("unexpected domain in independent fixture"),
            };

            // Independently generated literal input bytes must hash to the fixture key.
            let (pairs, remainder) = vector.derivation_bytes_hex.as_bytes().as_chunks::<2>();
            assert!(
                remainder.is_empty(),
                "fixture hex must contain complete bytes"
            );
            let expected_bytes = pairs
                .iter()
                .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(
                blake3::hash(&expected_bytes).to_hex().as_str(),
                vector.derived_seed_hex
            );
            let actual_seed = derive_seed(vector.master_seed, vector.pass_id, domain);
            assert_eq!(
                blake3::Hash::from_bytes(actual_seed).to_hex().as_str(),
                vector.derived_seed_hex
            );

            let mut stream = Stream::new(vector.master_seed, vector.pass_id, domain);
            let actual = std::array::from_fn(|_| stream.next_u64());
            assert_eq!(vector.raw_words_le, actual);
        }
    }

    #[test]
    fn rejection_sampler_has_equal_residue_counts() {
        // The small synthetic source is uniform on every u8 value.
        let bound = 6_u64;
        let threshold = (0_u8.wrapping_sub(bound as u8) % bound as u8) as u64;
        assert_eq!(threshold, 4);
        let mut counts = [0; 6];
        let mut rejections = 0;
        for word in 0..=u8::MAX {
            match accepted(u64::from(word), bound, threshold) {
                Some(value) => counts[value as usize] += 1,
                None => rejections += 1,
            }
        }
        assert_eq!(rejections, 4);
        assert_eq!(counts, [42; 6]);

        let threshold = bound.wrapping_neg() % bound;
        assert_eq!(accepted(threshold - 1, bound, threshold), None);
        assert_eq!(accepted(threshold, bound, threshold), Some(threshold));
        assert_eq!(accepted(u64::MAX, bound, threshold), Some(u64::MAX % bound));
        assert_eq!(accepted(0, 1, 0), Some(0));
        assert_eq!(accepted(u64::MAX, 1, 0), Some(0));
        let mut stream = Stream::new(17, 0, StreamDomain::Deal);
        assert_eq!(stream.bounded(NonZeroU64::MIN), 0);
    }
}
