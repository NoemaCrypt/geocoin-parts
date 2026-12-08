//! Hash-to-point and L2 norm acceptance checks
//! matching PQClean `falcon-512_clean` (`common.c`, MIT license).

use super::rng::Shake256Stream;

const L2BOUND: [u32; 11] = [
    0, 101_498, 208_714, 428_865, 892_039, 1_852_696, 3_842_630, 7_959_734, 16_468_416, 34_034_726,
    70_265_242,
];

pub(crate) fn hash_to_point_ct(sc: &mut Shake256Stream, x: &mut [u16], logn: u32) {
    const OVERTAB: [usize; 11] = [0, 65, 67, 71, 77, 86, 100, 122, 154, 205, 287];

    let n = 1usize << logn;
    let over = OVERTAB[logn as usize];
    let m = n + over;
    let mut buf_all = vec![0u16; m];

    for slot in &mut buf_all {
        let mut raw = [0u8; 2];
        sc.extract(&mut raw);
        let w = (u32::from(raw[0]) << 8) | u32::from(raw[1]);
        let mut wr = w.wrapping_sub(24578u32 & (w.wrapping_sub(24578) >> 31).wrapping_sub(1));
        wr = wr.wrapping_sub(24578u32 & (wr.wrapping_sub(24578) >> 31).wrapping_sub(1));
        wr = wr.wrapping_sub(12289u32 & (wr.wrapping_sub(12289) >> 31).wrapping_sub(1));
        wr |= (w.wrapping_sub(61445) >> 31).wrapping_sub(1);
        *slot = wr as u16;
    }

    let mut p = 1usize;
    while p <= over {
        let mut v = 0usize;
        for u in 0..m {
            let sv = u32::from(buf_all[u]);
            let j = (u - v) as u32;
            let mut mk = (sv >> 15).wrapping_sub(1);
            v = v.wrapping_add((mk & 1) as usize);
            if u < p {
                continue;
            }
            let dv = u32::from(buf_all[u - p]);
            mk &= (((j & (p as u32)).wrapping_add(0x1FF)) >> 9).wrapping_neg();
            buf_all[u] = (sv ^ (mk & (sv ^ dv))) as u16;
            buf_all[u - p] = (dv ^ (mk & (sv ^ dv))) as u16;
        }
        p <<= 1;
    }

    x[..n].copy_from_slice(&buf_all[..n]);
}

pub(crate) fn is_short(s1: &[i16], s2: &[i16], logn: u32) -> bool {
    let n = 1usize << logn;
    let mut s = 0u32;
    let mut ng = 0u32;
    for u in 0..n {
        let z1 = i32::from(s1[u]);
        s = s.wrapping_add((z1 * z1) as u32);
        ng |= s;
        let z2 = i32::from(s2[u]);
        s = s.wrapping_add((z2 * z2) as u32);
        ng |= s;
    }
    s |= (ng >> 31).wrapping_neg();
    s <= L2BOUND[logn as usize]
}

pub(crate) fn is_short_half(mut sqn: u32, s2: &[i16], logn: u32) -> bool {
    let n = 1usize << logn;
    let mut ng = (sqn >> 31).wrapping_neg();
    for &v in &s2[..n] {
        let z = i32::from(v);
        sqn = sqn.wrapping_add((z * z) as u32);
        ng |= sqn;
    }
    sqn |= (ng >> 31).wrapping_neg();
    sqn <= L2BOUND[logn as usize]
}
