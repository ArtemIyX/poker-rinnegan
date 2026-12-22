//! Bounded exact-byte streaming helpers for persisted physical digests.

/// Hash consecutive all-zero records without calling the hasher for each
/// field or allocating a buffer proportional to resident geometry.
pub(crate) fn zeros(hash: &mut blake3::Hasher, mut records: usize, width: usize) {
    static ZERO: [u8; 64 * 1024] = [0; 64 * 1024];
    let per_chunk = ZERO.len() / width;
    while records != 0 {
        let count = records.min(per_chunk);
        hash.update(&ZERO[..count * width]);
        records -= count;
    }
}

/// Preserve the original little-endian bit stream while amortizing updates
/// over occupied regret values.
pub(crate) fn words(hash: &mut blake3::Hasher, words: impl Iterator<Item = u64>) {
    hash_words(hash, words.map(u64::to_le_bytes));
}

pub(crate) fn f32_words(hash: &mut blake3::Hasher, words: &[f32]) {
    hash_words(hash, words.iter().map(|word| word.to_bits().to_le_bytes()));
}

pub(crate) fn signed_words(hash: &mut blake3::Hasher, words: &[i32]) {
    hash_words(hash, words.iter().map(|word| word.to_le_bytes()));
}

pub(crate) fn unsigned_words(hash: &mut blake3::Hasher, words: &[u32]) {
    hash_words(hash, words.iter().map(|word| word.to_le_bytes()));
}

fn hash_words<const WIDTH: usize>(
    hash: &mut blake3::Hasher,
    words: impl Iterator<Item = [u8; WIDTH]>,
) {
    let mut buffer = [0; 4096];
    let mut used = 0;
    for word in words {
        buffer[used..used + WIDTH].copy_from_slice(&word);
        used += WIDTH;
        if used == buffer.len() {
            hash.update(&buffer);
            used = 0;
        }
    }
    hash.update(&buffer[..used]);
}
