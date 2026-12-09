//! NTT modulo q = 12289, signature verification, public key computation, and
//! private key completion matching PQClean `falcon-512_clean` (`vrfy.c`, MIT license).

use zeroize::Zeroizing;

use super::common::is_short;
use super::tables::{GMB, IGMB};

const Q: u32 = 12289;
const Q0I: u32 = 12287;
const R: u32 = 4091;
const R2: u32 = 10952;

#[inline]
fn mq_conv_small(x: i32) -> u32 {
    let mut y = x as u32;
    y = y.wrapping_add(Q & (y >> 31).wrapping_neg());
    y
}

#[inline]
fn mq_add(x: u32, y: u32) -> u32 {
    let mut d = x.wrapping_add(y).wrapping_sub(Q);
    d = d.wrapping_add(Q & (d >> 31).wrapping_neg());
    d
}

#[inline]
fn mq_sub(x: u32, y: u32) -> u32 {
    let mut d = x.wrapping_sub(y);
    d = d.wrapping_add(Q & (d >> 31).wrapping_neg());
    d
}

#[inline]
fn mq_rshift1(mut x: u32) -> u32 {
    x = x.wrapping_add(Q & (x & 1).wrapping_neg());
    x >> 1
}

#[inline]
fn mq_montymul(x: u32, y: u32) -> u32 {
    let mut z = x.wrapping_mul(y);
    let w = (z.wrapping_mul(Q0I) & 0xFFFF).wrapping_mul(Q);
    z = z.wrapping_add(w) >> 16;
    z = z.wrapping_sub(Q);
    z = z.wrapping_add(Q & (z >> 31).wrapping_neg());
    z
}

#[inline]
fn mq_montysqr(x: u32) -> u32 {
    mq_montymul(x, x)
}

#[inline]
fn mq_div_12289(x: u32, y: u32) -> u32 {
    let y0 = mq_montymul(y, R2);
    let y1 = mq_montysqr(y0);
    let y2 = mq_montymul(y1, y0);
    let y3 = mq_montymul(y2, y1);
    let y4 = mq_montysqr(y3);
    let y5 = mq_montysqr(y4);
    let y6 = mq_montysqr(y5);
    let y7 = mq_montysqr(y6);
    let y8 = mq_montysqr(y7);
    let y9 = mq_montymul(y8, y2);
    let y10 = mq_montymul(y9, y8);
    let y11 = mq_montysqr(y10);
    let y12 = mq_montysqr(y11);
    let y13 = mq_montymul(y12, y9);
    let y14 = mq_montysqr(y13);
    let y15 = mq_montysqr(y14);
    let y16 = mq_montymul(y15, y10);
    let y17 = mq_montysqr(y16);
    let y18 = mq_montymul(y17, y0);
    mq_montymul(y18, x)
}

fn mq_ntt(a: &mut [u16], logn: u32) {
    let n = 1usize << logn;
    let mut t = n;
    let mut m = 1usize;
    while m < n {
        let ht = t >> 1;
        let mut j1 = 0usize;
        for i in 0..m {
            let s = u32::from(GMB[m + i]);
            let j2 = j1 + ht;
            for j in j1..j2 {
                let u = u32::from(a[j]);
                let v = mq_montymul(u32::from(a[j + ht]), s);
                a[j] = mq_add(u, v) as u16;
                a[j + ht] = mq_sub(u, v) as u16;
            }
            j1 += t;
        }
        t = ht;
        m <<= 1;
    }
}

fn mq_intt(a: &mut [u16], logn: u32) {
    let n = 1usize << logn;
    let mut t = 1usize;
    let mut m = n;
    while m > 1 {
        let hm = m >> 1;
        let dt = t << 1;
        let mut j1 = 0usize;
        for i in 0..hm {
            let j2 = j1 + t;
            let s = u32::from(IGMB[hm + i]);
            for j in j1..j2 {
                let u = u32::from(a[j]);
                let v = u32::from(a[j + t]);
                a[j] = mq_add(u, v) as u16;
                let w = mq_sub(u, v);
                a[j + t] = mq_montymul(w, s) as u16;
            }
            j1 += dt;
        }
        t = dt;
        m = hm;
    }

    let mut ni = R;
    let mut m = n;
    while m > 1 {
        ni = mq_rshift1(ni);
        m >>= 1;
    }
    for v in &mut a[..n] {
        *v = mq_montymul(u32::from(*v), ni) as u16;
    }
}

