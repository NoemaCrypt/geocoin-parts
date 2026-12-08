//! Encoding and decoding of Falcon-512 keys and compressed signatures
//! matching PQClean `falcon-512_clean` (`codec.c`, MIT license).

pub(crate) const MAX_FG_BITS: [u8; 11] = [0, 8, 8, 8, 8, 8, 7, 7, 6, 6, 5];
pub(crate) const MAX_FG_UPPER_BITS: [u8; 11] = [0, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8];

pub(crate) fn modq_encode(out: &mut [u8], x: &[u16], logn: u32) -> usize {
    let n = 1usize << logn;
    if x.len() < n {
        return 0;
    }
    for &v in &x[..n] {
        if v >= 12289 {
            return 0;
        }
    }
    let out_len = ((n * 14) + 7) >> 3;
    if out_len > out.len() {
        return 0;
    }
    let mut idx = 0usize;
    let mut acc = 0u32;
    let mut acc_len = 0u32;
    for &v in &x[..n] {
        acc = (acc << 14) | u32::from(v);
        acc_len += 14;
        while acc_len >= 8 {
            acc_len -= 8;
            out[idx] = (acc >> acc_len) as u8;
            idx += 1;
        }
    }
    if acc_len > 0 {
        out[idx] = (acc << (8 - acc_len)) as u8;
    }
    out_len
}

pub(crate) fn modq_decode(x: &mut [u16], logn: u32, inp: &[u8]) -> usize {
    let n = 1usize << logn;
    if x.len() < n {
        return 0;
    }
    let in_len = ((n * 14) + 7) >> 3;
    if in_len > inp.len() {
        return 0;
    }
    let mut bi = 0usize;
    let mut acc = 0u32;
    let mut acc_len = 0u32;
    let mut u = 0usize;
    while u < n {
        acc = (acc << 8) | u32::from(inp[bi]);
        bi += 1;
        acc_len += 8;
        if acc_len >= 14 {
            acc_len -= 14;
            let w = (acc >> acc_len) & 0x3FFF;
            if w >= 12289 {
                return 0;
            }
            x[u] = w as u16;
            u += 1;
        }
    }
    if (acc & ((1u32 << acc_len) - 1)) != 0 {
        return 0;
    }
    in_len
}

pub(crate) fn trim_i8_encode(out: &mut [u8], x: &[i8], logn: u32, bits: u32) -> usize {
    let n = 1usize << logn;
    if x.len() < n {
        return 0;
    }
    let maxv = (1i32 << (bits - 1)) - 1;
    let minv = -maxv;
    for &v in &x[..n] {
        let vi = i32::from(v);
        if vi < minv || vi > maxv {
            return 0;
        }
    }
    let out_len = ((n * (bits as usize)) + 7) >> 3;
    if out_len > out.len() {
        return 0;
    }
    let mut idx = 0usize;
    let mut acc = 0u32;
    let mut acc_len = 0u32;
    let mask = (1u32 << bits) - 1;
    for &v in &x[..n] {
        acc = (acc << bits) | (u32::from(v as u8) & mask);
        acc_len += bits;
        while acc_len >= 8 {
            acc_len -= 8;
            out[idx] = (acc >> acc_len) as u8;
            idx += 1;
        }
    }
    if acc_len > 0 {
        out[idx] = (acc << (8 - acc_len)) as u8;
    }
    out_len
}

pub(crate) fn trim_i8_decode(x: &mut [i8], logn: u32, bits: u32, inp: &[u8]) -> usize {
    let n = 1usize << logn;
    if x.len() < n {
        return 0;
    }
    let in_len = ((n * (bits as usize)) + 7) >> 3;
    if in_len > inp.len() {
        return 0;
    }
    let mut bi = 0usize;
    let mut u = 0usize;
    let mut acc = 0u32;
    let mut acc_len = 0u32;
    let mask1 = (1u32 << bits) - 1;
    let mask2 = 1u32 << (bits - 1);
    while u < n {
        acc = (acc << 8) | u32::from(inp[bi]);
        bi += 1;
        acc_len += 8;
        while acc_len >= bits && u < n {
            acc_len -= bits;
            let mut w = (acc >> acc_len) & mask1;
            w |= (w & mask2).wrapping_neg();
            if w == mask2.wrapping_neg() {
                return 0;
            }
            x[u] = (w as i32) as i8;
            u += 1;
        }
    }
    if (acc & ((1u32 << acc_len) - 1)) != 0 {
        return 0;
    }
    in_len
}

pub(crate) fn comp_encode(out: &mut [u8], x: &[i16], logn: u32) -> usize {
    let n = 1usize << logn;
    if x.len() < n {
        return 0;
    }
    for &v in &x[..n] {
        if !(-2047..=2047).contains(&v) {
            return 0;
        }
    }
    let mut acc = 0u32;
    let mut acc_len = 0u32;
    let mut v = 0usize;
    for &xi in &x[..n] {
        acc <<= 1;
        let mut t = i32::from(xi);
        if t < 0 {
            t = -t;
            acc |= 1;
        }
        let mut w = t as u32;

        acc <<= 7;
        acc |= w & 127;
        w >>= 7;
        acc_len += 8;

        acc <<= w + 1;
        acc |= 1;
        acc_len += w + 1;

        while acc_len >= 8 {
            acc_len -= 8;
            if v >= out.len() {
                return 0;
            }
            out[v] = (acc >> acc_len) as u8;
            v += 1;
        }
    }
    if acc_len > 0 {
        if v >= out.len() {
            return 0;
        }
        out[v] = (acc << (8 - acc_len)) as u8;
        v += 1;
    }
    v
}

pub(crate) fn comp_decode(x: &mut [i16], logn: u32, inp: &[u8]) -> usize {
    let n = 1usize << logn;
    if x.len() < n {
        return 0;
    }
    let mut acc = 0u32;
    let mut acc_len = 0u32;
    let mut v = 0usize;
    for xi in &mut x[..n] {
        if v >= inp.len() {
            return 0;
        }
        acc = (acc << 8) | u32::from(inp[v]);
        v += 1;
        let b = acc >> acc_len;
        let s = b & 128;
        let mut m = b & 127;

        loop {
            if acc_len == 0 {
                if v >= inp.len() {
                    return 0;
                }
                acc = (acc << 8) | u32::from(inp[v]);
                v += 1;
                acc_len = 8;
            }
            acc_len -= 1;
            if ((acc >> acc_len) & 1) != 0 {
                break;
            }
            m += 128;
            if m > 2047 {
                return 0;
            }
        }

        if s != 0 && m == 0 {
            return 0;
        }
        *xi = if s != 0 { -(m as i16) } else { m as i16 };
    }

    if (acc & ((1u32 << acc_len) - 1)) != 0 {
        return 0;
    }
    v
}
