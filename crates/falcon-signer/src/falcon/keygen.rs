//! Deterministic Falcon-512 CLEAN key generation (`keygen`) and NTRU equation solver
//! matching PQClean `falcon-512_clean` (`keygen.c`, MIT license) bit-for-bit.

use zeroize::{Zeroize, Zeroizing};

use super::codec::{MAX_FG_BITS, MAX_FG_UPPER_BITS};
use super::fft::{
    fft, ifft, poly_add, poly_add_muladj_fft, poly_adj_fft, poly_div_autoadj_fft,
    poly_invnorm2_fft, poly_mul_autoadj_fft, poly_mul_fft, poly_mulconst, poly_sub,
};
use super::fpr::{
    FPR_BNORM_MAX, FPR_MTWO31M1, FPR_MTWO63M1, FPR_ONE, FPR_ONEHALF, FPR_PTWO31, FPR_PTWO31M1,
    FPR_PTWO63M1, FPR_Q, FPR_TWO, FPR_ZERO, Fpr, fpr_add, fpr_lt, fpr_mul, fpr_of, fpr_rint,
    fpr_sqr,
};
use super::rng::Shake256Stream;
use super::tables::{PRIMES, REV10, SmallPrime};
use super::vrfy::compute_public;

const MAX_BL_SMALL: [usize; 11] = [1, 1, 2, 2, 4, 7, 14, 27, 53, 106, 209];
const MAX_BL_LARGE: [usize; 10] = [2, 2, 5, 7, 12, 21, 40, 78, 157, 308];

const BITLENGTH: [(i32, i32); 11] = [
    (4, 0),
    (11, 1),
    (24, 1),
    (50, 1),
    (102, 1),
    (202, 2),
    (401, 4),
    (794, 5),
    (1577, 8),
    (3138, 13),
    (6308, 25),
];

const DEPTH_INT_FG: u32 = 4;

const GAUSS_1024_12289: [u64; 27] = [
    1_283_868_770_400_643_928,
    6_416_574_995_475_331_444,
    4_078_260_278_032_692_663,
    2_353_523_259_288_686_585,
    1_227_179_971_273_316_331,
    575_931_623_374_121_527,
    242_543_240_509_105_209,
    91_437_049_221_049_666,
    30_799_446_349_977_173,
    9_255_276_791_179_340,
    2_478_152_334_826_140,
    590_642_893_610_164,
    125_206_034_929_641,
    23_590_435_911_403,
    3_948_334_035_941,
    586_753_615_614,
    77_391_054_539,
    9_056_793_210,
    940_121_950,
    86_539_696,
    7_062_824,
    510_971,
    32_764,
    1_862,
    94,
    4,
    0,
];

// =========================================================================
// Modular arithmetic modulo small 31-bit primes p (2^30 < p < 2^31)
// =========================================================================

#[inline]
fn modp_set(x: i32, p: u32) -> u32 {
    let mut w = x as u32;
    w = w.wrapping_add(p & (w >> 31).wrapping_neg());
    w
}

#[inline]
fn modp_norm(x: u32, p: u32) -> i32 {
    x.wrapping_sub(p & ((x.wrapping_sub((p + 1) >> 1) >> 31).wrapping_sub(1))) as i32
}

fn modp_ninv31(p: u32) -> u32 {
    let mut y = 2u32.wrapping_sub(p);
    y = y.wrapping_mul(2u32.wrapping_sub(p.wrapping_mul(y)));
    y = y.wrapping_mul(2u32.wrapping_sub(p.wrapping_mul(y)));
    y = y.wrapping_mul(2u32.wrapping_sub(p.wrapping_mul(y)));
    y = y.wrapping_mul(2u32.wrapping_sub(p.wrapping_mul(y)));
    0x7FFF_FFFFu32 & y.wrapping_neg()
}

#[inline]
fn modp_r(p: u32) -> u32 {
    (1u32 << 31).wrapping_sub(p)
}

#[inline]
fn modp_add(a: u32, b: u32, p: u32) -> u32 {
    let mut d = a.wrapping_add(b).wrapping_sub(p);
    d = d.wrapping_add(p & (d >> 31).wrapping_neg());
    d
}

#[inline]
fn modp_sub(a: u32, b: u32, p: u32) -> u32 {
    let mut d = a.wrapping_sub(b);
    d = d.wrapping_add(p & (d >> 31).wrapping_neg());
    d
}

#[inline]
fn modp_montymul(a: u32, b: u32, p: u32, p0i: u32) -> u32 {
    let z = u64::from(a).wrapping_mul(u64::from(b));
    let w = (z.wrapping_mul(u64::from(p0i)) & 0x7FFF_FFFFu64).wrapping_mul(u64::from(p));
    let mut d = ((z.wrapping_add(w) >> 31) as u32).wrapping_sub(p);
    d = d.wrapping_add(p & (d >> 31).wrapping_neg());
    d
}

fn modp_r2(p: u32, p0i: u32) -> u32 {
    let mut z = modp_r(p);
    z = modp_add(z, z, p);
    z = modp_montymul(z, z, p, p0i);
    z = modp_montymul(z, z, p, p0i);
    z = modp_montymul(z, z, p, p0i);
    z = modp_montymul(z, z, p, p0i);
    z = modp_montymul(z, z, p, p0i);
    z.wrapping_add(p & (z & 1).wrapping_neg()) >> 1
}

#[inline]
fn modp_rx(mut x: u32, p: u32, p0i: u32, r2: u32) -> u32 {
    x = x.wrapping_sub(1);
    let mut r = r2;
    let mut z = modp_r(p);
    let mut i = 0u32;
    while (1u32 << i) <= x {
        if (x & (1u32 << i)) != 0 {
            z = modp_montymul(z, r, p, p0i);
        }
        r = modp_montymul(r, r, p, p0i);
        i += 1;
    }
    z
}

fn modp_div(a: u32, b: u32, p: u32, p0i: u32, r: u32) -> u32 {
    let e = p - 2;
    let mut z = r;
    for i in (0..=30).rev() {
        z = modp_montymul(z, z, p, p0i);
        let z2 = modp_montymul(z, b, p, p0i);
        z ^= (z ^ z2) & ((e >> i) & 1).wrapping_neg();
    }
    z = modp_montymul(z, 1, p, p0i);
    modp_montymul(a, z, p, p0i)
}

fn modp_mkgm2(gm: &mut [u32], igm: &mut [u32], logn: u32, mut g: u32, p: u32, p0i: u32) {
    let n = 1usize << logn;
    let r2 = modp_r2(p, p0i);
    g = modp_montymul(g, r2, p, p0i);
    for _ in logn..10 {
        g = modp_montymul(g, g, p, p0i);
    }
    let ig = modp_div(r2, g, p, p0i, modp_r(p));
    let k = 10 - logn;
    let mut x1 = modp_r(p);
    let mut x2 = x1;
    for u in 0..n {
        let v = usize::from(REV10[u << k]);
        gm[v] = x1;
        igm[v] = x2;
        x1 = modp_montymul(x1, g, p, p0i);
        x2 = modp_montymul(x2, ig, p, p0i);
    }
}

fn modp_ntt2_ext(
    a: &mut [u32],
    base: usize,
    stride: usize,
    gm: &[u32],
    logn: u32,
    p: u32,
    p0i: u32,
) {
    if logn == 0 {
        return;
    }
    let n = 1usize << logn;
    let mut t = n;
    let mut m = 1usize;
    while m < n {
        let ht = t >> 1;
        let mut v1 = 0usize;
        for u in 0..m {
            let s = gm[m + u];
            let mut idx1 = base + v1 * stride;
            let mut idx2 = idx1 + ht * stride;
            for _ in 0..ht {
                let x = a[idx1];
                let y = modp_montymul(a[idx2], s, p, p0i);
                a[idx1] = modp_add(x, y, p);
                a[idx2] = modp_sub(x, y, p);
                idx1 += stride;
                idx2 += stride;
            }
            v1 += t;
        }
        t = ht;
        m <<= 1;
    }
}