fn mq_poly_tomonty(f: &mut [u16], logn: u32) {
    let n = 1usize << logn;
    for v in &mut f[..n] {
        *v = mq_montymul(u32::from(*v), R2) as u16;
    }
}

fn mq_poly_montymul_ntt(f: &mut [u16], g: &[u16], logn: u32) {
    let n = 1usize << logn;
    for u in 0..n {
        f[u] = mq_montymul(u32::from(f[u]), u32::from(g[u])) as u16;
    }
}

fn mq_poly_sub(f: &mut [u16], g: &[u16], logn: u32) {
    let n = 1usize << logn;
    for u in 0..n {
        f[u] = mq_sub(u32::from(f[u]), u32::from(g[u])) as u16;
    }
}

pub(crate) fn to_ntt_monty(h: &mut [u16], logn: u32) {
    mq_ntt(h, logn);
    mq_poly_tomonty(h, logn);
}

pub(crate) fn verify_raw(c0: &[u16], s2: &[i16], h: &[u16], logn: u32) -> bool {
    let n = 1usize << logn;
    let mut tt = vec![0u16; n];
    for u in 0..n {
        let mut w = i32::from(s2[u]) as u32;
        w = w.wrapping_add(Q & (w >> 31).wrapping_neg());
        tt[u] = w as u16;
    }

    mq_ntt(&mut tt, logn);
    mq_poly_montymul_ntt(&mut tt, h, logn);
    mq_intt(&mut tt, logn);
    mq_poly_sub(&mut tt, c0, logn);

    let mut s1 = vec![0i16; n];
    for u in 0..n {
        let mut w = i32::from(tt[u]);
        w -= (Q & (((Q >> 1).wrapping_sub(w as u32)) >> 31).wrapping_neg()) as i32;
        s1[u] = w as i16;
    }

    is_short(&s1, s2, logn)
}

pub(crate) fn compute_public(h: &mut [u16], f: &[i8], g: &[i8], logn: u32) -> bool {
    let n = 1usize << logn;
    let mut tt = Zeroizing::new(vec![0u16; n]);
    for u in 0..n {
        tt[u] = mq_conv_small(i32::from(f[u])) as u16;
        h[u] = mq_conv_small(i32::from(g[u])) as u16;
    }
    mq_ntt(h, logn);
    mq_ntt(&mut tt, logn);
    for u in 0..n {
        if tt[u] == 0 {
            return false;
        }
        h[u] = mq_div_12289(u32::from(h[u]), u32::from(tt[u])) as u16;
    }
    mq_intt(h, logn);
    true
}

pub(crate) fn complete_private(
    g_big: &mut [i8],
    f: &[i8],
    g: &[i8],
    f_big: &[i8],
    logn: u32,
) -> bool {
    let n = 1usize << logn;
    let mut t1 = Zeroizing::new(vec![0u16; n]);
    let mut t2 = Zeroizing::new(vec![0u16; n]);
    for u in 0..n {
        t1[u] = mq_conv_small(i32::from(g[u])) as u16;
        t2[u] = mq_conv_small(i32::from(f_big[u])) as u16;
    }
    mq_ntt(&mut t1, logn);
    mq_ntt(&mut t2, logn);
    mq_poly_tomonty(&mut t1, logn);
    mq_poly_montymul_ntt(&mut t1, &t2, logn);
    for u in 0..n {
        t2[u] = mq_conv_small(i32::from(f[u])) as u16;
    }
    mq_ntt(&mut t2, logn);
    for u in 0..n {
        if t2[u] == 0 {
            return false;
        }
        t1[u] = mq_div_12289(u32::from(t1[u]), u32::from(t2[u])) as u16;
    }
    mq_intt(&mut t1, logn);
    for u in 0..n {
        let mut w = u32::from(t1[u]);
        w = w.wrapping_sub(Q & !((w.wrapping_sub(Q >> 1) >> 31).wrapping_neg()));
        let gi = w as i32;
        if !(-127..=127).contains(&gi) {
            return false;
        }
        g_big[u] = gi as i8;
    }
    true
}
