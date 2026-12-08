//! FFT, inverse FFT, and polynomial arithmetic in FFT representation
//! matching PQClean `falcon-512_clean` (`fft.c`, MIT license).

use super::fpr::{
    FPR_ZERO, Fpr, fpr_add, fpr_double, fpr_half, fpr_inv, fpr_mul, fpr_neg, fpr_sqr, fpr_sub,
};
use super::tables::{FPR_GM_TAB, FPR_P2_TAB};

#[inline]
fn fpc_add(a_re: Fpr, a_im: Fpr, b_re: Fpr, b_im: Fpr) -> (Fpr, Fpr) {
    (fpr_add(a_re, b_re), fpr_add(a_im, b_im))
}

#[inline]
fn fpc_sub(a_re: Fpr, a_im: Fpr, b_re: Fpr, b_im: Fpr) -> (Fpr, Fpr) {
    (fpr_sub(a_re, b_re), fpr_sub(a_im, b_im))
}

#[inline]
fn fpc_mul(a_re: Fpr, a_im: Fpr, b_re: Fpr, b_im: Fpr) -> (Fpr, Fpr) {
    let d_re = fpr_sub(fpr_mul(a_re, b_re), fpr_mul(a_im, b_im));
    let d_im = fpr_add(fpr_mul(a_re, b_im), fpr_mul(a_im, b_re));
    (d_re, d_im)
}

#[inline]
fn fpc_div(a_re: Fpr, a_im: Fpr, b_re: Fpr, b_im: Fpr) -> (Fpr, Fpr) {
    let m = fpr_inv(fpr_add(fpr_sqr(b_re), fpr_sqr(b_im)));
    let br = fpr_mul(b_re, m);
    let bi = fpr_mul(fpr_neg(b_im), m);
    let d_re = fpr_sub(fpr_mul(a_re, br), fpr_mul(a_im, bi));
    let d_im = fpr_add(fpr_mul(a_re, bi), fpr_mul(a_im, br));
    (d_re, d_im)
}

pub(crate) fn fft(f: &mut [Fpr], logn: u32) {
    let n = 1usize << logn;
    let hn = n >> 1;
    let mut t = hn;
    let mut m = 2usize;
    for _u in 1..logn {
        let ht = t >> 1;
        let hm = m >> 1;
        let mut j1 = 0usize;
        for i1 in 0..hm {
            let j2 = j1 + ht;
            let s_re = FPR_GM_TAB[(m + i1) << 1];
            let s_im = FPR_GM_TAB[((m + i1) << 1) + 1];
            for j in j1..j2 {
                let x_re = f[j];
                let x_im = f[j + hn];
                let y_re = f[j + ht];
                let y_im = f[j + ht + hn];
                let (yr, yi) = fpc_mul(y_re, y_im, s_re, s_im);
                let (ar, ai) = fpc_add(x_re, x_im, yr, yi);
                let (sr, si) = fpc_sub(x_re, x_im, yr, yi);
                f[j] = ar;
                f[j + hn] = ai;
                f[j + ht] = sr;
                f[j + ht + hn] = si;
            }
            j1 += t;
        }
        t = ht;
        m <<= 1;
    }
}

pub(crate) fn ifft(f: &mut [Fpr], logn: u32) {
    let n = 1usize << logn;
    let mut t = 1usize;
    let mut m = n;
    let hn = n >> 1;
    let mut u = logn;
    while u > 1 {
        let hm = m >> 1;
        let dt = t << 1;
        let mut i1 = 0usize;
        let mut j1 = 0usize;
        while j1 < hn {
            let j2 = j1 + t;
            let s_re = FPR_GM_TAB[(hm + i1) << 1];
            let s_im = fpr_neg(FPR_GM_TAB[((hm + i1) << 1) + 1]);
            for j in j1..j2 {
                let x_re = f[j];
                let x_im = f[j + hn];
                let y_re = f[j + t];
                let y_im = f[j + t + hn];
                let (ar, ai) = fpc_add(x_re, x_im, y_re, y_im);
                let (dr, di) = fpc_sub(x_re, x_im, y_re, y_im);
                let (mr, mi) = fpc_mul(dr, di, s_re, s_im);
                f[j] = ar;
                f[j + hn] = ai;
                f[j + t] = mr;
                f[j + t + hn] = mi;
            }
            i1 += 1;
            j1 += dt;
        }
        t = dt;
        m = hm;
        u -= 1;
    }

    if logn > 0 {
        let ni = FPR_P2_TAB[logn as usize];
        for v in &mut f[..n] {
            *v = fpr_mul(*v, ni);
        }
    }
}

