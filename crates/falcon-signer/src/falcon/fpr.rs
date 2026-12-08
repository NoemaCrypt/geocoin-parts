//! Integer-emulated IEEE-754 binary64 floating-point arithmetic (`fpr`)
//! translated verbatim from PQClean `falcon-512_clean` (`fpr.h` / `fpr.c`, MIT license).
//! Guarantees bit-identical cross-architecture deterministic Falcon-512 key generation.

pub(crate) type Fpr = u64;

pub(crate) const FPR_Q: Fpr = 4_667_981_563_525_332_992;
pub(crate) const FPR_INVERSE_OF_Q: Fpr = 4_545_632_735_260_551_042;
pub(crate) const FPR_INV_2SQRSIGMA0: Fpr = 4_594_603_506_513_722_306;
pub(crate) const FPR_INV_SIGMA: [Fpr; 11] = [
    0,
    4_574_611_497_772_390_042,
    4_574_501_679_055_810_265,
    4_574_396_282_908_341_804,
    4_574_245_855_758_572_086,
    4_574_103_865_040_221_165,
    4_573_969_550_563_515_544,
    4_573_842_244_705_920_822,
    4_573_721_358_406_441_454,
    4_573_606_369_665_796_042,
    4_573_496_814_039_276_259,
];
pub(crate) const FPR_SIGMA_MIN: [Fpr; 11] = [
    0,
    4_607_707_126_469_777_035,
    4_607_777_455_861_499_430,
    4_607_846_828_256_951_418,
    4_607_949_175_006_100_261,
    4_608_049_571_757_433_526,
    4_608_148_125_896_792_003,
    4_608_244_935_301_382_692,
    4_608_340_089_478_362_016,
    4_608_433_670_533_905_013,
    4_608_525_754_002_622_308,
];
pub(crate) const FPR_LOG2: Fpr = 4_604_418_534_313_441_775;
pub(crate) const FPR_INV_LOG2: Fpr = 4_609_176_140_021_203_710;
pub(crate) const FPR_BNORM_MAX: Fpr = 4_670_353_323_383_631_276;
pub(crate) const FPR_ZERO: Fpr = 0;
pub(crate) const FPR_ONE: Fpr = 4_607_182_418_800_017_408;
pub(crate) const FPR_TWO: Fpr = 4_611_686_018_427_387_904;
pub(crate) const FPR_ONEHALF: Fpr = 4_602_678_819_172_646_912;
pub(crate) const FPR_PTWO31: Fpr = 4_746_794_007_248_502_784;
pub(crate) const FPR_PTWO31M1: Fpr = 4_746_794_007_244_308_480;
pub(crate) const FPR_MTWO31M1: Fpr = 13_970_166_044_099_084_288;
pub(crate) const FPR_PTWO63M1: Fpr = 4_890_909_195_324_358_656;
pub(crate) const FPR_MTWO63M1: Fpr = 14_114_281_232_179_134_464;
pub(crate) const FPR_PTWO63: Fpr = 4_890_909_195_324_358_656;

#[inline]
fn fpr_ursh(mut x: u64, n: i32) -> u64 {
    x ^= (x ^ (x >> 32)) & ((n >> 5) as u64).wrapping_neg();
    x >> ((n & 31) as u32)
}

#[inline]
fn fpr_irsh(mut x: i64, n: i32) -> i64 {
    x ^= (x ^ (x >> 32)) & ((n >> 5) as i64).wrapping_neg();
    x >> ((n & 31) as u32)
}

#[inline]
fn fpr_ulsh(mut x: u64, n: i32) -> u64 {
    x ^= (x ^ (x << 32)) & ((n >> 5) as u64).wrapping_neg();
    x << ((n & 31) as u32)
}

#[inline]
fn fpr_pack(s: i32, mut e: i32, mut m: u64) -> Fpr {
    e = e.wrapping_add(1076);
    let t = (e as u32) >> 31;
    m &= (t as u64).wrapping_sub(1);

    let t = (m >> 54) as u32;
    e &= (t as i32).wrapping_neg();

    let mut x = (((s as u64) << 63) | (m >> 2)).wrapping_add(((e as u32) as u64) << 52);
    let f = (m as u32) & 7;
    x = x.wrapping_add(((0xC8u32 >> f) & 1) as u64);
    x
}

