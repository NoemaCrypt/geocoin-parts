//! Falcon-512 dynamic FFT signature generation (`sign_dyn`) and discrete Gaussian sampler
//! matching PQClean `falcon-512_clean` (`sign.c`, MIT license).

use zeroize::Zeroizing;

use super::common::is_short_half;
use super::fft::{
    fft, ifft, poly_add, poly_ldl_fft, poly_merge_fft, poly_mul_fft, poly_muladj_fft,
    poly_mulconst, poly_mulselfadj_fft, poly_neg, poly_split_fft, poly_sub,
};
use super::fpr::{
    FPR_INV_2SQRSIGMA0, FPR_INV_LOG2, FPR_INV_SIGMA, FPR_INVERSE_OF_Q, FPR_LOG2, FPR_SIGMA_MIN,
    Fpr, fpr_expm_p63, fpr_floor, fpr_half, fpr_mul, fpr_neg, fpr_of, fpr_rint, fpr_sqr, fpr_sqrt,
    fpr_sub, fpr_trunc,
};
use super::rng::{FalconPrng, Shake256Stream};

struct SamplerContext {
    p: FalconPrng,
    sigma_min: Fpr,
}

fn smallints_to_fpr(r: &mut [Fpr], t: &[i8], logn: u32) {
    let n = 1usize << logn;
    for u in 0..n {
        r[u] = fpr_of(i64::from(t[u]));
    }
}

fn gaussian0_sampler(p: &mut FalconPrng) -> i32 {
    const DIST: [u32; 54] = [
        10_745_844, 3_068_844, 3_741_698, 5_559_083, 1_580_863, 8_248_194, 2_260_429, 13_669_192,
        2_736_639, 708_981, 4_421_575, 10_046_180, 169_348, 7_122_675, 4_136_815, 30_538,
        13_063_405, 7_650_655, 4_132, 14_505_003, 7_826_148, 417, 16_768_101, 11_363_290, 31,
        8_444_042, 8_086_568, 1, 12_844_466, 265_321, 0, 1_232_676, 13_644_283, 0, 38_047,
        9_111_839, 0, 870, 6_138_264, 0, 14, 12_545_723, 0, 0, 3_104_126, 0, 0, 28_824, 0, 0, 198,
        0, 0, 1,
    ];

    let lo = p.get_u64();
    let hi = u32::from(p.get_u8());
    let v0 = (lo as u32) & 0x00FF_FFFF;
    let v1 = ((lo >> 24) as u32) & 0x00FF_FFFF;
    let v2 = ((lo >> 48) as u32) | (hi << 16);

    let mut z = 0i32;
    let mut u = 0usize;
    while u < DIST.len() {
        let w0 = DIST[u + 2];
        let w1 = DIST[u + 1];
        let w2 = DIST[u];
        let cc = v0.wrapping_sub(w0) >> 31;
        let cc = v1.wrapping_sub(w1).wrapping_sub(cc) >> 31;
        let cc = v2.wrapping_sub(w2).wrapping_sub(cc) >> 31;
        z += cc as i32;
        u += 3;
    }
    z
}

fn ber_exp(p: &mut FalconPrng, x: Fpr, ccs: Fpr) -> bool {
    let mut s = fpr_trunc(fpr_mul(x, FPR_INV_LOG2)) as i32;
    let r = fpr_sub(x, fpr_mul(fpr_of(i64::from(s)), FPR_LOG2));

    let mut sw = s as u32;
    sw ^= (sw ^ 63) & ((63u32.wrapping_sub(sw) >> 31).wrapping_neg());
    s = sw as i32;

    let z = ((fpr_expm_p63(r, ccs) << 1).wrapping_sub(1)) >> (s as u32);

    let mut i = 64u32;
    let mut w: u32;
    loop {
        i -= 8;
        w = u32::from(p.get_u8()).wrapping_sub(((z >> i) as u32) & 0xFF);
        if w != 0 || i == 0 {
            break;
        }
    }
    (w >> 31) != 0
}

fn sampler(spc: &mut SamplerContext, mu: Fpr, isigma: Fpr) -> i32 {
    let s = fpr_floor(mu) as i32;
    let r = fpr_sub(mu, fpr_of(i64::from(s)));
    let dss = fpr_half(fpr_sqr(isigma));
    let ccs = fpr_mul(isigma, spc.sigma_min);

    loop {
        let z0 = gaussian0_sampler(&mut spc.p);
        let b = i32::from(spc.p.get_u8() & 1);
        let z = b + ((b << 1) - 1) * z0;

        let mut x = fpr_mul(fpr_sqr(fpr_sub(fpr_of(i64::from(z)), r)), dss);
        x = fpr_sub(x, fpr_mul(fpr_of(i64::from(z0 * z0)), FPR_INV_2SQRSIGMA0));
        if ber_exp(&mut spc.p, x, ccs) {
            return s + z;
        }
    }
}