pub(crate) fn poly_add(a: &mut [Fpr], b: &[Fpr], logn: u32) {
    let n = 1usize << logn;
    for u in 0..n {
        a[u] = fpr_add(a[u], b[u]);
    }
}

pub(crate) fn poly_sub(a: &mut [Fpr], b: &[Fpr], logn: u32) {
    let n = 1usize << logn;
    for u in 0..n {
        a[u] = fpr_sub(a[u], b[u]);
    }
}

pub(crate) fn poly_neg(a: &mut [Fpr], logn: u32) {
    let n = 1usize << logn;
    for v in &mut a[..n] {
        *v = fpr_neg(*v);
    }
}

pub(crate) fn poly_adj_fft(a: &mut [Fpr], logn: u32) {
    let n = 1usize << logn;
    for v in &mut a[(n >> 1)..n] {
        *v = fpr_neg(*v);
    }
}

pub(crate) fn poly_mul_fft(a: &mut [Fpr], b: &[Fpr], logn: u32) {
    let n = 1usize << logn;
    let hn = n >> 1;
    for u in 0..hn {
        let (re, im) = fpc_mul(a[u], a[u + hn], b[u], b[u + hn]);
        a[u] = re;
        a[u + hn] = im;
    }
}

pub(crate) fn poly_muladj_fft(a: &mut [Fpr], b: &[Fpr], logn: u32) {
    let n = 1usize << logn;
    let hn = n >> 1;
    for u in 0..hn {
        let (re, im) = fpc_mul(a[u], a[u + hn], b[u], fpr_neg(b[u + hn]));
        a[u] = re;
        a[u + hn] = im;
    }
}

pub(crate) fn poly_mulselfadj_fft(a: &mut [Fpr], logn: u32) {
    let n = 1usize << logn;
    let hn = n >> 1;
    for u in 0..hn {
        let a_re = a[u];
        let a_im = a[u + hn];
        a[u] = fpr_add(fpr_sqr(a_re), fpr_sqr(a_im));
        a[u + hn] = FPR_ZERO;
    }
}

pub(crate) fn poly_mulconst(a: &mut [Fpr], x: Fpr, logn: u32) {
    let n = 1usize << logn;
    for v in &mut a[..n] {
        *v = fpr_mul(*v, x);
    }
}

pub(crate) fn poly_invnorm2_fft(d: &mut [Fpr], a: &[Fpr], b: &[Fpr], logn: u32) {
    let n = 1usize << logn;
    let hn = n >> 1;
    for u in 0..hn {
        let a_re = a[u];
        let a_im = a[u + hn];
        let b_re = b[u];
        let b_im = b[u + hn];
        d[u] = fpr_inv(fpr_add(
            fpr_add(fpr_sqr(a_re), fpr_sqr(a_im)),
            fpr_add(fpr_sqr(b_re), fpr_sqr(b_im)),
        ));
    }
}

pub(crate) fn poly_add_muladj_fft(
    d: &mut [Fpr],
    f_big: &[Fpr],
    g_big: &[Fpr],
    f: &[Fpr],
    g: &[Fpr],
    logn: u32,
) {
    let n = 1usize << logn;
    let hn = n >> 1;
    for u in 0..hn {
        let (a_re, a_im) = fpc_mul(f_big[u], f_big[u + hn], f[u], fpr_neg(f[u + hn]));
        let (b_re, b_im) = fpc_mul(g_big[u], g_big[u + hn], g[u], fpr_neg(g[u + hn]));
        d[u] = fpr_add(a_re, b_re);
        d[u + hn] = fpr_add(a_im, b_im);
    }
}

