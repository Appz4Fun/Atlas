use super::{Frame, crc_byte};
use std::arch::x86_64::*;

pub(super) fn available() -> bool {
    is_x86_feature_detected!("avx512f")
        && is_x86_feature_detected!("avx512bw")
        && is_x86_feature_detected!("avx512vl")
        && is_x86_feature_detected!("avx512vbmi")
        && is_x86_feature_detected!("avx512vbmi2")
        && is_x86_feature_detected!("vpclmulqdq")
        && is_x86_feature_detected!("pclmulqdq")
        && is_x86_feature_detected!("popcnt")
}

// Work in GF(2)[x]/P, P = x^32 + reverse32(0xedb88320).
// Memory bit 0 is the highest coefficient of a reflected 128-bit lane.
// rev128(clmul(rev64(a), rev64(b))) = x*a*b (the product has only
// 127 significant bits). Thus shifting a lane by d bits needs reversed
// residues for d+64-1 (low memory half) and d-1 (high memory half).
const K512: [u64; 2] = [0x4419_bca6_u64.reverse_bits(), 0xf171_cb53_u64.reverse_bits()]; // x^575, x^511
const K128: [u64; 2] = [0x62dc_e6a6_u64.reverse_bits(), 0xf632_a5d9_u64.reverse_bits()]; // x^191, x^127

// In normal order the four words of the last lane, followed by the
// 32 zero bits of CRC augmentation, have weights x^128, x^96, x^64, x^32.
const X128: u64 = 0xe8a4_5605;
const X96: u64 = 0xf200_aa66;
const X64: u64 = 0x490d_678d;
const P: u64 = 0x1_04c1_1db7;
const MU: u64 = 0x1_04d1_01df; // polynomial quotient floor(x^64/P)
// Seed the last word with rev32(0xffffffff * x^-32 mod P). This cancels
// augmentation before the first byte; even an empty fold reduces to !0.
const SEED: u32 = 0x46af_6449_u32.reverse_bits();

pub(super) struct Fold {
    lanes: [u64; 8],
    stage: [u8; 64],
    len: usize,
}

// Active '=' prefixes at even distances from each run start. Adding the
// start bit carries through every one of the run and stops at the first
// zero. Add only at even starts: their runs become zeros and odd-start
// runs stay ones. XOR with EVEN selects the right parity in both cases.
#[inline]
fn prefixes(eq: u64, incoming: u64) -> u64 {
    const EVEN: u64 = 0x5555_5555_5555_5555;
    let m = eq & !incoming; // the first byte may already be escaped
    let starts = m & !(m << 1);
    m & (m.wrapping_add(starts & EVEN) ^ EVEN)
}

impl Fold {
    pub(super) fn new() -> Self {
        let mut lanes = [0; 8];
        lanes[7] = (SEED as u64) << 32;
        Self { lanes, stage: [0; 64], len: 0 }
    }

    pub(super) fn push(&mut self, byte: u8) {
        self.stage[self.len] = byte;
        self.len += 1;
        if self.len == 64 {
            // SAFETY: runtime dispatch checked the features. Both arrays
            // contain exactly 64 initialized bytes, with no alignment demand.
            unsafe {
                let lanes = _mm512_loadu_si512(self.lanes.as_ptr().cast());
                let block = _mm512_loadu_si512(self.stage.as_ptr().cast());
                _mm512_storeu_si512(self.lanes.as_mut_ptr().cast(), fold(lanes, block));
            }
            self.len = 0;
        }
    }