/// Recursive Fast Fourier Sampling over a single pre-allocated `Zeroizing` scratch slice
/// (`>= 10 * 2^logn` elements), eliminating ~6,600 per-signature heap allocations while
/// matching PQClean `ffSampling_fft_dyntree` bit-for-bit.
#[allow(clippy::too_many_arguments)]
fn ff_sampling_fft_dyntree(
    spc: &mut SamplerContext,
    t0: &mut [Fpr],
    t1: &mut [Fpr],
    g00: &mut [Fpr],
    g01: &mut [Fpr],
    g11: &mut [Fpr],
    scratch: &mut [Fpr],
    orig_logn: u32,
    logn: u32,
) {
    if logn == 0 {
        let leaf = fpr_mul(fpr_sqrt(g00[0]), FPR_INV_SIGMA[orig_logn as usize]);
        t0[0] = fpr_of(i64::from(sampler(spc, t0[0], leaf)));
        t1[0] = fpr_of(i64::from(sampler(spc, t1[0], leaf)));
        return;
    }

    let n = 1usize << logn;
    let hn = n >> 1;

    poly_ldl_fft(g00, g01, g11, logn);

    // Level frame layout: 10 * hn (= 5 * n) slots, remainder passed to child recursion.
    //   0..hn:     lg00
    //   hn..2hn:   lg01
    //   2hn..3hn:  lg11
    //   3hn..5hn:  l10 (reused as z0_0, z0_1 after tb0 update)
    //   5hn..8hn:  rg00, rg01, rg11 (reused as z1_merged in 5hn..7hn after right subtree)
    //   8hn..10hn: z1_0, z1_1 (reused as diff in 8hn..10hn after poly_merge_fft)
    let (frame, rest) = scratch.split_at_mut(10 * hn);

    {
        let (lg00, tail) = frame.split_at_mut(hn);
        let (lg01, tail) = tail.split_at_mut(hn);
        let (lg11, tail) = tail.split_at_mut(hn);
        let (l10, tail) = tail.split_at_mut(n);
        let (rg00, tail) = tail.split_at_mut(hn);
        let (rg01, tail) = tail.split_at_mut(hn);
        let (rg11, tail) = tail.split_at_mut(hn);
        let (z1_0, z1_1) = tail.split_at_mut(hn);

        poly_split_fft(lg00, lg01, g00, logn);
        lg11.copy_from_slice(lg00);

        poly_split_fft(rg00, rg01, g11, logn);
        rg11.copy_from_slice(rg00);

        l10.copy_from_slice(&g01[..n]);

        // Right sub-tree (t1)
        poly_split_fft(z1_0, z1_1, t1, logn);
        ff_sampling_fft_dyntree(spc, z1_0, z1_1, rg00, rg01, rg11, rest, orig_logn, logn - 1);
    }

    // Merge z1 into slots 5hn..7hn (rg00..rg01), then compute tb0 = t0 + (t1 - z1) * l10
    {
        let (after_lg, right_half) = frame[3 * hn..].split_at_mut(n);
        let l10 = after_lg;
        let (z1_merged_and_pad, z1_split) = right_half.split_at_mut(3 * hn);
        let z1_merged = &mut z1_merged_and_pad[..n];
        {
            let (z1_0, z1_1) = z1_split.split_at(hn);
            poly_merge_fft(z1_merged, z1_0, z1_1, logn);
        }
        let diff = z1_split;
        diff.copy_from_slice(&t1[..n]);
        poly_sub(diff, z1_merged, logn);
        t1[..n].copy_from_slice(z1_merged);
        poly_mul_fft(l10, diff, logn);
        poly_add(t0, l10, logn);
    }

    // Left sub-tree (tb0), reusing slots 3hn..5hn as z0_0 / z0_1
    {
        let (lg00, tail) = frame.split_at_mut(hn);
        let (lg01, tail) = tail.split_at_mut(hn);
        let (lg11, tail) = tail.split_at_mut(hn);
        let (z0_0, tail) = tail.split_at_mut(hn);
        let (z0_1, _) = tail.split_at_mut(hn);

        poly_split_fft(z0_0, z0_1, t0, logn);
        ff_sampling_fft_dyntree(spc, z0_0, z0_1, lg00, lg01, lg11, rest, orig_logn, logn - 1);
        poly_merge_fft(t0, z0_0, z0_1, logn);
    }
}