fn modp_intt2_ext(
    a: &mut [u32],
    base: usize,
    stride: usize,
    igm: &[u32],
    logn: u32,
    p: u32,
    p0i: u32,
) {
    if logn == 0 {
        return;
    }
    let n = 1usize << logn;
    let mut t = 1usize;
    let mut m = n;
    while m > 1 {
        let hm = m >> 1;
        let dt = t << 1;
        let mut v1 = 0usize;
        for u in 0..hm {
            let s = igm[hm + u];
            let mut idx1 = base + v1 * stride;
            let mut idx2 = idx1 + t * stride;
            for _ in 0..t {
                let x = a[idx1];
                let y = a[idx2];
                a[idx1] = modp_add(x, y, p);
                a[idx2] = modp_montymul(modp_sub(x, y, p), s, p, p0i);
                idx1 += stride;
                idx2 += stride;
            }
            v1 += dt;
        }
        t = dt;
        m = hm;
    }
    let ni = 1u32 << (31 - logn);
    let mut idx = base;
    for _ in 0..n {
        a[idx] = modp_montymul(a[idx], ni, p, p0i);
        idx += stride;
    }
}

#[inline]
fn modp_ntt2(a: &mut [u32], gm: &[u32], logn: u32, p: u32, p0i: u32) {
    modp_ntt2_ext(a, 0, 1, gm, logn, p, p0i);
}

#[inline]
fn modp_intt2(a: &mut [u32], igm: &[u32], logn: u32, p: u32, p0i: u32) {
    modp_intt2_ext(a, 0, 1, igm, logn, p, p0i);
}

fn modp_poly_rec_res(f: &mut [u32], logn: u32, p: u32, p0i: u32, r2: u32) {
    let hn = 1usize << (logn - 1);
    for u in 0..hn {
        let w0 = f[u << 1];
        let w1 = f[(u << 1) + 1];
        f[u] = modp_montymul(modp_montymul(w0, w1, p, p0i), r2, p, p0i);
    }
}

// =========================================================================
// Big integer arithmetic over 31-bit limbs
// =========================================================================

fn zint_sub(a: &mut [u32], b: &[u32], len: usize, ctl: u32) -> u32 {
    let mut cc = 0u32;
    let m = ctl.wrapping_neg();
    for u in 0..len {
        let mut aw = a[u];
        let w = aw.wrapping_sub(b[u]).wrapping_sub(cc);
        cc = w >> 31;
        aw ^= ((w & 0x7FFF_FFFF) ^ aw) & m;
        a[u] = aw;
    }
    cc
}

fn zint_mul_small(m: &mut [u32], mlen: usize, x: u32) -> u32 {
    let mut cc = 0u32;
    for slot in &mut m[..mlen] {
        let z = u64::from(*slot)
            .wrapping_mul(u64::from(x))
            .wrapping_add(u64::from(cc));
        *slot = (z as u32) & 0x7FFF_FFFF;
        cc = (z >> 31) as u32;
    }
    cc
}

fn zint_mod_small_unsigned(d: &[u32], dlen: usize, p: u32, p0i: u32, r2: u32) -> u32 {
    let mut x = 0u32;
    let mut u = dlen;
    while u > 0 {
        u -= 1;
        x = modp_montymul(x, r2, p, p0i);
        let mut w = d[u].wrapping_sub(p);
        w = w.wrapping_add(p & (w >> 31).wrapping_neg());
        x = modp_add(x, w, p);
    }
    x
}

fn zint_mod_small_signed(d: &[u32], dlen: usize, p: u32, p0i: u32, r2: u32, rx: u32) -> u32 {
    if dlen == 0 {
        return 0;
    }
    let z = zint_mod_small_unsigned(d, dlen, p, p0i, r2);
    modp_sub(z, rx & (d[dlen - 1] >> 30).wrapping_neg(), p)
}

fn zint_add_mul_small(x: &mut [u32], y: &[u32], len: usize, s: u32) {
    let mut cc = 0u32;
    for u in 0..len {
        let xw = x[u];
        let yw = y[u];
        let z = u64::from(yw)
            .wrapping_mul(u64::from(s))
            .wrapping_add(u64::from(xw))
            .wrapping_add(u64::from(cc));
        x[u] = (z as u32) & 0x7FFF_FFFF;
        cc = (z >> 31) as u32;
    }
    x[len] = cc;
}

fn zint_norm_zero(x: &mut [u32], p: &[u32], len: usize) {
    let mut r = 0u32;
    let mut bb = 0u32;
    let mut u = len;
    while u > 0 {
        u -= 1;
        let wx = x[u];
        let wp = (p[u] >> 1) | (bb << 30);
        bb = p[u] & 1;

        let cc = wp.wrapping_sub(wx);
        let cc = (cc.wrapping_neg() >> 31) | (cc >> 31).wrapping_neg();
        r |= cc & (r & 1).wrapping_sub(1);
    }
    zint_sub(x, p, len, r >> 31);
}

fn zint_rebuild_crt(
    xx: &mut [u32],
    xlen: usize,
    xstride: usize,
    num: usize,
    primes: &[SmallPrime],
    normalize_signed: bool,
) {
    let mut tmp = vec![0u32; xlen];
    tmp[0] = primes[0].p;
    for u in 1..xlen {
        let p = primes[u].p;
        let s = primes[u].s;
        let p0i = modp_ninv31(p);
        let r2 = modp_r2(p, p0i);

        for v in 0..num {
            let off = v * xstride;
            let x = &mut xx[off..off + xlen];
            let xp = x[u];
            let xq = zint_mod_small_unsigned(x, u, p, p0i, r2);
            let xr = modp_montymul(s, modp_sub(xp, xq, p), p, p0i);
            zint_add_mul_small(x, &tmp, u, xr);
        }

        tmp[u] = zint_mul_small(&mut tmp, u, p);
    }

    if normalize_signed {
        for v in 0..num {
            let off = v * xstride;
            zint_norm_zero(&mut xx[off..off + xlen], &tmp, xlen);
        }
    }
}

fn zint_negate(a: &mut [u32], len: usize, ctl: u32) {
    let mut cc = ctl;
    let m = ctl.wrapping_neg() >> 1;
    for slot in &mut a[..len] {
        let aw = (*slot ^ m).wrapping_add(cc);
        *slot = aw & 0x7FFF_FFFF;
        cc = aw >> 31;
    }
}

fn zint_co_reduce(
    a: &mut [u32],
    b: &mut [u32],
    len: usize,
    xa: i64,
    xb: i64,
    ya: i64,
    yb: i64,
) -> u32 {
    let mut cca = 0i64;
    let mut ccb = 0i64;
    for u in 0..len {
        let wa = u64::from(a[u]);
        let wb = u64::from(b[u]);
        let za = wa
            .wrapping_mul(xa as u64)
            .wrapping_add(wb.wrapping_mul(xb as u64))
            .wrapping_add(cca as u64);
        let zb = wa
            .wrapping_mul(ya as u64)
            .wrapping_add(wb.wrapping_mul(yb as u64))
            .wrapping_add(ccb as u64);
        if u > 0 {
            a[u - 1] = (za as u32) & 0x7FFF_FFFF;
            b[u - 1] = (zb as u32) & 0x7FFF_FFFF;
        }
        cca = (za as i64) >> 31;
        ccb = (zb as i64) >> 31;
    }
    a[len - 1] = cca as u32;
    b[len - 1] = ccb as u32;

    let nega = ((cca as u64) >> 63) as u32;
    let negb = ((ccb as u64) >> 63) as u32;
    zint_negate(a, len, nega);
    zint_negate(b, len, negb);
    nega | (negb << 1)
}

fn zint_finish_mod(a: &mut [u32], len: usize, m: &[u32], neg: u32) {
    let mut cc = 0u32;
    for u in 0..len {
        cc = a[u].wrapping_sub(m[u]).wrapping_sub(cc) >> 31;
    }
    let xm = neg.wrapping_neg() >> 1;
    let ym = (neg | (1u32.wrapping_sub(cc))).wrapping_neg();
    cc = neg;
    for u in 0..len {
        let aw = a[u];
        let mw = (m[u] ^ xm) & ym;
        let aw = aw.wrapping_sub(mw).wrapping_sub(cc);
        a[u] = aw & 0x7FFF_FFFF;
        cc = aw >> 31;
    }
}

