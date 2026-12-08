//! SHAKE256 incremental XOF and ChaCha20 AVX2-interleaved PRNG
//! matching PQClean `falcon-512_clean` (`rng.c` / `inner.h`, MIT license).

use sha3::digest::{ExtendableOutput, Update, XofReader};
use sha3::{Shake256, Shake256Reader};
use zeroize::Zeroize;

pub(crate) struct Shake256Stream {
    reader: Shake256Reader,
}

impl Shake256Stream {
    pub(crate) fn from_seed(seed: &[u8]) -> Self {
        let mut h = Shake256::default();
        h.update(seed);
        Self {
            reader: h.finalize_xof(),
        }
    }

    pub(crate) fn from_parts(a: &[u8], b: &[u8]) -> Self {
        let mut h = Shake256::default();
        h.update(a);
        h.update(b);
        Self {
            reader: h.finalize_xof(),
        }
    }

    #[inline]
    pub(crate) fn extract(&mut self, out: &mut [u8]) {
        self.reader.read(out);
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
        let mut tmp = [0u8; 56];
        src.extract(&mut tmp);
        let mut state_d32 = [0u32; 12];
        for (i, word) in state_d32.iter_mut().enumerate() {
            let off = i << 2;
            *word = u32::from_le_bytes([tmp[off], tmp[off + 1], tmp[off + 2], tmp[off + 3]]);
        }
        let tl = u32::from_le_bytes([tmp[48], tmp[49], tmp[50], tmp[51]]) as u64;
        let th = u32::from_le_bytes([tmp[52], tmp[53], tmp[54], tmp[55]]) as u64;
        let counter = tl + (th << 32);
        tmp.zeroize();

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
        for u in 0..8usize {
            let mut state = [0u32; 16];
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