#[inline]
fn fpr_norm64(m: &mut u64, e: &mut i32) {
    *e = e.wrapping_sub(63);

    let mut nt = (*m >> 32) as u32;
    nt = (nt | nt.wrapping_neg()) >> 31;
    *m ^= (*m ^ (*m << 32)) & (nt as u64).wrapping_sub(1);
    *e = e.wrapping_add((nt << 5) as i32);

    nt = (*m >> 48) as u32;
    nt = (nt | nt.wrapping_neg()) >> 31;
    *m ^= (*m ^ (*m << 16)) & (nt as u64).wrapping_sub(1);
    *e = e.wrapping_add((nt << 4) as i32);

    nt = (*m >> 56) as u32;
    nt = (nt | nt.wrapping_neg()) >> 31;
    *m ^= (*m ^ (*m << 8)) & (nt as u64).wrapping_sub(1);
    *e = e.wrapping_add((nt << 3) as i32);

    nt = (*m >> 60) as u32;
    nt = (nt | nt.wrapping_neg()) >> 31;
    *m ^= (*m ^ (*m << 4)) & (nt as u64).wrapping_sub(1);
    *e = e.wrapping_add((nt << 2) as i32);

    nt = (*m >> 62) as u32;
    nt = (nt | nt.wrapping_neg()) >> 31;
    *m ^= (*m ^ (*m << 2)) & (nt as u64).wrapping_sub(1);
    *e = e.wrapping_add((nt << 1) as i32);

    nt = (*m >> 63) as u32;
    *m ^= (*m ^ (*m << 1)) & (nt as u64).wrapping_sub(1);
    *e = e.wrapping_add(nt as i32);
}

pub(crate) fn fpr_scaled(mut i: i64, sc: i32) -> Fpr {
    let s = ((i as u64) >> 63) as i32;
    i ^= (s as i64).wrapping_neg();
    i = i.wrapping_add(s as i64);

    let mut m = i as u64;
    let mut e = 9i32.wrapping_add(sc);
    fpr_norm64(&mut m, &mut e);

    m |= ((m as u32 & 0x1FF).wrapping_add(0x1FF)) as u64;
    m >>= 9;

    let t = (((i | i.wrapping_neg()) as u64) >> 63) as u32;
    m &= (t as u64).wrapping_neg();
    e &= (t as i32).wrapping_neg();

    fpr_pack(s, e, m)
}

#[inline]
pub(crate) fn fpr_of(i: i64) -> Fpr {
    fpr_scaled(i, 0)
}

#[inline]
pub(crate) fn fpr_rint(x: Fpr) -> i64 {
    let mut m = ((x << 10) | (1u64 << 62)) & ((1u64 << 63) - 1);
    let mut e = 1085i32.wrapping_sub(((x >> 52) as i32) & 0x7FF);

    m &= (((e.wrapping_sub(64) as u32) >> 31) as u64).wrapping_neg();
    e &= 63;

    let d = fpr_ulsh(m, 63 - e);
    let dd = (d as u32) | (((d >> 32) as u32) & 0x1FFF_FFFF);
    let f = ((d >> 61) as u32) | ((dd | dd.wrapping_neg()) >> 31);
    m = fpr_ursh(m, e).wrapping_add(((0xC8u32 >> f) & 1) as u64);

    let s = (x >> 63) as u32;
    ((m as i64) ^ (s as i64).wrapping_neg()).wrapping_add(s as i64)
}

#[inline]
pub(crate) fn fpr_floor(x: Fpr) -> i64 {
    let e = ((x >> 52) as i32) & 0x7FF;
    let t = x >> 63;
    let mut xi = (((x << 10) | (1u64 << 62)) & ((1u64 << 63) - 1)) as i64;
    xi = (xi ^ (t as i64).wrapping_neg()).wrapping_add(t as i64);
    let cc = 1085i32.wrapping_sub(e);
    xi = fpr_irsh(xi, cc & 63);
    xi ^= (xi ^ (t as i64).wrapping_neg())
        & (((63i32.wrapping_sub(cc) as u32) >> 31) as i64).wrapping_neg();
    xi
}

#[inline]
pub(crate) fn fpr_trunc(x: Fpr) -> i64 {
    let e = ((x >> 52) as i32) & 0x7FF;
    let mut xu = ((x << 10) | (1u64 << 62)) & ((1u64 << 63) - 1);
    let cc = 1085i32.wrapping_sub(e);
    xu = fpr_ursh(xu, cc & 63);
    xu &= (((cc.wrapping_sub(64) as u32) >> 31) as u64).wrapping_neg();
    let t = x >> 63;
    xu = (xu ^ t.wrapping_neg()).wrapping_add(t);
    xu as i64
}

