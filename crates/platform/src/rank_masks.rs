//! Independent seven-card rank mask updates. One opponent hand per SIMD lane.

pub const LANES: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kernel(Backend);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backend {
    Portable,
    Avx2,
    Avx512,
}

impl Backend {
    fn supported(self) -> bool {
        match self {
            Self::Portable => true,
            #[cfg(target_arch = "x86_64")]
            Self::Avx2 => std::is_x86_feature_detected!("avx2"),
            #[cfg(target_arch = "x86_64")]
            Self::Avx512 => std::is_x86_feature_detected!("avx512f"),
            #[cfg(not(target_arch = "x86_64"))]
            _ => false,
        }
    }
}

impl Kernel {
    /// Parse an experimental kernel with runtime feature checks.
    pub fn select(name: &str) -> Option<Self> {
        let backend = match name {
            "portable" => Backend::Portable,
            "avx2" => Backend::Avx2,
            "avx512" => Backend::Avx512,
            _ => return None,
        };
        backend.supported().then_some(Self(backend))
    }
}

/// Rank occurrence masks for each independent hand (one, two, three, four
/// or more occurrences respectively). Invalid tail lanes are ignored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Masks {
    pub one: [u32; LANES],
    pub two: [u32; LANES],
    pub three: [u32; LANES],
    pub four: [u32; LANES],
}

impl Kernel {
    /// Dispatch to the verified backend. All arrays have valid storage for
    /// the fixed vector width, including tail lanes.
    pub fn calculate(self, board: [u32; 4], first: &[u32; LANES], second: &[u32; LANES]) -> Masks {
        let mut result = Masks::default();
        match self.0 {
            Backend::Portable => portable(board, first, second, &mut result),
            #[cfg(target_arch = "x86_64")]
            Backend::Avx2 => {
                // SAFETY: Kernel construction checked the feature and all memory is bounded.
                unsafe { x86::avx2(board, first, second, &mut result) };
            }
            #[cfg(target_arch = "x86_64")]
            Backend::Avx512 => {
                // SAFETY: Kernel construction checked the feature and all memory is bounded.
                unsafe { x86::avx512(board, first, second, &mut result) };
            }
            #[cfg(not(target_arch = "x86_64"))]
            _ => unreachable!("unsupported backend cannot be selected"),
        }
        result
    }
}

fn portable(board: [u32; 4], first: &[u32; LANES], second: &[u32; LANES], result: &mut Masks) {
    for lane in 0..LANES {
        let [mut one, mut two, mut three, mut four] = board;
        for mask in [first[lane], second[lane]] {
            four |= three & mask;
            three |= two & mask;
            two |= one & mask;
            one |= mask;
        }
        result.one[lane] = one;
        result.two[lane] = two;
        result.three[lane] = three;
        result.four[lane] = four;
    }
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::*;
    use std::arch::x86_64::*;

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn avx2(
        board: [u32; 4],
        first: &[u32; LANES],
        second: &[u32; LANES],
        result: &mut Masks,
    ) {
        for lane in [0, 8] {
            let [mut one, mut two, mut three, mut four] =
                board.map(|bits| _mm256_set1_epi32(bits as i32));
            // SAFETY: each 8-lane unaligned load/store falls within a 16-lane
            // array, and the caller verified AVX2.
            unsafe {
                for mask in [
                    _mm256_loadu_si256(first.as_ptr().add(lane).cast()),
                    _mm256_loadu_si256(second.as_ptr().add(lane).cast()),
                ] {
                    four = _mm256_or_si256(four, _mm256_and_si256(three, mask));
                    three = _mm256_or_si256(three, _mm256_and_si256(two, mask));
                    two = _mm256_or_si256(two, _mm256_and_si256(one, mask));
                    one = _mm256_or_si256(one, mask);
                }
                _mm256_storeu_si256(result.one.as_mut_ptr().add(lane).cast(), one);
                _mm256_storeu_si256(result.two.as_mut_ptr().add(lane).cast(), two);
                _mm256_storeu_si256(result.three.as_mut_ptr().add(lane).cast(), three);
                _mm256_storeu_si256(result.four.as_mut_ptr().add(lane).cast(), four);
            }
        }
    }

    #[target_feature(enable = "avx512f")]
    pub(super) unsafe fn avx512(
        board: [u32; 4],
        first: &[u32; LANES],
        second: &[u32; LANES],
        result: &mut Masks,
    ) {
        let [mut one, mut two, mut three, mut four] =
            board.map(|bits| _mm512_set1_epi32(bits as i32));
        // SAFETY: each unaligned load/store covers exactly 16 valid lanes,
        // and the caller verified AVX512F and OS support.
        unsafe {
            for mask in [
                _mm512_loadu_si512(first.as_ptr().cast()),
                _mm512_loadu_si512(second.as_ptr().cast()),
            ] {
                four = _mm512_or_si512(four, _mm512_and_si512(three, mask));
                three = _mm512_or_si512(three, _mm512_and_si512(two, mask));
                two = _mm512_or_si512(two, _mm512_and_si512(one, mask));
                one = _mm512_or_si512(one, mask);
            }
            _mm512_storeu_si512(result.one.as_mut_ptr().cast(), one);
            _mm512_storeu_si512(result.two.as_mut_ptr().cast(), two);
            _mm512_storeu_si512(result.three.as_mut_ptr().cast(), three);
            _mm512_storeu_si512(result.four.as_mut_ptr().cast(), four);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_backends_match_all_lanes() {
        let first = std::array::from_fn(|lane| 1u32 << (lane % 13));
        let second = std::array::from_fn(|lane| 1u32 << ((lane * 7) % 13));
        let board = [0x100f, 0x1001, 0x1000, 0];
        let expected = Kernel::select("portable")
            .unwrap()
            .calculate(board, &first, &second);
        for name in ["avx2", "avx512"] {
            if let Some(kernel) = Kernel::select(name) {
                assert_eq!(expected, kernel.calculate(board, &first, &second));
            }
        }
        assert!(Kernel::select("invalid").is_none());
    }
}
