//! Branded vector SVG QR code generator for GeoCoin Parts.
//! Fixes integer-division knockoutSize bug, Version-1 cutout safety,
//! gradientUnits="userSpaceOnUse", quiet-zone validation, and optional private permissions.

use std::fmt::Write as _;
use std::fs::File;
use std::io::Read;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, ValueEnum};
use geocoin_parts_core::atomic_write_file;
use qrcode::{Color, EcLevel, QrCode};
use zeroize::{Zeroize, Zeroizing};

const MAX_PAYLOAD_BYTES: usize = 8 * 1024;

#[derive(Copy, Clone, Debug, ValueEnum)]
enum StyleName {
    Light,
    Dark,
    Ink,
}

#[derive(Clone, Copy)]
struct Palette {
    bg: &'static str,
    fg: &'static str,
    fg2: &'static str,
    emblem: &'static str,
    knockout: &'static str,
}

impl StyleName {
    const fn palette(self) -> Palette {
        match self {
            Self::Light => Palette {
                bg: "#ffffff",
                fg: "#165c7d",
                fg2: "#0d4560",
                emblem: "#165c7d",
                knockout: "#ffffff",
            },
            Self::Dark => Palette {
                bg: "#165c7d",
                fg: "#ffffff",
                fg2: "#d9edf2",
                emblem: "#ffffff",
                knockout: "#165c7d",
            },
            Self::Ink => Palette {
                bg: "#ffffff",
                fg: "#0b2531",
                fg2: "#165c7d",
                emblem: "#165c7d",
                knockout: "#ffffff",
            },
        }
    }
}

#[derive(Parser, Debug)]
#[command(name = "qr-studio", about = "Branded SVG QR generator")]
struct Args {
    /// Data / URL encoded into the QR code (for sensitive payloads prefer --stdin or --url-file)
    #[arg(long = "url", conflicts_with_all = ["stdin", "url_file"])]
    url: Option<String>,

    /// Read payload from stdin (avoids exposing sensitive URLs in process argv)
    #[arg(long = "stdin", default_value_t = false, conflicts_with = "url_file")]
    stdin: bool,

    /// Read payload from a file (avoids exposing sensitive URLs in process argv)
    #[arg(long = "url-file")]
    url_file: Option<PathBuf>,

    /// Output SVG file path
    #[arg(long = "out", default_value = "qr.svg")]
    out: PathBuf,

    /// Color style: light | dark | ink (note: dark produces an inverted QR with lower hardware-scanner compatibility)
    #[arg(long = "style", value_enum, default_value_t = StyleName::Light)]
    style: StyleName,

    /// Include center emblem cutout (automatically disabled on small QR versions to preserve scannability)
    #[arg(long = "logo", default_value_t = true, action = clap::ArgAction::Set)]
    logo: bool,

    /// Quiet zone in modules (ISO/IEC 18004 requires >= 4; max 64)
    #[arg(long = "quiet", default_value_t = 4)]
    quiet: usize,

    /// Write file with 0600 permissions and omit URL from logs (automatically enabled for --stdin / --url-file)
    #[arg(long = "private", default_value_t = false)]
    private: bool,
}

fn main() -> Result<()> {
    let args = Args::parse();
    if !(4..=64).contains(&args.quiet) {
        bail!("--quiet must be within 4..=64 (ISO/IEC 18004 minimum is 4)");
    }
    let is_private = args.private || args.stdin || args.url_file.is_some();
    let payload = load_payload(&args)?;
    if payload.is_empty() {
        bail!("QR payload must not be empty");
    }

    let qr = QrCode::with_error_correction_level(payload.as_bytes(), EcLevel::H)
        .context("encode QR code")?;
    let n = qr.width();
    let matrix: Vec<Vec<bool>> = (0..n)
        .map(|y| (0..n).map(|x| qr[(x, y)] == Color::Dark).collect())
        .collect();

    let svg = Zeroizing::new(render_svg(
        &matrix,
        args.style.palette(),
        args.logo,
        args.quiet,
    ));
    let mode = if is_private { 0o600 } else { 0o644 };
    atomic_write_file(&args.out, svg.as_bytes(), mode)
        .with_context(|| format!("write {}", args.out.display()))?;

    if is_private {
        eprintln!("[redacted]: {n}x{n} modules -> {}", args.out.display());
    } else {
        eprintln!(
            "{}: {n}x{n} modules -> {}",
            payload.as_str(),
            args.out.display()
        );
    }
    Ok(())
}

fn utf8_zeroizing(raw: Vec<u8>, label: &str) -> Result<Zeroizing<String>> {
    match String::from_utf8(raw) {
        Ok(s) => Ok(Zeroizing::new(strip_single_newline(s))),
        Err(err) => {
            let mut bytes = err.into_bytes();
            bytes.zeroize();
            bail!("{label} must be valid UTF-8")
        }
    }
}