#[allow(clippy::too_many_arguments)]
fn do_sign_dyn(
    spc: &mut SamplerContext,
    s2_out: &mut [i16],
    f: &[i8],
    g: &[i8],
    f_big: &[i8],
    g_big: &[i8],
    hm: &[u16],
    logn: u32,
) -> bool {
    let n = 1usize << logn;

    let mut b00 = Zeroizing::new(vec![0u64; n]);
    let mut b01 = Zeroizing::new(vec![0u64; n]);
    let mut b10 = Zeroizing::new(vec![0u64; n]);
    let mut b11 = Zeroizing::new(vec![0u64; n]);

    smallints_to_fpr(&mut b01, f, logn);
    smallints_to_fpr(&mut b00, g, logn);
    smallints_to_fpr(&mut b11, f_big, logn);
    smallints_to_fpr(&mut b10, g_big, logn);
    fft(&mut b01, logn);
    fft(&mut b00, logn);
    fft(&mut b11, logn);
    fft(&mut b10, logn);
    poly_neg(&mut b01, logn);
    poly_neg(&mut b11, logn);

    // Gram matrix G = B * B*
    let mut g00 = Zeroizing::new((*b00).clone());
    poly_mulselfadj_fft(&mut g00, logn);
    let mut tmp = Zeroizing::new((*b01).clone());
    poly_mulselfadj_fft(&mut tmp, logn);
    poly_add(&mut g00, &tmp, logn);

    let mut g01 = Zeroizing::new((*b00).clone());
    poly_muladj_fft(&mut g01, &b10, logn);
    tmp.copy_from_slice(&b01);
    poly_muladj_fft(&mut tmp, &b11, logn);
    poly_add(&mut g01, &tmp, logn);

    let mut g11 = Zeroizing::new((*b10).clone());
    poly_mulselfadj_fft(&mut g11, logn);
    tmp.copy_from_slice(&b11);
    poly_mulselfadj_fft(&mut tmp, logn);
    poly_add(&mut g11, &tmp, logn);

    // Target vector [hm, 0] * B^{-1}
    let mut t0 = Zeroizing::new(vec![0u64; n]);
    for u in 0..n {
        t0[u] = fpr_of(i64::from(hm[u]));
    }
    fft(&mut t0, logn);
    let ni = FPR_INVERSE_OF_Q;
    let mut t1 = Zeroizing::new((*t0).clone());
    poly_mul_fft(&mut t1, &b01, logn);
    poly_mulconst(&mut t1, fpr_neg(ni), logn);
    poly_mul_fft(&mut t0, &b11, logn);
    poly_mulconst(&mut t0, ni, logn);

    // Single pre-allocated arena for the entire recursive ffSampling tree (10 * N Fpr words).
    let mut scratch = Zeroizing::new(vec![0u64; 10 * n]);
    ff_sampling_fft_dyntree(
        spc,
        &mut t0,
        &mut t1,
        &mut g00,
        &mut g01,
        &mut g11,
        &mut scratch,
        logn,
        logn,
    );

    // Lattice point
    let mut tx = Zeroizing::new((*t0).clone());
    let mut ty = Zeroizing::new((*t1).clone());
    poly_mul_fft(&mut tx, &b00, logn);
    poly_mul_fft(&mut ty, &b10, logn);
    poly_add(&mut tx, &ty, logn);

    ty.copy_from_slice(&t0);
    poly_mul_fft(&mut ty, &b01, logn);
    poly_mul_fft(&mut t1, &b11, logn);
    poly_add(&mut t1, &ty, logn);

    ifft(&mut tx, logn);
    ifft(&mut t1, logn);

    let mut sqn = 0u32;
    let mut ng = 0u32;
    for u in 0..n {
        let z = i32::from(hm[u]).wrapping_sub(fpr_rint(tx[u]) as i32);
        sqn = sqn.wrapping_add((z.wrapping_mul(z)) as u32);
        ng |= sqn;
    }
    sqn |= (ng >> 31).wrapping_neg();

    let mut s2tmp = Zeroizing::new(vec![0i16; n]);
    for u in 0..n {
        s2tmp[u] = (-fpr_rint(t1[u])) as i16;
    }

    let ok = is_short_half(sqn, &s2tmp, logn);
    if ok {
        s2_out[..n].copy_from_slice(&s2tmp);
    }
    ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sign_dyn(
    sig: &mut [i16],
    rng: &mut Shake256Stream,
    f: &[i8],
    g: &[i8],
    f_big: &[i8],
    g_big: &[i8],
    hm: &[u16],
    logn: u32,
) {
    loop {
        let mut spc = SamplerContext {
            p: FalconPrng::init(rng),
            sigma_min: FPR_SIGMA_MIN[logn as usize],
        };
        if do_sign_dyn(&mut spc, sig, f, g, f_big, g_big, hm, logn) {
            break;
        }
    }
}