    #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512vbmi,avx512vbmi2,vpclmulqdq")]
    #[target_feature(enable = "popcnt")]
    pub(super) unsafe fn blocks(
        &mut self,
        frame: &mut Frame,
        escaped: &mut bool,
        input: &[u8],
        output: &mut [u8],
    ) -> (usize, usize) {
        // SAFETY: loads/stores of state use complete arrays. Each body load
        // and masked store has at least 64 bytes left by the loop bounds.
        unsafe {
            let mut lanes = _mm512_loadu_si512(self.lanes.as_ptr().cast());
            let mut stage = _mm512_loadu_si512(self.stage.as_ptr().cast());
            let mut len = self.len;
            let mut escape = *escaped as u64;
            // Bit 0 means line start, bit 1 means a final CR.
            let mut carry = (*frame == Frame::LineStart) as u64 | (((*frame == Frame::Cr) as u64) << 1);
            let first = input.as_ptr();
            let base = output.as_mut_ptr();
            let mut i = 0;
            let mut dst = base;
            let index = _mm512_loadu_si512(std::array::from_fn::<_, 64, _>(|i| i as u8).as_ptr().cast());
            // One input block emits at most one output block. Hoist both
            // bounds checks; update can re-enter with any remaining capacity.
            let limit = input.len().min(output.len()) & !63;
            while i < limit {
                let raw = _mm512_loadu_si512(first.add(i).cast());
                let cr = _mm512_cmpeq_epi8_mask(raw, _mm512_set1_epi8(13));
                let lf = _mm512_cmpeq_epi8_mask(raw, _mm512_set1_epi8(10));
                let dots = _mm512_cmpeq_epi8_mask(raw, _mm512_set1_epi8(46));
                let breaks = ((cr << 1) | (carry >> 1)) & lf;
                let leading = dots & ((breaks << 1) | (carry & 1));
                // A dot at 62 followed by CR, or a dot at 63, needs
                // lookahead. Treat missing lookahead as a possible match.
                let stop = leading & ((cr >> 1) | (1 << 63)) & ((lf >> 2) | (3 << 62));
                let before = stop.isolate_lowest_one().wrapping_sub(1);
                let keep = before & !(cr | lf | (leading & (dots >> 1)));
                let body = _mm512_maskz_compress_epi8(keep, raw);

                let count = keep.count_ones();
                let eq = _mm512_cmpeq_epi8_mask(body, _mm512_set1_epi8(61));
                let active = prefixes(eq, escape);
                let targets = (active << 1) | escape;
                // Empty blocks preserve the incoming escape. Otherwise only
                // the final valid byte can carry an active prefix forward.
                let valid = _mm512_cmplt_epi8_mask(index, _mm512_set1_epi8(count as i8));
                escape = (active >> 63) | ((targets & !valid) != 0) as u64;
                let emit = valid & !active;
                let bias = _mm512_mask_blend_epi8(targets, _mm512_set1_epi8(42), _mm512_set1_epi8(106));
                let decoded = _mm512_maskz_compress_epi8(emit, _mm512_sub_epi8(body, bias));
                let k = emit.count_ones() as usize;
                let store = _mm512_cmplt_epi8_mask(index, _mm512_set1_epi8(k as i8));
                _mm512_mask_storeu_epi8(dst.cast(), store, decoded);

                // Permute modulo 64. The first len bytes stay in place;
                // the next 64-len take the beginning of decoded. The same
                // rotation places any overflow at offset zero. Bytes above
                // the new len are don't-care and are overwritten before use.
                let shift = _mm512_sub_epi8(index, _mm512_set1_epi8(len as i8));
                let rotated = _mm512_permutexvar_epi8(shift, decoded);
                let joined =
                    _mm512_mask_blend_epi8(_mm512_cmpge_epi8_mask(shift, _mm512_setzero_si512()), stage, rotated);
                let total = len + k;
                let full = 0u8.wrapping_sub((total >> 6) as u8);
                lanes = _mm512_mask_blend_epi64(full, lanes, fold(lanes, joined));
                stage = _mm512_mask_blend_epi64(full, joined, rotated);
                len = total & 63;
                dst = dst.add(k);
                i += 64;
                carry = (breaks >> 63) | ((cr >> 62) & 2);
                // Only ambiguous block suffixes and actual termination leave
                // the loop early. Resolve a held dot with scalar framing.
                if stop != 0 {
                    let pos = stop.trailing_zeros() as usize;
                    *frame = match pos {
                        63 => Frame::Dot,
                        62 => Frame::DotCr,
                        _ => {
                            i -= 61 - pos;
                            Frame::End
                        }
                    };
                    break;
                }
            }
            if !matches!(*frame, Frame::End | Frame::Dot | Frame::DotCr) {
                *frame = if carry == 1 {
                    Frame::LineStart
                } else if carry == 2 {
                    Frame::Cr
                } else {
                    Frame::Mid
                };
            }
            *escaped = escape != 0;
            self.len = len;
            _mm512_storeu_si512(self.lanes.as_mut_ptr().cast(), lanes);
            _mm512_storeu_si512(self.stage.as_mut_ptr().cast(), stage);
            (i, dst.offset_from_unsigned(base))
        }
    }

