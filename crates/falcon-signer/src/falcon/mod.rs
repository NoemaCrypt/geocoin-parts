//! Pure-Rust PQClean Falcon-512 CLEAN implementation matching GeoCoin L1 (`falcon512.cpp`).

pub(crate) mod codec;
pub(crate) mod common;
pub(crate) mod fft;
pub(crate) mod fpr;
pub(crate) mod keygen;
pub(crate) mod rng;
pub(crate) mod sign;
pub(crate) mod tables;
pub(crate) mod vrfy;

use rand::RngCore;
use rand::rngs::OsRng;
use zeroize::Zeroizing;

use codec::{
    MAX_FG_BITS, MAX_FG_UPPER_BITS, comp_decode, comp_encode, modq_decode, modq_encode,
    trim_i8_decode, trim_i8_encode,
};
use common::hash_to_point_ct;
use keygen::keygen;
use rng::Shake256Stream;
use sign::sign_dyn;
use vrfy::{complete_private, to_ntt_monty, verify_raw};

pub const LOGN: u32 = 9;
pub const N: usize = 512;
pub const NONCE_LEN: usize = 40;
pub const PUBLIC_KEY_BYTES: usize = 897;
pub const SECRET_KEY_BYTES: usize = 1281;
pub const MAX_SIG_BYTES: usize = 752;
pub const PADDED_SIG_BYTES: usize = 666;

/// Deterministically expanded Falcon-512 keypair derived from a 32-byte seed.
/// Secret key material is scrubbed on drop.
pub struct ExpandedKeyPair {
    pub public_key: [u8; PUBLIC_KEY_BYTES],
    pub secret_key: Zeroizing<[u8; SECRET_KEY_BYTES]>,
}

impl ExpandedKeyPair {
    pub fn valid(&self) -> bool {
        self.public_key[0] == (LOGN as u8) && self.secret_key[0] == (0x50 + LOGN as u8)
    }

    /// Deterministically derives the exact PQClean Falcon-512 CLEAN keypair from a 32-byte seed,
    /// matching `geocoin::crypto::falcon512::expand_keypair_from_seed32` bit-for-bit.
    pub fn from_seed32(seed32: &[u8; 32]) -> Result<Self, &'static str> {
        let mut seed48 = Zeroizing::new([0u8; 48]);
        {
            let mut expander = Shake256Stream::from_seed(seed32);
            expander.extract(seed48.as_mut());
        }

        let mut f = Zeroizing::new([0i8; N]);
        let mut g = Zeroizing::new([0i8; N]);
        let mut f_big = Zeroizing::new([0i8; N]);
        let mut h = [0u16; N];

        let mut rng = Shake256Stream::from_seed(seed48.as_ref());
        keygen(
            &mut rng,
            f.as_mut(),
            g.as_mut(),
            f_big.as_mut(),
            &mut h,
            LOGN,
        );

        let mut sk = Zeroizing::new([0u8; SECRET_KEY_BYTES]);
        sk[0] = 0x50 + (LOGN as u8);
        let mut u = 1usize;
        let v = trim_i8_encode(
            &mut sk[u..],
            f.as_ref(),
            LOGN,
            u32::from(MAX_FG_BITS[LOGN as usize]),
        );
        if v == 0 {
            return Err("failed to encode Falcon secret polynomial f");
        }
        u += v;
        let v = trim_i8_encode(
            &mut sk[u..],
            g.as_ref(),
            LOGN,
            u32::from(MAX_FG_BITS[LOGN as usize]),
        );
        if v == 0 {
            return Err("failed to encode Falcon secret polynomial g");
        }
        u += v;
        let v = trim_i8_encode(
            &mut sk[u..],
            f_big.as_ref(),
            LOGN,
            u32::from(MAX_FG_UPPER_BITS[LOGN as usize]),
        );
        if v == 0 {
            return Err("failed to encode Falcon secret polynomial F");
        }
        u += v;
        if u != SECRET_KEY_BYTES {
            return Err("unexpected Falcon secret key length");
        }

        let mut pk = [0u8; PUBLIC_KEY_BYTES];
        pk[0] = LOGN as u8;
        let v = modq_encode(&mut pk[1..], &h, LOGN);
        if v != PUBLIC_KEY_BYTES - 1 {
            return Err("failed to encode Falcon public key");
        }