#[allow(clippy::too_many_arguments)]
fn zint_co_reduce_mod(
    a: &mut [u32],
    b: &mut [u32],
    m: &[u32],
    len: usize,
    m0i: u32,
    xa: i64,
    xb: i64,
    ya: i64,
    yb: i64,
) {
    let mut cca = 0i64;
    let mut ccb = 0i64;
    let fa = (a[0]
        .wrapping_mul(xa as u32)
        .wrapping_add(b[0].wrapping_mul(xb as u32)))
    .wrapping_mul(m0i)
        & 0x7FFF_FFFF;
    let fb = (a[0]
        .wrapping_mul(ya as u32)
        .wrapping_add(b[0].wrapping_mul(yb as u32)))
    .wrapping_mul(m0i)
        & 0x7FFF_FFFF;
    for u in 0..len {
        let wa = u64::from(a[u]);
        let wb = u64::from(b[u]);
        let za = wa
            .wrapping_mul(xa as u64)
            .wrapping_add(wb.wrapping_mul(xb as u64))
            .wrapping_add(u64::from(m[u]).wrapping_mul(u64::from(fa)))
            .wrapping_add(cca as u64);
        let zb = wa
            .wrapping_mul(ya as u64)
            .wrapping_add(wb.wrapping_mul(yb as u64))
            .wrapping_add(u64::from(m[u]).wrapping_mul(u64::from(fb)))
            .wrapping_add(ccb as u64);
        if u > 0 {
            a[u - 1] = (za as u32) & 0x7FFF_FFFF;
            b[u - 1] = (zb as u32) & 0x7FFF_FFFF;
        }
        cca = (za as i64) >> 31;
        ccb = (zb as i64) >> 31;
    }
    a[len - 1] = cca as u32;
    b[len - 1] = ccb as u32;

    zint_finish_mod(a, len, m, ((cca as u64) >> 63) as u32);
    zint_finish_mod(b, len, m, ((ccb as u64) >> 63) as u32);
}

fn zint_bezout(u0: &mut [u32], v0: &mut [u32], x: &[u32], y: &[u32], len: usize) -> bool {
    if len == 0 {
        return false;
    }
    let x0i = modp_ninv31(x[0]);
    let y0i = modp_ninv31(y[0]);

    let mut a = Zeroizing::new(x[..len].to_vec());
    let mut b = Zeroizing::new(y[..len].to_vec());
    u0[0] = 1;
    u0[1..len].fill(0);
    v0[..len].fill(0);
    let mut u1 = Zeroizing::new(y[..len].to_vec());
    let mut v1 = Zeroizing::new(x[..len].to_vec());
    v1[0] = v1[0].wrapping_sub(1);

    let mut num = 62u32 * (len as u32) + 30;
    while num >= 30 {
        let mut c0 = u32::MAX;
        let mut c1 = u32::MAX;
        let mut a0 = 0u32;
        let mut a1 = 0u32;
        let mut b0 = 0u32;
        let mut b1 = 0u32;
        let mut j = len;
        while j > 0 {
            j -= 1;
            let aw = a[j];
            let bw = b[j];
            a0 ^= (a0 ^ aw) & c0;
            a1 ^= (a1 ^ aw) & c1;
            b0 ^= (b0 ^ bw) & c0;
            b1 ^= (b1 ^ bw) & c1;
            c1 = c0;
            c0 &= (((aw | bw).wrapping_add(0x7FFF_FFFF)) >> 31).wrapping_sub(1);
        }

        a1 |= a0 & c1;
        a0 &= !c1;
        b1 |= b0 & c1;
        b0 &= !c1;
        let mut a_hi = (u64::from(a0) << 31).wrapping_add(u64::from(a1));
        let mut b_hi = (u64::from(b0) << 31).wrapping_add(u64::from(b1));
        let mut a_lo = a[0];
        let mut b_lo = b[0];

        let mut pa = 1i64;
        let mut pb = 0i64;
        let mut qa = 0i64;
        let mut qb = 1i64;
        for i in 0..31u32 {
            let rz = b_hi.wrapping_sub(a_hi);
            let rt = ((rz ^ ((a_hi ^ b_hi) & (a_hi ^ rz))) >> 63) as u32;

            let oa = (a_lo >> i) & 1;
            let ob = (b_lo >> i) & 1;
            let c_ab = oa & ob & rt;
            let c_ba = oa & ob & (rt ^ 1);
            let c_a = c_ab | (oa ^ 1);

            a_lo = a_lo.wrapping_sub(b_lo & c_ab.wrapping_neg());
            a_hi = a_hi.wrapping_sub(b_hi & u64::from(c_ab).wrapping_neg());
            pa = pa.wrapping_sub(qa & i64::from(c_ab).wrapping_neg());
            pb = pb.wrapping_sub(qb & i64::from(c_ab).wrapping_neg());
            b_lo = b_lo.wrapping_sub(a_lo & c_ba.wrapping_neg());
            b_hi = b_hi.wrapping_sub(a_hi & u64::from(c_ba).wrapping_neg());
            qa = qa.wrapping_sub(pa & i64::from(c_ba).wrapping_neg());
            qb = qb.wrapping_sub(pb & i64::from(c_ba).wrapping_neg());

            a_lo = a_lo.wrapping_add(a_lo & c_a.wrapping_sub(1));
            pa = pa.wrapping_add(pa & i64::from(c_a).wrapping_sub(1));
            pb = pb.wrapping_add(pb & i64::from(c_a).wrapping_sub(1));
            a_hi ^= (a_hi ^ (a_hi >> 1)) & u64::from(c_a).wrapping_neg();
            b_lo = b_lo.wrapping_add(b_lo & c_a.wrapping_neg());
            qa = qa.wrapping_add(qa & i64::from(c_a).wrapping_neg());
            qb = qb.wrapping_add(qb & i64::from(c_a).wrapping_neg());
            b_hi ^= (b_hi ^ (b_hi >> 1)) & u64::from(c_a).wrapping_sub(1);
        }

        let r = zint_co_reduce(&mut a, &mut b, len, pa, pb, qa, qb);
        pa = pa.wrapping_sub(pa.wrapping_add(pa) & i64::from(r & 1).wrapping_neg());
        pb = pb.wrapping_sub(pb.wrapping_add(pb) & i64::from(r & 1).wrapping_neg());
        qa = qa.wrapping_sub(qa.wrapping_add(qa) & i64::from(r >> 1).wrapping_neg());
        qb = qb.wrapping_sub(qb.wrapping_add(qb) & i64::from(r >> 1).wrapping_neg());
        zint_co_reduce_mod(u0, &mut u1, y, len, y0i, pa, pb, qa, qb);
        zint_co_reduce_mod(v0, &mut v1, x, len, x0i, pa, pb, qa, qb);

        num -= 30;
    }

    let mut rc = a[0] ^ 1;
    for &aw in &a[1..len] {
        rc |= aw;
    }
    let ok = (1u32.wrapping_sub((rc | rc.wrapping_neg()) >> 31)) & x[0] & y[0];
    ok != 0
}

fn zint_add_scaled_mul_small(
    x: &mut [u32],
    xlen: usize,
    y: &[u32],
    ylen: usize,
    k: i32,
    sch: u32,
    scl: u32,
) {
    if ylen == 0 {
        return;
    }
    let ysign = (y[ylen - 1] >> 30).wrapping_neg() >> 1;
    let mut tw = 0u32;
    let mut cc = 0i32;
    let sch_usize = sch as usize;
    for (u, xu) in x.iter_mut().enumerate().take(xlen).skip(sch_usize) {
        let v = u - sch_usize;
        let wy = if v < ylen { y[v] } else { ysign };
        let wys = ((wy << scl) & 0x7FFF_FFFF) | tw;
        tw = wy >> (31 - scl);

        let z = i64::from(wys)
            .wrapping_mul(i64::from(k))
            .wrapping_add(i64::from(*xu))
            .wrapping_add(i64::from(cc));
        *xu = (z as u32) & 0x7FFF_FFFF;
        cc = (z >> 31) as i32;
    }
}

fn zint_sub_scaled(x: &mut [u32], xlen: usize, y: &[u32], ylen: usize, sch: u32, scl: u32) {
    if ylen == 0 {
        return;
    }
    let ysign = (y[ylen - 1] >> 30).wrapping_neg() >> 1;
    let mut tw = 0u32;
    let mut cc = 0u32;
    let sch_usize = sch as usize;
    for (u, xu) in x.iter_mut().enumerate().take(xlen).skip(sch_usize) {
        let v = u - sch_usize;
        let wy = if v < ylen { y[v] } else { ysign };
        let wys = ((wy << scl) & 0x7FFF_FFFF) | tw;
        tw = wy >> (31 - scl);

        let w = xu.wrapping_sub(wys).wrapping_sub(cc);
        *xu = w & 0x7FFF_FFFF;
        cc = w >> 31;
    }
}

#[inline]
fn zint_one_to_plain(x: u32) -> i32 {
    let mut w = x;
    w |= (w & 0x4000_0000) << 1;
    w as i32
}

