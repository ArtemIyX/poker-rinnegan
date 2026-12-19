//! Reproducible, suit-orbit-disjoint physical-observation samples.

use std::{collections::HashMap, num::NonZeroU64};

use rinnegan_cards::{Card, CardError, Stream, StreamDomain};
use rinnegan_game::Street;
use thiserror::Error;

use crate::{CanonicalKey, CardIdentityError, CardInput};

/// Identity of the corpus draw algorithm.
pub const CORPUS_STREAM_VERSION: &str = "physical-observation-cha-cha12-v1";
/// Sample physical draws uniformly, then use one training weight per distinct orbit.
pub const CORPUS_WEIGHTING: &str = "uniform-physical-draws-unit-unique-orbit-weight";
/// Upper bound on unique observations per street, across both splits.
pub const MAX_CORPUS_SIZE: usize = 100_000;
const RETRIES_PER_SAMPLE: usize = 16;

#[derive(Debug, Error)]
pub enum CorpusError {
    #[error("corpus requires a postflop street")]
    Preflop,
    #[error(
        "both corpus split sizes must be positive and their sum must be at most {MAX_CORPUS_SIZE}"
    )]
    InvalidSize,
    #[error("corpus exhausted its {0} physical draw budget")]
    RetryLimit(usize),
    #[error("corpus allocation failed: {0}")]
    Allocation(#[from] std::collections::TryReserveError),
    #[error("canonical key is malformed")]
    InvalidCanonicalKey,
    #[error(transparent)]
    Card(#[from] CardError),
    #[error(transparent)]
    Input(#[from] CardIdentityError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CorpusSample {
    pub key: CanonicalKey,
    /// Number of sampled physical observations mapped to this orbit.
    pub multiplicity: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Corpus {
    pub training: Vec<CorpusSample>,
    pub held_out: Vec<CorpusSample>,
    pub training_digest: String,
    pub held_out_digest: String,
    pub physical_draws: u64,
}

/// Decode the representative already selected by grouped canonicalization.
pub fn canonical_input(key: CanonicalKey) -> Result<CardInput, CorpusError> {
    let bytes = key.as_bytes();
    let street = match bytes.len() {
        7 => Street::Preflop,
        10 => Street::Flop,
        11 => Street::Turn,
        12 => Street::River,
        _ => return Err(CorpusError::InvalidCanonicalKey),
    };
    let hole = [Card::try_from(bytes[2])?, Card::try_from(bytes[3])?];
    let mut board = [hole[0]; 5];
    if street != Street::Preflop {
        for (slot, &id) in board.iter_mut().zip(&bytes[5..8]) {
            *slot = Card::try_from(id)?;
        }
        if street.visible_count() >= 4 {
            board[3] = Card::try_from(bytes[9])?;
        }
        if street.visible_count() == 5 {
            board[4] = Card::try_from(bytes[11])?;
        }
    }
    let input = CardInput::new(street, hole, &board[..street.visible_count()])?;
    // CanonicalKey is opaque and can only be obtained through the encoder.
    debug_assert_eq!(input.canonical(), key);
    Ok(input)
}

/// Deterministic corpus draws use the existing pinned chance primitive, with an
/// explicit corpus label and street-specific seed. Draw order never depends on
/// the hash table's random hasher or its iteration order.
pub fn build_corpus(
    street: Street,
    seed: u64,
    training_count: usize,
    held_out_count: usize,
) -> Result<Corpus, CorpusError> {
    if street == Street::Preflop {
        return Err(CorpusError::Preflop);
    }
    let total = training_count
        .checked_add(held_out_count)
        .filter(|&total| total <= MAX_CORPUS_SIZE)
        .ok_or(CorpusError::InvalidSize)?;
    if training_count == 0 || held_out_count == 0 {
        return Err(CorpusError::InvalidSize);
    }
    let limit = total
        .checked_mul(RETRIES_PER_SAMPLE)
        .ok_or(CorpusError::InvalidSize)?;
    let mut stream = domain_stream(CORPUS_STREAM_VERSION, seed, &[street.visible_count() as u8]);
    let mut samples = Vec::<CorpusSample>::new();
    samples.try_reserve_exact(total)?;
    let mut indexes = HashMap::<CanonicalKey, usize>::new();
    indexes.try_reserve(total)?;
    let mut deck = [Card::try_from(0)?; 52];
    for (id, slot) in deck.iter_mut().enumerate() {
        *slot = Card::try_from(id as u8)?;
    }
    let visible_count = 2 + street.visible_count();
    let mut physical_draws = 0;
    while samples.len() < total {
        if physical_draws == limit {
            return Err(CorpusError::RetryLimit(limit));
        }
        // Partial Fisher-Yates: the first N cards form a uniform ordered draw;
        // the next draw can start from any permutation of the whole deck.
        for index in 0..visible_count {
            let swap = index + bounded(&mut stream, deck.len() - index);
            deck.swap(index, swap);
        }
        physical_draws += 1;
        let input = CardInput::new(street, [deck[0], deck[1]], &deck[2..visible_count])?;
        let key = input.canonical();
        if let Some(&index) = indexes.get(&key) {
            samples[index].multiplicity += 1;
        } else {
            indexes.insert(key, samples.len());
            samples.push(CorpusSample {
                key,
                multiplicity: 1,
            });
        }
    }
    let mut held_out = Vec::new();
    held_out.try_reserve_exact(held_out_count)?;
    held_out.extend(samples.drain(training_count..));
    let training = samples;
    Ok(Corpus {
        training_digest: split_digest(&training, street, seed, b"training"),
        held_out_digest: split_digest(&held_out, street, seed, b"held-out"),
        training,
        held_out,
        physical_draws: physical_draws as u64,
    })
}

fn split_digest(samples: &[CorpusSample], street: Street, seed: u64, split: &[u8]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rinnegan-corpus-split-v1\0");
    hasher.update(&[street.visible_count() as u8]);
    hasher.update(&seed.to_le_bytes());
    hasher.update(split);
    hasher.update(&(samples.len() as u64).to_le_bytes());
    for sample in samples {
        let bytes = sample.key.as_bytes();
        hasher.update(&[bytes.len() as u8]);
        hasher.update(bytes);
        hasher.update(&sample.multiplicity.to_le_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

/// Domain separation combines caller identity, seed and observation context.
/// Convert the first sixteen BLAKE3 bytes into the pinned deterministic stream's
/// seed/pass pair. Existing deal, opponent and training streams remain intact.
pub(crate) fn domain_stream(label: &str, seed: u64, context: &[u8]) -> Stream {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rinnegan-card-artifact-v1\0");
    hasher.update(&(label.len() as u64).to_le_bytes());
    hasher.update(label.as_bytes());
    hasher.update(&seed.to_le_bytes());
    hasher.update(&(context.len() as u64).to_le_bytes());
    hasher.update(context);
    let digest = hasher.finalize();
    let words = digest.as_bytes();
    let stream_seed = u64::from_le_bytes(words[..8].try_into().expect("eight bytes"));
    let stream_pass = u64::from_le_bytes(words[8..16].try_into().expect("eight bytes"));
    Stream::new(stream_seed, stream_pass, StreamDomain::Arena)
}

/// Draw a bounded index from the pinned rejection sampler.
pub(crate) fn bounded(stream: &mut Stream, bound: usize) -> usize {
    let bound = NonZeroU64::new(bound as u64).expect("card sampling bound is nonzero");
    stream.bounded(bound) as usize
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn disjoint_and_reproducible_corpora() {
        for street in [Street::Flop, Street::Turn, Street::River] {
            let corpus = build_corpus(street, 17, 128, 32).unwrap();
            assert_eq!(corpus, build_corpus(street, 17, 128, 32).unwrap());
            assert_ne!(corpus, build_corpus(street, 18, 128, 32).unwrap());
            let mut keys = HashSet::new();
            for sample in corpus.training.iter().chain(&corpus.held_out) {
                assert!(keys.insert(sample.key));
                assert_eq!(canonical_input(sample.key).unwrap().canonical(), sample.key);
            }
            assert_eq!(keys.len(), 160);
            assert_eq!(
                corpus.physical_draws,
                corpus
                    .training
                    .iter()
                    .chain(&corpus.held_out)
                    .map(|s| s.multiplicity)
                    .sum::<u64>()
            );
            assert_ne!(corpus.training_digest, corpus.held_out_digest);
        }
    }

    #[test]
    fn rejects_invalid_corpus_requests() {
        assert!(matches!(
            build_corpus(Street::Preflop, 17, 1, 1),
            Err(CorpusError::Preflop)
        ));
        assert!(matches!(
            build_corpus(Street::Flop, 17, 0, 1),
            Err(CorpusError::InvalidSize)
        ));
        assert!(matches!(
            build_corpus(Street::Turn, 17, usize::MAX, 1),
            Err(CorpusError::InvalidSize)
        ));
    }
}