        Ok(Self {
            public_key: pk,
            secret_key: sk,
        })
    }

    /// Signs a 32-byte digest with fresh OS randomness (40-byte nonce + 48-byte signing RNG seed).
    pub fn sign_digest32(&self, msg32: &[u8; 32]) -> Result<Vec<u8>, &'static str> {
        let mut nonce = [0u8; NONCE_LEN];
        let mut seed = Zeroizing::new([0u8; 48]);
        OsRng.fill_bytes(&mut nonce);
        OsRng.fill_bytes(seed.as_mut());
        self.sign_digest32_with_randomness(msg32, &nonce, &seed)
    }

    /// Signs a 32-byte digest with explicit nonce and signing RNG seed (used by deterministic tests).
    pub(crate) fn sign_digest32_with_randomness(
        &self,
        msg32: &[u8; 32],
        nonce: &[u8; NONCE_LEN],
        seed: &[u8; 48],
    ) -> Result<Vec<u8>, &'static str> {
        if !self.valid() {
            return Err("invalid Falcon keypair");
        }

        let sk = self.secret_key.as_ref();
        let mut f = Zeroizing::new([0i8; N]);
        let mut g = Zeroizing::new([0i8; N]);
        let mut f_big = Zeroizing::new([0i8; N]);
        let mut g_big = Zeroizing::new([0i8; N]);

        let mut u = 1usize;
        let v = trim_i8_decode(
            f.as_mut(),
            LOGN,
            u32::from(MAX_FG_BITS[LOGN as usize]),
            &sk[u..],
        );
        if v == 0 {
            return Err("failed to decode Falcon secret polynomial f");
        }
        u += v;
        let v = trim_i8_decode(
            g.as_mut(),
            LOGN,
            u32::from(MAX_FG_BITS[LOGN as usize]),
            &sk[u..],
        );
        if v == 0 {
            return Err("failed to decode Falcon secret polynomial g");
        }
        u += v;
        let v = trim_i8_decode(
            f_big.as_mut(),
            LOGN,
            u32::from(MAX_FG_UPPER_BITS[LOGN as usize]),
            &sk[u..],
        );
        if v == 0 {
            return Err("failed to decode Falcon secret polynomial F");
        }
        u += v;
        if u != SECRET_KEY_BYTES {
            return Err("invalid Falcon secret key encoding");
        }
        if !complete_private(g_big.as_mut(), f.as_ref(), g.as_ref(), f_big.as_ref(), LOGN) {
            return Err("failed to complete Falcon private basis G");
        }

        let mut hm = [0u16; N];
        {
            let mut sc = Shake256Stream::from_parts(nonce, msg32);
            hash_to_point_ct(&mut sc, &mut hm, LOGN);
        }

        let mut sig_poly = Zeroizing::new([0i16; N]);
        let mut sig = vec![0u8; MAX_SIG_BYTES];
        sig[0] = 0x30 + (LOGN as u8);
        sig[1..1 + NONCE_LEN].copy_from_slice(nonce);

        // Matches PQClean `do_sign_dyn` + `comp_encode` retry loop reusing the same Shake256Stream.
        let mut rng = Shake256Stream::from_seed(seed);
        let vlen = loop {
            sign_dyn(
                sig_poly.as_mut(),
                &mut rng,
                f.as_ref(),
                g.as_ref(),
                f_big.as_ref(),
                g_big.as_ref(),
                &hm,
                LOGN,
            );
            let len = comp_encode(&mut sig[1 + NONCE_LEN..], sig_poly.as_ref(), LOGN);
            if len != 0 {
                break len;
            }
        };
        sig.truncate(1 + NONCE_LEN + vlen);
        Ok(sig)
    }
}

/// Checks minimal (canonical) Falcon-512 compressed signature encoding
/// matching `geocoin::crypto::falcon512::is_canonical_signature_encoding`.
pub fn is_canonical_signature_encoding(signature: &[u8]) -> bool {
    const HEADER_AND_NONCE: usize = 1 + NONCE_LEN;
    if signature.len() <= HEADER_AND_NONCE
        || signature.len() > MAX_SIG_BYTES
        || signature[0] != 0x30 + (LOGN as u8)
    {
        return false;
    }
    let mut coeffs = [0i16; N];
    let encoded = &signature[HEADER_AND_NONCE..];
    comp_decode(&mut coeffs, LOGN, encoded) == encoded.len()
}

/// Verifies a Falcon-512 signature over a 32-byte digest matching `falcon512::verify_digest32`.
pub fn verify_digest32(
    msg32: &[u8; 32],
    public_key: &[u8],
    signature: &[u8],
    require_canonical: bool,
) -> bool {
    if public_key.len() != PUBLIC_KEY_BYTES || public_key[0] != (LOGN as u8) {
        return false;
    }
    if signature.len() <= 1 + NONCE_LEN
        || signature.len() > MAX_SIG_BYTES
        || signature[0] != 0x30 + (LOGN as u8)
    {
        return false;
    }

    let nonce = &signature[1..1 + NONCE_LEN];
    let sigbuf = &signature[1 + NONCE_LEN..];

    let mut sig_poly = [0i16; N];
    let consumed = comp_decode(&mut sig_poly, LOGN, sigbuf);
    if consumed == 0 {
        return false;
    }
    if consumed != sigbuf.len() {
        if require_canonical {
            return false;
        }
        if sigbuf.len() == PADDED_SIG_BYTES - NONCE_LEN - 1 {
            if sigbuf[consumed..].iter().any(|&b| b != 0) {
                return false;
            }
        } else {
            return false;
        }
    }

    let mut h = [0u16; N];
    if modq_decode(&mut h, LOGN, &public_key[1..]) != PUBLIC_KEY_BYTES - 1 {
        return false;
    }
    to_ntt_monty(&mut h, LOGN);

    let mut hm = [0u16; N];
    {
        let mut sc = Shake256Stream::from_parts(nonce, msg32);
        hash_to_point_ct(&mut sc, &mut hm, LOGN);
    }

    verify_raw(&hm, &sig_poly, &h, LOGN)
}