// =========================================================================
// Polynomial helpers for NTRU solving
// =========================================================================

fn poly_big_to_fp(
    d: &mut [Fpr],
    f: &[u32],
    f_start: usize,
    flen: usize,
    fstride: usize,
    logn: u32,
) {
    let n = 1usize << logn;
    if flen == 0 {
        d[..n].fill(FPR_ZERO);
        return;
    }
    for (u, du) in d[..n].iter_mut().enumerate() {
        let slice = &f[f_start + u * fstride..f_start + u * fstride + flen];
        let neg = (slice[flen - 1] >> 30).wrapping_neg();
        let xm = neg >> 1;
        let mut cc = neg & 1;
        let mut x = FPR_ZERO;
        let mut fsc = FPR_ONE;
        for &fv in slice {
            let mut w = (fv ^ xm).wrapping_add(cc);
            cc = w >> 31;
            w &= 0x7FFF_FFFF;
            w = w.wrapping_sub((w << 1) & neg);
            x = fpr_add(x, fpr_mul(fpr_of(i64::from(w as i32)), fsc));
            fsc = fpr_mul(fsc, FPR_PTWO31);
        }
        *du = x;
    }
}

fn poly_big_to_small(d: &mut [i8], s: &[u32], lim: i32, logn: u32) -> bool {
    let n = 1usize << logn;
    for u in 0..n {
        let z = zint_one_to_plain(s[u]);
        if z < -lim || z > lim {
            return false;
        }
        d[u] = z as i8;
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn poly_sub_scaled(
    f_big: &mut [u32],
    f_big_len: usize,
    f_big_stride: usize,
    f: &[u32],
    flen: usize,
    fstride: usize,
    k: &[i32],
    sch: u32,
    scl: u32,
    logn: u32,
) {
    let n = 1usize << logn;
    for (u, &ku) in k.iter().enumerate().take(n) {
        let mut kf = -ku;
        let mut x_idx = u;
        for v in 0..n {
            let x_off = x_idx * f_big_stride;
            let y_off = v * fstride;
            zint_add_scaled_mul_small(
                &mut f_big[x_off..x_off + f_big_len],
                f_big_len,
                &f[y_off..y_off + flen],
                flen,
                kf,
                sch,
                scl,
            );
            if u + v == n - 1 {
                x_idx = 0;
                kf = -kf;
            } else {
                x_idx += 1;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn poly_sub_scaled_ntt(
    f_big: &mut [u32],
    f_big_len: usize,
    f_big_stride: usize,
    f: &[u32],
    flen: usize,
    fstride: usize,
    k: &[i32],
    sch: u32,
    scl: u32,
    logn: u32,
) {
    let n = 1usize << logn;
    let tlen = flen + 1;
    let mut gm = vec![0u32; n];
    let mut igm = vec![0u32; n];
    let mut fk = Zeroizing::new(vec![0u32; n * tlen]);
    let mut t1 = Zeroizing::new(vec![0u32; n]);

    for u in 0..tlen {
        let p = PRIMES[u].p;
        let p0i = modp_ninv31(p);
        let r2 = modp_r2(p, p0i);
        let rx = modp_rx(flen as u32, p, p0i, r2);
        modp_mkgm2(&mut gm, &mut igm, logn, PRIMES[u].g, p, p0i);

        for v in 0..n {
            t1[v] = modp_set(k[v], p);
        }
        modp_ntt2(&mut t1, &gm, logn, p, p0i);

        for v in 0..n {
            let y_off = v * fstride;
            fk[v * tlen + u] = zint_mod_small_signed(&f[y_off..y_off + flen], flen, p, p0i, r2, rx);
        }
        modp_ntt2_ext(&mut fk, u, tlen, &gm, logn, p, p0i);
        for (v, &t1v) in t1.iter().enumerate().take(n) {
            let idx = v * tlen + u;
            fk[idx] = modp_montymul(modp_montymul(t1v, fk[idx], p, p0i), r2, p, p0i);
        }
        modp_intt2_ext(&mut fk, u, tlen, &igm, logn, p, p0i);
    }

    zint_rebuild_crt(&mut fk, tlen, tlen, n, PRIMES, true);

    for u in 0..n {
        let x_off = u * f_big_stride;
        let y_off = u * tlen;
        zint_sub_scaled(
            &mut f_big[x_off..x_off + f_big_len],
            f_big_len,
            &fk[y_off..y_off + tlen],
            tlen,
            sch,
            scl,
        );
    }
}

#[inline]
fn get_rng_u64(rng: &mut Shake256Stream) -> u64 {
    let mut tmp = [0u8; 8];
    rng.extract(&mut tmp);
    u64::from_le_bytes(tmp)
}

fn mkgauss(rng: &mut Shake256Stream, logn: u32) -> i32 {
    let g = 1u32 << (10 - logn);
    let mut val = 0i32;
    for _ in 0..g {
        let r = get_rng_u64(rng);
        let neg = (r >> 63) as u32;
        let r = r & !(1u64 << 63);
        let mut f = (r.wrapping_sub(GAUSS_1024_12289[0]) >> 63) as u32;

        let mut v = 0u32;
        let r = get_rng_u64(rng) & !(1u64 << 63);
        for (k, &gk) in GAUSS_1024_12289.iter().enumerate().skip(1) {
            let t = ((r.wrapping_sub(gk) >> 63) as u32) ^ 1;
            v |= (k as u32) & (t & (f ^ 1)).wrapping_neg();
            f |= t;
        }
        v = (v ^ neg.wrapping_neg()).wrapping_add(neg);
        val = val.wrapping_add(v as i32);
    }
    val
}

fn poly_small_sqnorm(f: &[i8], logn: u32) -> u32 {
    let n = 1usize << logn;
    let mut s = 0u32;
    let mut ng = 0u32;
    for &fv in &f[..n] {
        let z = i32::from(fv);
        s = s.wrapping_add((z * z) as u32);
        ng |= s;
    }
    s | (ng >> 31).wrapping_neg()
}

fn poly_small_to_fp(x: &mut [Fpr], f: &[i8], logn: u32) {
    let n = 1usize << logn;
    for u in 0..n {
        x[u] = fpr_of(i64::from(f[u]));
    }
}

fn make_fg_step(
    fs_in: &[u32],
    gs_in: &[u32],
    logn: u32,
    depth: u32,
    in_ntt: bool,
    out_ntt: bool,
) -> (Vec<u32>, Vec<u32>) {
    let n = 1usize << logn;
    let hn = n >> 1;
    let slen = MAX_BL_SMALL[depth as usize];
    let tlen = MAX_BL_SMALL[(depth + 1) as usize];

    let mut fd = vec![0u32; hn * tlen];
    let mut gd = vec![0u32; hn * tlen];
    let mut fs = Zeroizing::new(fs_in[..n * slen].to_vec());
    let mut gs = Zeroizing::new(gs_in[..n * slen].to_vec());
    let mut gm = vec![0u32; n];
    let mut igm = vec![0u32; n];
    let mut t1 = Zeroizing::new(vec![0u32; n]);

    for u in 0..slen {
        let p = PRIMES[u].p;
        let p0i = modp_ninv31(p);
        let r2 = modp_r2(p, p0i);
        modp_mkgm2(&mut gm, &mut igm, logn, PRIMES[u].g, p, p0i);

        for v in 0..n {
            t1[v] = fs[v * slen + u];
        }
        if !in_ntt {
            modp_ntt2(&mut t1, &gm, logn, p, p0i);
        }
        for v in 0..hn {
            let w0 = t1[v << 1];
            let w1 = t1[(v << 1) + 1];
            fd[v * tlen + u] = modp_montymul(modp_montymul(w0, w1, p, p0i), r2, p, p0i);
        }
        if in_ntt {
            modp_intt2_ext(&mut fs, u, slen, &igm, logn, p, p0i);
        }

        for v in 0..n {
            t1[v] = gs[v * slen + u];
        }
        if !in_ntt {
            modp_ntt2(&mut t1, &gm, logn, p, p0i);
        }
        for v in 0..hn {
            let w0 = t1[v << 1];
            let w1 = t1[(v << 1) + 1];
            gd[v * tlen + u] = modp_montymul(modp_montymul(w0, w1, p, p0i), r2, p, p0i);
        }
        if in_ntt {
            modp_intt2_ext(&mut gs, u, slen, &igm, logn, p, p0i);
        }

        if !out_ntt {
            modp_intt2_ext(&mut fd, u, tlen, &igm, logn - 1, p, p0i);
            modp_intt2_ext(&mut gd, u, tlen, &igm, logn - 1, p, p0i);
        }
    }

    zint_rebuild_crt(&mut fs, slen, slen, n, PRIMES, true);
    zint_rebuild_crt(&mut gs, slen, slen, n, PRIMES, true);

    for u in slen..tlen {
        let p = PRIMES[u].p;
        let p0i = modp_ninv31(p);
        let r2 = modp_r2(p, p0i);
        let rx = modp_rx(slen as u32, p, p0i, r2);
        modp_mkgm2(&mut gm, &mut igm, logn, PRIMES[u].g, p, p0i);

        for (v, t1v) in t1.iter_mut().enumerate().take(n) {
            let off = v * slen;
            *t1v = zint_mod_small_signed(&fs[off..off + slen], slen, p, p0i, r2, rx);
        }
        modp_ntt2(&mut t1, &gm, logn, p, p0i);
        for v in 0..hn {
            let w0 = t1[v << 1];
            let w1 = t1[(v << 1) + 1];
            fd[v * tlen + u] = modp_montymul(modp_montymul(w0, w1, p, p0i), r2, p, p0i);
        }

        for (v, t1v) in t1.iter_mut().enumerate().take(n) {
            let off = v * slen;
            *t1v = zint_mod_small_signed(&gs[off..off + slen], slen, p, p0i, r2, rx);
        }
        modp_ntt2(&mut t1, &gm, logn, p, p0i);
        for v in 0..hn {
            let w0 = t1[v << 1];
            let w1 = t1[(v << 1) + 1];
            gd[v * tlen + u] = modp_montymul(modp_montymul(w0, w1, p, p0i), r2, p, p0i);
        }

        if !out_ntt {
            modp_intt2_ext(&mut fd, u, tlen, &igm, logn - 1, p, p0i);
            modp_intt2_ext(&mut gd, u, tlen, &igm, logn - 1, p, p0i);
        }
    }

    (fd, gd)
}

fn make_fg(f: &[i8], g: &[i8], logn: u32, depth: u32, out_ntt: bool) -> (Vec<u32>, Vec<u32>) {
    let n = 1usize << logn;
    let p0 = PRIMES[0].p;
    let mut ft = vec![0u32; n];
    let mut gt = vec![0u32; n];
    for u in 0..n {
        ft[u] = modp_set(i32::from(f[u]), p0);
        gt[u] = modp_set(i32::from(g[u]), p0);
    }

    if depth == 0 && out_ntt {
        let p0i = modp_ninv31(p0);
        let mut gm = vec![0u32; n];
        let mut igm = vec![0u32; n];
        modp_mkgm2(&mut gm, &mut igm, logn, PRIMES[0].g, p0, p0i);
        modp_ntt2(&mut ft, &gm, logn, p0, p0i);
        modp_ntt2(&mut gt, &gm, logn, p0, p0i);
        return (ft, gt);
    }
    if depth == 0 {
        return (ft, gt);
    }
    if depth == 1 {
        return make_fg_step(&ft, &gt, logn, 0, false, out_ntt);
    }

    let (mut cur_f, mut cur_g) = make_fg_step(&ft, &gt, logn, 0, false, true);
    for d in 1..(depth - 1) {
        let (nf, ng) = make_fg_step(&cur_f, &cur_g, logn - d, d, true, true);
        cur_f.zeroize();
        cur_g.zeroize();
        cur_f = nf;
        cur_g = ng;
    }
    let res = make_fg_step(&cur_f, &cur_g, logn - depth + 1, depth - 1, true, out_ntt);
    cur_f.zeroize();
    cur_g.zeroize();
    res
}

fn solve_ntru_deepest(logn_top: u32, f: &[i8], g: &[i8]) -> Option<(Vec<u32>, Vec<u32>)> {
    let len = MAX_BL_SMALL[logn_top as usize];
    let (mut fp, mut gp) = make_fg(f, g, logn_top, logn_top, false);

    zint_rebuild_crt(&mut fp, len, len, 1, PRIMES, false);
    zint_rebuild_crt(&mut gp, len, len, 1, PRIMES, false);

    let mut f_big = vec![0u32; len];
    let mut g_big = vec![0u32; len];
    if !zint_bezout(&mut g_big, &mut f_big, &fp, &gp, len) {
        fp.zeroize();
        gp.zeroize();
        return None;
    }

    let q = 12289u32;
    let ok = zint_mul_small(&mut f_big, len, q) == 0 && zint_mul_small(&mut g_big, len, q) == 0;
    fp.zeroize();
    gp.zeroize();
    if ok {
        Some((f_big, g_big))
    } else {
        f_big.zeroize();
        g_big.zeroize();
        None
    }
}

fn solve_ntru_intermediate(
    logn_top: u32,
    f: &[i8],
    g: &[i8],
    depth: u32,
    fd: &[u32],
    gd: &[u32],
) -> Option<(Vec<u32>, Vec<u32>)> {
    let logn = logn_top - depth;
    let n = 1usize << logn;
    let hn = n >> 1;

    let slen = MAX_BL_SMALL[depth as usize];
    let dlen = MAX_BL_SMALL[(depth + 1) as usize];
    let llen = MAX_BL_LARGE[depth as usize];

    let (ft, gt) = make_fg(f, g, logn_top, depth, true);
    let mut ft = Zeroizing::new(ft);
    let mut gt = Zeroizing::new(gt);
    let mut f_t = Zeroizing::new(vec![0u32; n * llen]);
    let mut g_t = Zeroizing::new(vec![0u32; n * llen]);

    for u in 0..llen {
        let p = PRIMES[u].p;
        let p0i = modp_ninv31(p);
        let r2 = modp_r2(p, p0i);
        let rx = modp_rx(dlen as u32, p, p0i, r2);
        for v in 0..hn {
            let xs = &fd[v * dlen..v * dlen + dlen];
            let ys = &gd[v * dlen..v * dlen + dlen];
            f_t[v * llen + u] = zint_mod_small_signed(xs, dlen, p, p0i, r2, rx);
            g_t[v * llen + u] = zint_mod_small_signed(ys, dlen, p, p0i, r2, rx);
        }
    }

    let mut gm = vec![0u32; n];
    let mut igm = vec![0u32; n];
    let mut fx = vec![0u32; n];
    let mut gx = vec![0u32; n];
    let mut fp_buf = vec![0u32; hn];
    let mut gp_buf = vec![0u32; hn];

    for u in 0..llen {
        let p = PRIMES[u].p;
        let p0i = modp_ninv31(p);
        let r2 = modp_r2(p, p0i);

        if u == slen {
            zint_rebuild_crt(&mut ft, slen, slen, n, PRIMES, true);
            zint_rebuild_crt(&mut gt, slen, slen, n, PRIMES, true);
        }

        modp_mkgm2(&mut gm, &mut igm, logn, PRIMES[u].g, p, p0i);

        if u < slen {
            for v in 0..n {
                fx[v] = ft[v * slen + u];
                gx[v] = gt[v * slen + u];
            }
            modp_intt2_ext(&mut ft, u, slen, &igm, logn, p, p0i);
            modp_intt2_ext(&mut gt, u, slen, &igm, logn, p, p0i);
        } else {
            let rx = modp_rx(slen as u32, p, p0i, r2);
            for v in 0..n {
                let off = v * slen;
                fx[v] = zint_mod_small_signed(&ft[off..off + slen], slen, p, p0i, r2, rx);
                gx[v] = zint_mod_small_signed(&gt[off..off + slen], slen, p, p0i, r2, rx);
            }
            modp_ntt2(&mut fx, &gm, logn, p, p0i);
            modp_ntt2(&mut gx, &gm, logn, p, p0i);
        }

        for v in 0..hn {
            fp_buf[v] = f_t[v * llen + u];
            gp_buf[v] = g_t[v * llen + u];
        }
        modp_ntt2(&mut fp_buf, &gm, logn - 1, p, p0i);
        modp_ntt2(&mut gp_buf, &gm, logn - 1, p, p0i);

        for v in 0..hn {
            let ft_a = fx[v << 1];
            let ft_b = fx[(v << 1) + 1];
            let gt_a = gx[v << 1];
            let gt_b = gx[(v << 1) + 1];
            let m_fp = modp_montymul(fp_buf[v], r2, p, p0i);
            let m_gp = modp_montymul(gp_buf[v], r2, p, p0i);
            let x_off = v * (llen << 1) + u;
            f_t[x_off] = modp_montymul(gt_b, m_fp, p, p0i);
            f_t[x_off + llen] = modp_montymul(gt_a, m_fp, p, p0i);
            g_t[x_off] = modp_montymul(ft_b, m_gp, p, p0i);
            g_t[x_off + llen] = modp_montymul(ft_a, m_gp, p, p0i);
        }
        modp_intt2_ext(&mut f_t, u, llen, &igm, logn, p, p0i);
        modp_intt2_ext(&mut g_t, u, llen, &igm, logn, p, p0i);
    }

    zint_rebuild_crt(&mut f_t, llen, llen, n, PRIMES, true);
    zint_rebuild_crt(&mut g_t, llen, llen, n, PRIMES, true);

    // Babai reduction
    let rlen = slen.min(10);
    let mut rt3 = Zeroizing::new(vec![0u64; n]);
    let mut rt4 = Zeroizing::new(vec![0u64; n]);
    let mut rt5 = Zeroizing::new(vec![0u64; hn]);
    poly_big_to_fp(&mut rt3, &ft, slen - rlen, rlen, slen, logn);
    poly_big_to_fp(&mut rt4, &gt, slen - rlen, rlen, slen, logn);
    let scale_fg = 31 * ((slen - rlen) as i32);

    let (avg_bl, std_bl) = BITLENGTH[depth as usize];
    let minbl_fg = avg_bl - 6 * std_bl;
    let maxbl_fg = avg_bl + 6 * std_bl;

    fft(&mut rt3, logn);
    fft(&mut rt4, logn);
    poly_invnorm2_fft(&mut rt5, &rt3, &rt4, logn);
    poly_adj_fft(&mut rt3, logn);
    poly_adj_fft(&mut rt4, logn);

    let mut fg_len = llen;
    let mut maxbl_fg_big = 31 * (llen as i32);
    let mut scale_k = maxbl_fg_big - minbl_fg;

    let mut rt1 = Zeroizing::new(vec![0u64; n]);
    let mut rt2 = Zeroizing::new(vec![0u64; n]);
    let mut k_poly = Zeroizing::new(vec![0i32; n]);

    loop {
        let rlen_fg = fg_len.min(10);
        let scale_fg_big = 31 * ((fg_len - rlen_fg) as i32);
        poly_big_to_fp(&mut rt1, &f_t, fg_len - rlen_fg, rlen_fg, llen, logn);
        poly_big_to_fp(&mut rt2, &g_t, fg_len - rlen_fg, rlen_fg, llen, logn);

        fft(&mut rt1, logn);
        fft(&mut rt2, logn);
        poly_mul_fft(&mut rt1, &rt3, logn);
        poly_mul_fft(&mut rt2, &rt4, logn);
        poly_add(&mut rt2, &rt1, logn);
        poly_mul_autoadj_fft(&mut rt2, &rt5, logn);
        ifft(&mut rt2, logn);

        let mut dc = scale_k - scale_fg_big + scale_fg;
        let mut pt = if dc < 0 {
            dc = -dc;
            FPR_TWO
        } else {
            FPR_ONEHALF
        };
        let mut pdc = FPR_ONE;
        while dc != 0 {
            if (dc & 1) != 0 {
                pdc = fpr_mul(pdc, pt);
            }
            dc >>= 1;
            pt = fpr_sqr(pt);
        }

        for u in 0..n {
            let xv = fpr_mul(rt2[u], pdc);
            if !fpr_lt(FPR_MTWO31M1, xv) || !fpr_lt(xv, FPR_PTWO31M1) {
                return None;
            }
            k_poly[u] = fpr_rint(xv) as i32;
        }

        let sch = (scale_k / 31) as u32;
        let scl = (scale_k % 31) as u32;
        if depth <= DEPTH_INT_FG {
            poly_sub_scaled_ntt(
                &mut f_t, fg_len, llen, &ft, slen, slen, &k_poly, sch, scl, logn,
            );
            poly_sub_scaled_ntt(
                &mut g_t, fg_len, llen, &gt, slen, slen, &k_poly, sch, scl, logn,
            );
        } else {
            poly_sub_scaled(
                &mut f_t, fg_len, llen, &ft, slen, slen, &k_poly, sch, scl, logn,
            );
            poly_sub_scaled(
                &mut g_t, fg_len, llen, &gt, slen, slen, &k_poly, sch, scl, logn,
            );
        }

        let new_maxbl_fg = scale_k + maxbl_fg + 10;
        if new_maxbl_fg < maxbl_fg_big {
            maxbl_fg_big = new_maxbl_fg;
            if (fg_len as i32) * 31 >= maxbl_fg_big + 31 {
                fg_len -= 1;
            }
        }

        if scale_k <= 0 {
            break;
        }
        scale_k -= 25;
        if scale_k < 0 {
            scale_k = 0;
        }
    }

    if fg_len < slen {
        for u in 0..n {
            let off = u * llen;
            let sw_f = (f_t[off + fg_len - 1] >> 30).wrapping_neg() >> 1;
            for v in fg_len..slen {
                f_t[off + v] = sw_f;
            }
            let sw_g = (g_t[off + fg_len - 1] >> 30).wrapping_neg() >> 1;
            for v in fg_len..slen {
                g_t[off + v] = sw_g;
            }
        }
    }

    let mut f_out = vec![0u32; n * slen];
    let mut g_out = vec![0u32; n * slen];
    for u in 0..n {
        f_out[u * slen..u * slen + slen].copy_from_slice(&f_t[u * llen..u * llen + slen]);
        g_out[u * slen..u * slen + slen].copy_from_slice(&g_t[u * llen..u * llen + slen]);
    }

    Some((f_out, g_out))
}

fn solve_ntru_binary_depth1(
    logn_top: u32,
    f: &[i8],
    g: &[i8],
    fd: &[u32],
    gd: &[u32],
) -> Option<(Vec<u32>, Vec<u32>)> {
    let depth = 1u32;
    let n_top = 1usize << logn_top;
    let logn = logn_top - depth;
    let n = 1usize << logn;
    let hn = n >> 1;

    let slen = MAX_BL_SMALL[depth as usize];
    let dlen = MAX_BL_SMALL[(depth + 1) as usize];
    let llen = MAX_BL_LARGE[depth as usize];

    let mut f_t = Zeroizing::new(vec![0u32; n * llen]);
    let mut g_t = Zeroizing::new(vec![0u32; n * llen]);
    for u in 0..llen {
        let p = PRIMES[u].p;
        let p0i = modp_ninv31(p);
        let r2 = modp_r2(p, p0i);
        let rx = modp_rx(dlen as u32, p, p0i, r2);
        for v in 0..hn {
            let xs = &fd[v * dlen..v * dlen + dlen];
            let ys = &gd[v * dlen..v * dlen + dlen];
            f_t[v * llen + u] = zint_mod_small_signed(xs, dlen, p, p0i, r2, rx);
            g_t[v * llen + u] = zint_mod_small_signed(ys, dlen, p, p0i, r2, rx);
        }
    }

    let mut ft = Zeroizing::new(vec![0u32; n * slen]);
    let mut gt = Zeroizing::new(vec![0u32; n * slen]);
    let mut gm = vec![0u32; n_top];
    let mut igm = vec![0u32; n_top];
    let mut fx = Zeroizing::new(vec![0u32; n_top]);
    let mut gx = Zeroizing::new(vec![0u32; n_top]);
    let mut fp_buf = Zeroizing::new(vec![0u32; hn]);
    let mut gp_buf = Zeroizing::new(vec![0u32; hn]);

    for u in 0..llen {
        let p = PRIMES[u].p;
        let p0i = modp_ninv31(p);
        let r2 = modp_r2(p, p0i);

        modp_mkgm2(&mut gm, &mut igm, logn_top, PRIMES[u].g, p, p0i);
        for v in 0..n_top {
            fx[v] = modp_set(i32::from(f[v]), p);
            gx[v] = modp_set(i32::from(g[v]), p);
        }
        modp_ntt2(&mut fx, &gm, logn_top, p, p0i);
        modp_ntt2(&mut gx, &gm, logn_top, p, p0i);
        let mut e = logn_top;
        while e > logn {
            modp_poly_rec_res(&mut fx, e, p, p0i, r2);
            modp_poly_rec_res(&mut gx, e, p, p0i, r2);
            e -= 1;
        }

        for v in 0..hn {
            fp_buf[v] = f_t[v * llen + u];
            gp_buf[v] = g_t[v * llen + u];
        }
        modp_ntt2(&mut fp_buf, &gm, logn - 1, p, p0i);
        modp_ntt2(&mut gp_buf, &gm, logn - 1, p, p0i);

        for v in 0..hn {
            let ft_a = fx[v << 1];
            let ft_b = fx[(v << 1) + 1];
            let gt_a = gx[v << 1];
            let gt_b = gx[(v << 1) + 1];
            let m_fp = modp_montymul(fp_buf[v], r2, p, p0i);
            let m_gp = modp_montymul(gp_buf[v], r2, p, p0i);
            let x_off = v * (llen << 1) + u;
            f_t[x_off] = modp_montymul(gt_b, m_fp, p, p0i);
            f_t[x_off + llen] = modp_montymul(gt_a, m_fp, p, p0i);
            g_t[x_off] = modp_montymul(ft_b, m_gp, p, p0i);
            g_t[x_off + llen] = modp_montymul(ft_a, m_gp, p, p0i);
        }
        modp_intt2_ext(&mut f_t, u, llen, &igm, logn, p, p0i);
        modp_intt2_ext(&mut g_t, u, llen, &igm, logn, p, p0i);

        if u < slen {
            modp_intt2(&mut fx, &igm, logn, p, p0i);
            modp_intt2(&mut gx, &igm, logn, p, p0i);
            for v in 0..n {
                ft[v * slen + u] = fx[v];
                gt[v * slen + u] = gx[v];
            }
        }
    }

    zint_rebuild_crt(&mut f_t, llen, llen, n, PRIMES, true);
    zint_rebuild_crt(&mut g_t, llen, llen, n, PRIMES, true);
    zint_rebuild_crt(&mut ft, slen, slen, n, PRIMES, true);
    zint_rebuild_crt(&mut gt, slen, slen, n, PRIMES, true);

    let mut rt1 = Zeroizing::new(vec![0u64; n]);
    let mut rt2 = Zeroizing::new(vec![0u64; n]);
    let mut rt3 = Zeroizing::new(vec![0u64; n]);
    let mut rt4 = Zeroizing::new(vec![0u64; n]);
    poly_big_to_fp(&mut rt1, &f_t, 0, llen, llen, logn);
    poly_big_to_fp(&mut rt2, &g_t, 0, llen, llen, logn);
    poly_big_to_fp(&mut rt3, &ft, 0, slen, slen, logn);
    poly_big_to_fp(&mut rt4, &gt, 0, slen, slen, logn);

    fft(&mut rt1, logn);
    fft(&mut rt2, logn);
    fft(&mut rt3, logn);
    fft(&mut rt4, logn);

    let mut rt5 = Zeroizing::new(vec![0u64; n]);
    let mut rt6 = Zeroizing::new(vec![0u64; hn]);
    poly_add_muladj_fft(&mut rt5, &rt1, &rt2, &rt3, &rt4, logn);
    poly_invnorm2_fft(&mut rt6, &rt3, &rt4, logn);
    poly_mul_autoadj_fft(&mut rt5, &rt6, logn);
    ifft(&mut rt5, logn);

    for z in rt5.iter_mut() {
        if !fpr_lt(*z, FPR_PTWO63M1) || !fpr_lt(FPR_MTWO63M1, *z) {
            return None;
        }
        *z = fpr_of(fpr_rint(*z));
    }
    fft(&mut rt5, logn);

    poly_mul_fft(&mut rt3, &rt5, logn);
    poly_mul_fft(&mut rt4, &rt5, logn);
    poly_sub(&mut rt1, &rt3, logn);
    poly_sub(&mut rt2, &rt4, logn);
    ifft(&mut rt1, logn);
    ifft(&mut rt2, logn);

    let mut f_out = vec![0u32; n];
    let mut g_out = vec![0u32; n];
    for u in 0..n {
        f_out[u] = fpr_rint(rt1[u]) as u32;
        g_out[u] = fpr_rint(rt2[u]) as u32;
    }

    Some((f_out, g_out))
}

fn solve_ntru_binary_depth0(
    logn: u32,
    f: &[i8],
    g: &[i8],
    fp_in: &[u32],
    gp_in: &[u32],
) -> (Vec<u32>, Vec<u32>) {
    let n = 1usize << logn;
    let hn = n >> 1;

    let p = PRIMES[0].p;
    let p0i = modp_ninv31(p);
    let r2 = modp_r2(p, p0i);

    let mut gm = vec![0u32; n];
    let mut igm = vec![0u32; n];
    modp_mkgm2(&mut gm, &mut igm, logn, PRIMES[0].g, p, p0i);

    let mut fp_half = vec![0u32; hn];
    let mut gp_half = vec![0u32; hn];
    for u in 0..hn {
        fp_half[u] = modp_set(zint_one_to_plain(fp_in[u]), p);
        gp_half[u] = modp_set(zint_one_to_plain(gp_in[u]), p);
    }
    modp_ntt2(&mut fp_half, &gm, logn - 1, p, p0i);
    modp_ntt2(&mut gp_half, &gm, logn - 1, p, p0i);

    let mut ft = vec![0u32; n];
    let mut gt = vec![0u32; n];
    for u in 0..n {
        ft[u] = modp_set(i32::from(f[u]), p);
        gt[u] = modp_set(i32::from(g[u]), p);
    }
    modp_ntt2(&mut ft, &gm, logn, p, p0i);
    modp_ntt2(&mut gt, &gm, logn, p, p0i);

    let mut u = 0usize;
    while u < n {
        let ft_a = ft[u];
        let ft_b = ft[u + 1];
        let gt_a = gt[u];
        let gt_b = gt[u + 1];
        let m_fp = modp_montymul(fp_half[u >> 1], r2, p, p0i);
        let m_gp = modp_montymul(gp_half[u >> 1], r2, p, p0i);
        ft[u] = modp_montymul(gt_b, m_fp, p, p0i);
        ft[u + 1] = modp_montymul(gt_a, m_fp, p, p0i);
        gt[u] = modp_montymul(ft_b, m_gp, p, p0i);
        gt[u + 1] = modp_montymul(ft_a, m_gp, p, p0i);
        u += 2;
    }
    modp_intt2(&mut ft, &igm, logn, p, p0i);
    modp_intt2(&mut gt, &igm, logn, p, p0i);

    // Babai reduction modulo p
    let mut f_big = ft;
    let mut g_big = gt;
    modp_ntt2(&mut f_big, &gm, logn, p, p0i);
    modp_ntt2(&mut g_big, &gm, logn, p, p0i);

    let mut t4 = vec![0u32; n];
    let mut t5 = vec![0u32; n];
    t4[0] = modp_set(i32::from(f[0]), p);
    t5[0] = t4[0];
    for i in 1..n {
        t4[i] = modp_set(i32::from(f[i]), p);
        t5[n - i] = modp_set(-i32::from(f[i]), p);
    }
    modp_ntt2(&mut t4, &gm, logn, p, p0i);
    modp_ntt2(&mut t5, &gm, logn, p, p0i);

    let mut t2 = vec![0u32; n];
    let mut t3 = vec![0u32; n];
    for i in 0..n {
        let w = modp_montymul(t5[i], r2, p, p0i);
        t2[i] = modp_montymul(w, f_big[i], p, p0i);
        t3[i] = modp_montymul(w, t4[i], p, p0i);
    }

    t4[0] = modp_set(i32::from(g[0]), p);
    t5[0] = t4[0];
    for i in 1..n {
        t4[i] = modp_set(i32::from(g[i]), p);
        t5[n - i] = modp_set(-i32::from(g[i]), p);
    }
    modp_ntt2(&mut t4, &gm, logn, p, p0i);
    modp_ntt2(&mut t5, &gm, logn, p, p0i);

    for i in 0..n {
        let w = modp_montymul(t5[i], r2, p, p0i);
        t2[i] = modp_add(t2[i], modp_montymul(w, g_big[i], p, p0i), p);
        t3[i] = modp_add(t3[i], modp_montymul(w, t4[i], p, p0i), p);
    }

    modp_intt2(&mut t2, &igm, logn, p, p0i);
    modp_intt2(&mut t3, &igm, logn, p, p0i);

    let mut rt_denom = vec![0u64; n];
    for i in 0..n {
        rt_denom[i] = fpr_of(i64::from(modp_norm(t3[i], p)));
    }
    fft(&mut rt_denom, logn);

    let mut rt_num = vec![0u64; n];
    for i in 0..n {
        rt_num[i] = fpr_of(i64::from(modp_norm(t2[i], p)));
    }
    fft(&mut rt_num, logn);

    poly_div_autoadj_fft(&mut rt_num, &rt_denom[..hn], logn);
    ifft(&mut rt_num, logn);

    let mut k_ntt = vec![0u32; n];
    for i in 0..n {
        k_ntt[i] = modp_set(fpr_rint(rt_num[i]) as i32, p);
    }

    for i in 0..n {
        t4[i] = modp_set(i32::from(f[i]), p);
        t5[i] = modp_set(i32::from(g[i]), p);
    }
    modp_ntt2(&mut k_ntt, &gm, logn, p, p0i);
    modp_ntt2(&mut t4, &gm, logn, p, p0i);
    modp_ntt2(&mut t5, &gm, logn, p, p0i);

    for i in 0..n {
        let kw = modp_montymul(k_ntt[i], r2, p, p0i);
        f_big[i] = modp_sub(f_big[i], modp_montymul(kw, t4[i], p, p0i), p);
        g_big[i] = modp_sub(g_big[i], modp_montymul(kw, t5[i], p, p0i), p);
    }
    modp_intt2(&mut f_big, &igm, logn, p, p0i);
    modp_intt2(&mut g_big, &igm, logn, p, p0i);
    for i in 0..n {
        f_big[i] = modp_norm(f_big[i], p) as u32;
        g_big[i] = modp_norm(g_big[i], p) as u32;
    }

    (f_big, g_big)
}

fn solve_ntru(logn: u32, f_big_out: &mut [i8], f: &[i8], g: &[i8], lim: i32) -> bool {
    let n = 1usize << logn;
    let Some((mut cur_f, mut cur_g)) = solve_ntru_deepest(logn, f, g) else {
        return false;
    };

    if logn <= 2 {
        let mut depth = logn;
        while depth > 0 {
            depth -= 1;
            let Some((nf, ng)) = solve_ntru_intermediate(logn, f, g, depth, &cur_f, &cur_g) else {
                cur_f.zeroize();
                cur_g.zeroize();
                return false;
            };
            cur_f.zeroize();
            cur_g.zeroize();
            cur_f = nf;
            cur_g = ng;
        }
    } else {
        let mut depth = logn;
        while depth > 2 {
            depth -= 1;
            let Some((nf, ng)) = solve_ntru_intermediate(logn, f, g, depth, &cur_f, &cur_g) else {
                cur_f.zeroize();
                cur_g.zeroize();
                return false;
            };
            cur_f.zeroize();
            cur_g.zeroize();
            cur_f = nf;
            cur_g = ng;
        }
        let Some((nf1, ng1)) = solve_ntru_binary_depth1(logn, f, g, &cur_f, &cur_g) else {
            cur_f.zeroize();
            cur_g.zeroize();
            return false;
        };
        cur_f.zeroize();
        cur_g.zeroize();
        let (nf0, ng0) = solve_ntru_binary_depth0(logn, f, g, &nf1, &ng1);
        cur_f = nf0;
        cur_g = ng0;
    }

    let mut g_big_tmp = Zeroizing::new(vec![0i8; n]);
    if !poly_big_to_small(f_big_out, &cur_f, lim, logn)
        || !poly_big_to_small(&mut g_big_tmp, &cur_g, lim, logn)
    {
        cur_f.zeroize();
        cur_g.zeroize();
        return false;
    }
    cur_f.zeroize();
    cur_g.zeroize();

    // Verify NTRU equation f*G - g*F = q mod p
    let p = PRIMES[0].p;
    let p0i = modp_ninv31(p);
    let mut gm = vec![0u32; n];
    let mut igm = vec![0u32; n];
    modp_mkgm2(&mut gm, &mut igm, logn, PRIMES[0].g, p, p0i);

    let mut ft = Zeroizing::new(vec![0u32; n]);
    let mut gt = Zeroizing::new(vec![0u32; n]);
    let mut f_big_ntt = Zeroizing::new(vec![0u32; n]);
    let mut g_big_ntt = Zeroizing::new(vec![0u32; n]);
    for u in 0..n {
        ft[u] = modp_set(i32::from(f[u]), p);
        gt[u] = modp_set(i32::from(g[u]), p);
        f_big_ntt[u] = modp_set(i32::from(f_big_out[u]), p);
        g_big_ntt[u] = modp_set(i32::from(g_big_tmp[u]), p);
    }
    modp_ntt2(&mut ft, &gm, logn, p, p0i);
    modp_ntt2(&mut gt, &gm, logn, p, p0i);
    modp_ntt2(&mut f_big_ntt, &gm, logn, p, p0i);
    modp_ntt2(&mut g_big_ntt, &gm, logn, p, p0i);

    let r = modp_montymul(12289, 1, p, p0i);
    let mut ok = true;
    for u in 0..n {
        let z = modp_sub(
            modp_montymul(ft[u], g_big_ntt[u], p, p0i),
            modp_montymul(gt[u], f_big_ntt[u], p, p0i),
            p,
        );
        if z != r {
            ok = false;
            break;
        }
    }
    g_big_tmp.zeroize();
    ok
}

fn poly_small_mkgauss(rng: &mut Shake256Stream, f: &mut [i8], logn: u32) {
    let n = 1usize << logn;
    let mut mod2 = 0u32;
    for (u, slot) in f[..n].iter_mut().enumerate() {
        loop {
            let s = mkgauss(rng, logn);
            if !(-127..=127).contains(&s) {
                continue;
            }
            if u == n - 1 {
                if (mod2 ^ ((s as u32) & 1)) == 0 {
                    continue;
                }
            } else {
                mod2 ^= (s as u32) & 1;
            }
            *slot = s as i8;
            break;
        }
    }
}

pub(crate) fn keygen(
    rng: &mut Shake256Stream,
    f: &mut [i8],
    g: &mut [i8],
    f_big: &mut [i8],
    h: &mut [u16],
    logn: u32,
) {
    let n = 1usize << logn;
    let mut rt1 = Zeroizing::new(vec![0u64; n]);
    let mut rt2 = Zeroizing::new(vec![0u64; n]);
    let mut rt3 = Zeroizing::new(vec![0u64; n >> 1]);

    loop {
        poly_small_mkgauss(rng, f, logn);
        poly_small_mkgauss(rng, g, logn);

        let lim = 1i32 << (MAX_FG_BITS[logn as usize] - 1);
        let mut within = true;
        for u in 0..n {
            let fu = i32::from(f[u]);
            let gu = i32::from(g[u]);
            if fu >= lim || fu <= -lim || gu >= lim || gu <= -lim {
                within = false;
                break;
            }
        }
        if !within {
            continue;
        }

        let normf = poly_small_sqnorm(f, logn);
        let normg = poly_small_sqnorm(g, logn);
        let norm = normf.wrapping_add(normg) | ((normf | normg) >> 31).wrapping_neg();
        if norm >= 16823 {
            continue;
        }

        poly_small_to_fp(&mut rt1, f, logn);
        poly_small_to_fp(&mut rt2, g, logn);
        fft(&mut rt1, logn);
        fft(&mut rt2, logn);
        poly_invnorm2_fft(&mut rt3, &rt1, &rt2, logn);
        poly_adj_fft(&mut rt1, logn);
        poly_adj_fft(&mut rt2, logn);
        poly_mulconst(&mut rt1, FPR_Q, logn);
        poly_mulconst(&mut rt2, FPR_Q, logn);
        poly_mul_autoadj_fft(&mut rt1, &rt3, logn);
        poly_mul_autoadj_fft(&mut rt2, &rt3, logn);
        ifft(&mut rt1, logn);
        ifft(&mut rt2, logn);

        let mut bnorm = FPR_ZERO;
        for u in 0..n {
            bnorm = fpr_add(bnorm, fpr_sqr(rt1[u]));
            bnorm = fpr_add(bnorm, fpr_sqr(rt2[u]));
        }
        if !fpr_lt(bnorm, FPR_BNORM_MAX) {
            continue;
        }

        if !compute_public(h, f, g, logn) {
            continue;
        }

        let lim_fg = (1i32 << (MAX_FG_UPPER_BITS[logn as usize] - 1)) - 1;
        if !solve_ntru(logn, f_big, f, g, lim_fg) {
            continue;
        }

        break;
    }
}