    #[target_feature(enable = "pclmulqdq")]
    pub(super) unsafe fn checksum(&self) -> u32 {
        // SAFETY: four non-overlapping 16-byte loads cover the 64-byte state.
        let lane = |i: usize| unsafe { _mm_loadu_si128(self.lanes.as_ptr().add(i * 2).cast()) };
        let factor = _mm_set_epi64x(K128[1] as i64, K128[0] as i64);
        let mut acc = lane(0);
        for i in 1..4 {
            let lo = _mm_clmulepi64_si128::<0x00>(acc, factor);
            let hi = _mm_clmulepi64_si128::<0x11>(acc, factor);
            acc = _mm_xor_si128(_mm_xor_si128(lo, hi), lane(i));
        }
        // SAFETY: both types are 128 bits, all bit patterns valid.
        let [a, b, c, d] = unsafe { std::mem::transmute::<__m128i, [u32; 4]>(acc) }.map(|x| x.reverse_bits() as u64);
        let product = |a: u64, b: u64| {
            _mm_cvtsi128_si64(_mm_clmulepi64_si128::<0>(_mm_cvtsi64_si128(a as i64), _mm_cvtsi64_si128(b as i64)))
                as u64
        };
        let wide = product(a, X128) ^ product(b, X96) ^ product(c, X64) ^ (d << 32);
        // Barrett: the high 32 coefficients of high32(wide)*MU give
        // floor(wide/P). Subtract qP by XOR to leave the low 32-bit residue.
        let q = product(wide >> 32, MU) >> 32;
        let crc = ((wide ^ product(q, P)) as u32).reverse_bits();
        !self.stage[..self.len].iter().copied().fold(crc, crc_byte)
    }
}

#[inline]
#[target_feature(enable = "avx512f,vpclmulqdq")]
fn fold(lanes: __m512i, block: __m512i) -> __m512i {
    let factor = _mm512_set4_epi64(K512[1] as i64, K512[0] as i64, K512[1] as i64, K512[0] as i64);
    let lo = _mm512_clmulepi64_epi128::<0x00>(lanes, factor);
    let hi = _mm512_clmulepi64_epi128::<0x11>(lanes, factor);
    _mm512_xor_si512(_mm512_xor_si512(lo, hi), block)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polynomial_constants() {
        let polynomial = (1u64 << 32) | super::super::POLY.reverse_bits() as u64;
        assert_eq!(P, polynomial);
        // Long-divide x^n one bit at a time, retaining the low 64 quotient bits.
        let divide = |n| {
            let (mut r, mut q) = (1u64, 0u64);
            for _ in 0..n {
                r <<= 1;
                q = (q << 1) | (r >> 32);
                if r >> 32 != 0 {
                    r ^= polynomial;
                }
            }
            (q, r)
        };
        assert_eq!(K512, [575, 511].map(|n| divide(n).1.reverse_bits()));
        assert_eq!(K128, [191, 127].map(|n| divide(n).1.reverse_bits()));
        assert_eq!((MU, X64), divide(64));
        assert_eq!(X96, divide(96).1);
        assert_eq!(X128, divide(128).1);
        let mut seed = SEED;
        for _ in 0..32 {
            seed = (seed >> 1) ^ if seed & 1 != 0 { super::super::POLY } else { 0 };
        }
        assert_eq!(seed, u32::MAX);
    }
}
