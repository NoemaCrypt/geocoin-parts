//! Self-contained FIPS-202 SHAKE256 incremental XOF (with zeroized Keccak-f[1600] sponge)
//! and ChaCha20 AVX2-interleaved PRNG matching PQClean `falcon-512_clean`
//! (`rng.c` / `inner.h`, MIT license).

use zeroize::{Zeroize, Zeroizing};

const SHAKE256_RATE: usize = 136;

const KECCAKF_RC: [u64; 24] = [
    0x0000_0000_0000_0001,
    0x0000_0000_0000_8082,
    0x8000_0000_0000_808A,
    0x8000_0000_8000_8000,
    0x0000_0000_0000_808B,
    0x0000_0000_8000_0001,
    0x8000_0000_8000_8081,
    0x8000_0000_0000_8009,
    0x0000_0000_0000_008A,
    0x0000_0000_0000_0088,
    0x0000_0000_8000_8009,
    0x0000_0000_8000_000A,
    0x0000_0000_8000_808B,
    0x8000_0000_0000_008B,
    0x8000_0000_0000_8089,
    0x8000_0000_0000_8003,
    0x8000_0000_0000_8002,
    0x8000_0000_0000_0080,
    0x0000_0000_0000_800A,
    0x8000_0000_8000_000A,
    0x8000_0000_8000_8081,
    0x8000_0000_0000_8080,
    0x0000_0000_8000_0001,
    0x8000_0000_8000_8008,
];

const KECCAKF_ROTC: [u32; 24] = [
    1, 3, 6, 10, 15, 21, 28, 36, 45, 55, 2, 14, 27, 41, 56, 8, 25, 43, 62, 18, 39, 61, 20, 44,
];

const KECCAKF_PILN: [usize; 24] = [
    10, 7, 11, 17, 18, 3, 5, 16, 8, 21, 24, 4, 15, 23, 19, 13, 12, 2, 20, 14, 22, 9, 6, 1,
];

fn keccak_f1600(st: &mut [u64; 25]) {
    let mut bc = [0u64; 5];
    for &rc in &KECCAKF_RC {
        // Theta
        for i in 0..5 {
            bc[i] = st[i] ^ st[i + 5] ^ st[i + 10] ^ st[i + 15] ^ st[i + 20];
        }
        for i in 0..5 {
            let t = bc[(i + 4) % 5] ^ bc[(i + 1) % 5].rotate_left(1);
            for j in (0..25).step_by(5) {
                st[j + i] ^= t;
            }
        }

        // Rho + Pi
        let mut t = st[1];
        for i in 0..24 {
            let j = KECCAKF_PILN[i];
            bc[0] = st[j];
            st[j] = t.rotate_left(KECCAKF_ROTC[i]);
            t = bc[0];
        }

        // Chi
        for j in (0..25).step_by(5) {
            bc.copy_from_slice(&st[j..j + 5]);
            for i in 0..5 {
                st[j + i] ^= (!bc[(i + 1) % 5]) & bc[(i + 2) % 5];
            }
        }

        // Iota
        st[0] ^= rc;
    }
    bc.zeroize();
}

/// FIPS-202 SHAKE256 incremental XOF whose Keccak sponge state is zeroized on drop.
pub(crate) struct Shake256Stream {
    state: Zeroizing<[u64; 25]>,
    pos: usize,
    squeezing: bool,
}

impl Shake256Stream {
    fn new() -> Self {
        Self {
            state: Zeroizing::new([0u64; 25]),
            pos: 0,
            squeezing: false,
        }
    }

    fn absorb(&mut self, data: &[u8]) {
        debug_assert!(!self.squeezing);
        for &b in data {
            self.state[self.pos >> 3] ^= u64::from(b) << ((self.pos & 7) << 3);
            self.pos += 1;
            if self.pos == SHAKE256_RATE {
                keccak_f1600(&mut self.state);
                self.pos = 0;
            }
        }
    }

    fn finalize_absorb(&mut self) {
        if !self.squeezing {
            self.state[self.pos >> 3] ^= 0x1Fu64 << ((self.pos & 7) << 3);
            self.state[(SHAKE256_RATE - 1) >> 3] ^= 0x80u64 << (((SHAKE256_RATE - 1) & 7) << 3);
            keccak_f1600(&mut self.state);
            self.pos = 0;
            self.squeezing = true;
        }
    }

    pub(crate) fn from_seed(seed: &[u8]) -> Self {
        let mut s = Self::new();
        s.absorb(seed);
        s.finalize_absorb();
        s
    }

    pub(crate) fn from_parts(a: &[u8], b: &[u8]) -> Self {
        let mut s = Self::new();
        s.absorb(a);
        s.absorb(b);
        s.finalize_absorb();
        s
    }

    #[inline]
    pub(crate) fn extract(&mut self, out: &mut [u8]) {
        debug_assert!(self.squeezing);
        for slot in out.iter_mut() {
            if self.pos == SHAKE256_RATE {
                keccak_f1600(&mut self.state);
                self.pos = 0;
            }
            *slot = ((self.state[self.pos >> 3] >> ((self.pos & 7) << 3)) & 0xFF) as u8;
            self.pos += 1;
        }
    }
}

/// ChaCha20-based PRNG matching `PQCLEAN_FALCON512_CLEAN_prng_*` bit-for-bit.
pub(crate) struct FalconPrng {
    buf: [u8; 512],
    ptr: usize,
    state_d32: [u32; 12],
    counter: u64,
}

