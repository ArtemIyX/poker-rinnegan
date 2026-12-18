"""Independent scalar reference for the v1 chance vectors (Python 3, stdlib only).

All contract seed messages fit in a single BLAKE3 block. The limited hash
routine here intentionally refuses longer input rather than implementing a
general hash. ChaCha12 is implemented with scalar integer quarter rounds.
"""
import json
from pathlib import Path
import struct
import sys

MASK = (1 << 32) - 1
IV = [
    0x6A09E667, 0xBB67AE85, 0x3C6EF372, 0xA54FF53A,
    0x510E527F, 0x9B05688C, 0x1F83D9AB, 0x5BE0CD19,
]
PERMUTATION = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8]
COLUMNS = [(0, 4, 8, 12), (1, 5, 9, 13), (2, 6, 10, 14), (3, 7, 11, 15)]
DIAGONALS = [(0, 5, 10, 15), (1, 6, 11, 12), (2, 7, 8, 13), (3, 4, 9, 14)]


def right(x, n):
    return ((x >> n) | (x << (32 - n))) & MASK


def left(x, n):
    return right(x, 32 - n)


def blake3_single_block(data):
    assert len(data) <= 64
    words = list(struct.unpack("<16I", data.ljust(64, b"\0")))
    # Initial chaining value, IV prefix, zero counter, length, START|END|ROOT.
    state = IV + IV[:4] + [0, 0, len(data), 11]

    def mix(a, b, c, d, x, y):
        state[a] = (state[a] + state[b] + x) & MASK
        state[d] = right(state[d] ^ state[a], 16)
        state[c] = (state[c] + state[d]) & MASK
        state[b] = right(state[b] ^ state[c], 12)
        state[a] = (state[a] + state[b] + y) & MASK
        state[d] = right(state[d] ^ state[a], 8)
        state[c] = (state[c] + state[d]) & MASK
        state[b] = right(state[b] ^ state[c], 7)

    for _ in range(7):
        for i, indices in enumerate(COLUMNS + DIAGONALS):
            mix(*indices, words[2 * i], words[2 * i + 1])
        words = [words[i] for i in PERMUTATION]
    return struct.pack("<8I", *(state[i] ^ state[i + 8] for i in range(8)))


def chacha12_block(key, counter):
    initial = list(struct.unpack("<4I", b"expand 32-byte k"))
    initial += list(struct.unpack("<8I", key))
    initial += [counter & MASK, counter >> 32, 0, 0]
    state = list(initial)

    def mix(a, b, c, d):
        state[a] = (state[a] + state[b]) & MASK
        state[d] = left(state[d] ^ state[a], 16)
        state[c] = (state[c] + state[d]) & MASK
        state[b] = left(state[b] ^ state[c], 12)
        state[a] = (state[a] + state[b]) & MASK
        state[d] = left(state[d] ^ state[a], 8)
        state[c] = (state[c] + state[d]) & MASK
        state[b] = left(state[b] ^ state[c], 7)

    for _ in range(6):
        for indices in COLUMNS + DIAGONALS:
            mix(*indices)
    return struct.pack("<16I", *((a + b) & MASK for a, b in zip(state, initial)))


def words(key):
    counter = 0
    while True:
        yield from struct.unpack("<8Q", chacha12_block(key, counter))
        counter += 1


def vector(seed, pass_id, label):
    message = b"rinnegan-stream-v1\0" + struct.pack("<QQI", seed, pass_id, len(label)) + label
    key = blake3_single_block(message)
    prefix = words(key)
    value = {
        "master_seed": seed, "pass_id": pass_id, "domain": label.decode("ascii"),
        "derivation_bytes_hex": message.hex(), "derived_seed_hex": key.hex(),
        "raw_words_le": [next(prefix) for _ in range(8)],
    }
    if label == b"DEAL":
        deck = list(range(52))
        source = words(key)
        for end in reversed(range(1, 52)):
            bound = end + 1
            threshold = (1 << 64) % bound
            draw = next(source)
            while draw < threshold:
                draw = next(source)
            index = draw % bound
            deck[end], deck[index] = deck[index], deck[end]
        value["deck"] = deck
        by_seat = [(deck[(seat - 1) % 6], deck[6 + (seat - 1) % 6]) for seat in range(6)]
        value["canonical_deal"] = [card for pair in by_seat for card in pair] + deck[12:17]
    return value


if __name__ == "__main__":
    # Known independent official BLAKE3 empty-message check.
    assert blake3_single_block(b"").hex() == "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
    cases = [(17, 0), (0, (1 << 64) - 1), ((1 << 64) - 1, 42)]
    result = [vector(seed, pass_id, domain) for seed, pass_id in cases
              for domain in (b"DEAL", b"OPPONENT", b"PRUNE", b"ARENA")]
    encoded = json.dumps(result, indent=2) + "\n"
    if len(sys.argv) == 2:
        Path(sys.argv[1]).write_text(encoded, encoding="utf-8", newline="\n")
    else:
        print(encoded, end="")