pub(crate) fn poly_mul_autoadj_fft(a: &mut [Fpr], b: &[Fpr], logn: u32) {
    let n = 1usize << logn;
    let hn = n >> 1;
    for u in 0..hn {
        a[u] = fpr_mul(a[u], b[u]);
        a[u + hn] = fpr_mul(a[u + hn], b[u]);
    }
}

pub(crate) fn poly_div_autoadj_fft(a: &mut [Fpr], b: &[Fpr], logn: u32) {
    let n = 1usize << logn;
    let hn = n >> 1;
    for u in 0..hn {
        let ib = fpr_inv(b[u]);
        a[u] = fpr_mul(a[u], ib);
        a[u + hn] = fpr_mul(a[u + hn], ib);
    }
}

pub(crate) fn poly_ldl_fft(g00: &[Fpr], g01: &mut [Fpr], g11: &mut [Fpr], logn: u32) {
    let n = 1usize << logn;
    let hn = n >> 1;
    for u in 0..hn {
        let g00_re = g00[u];
        let g00_im = g00[u + hn];
        let g01_re = g01[u];
        let g01_im = g01[u + hn];
        let g11_re = g11[u];
        let g11_im = g11[u + hn];
        let (mu_re, mu_im) = fpc_div(g01_re, g01_im, g00_re, g00_im);
        let (p_re, p_im) = fpc_mul(mu_re, mu_im, g01_re, fpr_neg(g01_im));
        let (d_re, d_im) = fpc_sub(g11_re, g11_im, p_re, p_im);
        g11[u] = d_re;
        g11[u + hn] = d_im;
        g01[u] = mu_re;
        g01[u + hn] = fpr_neg(mu_im);
    }
}

pub(crate) fn poly_split_fft(f0: &mut [Fpr], f1: &mut [Fpr], f: &[Fpr], logn: u32) {
    let n = 1usize << logn;
    let hn = n >> 1;
    let qn = hn >> 1;

    f0[0] = f[0];
    f1[0] = f[hn];

    for u in 0..qn {
        let a_re = f[u << 1];
        let a_im = f[(u << 1) + hn];
        let b_re = f[(u << 1) + 1];
        let b_im = f[(u << 1) + 1 + hn];

        let (t_re, t_im) = fpc_add(a_re, a_im, b_re, b_im);
        f0[u] = fpr_half(t_re);
        f0[u + qn] = fpr_half(t_im);

        let (t_re, t_im) = fpc_sub(a_re, a_im, b_re, b_im);
        let (t_re, t_im) = fpc_mul(
            t_re,
            t_im,
            FPR_GM_TAB[(u + hn) << 1],
            fpr_neg(FPR_GM_TAB[((u + hn) << 1) + 1]),
        );
        f1[u] = fpr_half(t_re);
        f1[u + qn] = fpr_half(t_im);
    }
}

pub(crate) fn poly_merge_fft(f: &mut [Fpr], f0: &[Fpr], f1: &[Fpr], logn: u32) {
    let n = 1usize << logn;
    let hn = n >> 1;
    let qn = hn >> 1;

    f[0] = f0[0];
    f[hn] = f1[0];

    for u in 0..qn {
        let a_re = f0[u];
        let a_im = f0[u + qn];
        let (b_re, b_im) = fpc_mul(
            f1[u],
            f1[u + qn],
            FPR_GM_TAB[(u + hn) << 1],
            FPR_GM_TAB[((u + hn) << 1) + 1],
        );
        let (t_re, t_im) = fpc_add(a_re, a_im, b_re, b_im);
        f[u << 1] = t_re;
        f[(u << 1) + hn] = t_im;
        let (t_re, t_im) = fpc_sub(a_re, a_im, b_re, b_im);
        f[(u << 1) + 1] = t_re;
        f[(u << 1) + 1 + hn] = t_im;
    }
}

#[allow(dead_code)]
#[inline]
pub(crate) fn _keep_fpr_double(x: Fpr) -> Fpr {
    fpr_double(x)
}