pub(crate) fn fpr_add(mut x: Fpr, mut y: Fpr) -> Fpr {
    let mut m = (1u64 << 63) - 1;
    let za = (x & m).wrapping_sub(y & m);
    let cs = ((za >> 63) as u32)
        | ((1u32.wrapping_sub((za.wrapping_neg() >> 63) as u32)) & ((x >> 63) as u32));
    m = (x ^ y) & (cs as u64).wrapping_neg();
    x ^= m;
    y ^= m;

    let mut ex = (x >> 52) as i32;
    let sx = ex >> 11;
    ex &= 0x7FF;
    m = (((ex.wrapping_add(0x7FF) >> 11) as u32) as u64) << 52;
    let mut xu = ((x & ((1u64 << 52) - 1)) | m) << 3;
    ex = ex.wrapping_sub(1078);

    let mut ey = (y >> 52) as i32;
    let sy = ey >> 11;
    ey &= 0x7FF;
    m = (((ey.wrapping_add(0x7FF) >> 11) as u32) as u64) << 52;
    let mut yu = ((y & ((1u64 << 52) - 1)) | m) << 3;
    ey = ey.wrapping_sub(1078);

    let mut cc = ex.wrapping_sub(ey);
    yu &= (((cc.wrapping_sub(60) as u32) >> 31) as u64).wrapping_neg();
    cc &= 63;

    m = fpr_ulsh(1, cc).wrapping_sub(1);
    yu |= (yu & m).wrapping_add(m);
    yu = fpr_ursh(yu, cc);

    xu = xu.wrapping_add(yu.wrapping_sub((yu << 1) & ((sx ^ sy) as u64).wrapping_neg()));

    fpr_norm64(&mut xu, &mut ex);

    xu |= ((xu as u32 & 0x1FF).wrapping_add(0x1FF)) as u64;
    xu >>= 9;
    ex = ex.wrapping_add(9);

    fpr_pack(sx, ex, xu)
}

#[inline]
pub(crate) fn fpr_sub(x: Fpr, y: Fpr) -> Fpr {
    fpr_add(x, y ^ (1u64 << 63))
}

#[inline]
pub(crate) fn fpr_neg(x: Fpr) -> Fpr {
    x ^ (1u64 << 63)
}

#[inline]
pub(crate) fn fpr_half(mut x: Fpr) -> Fpr {
    x = x.wrapping_sub(1u64 << 52);
    let t = ((((x >> 52) as u32) & 0x7FF).wrapping_add(1)) >> 11;
    x &= (t as u64).wrapping_sub(1);
    x
}

#[inline]
pub(crate) fn fpr_double(x: Fpr) -> Fpr {
    x.wrapping_add(((((((x >> 52) as u32) & 0x7FF).wrapping_add(0x7FF)) >> 11) as u64) << 52)
}

pub(crate) fn fpr_mul(x: Fpr, y: Fpr) -> Fpr {
    let xu = (x & ((1u64 << 52) - 1)) | (1u64 << 52);
    let yu = (y & ((1u64 << 52) - 1)) | (1u64 << 52);

    let x0 = (xu as u32) & 0x01FF_FFFF;
    let x1 = (xu >> 25) as u32;
    let y0 = (yu as u32) & 0x01FF_FFFF;
    let y1 = (yu >> 25) as u32;

    let mut w = (x0 as u64) * (y0 as u64);
    let z0 = (w as u32) & 0x01FF_FFFF;
    let mut z1 = (w >> 25) as u32;
    w = (x0 as u64) * (y1 as u64);
    z1 = z1.wrapping_add((w as u32) & 0x01FF_FFFF);
    let mut z2 = (w >> 25) as u32;
    w = (x1 as u64) * (y0 as u64);
    z1 = z1.wrapping_add((w as u32) & 0x01FF_FFFF);
    z2 = z2.wrapping_add((w >> 25) as u32);
    let mut zu = (x1 as u64) * (y1 as u64);
    z2 = z2.wrapping_add(z1 >> 25);
    z1 &= 0x01FF_FFFF;
    zu = zu.wrapping_add(z2 as u64);

    zu |= (((z0 | z1).wrapping_add(0x01FF_FFFF)) >> 25) as u64;

    let zv = (zu >> 1) | (zu & 1);
    let w = zu >> 55;
    zu ^= (zu ^ zv) & w.wrapping_neg();

    let ex = ((x >> 52) & 0x7FF) as i32;
    let ey = ((y >> 52) & 0x7FF) as i32;
    let e = ex
        .wrapping_add(ey)
        .wrapping_sub(2100)
        .wrapping_add(w as i32);
    let s = ((x ^ y) >> 63) as i32;

    let d = ((ex.wrapping_add(0x7FF)) & (ey.wrapping_add(0x7FF))) >> 11;
    zu &= (d as u64).wrapping_neg();

    fpr_pack(s, e, zu)
}