fn load_payload(args: &Args) -> Result<Zeroizing<String>> {
    if args.stdin {
        let mut buf = Zeroizing::new(Vec::new());
        std::io::stdin()
            .take((MAX_PAYLOAD_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .context("read QR payload from stdin")?;
        if buf.len() > MAX_PAYLOAD_BYTES {
            bail!("QR payload exceeds {MAX_PAYLOAD_BYTES} bytes");
        }
        return utf8_zeroizing(std::mem::take(&mut *buf), "QR payload on stdin");
    }
    if let Some(ref path) = args.url_file {
        let f = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let mut buf = Zeroizing::new(Vec::new());
        f.take((MAX_PAYLOAD_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .with_context(|| format!("read {}", path.display()))?;
        if buf.len() > MAX_PAYLOAD_BYTES {
            bail!("QR payload file exceeds {MAX_PAYLOAD_BYTES} bytes");
        }
        return utf8_zeroizing(std::mem::take(&mut *buf), &path.display().to_string());
    }
    if let Some(ref u) = args.url {
        if args.private {
            eprintln!(
                "warning: passing --url on argv exposes sensitive payloads in process lists; prefer --stdin or --url-file"
            );
        }
        return Ok(Zeroizing::new(u.clone()));
    }
    Ok(Zeroizing::new("https://check.geocoin.network".into()))
}

fn strip_single_newline(mut s: String) -> String {
    if s.ends_with('\n') {
        s.pop();
        if s.ends_with('\r') {
            s.pop();
        }
    }
    s
}

/// Computes center cutout width (~18% of matrix side), matching parity of `n`.
/// Returns `0` whenever proportional cutout would be `< 7` modules (Versions 1–3)
/// instead of inflating it to 7x7, preserving Level-H scannability on compact codes.
fn knockout_size(n: usize, logo: bool) -> usize {
    if !logo || n <= 25 {
        return 0;
    }
    let mut k = (n * 18 + 50) / 100;
    if k % 2 != n % 2 {
        k += 1;
    }
    if k < 7 || n.saturating_sub(k) < 14 {
        return 0;
    }
    k
}

fn finder_at(n: usize, x: usize, y: usize) -> bool {
    let top = y < 7;
    let left = x < 7;
    let right = x >= n - 7;
    let bottom = y >= n - 7;
    (top && (left || right)) || (bottom && left)
}

fn fmt_num(v: f64) -> String {
    let s = format!("{v:.2}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

fn ring_path(x: f64, y: f64, size: f64, inner: f64, r: f64) -> String {
    let outer = round_rect(x, y, size, size, r);
    let ix = x + (size - inner) / 2.0;
    let iy = y + (size - inner) / 2.0;
    let hole = round_rect(ix, iy, inner, inner, r * inner / size);
    format!("{outer} {hole}")
}

fn round_rect(x: f64, y: f64, w: f64, h: f64, r: f64) -> String {
    let f = fmt_num;
    format!(
        "M{},{} h{} a{},{} 0 0 1 {},{} v{} a{},{} 0 0 1 {},{} h{} a{},{} 0 0 1 {},{} v{} a{},{} 0 0 1 {},{} z",
        f(x + r),
        f(y),
        f(w - 2.0 * r),
        f(r),
        f(r),
        f(r),
        f(r),
        f(h - 2.0 * r),
        f(r),
        f(r),
        f(-r),
        f(r),
        f(-(w - 2.0 * r)),
        f(r),
        f(r),
        f(-r),
        f(-r),
        f(-(h - 2.0 * r)),
        f(r),
        f(r),
        f(r),
        f(-r),
    )
}

fn emblem_svg(cx: f64, cy: f64, r: f64, color: &str) -> String {
    let f = fmt_num;
    let r_out = r * 0.78;
    let c_out = 2.0 * std::f64::consts::PI * r_out;
    let r_in = r * 0.36;
    let c_in = 2.0 * std::f64::consts::PI * r_in;
    format!(
        "<g fill=\"none\" stroke=\"{color}\" stroke-linecap=\"round\">\n  <circle cx=\"{}\" cy=\"{}\" r=\"{}\" stroke-width=\"{}\" stroke-dasharray=\"{} {}\" transform=\"rotate(-38 {} {})\"/>\n  <circle cx=\"{}\" cy=\"{}\" r=\"{}\" stroke-width=\"{}\" stroke-dasharray=\"{} {}\" transform=\"rotate(126 {} {})\"/>\n</g>\n<circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"{color}\"/>\n",
        f(cx),
        f(cy),
        f(r_out),
        f(r * 0.30),
        f(c_out * 0.56),
        f(c_out * 0.44),
        f(cx),
        f(cy),
        f(cx),
        f(cy),
        f(r_in),
        f(r * 0.28),
        f(c_in * 0.50),
        f(c_in * 0.50),
        f(cx),
        f(cy),
        f(cx),
        f(cy),
        f(r * 0.17),
    )
}

fn render_svg(m: &[Vec<bool>], st: Palette, logo: bool, quiet: usize) -> String {
    let n = m.len();
    let total = n + 2 * quiet;
    let grad = !st.fg2.is_empty() && st.fg2 != st.fg;
    let ko = knockout_size(n, logo);
    let kox = (n - ko) / 2;

    let mut b = String::with_capacity(n * n * 36);
    let _ = writeln!(
        b,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {total} {total}\" width=\"1024\" height=\"1024\" role=\"img\" aria-label=\"Verification QR\">"
    );
    b.push_str("<title>QR</title>\n<defs>\n");
    if grad {
        // userSpaceOnUse spans the gradient smoothly across the whole QR code rather than resetting per module.
        let _ = writeln!(
            b,
            "  <linearGradient id=\"fg\" gradientUnits=\"userSpaceOnUse\" x1=\"0\" y1=\"0\" x2=\"{total}\" y2=\"{total}\"><stop offset=\"0\" stop-color=\"{}\"/><stop offset=\"1\" stop-color=\"{}\"/></linearGradient>",
            st.fg, st.fg2
        );
    }
    b.push_str("</defs>\n");

    let fill = if grad { "url(#fg)" } else { st.fg };
    if !st.bg.is_empty() {
        let _ = writeln!(
            b,
            "<rect width=\"{total}\" height=\"{total}\" fill=\"{}\"/>",
            st.bg
        );
    }

    let o = quiet as f64;
    let _ = writeln!(b, "<g fill=\"{fill}\">");
    for (y, row) in m.iter().enumerate() {
        for (x, &dark) in row.iter().enumerate() {
            if !dark || finder_at(n, x, y) {
                continue;
            }
            if ko > 0 && x >= kox && x < kox + ko && y >= kox && y < kox + ko {
                continue;
            }
            let _ = writeln!(
                b,
                "<rect x=\"{}\" y=\"{}\" width=\"0.88\" height=\"0.88\" rx=\"0.36\"/>",
                fmt_num(o + x as f64 + 0.06),
                fmt_num(o + y as f64 + 0.06),
            );
        }
    }

    for (ex, ey) in [(0usize, 0usize), (n - 7, 0), (0, n - 7)] {
        let x = o + ex as f64;
        let y = o + ey as f64;
        let _ = writeln!(
            b,
            "<path fill-rule=\"evenodd\" d=\"{}\"/>",
            ring_path(x, y, 7.0, 5.0, 1.9)
        );
        let _ = writeln!(
            b,
            "<rect x=\"{}\" y=\"{}\" width=\"3\" height=\"3\" rx=\"1.05\"/>",
            fmt_num(x + 2.0),
            fmt_num(y + 2.0),
        );
    }
    b.push_str("</g>\n");

    if ko > 0 {
        let x = o + kox as f64;
        let c = x + ko as f64 / 2.0;
        let _ = writeln!(
            b,
            "<rect x=\"{}\" y=\"{}\" width=\"{ko}\" height=\"{ko}\" rx=\"{}\" fill=\"{}\"/>",
            fmt_num(x),
            fmt_num(x),
            fmt_num(ko as f64 * 0.22),
            st.knockout,
        );
        b.push_str(&emblem_svg(c, c, ko as f64 * 0.40, st.emblem));
    }

    b.push_str("</svg>\n");
    b
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn knockout_size_proportional_and_disables_small_versions() {
        assert_eq!(knockout_size(21, true), 0); // Version 1 stays scannable
        assert_eq!(knockout_size(25, true), 0); // Version 2 avoids oversized 7x7 cutout
        assert_eq!(knockout_size(29, true), 0); // Version 3 (18% = 5 < 7) stays cutout-free
        assert_eq!(knockout_size(33, true), 7); // Version 4 (18% = 6 -> parity 7)
        assert_eq!(knockout_size(49, true), 9); // 49 * 0.18 = 8.82 -> 9 (matches odd parity)
        assert_eq!(knockout_size(49, false), 0);
    }

    #[test]
    fn render_uses_user_space_gradient_grouped_fill_and_exact_quiet_zone() {
        let qr = QrCode::with_error_correction_level(b"https://check.geocoin.network", EcLevel::H)
            .expect("qr");
        let n = qr.width();
        let m: Vec<Vec<bool>> = (0..n)
            .map(|y| (0..n).map(|x| qr[(x, y)] == Color::Dark).collect())
            .collect();
        let svg = render_svg(&m, StyleName::Light.palette(), true, 4);
        assert!(svg.contains("gradientUnits=\"userSpaceOnUse\""));
        assert!(svg.contains("<g fill=\"url(#fg)\">"));
        assert!(svg.contains(&format!("viewBox=\"0 0 {} {}\"", n + 8, n + 8)));
    }
}