impl Drop for FalconPrng {
    fn drop(&mut self) {
        self.buf.zeroize();
        self.state_d32.zeroize();
        self.counter.zeroize();
        self.ptr = 0;
    }
}

impl FalconPrng {
    pub(crate) fn init(src: &mut Shake256Stream) -> Self {
        let mut tmp = Zeroizing::new([0u8; 56]);
        src.extract(tmp.as_mut());
        let mut state_d32 = [0u32; 12];
        for (i, word) in state_d32.iter_mut().enumerate() {
            let off = i << 2;
            *word = u32::from_le_bytes([tmp[off], tmp[off + 1], tmp[off + 2], tmp[off + 3]]);
        }
        let tl = u32::from_le_bytes([tmp[48], tmp[49], tmp[50], tmp[51]]) as u64;
        let th = u32::from_le_bytes([tmp[52], tmp[53], tmp[54], tmp[55]]) as u64;
        let counter = tl + (th << 32);

        let mut p = Self {
            buf: [0u8; 512],
            ptr: 0,
            state_d32,
            counter,
        };
        p.refill();
        p
    }

    fn refill(&mut self) {
        const CW: [u32; 4] = [0x6170_7865, 0x3320_646E, 0x7962_2D32, 0x6B20_6574];

        let mut cc = self.counter;
        let mut state = Zeroizing::new([0u32; 16]);
        for u in 0..8usize {
            state[0..4].copy_from_slice(&CW);
            state[4..16].copy_from_slice(&self.state_d32);
            state[14] ^= cc as u32;
            state[15] ^= (cc >> 32) as u32;

            for _ in 0..10 {
                macro_rules! qround {
                    ($a:expr, $b:expr, $c:expr, $d:expr) => {
                        state[$a] = state[$a].wrapping_add(state[$b]);
                        state[$d] ^= state[$a];
                        state[$d] = state[$d].rotate_left(16);
                        state[$c] = state[$c].wrapping_add(state[$d]);
                        state[$b] ^= state[$c];
                        state[$b] = state[$b].rotate_left(12);
                        state[$a] = state[$a].wrapping_add(state[$b]);
                        state[$d] ^= state[$a];
                        state[$d] = state[$d].rotate_left(8);
                        state[$c] = state[$c].wrapping_add(state[$d]);
                        state[$b] ^= state[$c];
                        state[$b] = state[$b].rotate_left(7);
                    };
                }
                qround!(0, 4, 8, 12);
                qround!(1, 5, 9, 13);
                qround!(2, 6, 10, 14);
                qround!(3, 7, 11, 15);
                qround!(0, 5, 10, 15);
                qround!(1, 6, 11, 12);
                qround!(2, 7, 8, 13);
                qround!(3, 4, 9, 14);
            }

            for v in 0..4 {
                state[v] = state[v].wrapping_add(CW[v]);
            }
            for (v, st) in state.iter_mut().enumerate().take(14).skip(4) {
                *st = st.wrapping_add(self.state_d32[v - 4]);
            }
            state[14] = state[14].wrapping_add(self.state_d32[10] ^ (cc as u32));
            state[15] = state[15].wrapping_add(self.state_d32[11] ^ ((cc >> 32) as u32));
            cc = cc.wrapping_add(1);

            for (v, &sv) in state.iter().enumerate() {
                let off = (u << 2) + (v << 5);
                let le = sv.to_le_bytes();
                self.buf[off] = le[0];
                self.buf[off + 1] = le[1];
                self.buf[off + 2] = le[2];
                self.buf[off + 3] = le[3];
            }
        }
        self.counter = cc;
        self.ptr = 0;
    }

    #[inline]
    pub(crate) fn get_u64(&mut self) -> u64 {
        let mut u = self.ptr;
        if u >= self.buf.len() - 9 {
            self.refill();
            u = 0;
        }
        self.ptr = u + 8;
        u64::from_le_bytes([
            self.buf[u],
            self.buf[u + 1],
            self.buf[u + 2],
            self.buf[u + 3],
            self.buf[u + 4],
            self.buf[u + 5],
            self.buf[u + 6],
            self.buf[u + 7],
        ])
    }

    #[inline]
    pub(crate) fn get_u8(&mut self) -> u8 {
        let v = self.buf[self.ptr];
        self.ptr += 1;
        if self.ptr == self.buf.len() {
            self.refill();
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shake256_matches_nist_fips202_kat_and_multi_block_squeeze() {
        // NIST FIPS 202 SHAKE256("", 32 bytes)
        let mut empty = Shake256Stream::from_seed(b"");
        let mut out = [0u8; 32];
        empty.extract(&mut out);
        assert_eq!(
            hex::encode(out),
            "46b9dd2b0ba88d13233b3feb743eeb243fcd52ea62b81b82b50c27646ed5762f"
        );

        // SHAKE256("abc", 32 bytes)
        let mut abc = Shake256Stream::from_seed(b"abc");
        abc.extract(&mut out);
        assert_eq!(
            hex::encode(out),
            "483366601360a8771c6863080cc4114d8db44530f8f1e1ee4f94ea37e78b5739"
        );

        // Multi-block absorb (>136 bytes) + multi-block squeeze (>136 bytes) split equivalence
        let msg = [0xABu8; 300];
        let mut full = Shake256Stream::from_seed(&msg);
        let mut a = [0u8; 200];
        full.extract(&mut a);

        let mut parts = Shake256Stream::from_parts(&msg[..137], &msg[137..]);
        let mut b = [0u8; 200];
        parts.extract(&mut b[..73]);
        parts.extract(&mut b[73..]);
        assert_eq!(a, b);
    }
}