#[inline]
pub(crate) fn fpr_sqr(x: Fpr) -> Fpr {
    fpr_mul(x, x)
}

pub(crate) fn fpr_div(x: Fpr, y: Fpr) -> Fpr {
    let mut xu = (x & ((1u64 << 52) - 1)) | (1u64 << 52);
    let yu = (y & ((1u64 << 52) - 1)) | (1u64 << 52);

    let mut q = 0u64;
    for _ in 0..55 {
        let b = (xu.wrapping_sub(yu) >> 63).wrapping_sub(1);
        xu = xu.wrapping_sub(b & yu);
        q |= b & 1;
        xu <<= 1;
        q <<= 1;
    }
    q |= (xu | xu.wrapping_neg()) >> 63;

    let q2 = (q >> 1) | (q & 1);
    let w = q >> 55;
    q ^= (q ^ q2) & w.wrapping_neg();

    let ex = ((x >> 52) & 0x7FF) as i32;
    let ey = ((y >> 52) & 0x7FF) as i32;
    let mut e = ex.wrapping_sub(ey).wrapping_sub(55).wrapping_add(w as i32);
    let mut s = ((x ^ y) >> 63) as i32;

    let d = ex.wrapping_add(0x7FF) >> 11;
    s &= d;
    e &= d.wrapping_neg();
    q &= (d as u64).wrapping_neg();

    fpr_pack(s, e, q)
}

#[inline]
pub(crate) fn fpr_inv(x: Fpr) -> Fpr {
    fpr_div(FPR_ONE, x)
}

pub(crate) fn fpr_sqrt(x: Fpr) -> Fpr {
    let mut xu = (x & ((1u64 << 52) - 1)) | (1u64 << 52);
    let ex = ((x >> 52) & 0x7FF) as i32;
    let mut e = ex.wrapping_sub(1023);

    xu = xu.wrapping_add(xu & ((e & 1) as u64).wrapping_neg());
    e >>= 1;
    xu <<= 1;

    let mut q = 0u64;
    let mut s = 0u64;
    let mut r = 1u64 << 53;
    for _ in 0..54 {
        let t = s.wrapping_add(r);
        let b = (xu.wrapping_sub(t) >> 63).wrapping_sub(1);
        s = s.wrapping_add((r << 1) & b);
        xu = xu.wrapping_sub(t & b);
        q = q.wrapping_add(r & b);
        xu <<= 1;
        r >>= 1;
    }

    q <<= 1;
    q |= (xu | xu.wrapping_neg()) >> 63;

    e = e.wrapping_sub(54);
    q &= ((ex.wrapping_add(0x7FF) >> 11) as u64).wrapping_neg();

    fpr_pack(0, e, q)
}

#[inline]
pub(crate) fn fpr_lt(x: Fpr, y: Fpr) -> bool {
    let sx = x as i64;
    let mut sy = y as i64;
    sy &= !((sx ^ sy) >> 63);

    let cc0 = ((sx.wrapping_sub(sy) >> 63) as i32) & 1;
    let cc1 = ((sy.wrapping_sub(sx) >> 63) as i32) & 1;

    (cc0 ^ ((cc0 ^ cc1) & (((x & y) >> 63) as i32))) != 0
}

pub(crate) fn fpr_expm_p63(x: Fpr, ccs: Fpr) -> u64 {
    const C: [u64; 13] = [
        0x0000_0004_7411_83A3,
        0x0000_0036_548C_FC06,
        0x0000_024F_DCBF_140A,
        0x0000_171D_939D_E045,
        0x0000_D00C_F58F_6F84,
        0x0006_8068_1CF7_96E3,
        0x002D_82D8_305B_0FEA,
        0x0111_1111_0E06_6FD0,
        0x0555_5555_5507_0F00,
        0x1555_5555_5581_FF00,
        0x4000_0000_0002_B400,
        0x7FFF_FFFF_FFFF_4800,
        0x8000_0000_0000_0000,
    ];

    let mut y = C[0];
    let z = (fpr_trunc(fpr_mul(x, FPR_PTWO63)) as u64) << 1;
    for &c_u in &C[1..] {
        let hi = ((u128::from(z) * u128::from(y)) >> 64) as u64;
        y = c_u.wrapping_sub(hi);
    }

    let z = (fpr_trunc(fpr_mul(ccs, FPR_PTWO63)) as u64) << 1;
    ((u128::from(z) * u128::from(y)) >> 64) as u64
}
