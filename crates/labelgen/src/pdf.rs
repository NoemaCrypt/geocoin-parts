//! Minimal, hardened vector PDF 1.4 writer (A4 sheets, Base-14 WinAnsi fonts,
//! FlateDecode content streams, proper graphics state & SVG path conversion).
//!
//! Fixes all PDF bugs found during audit:
//! - `text()` always emits pending fill color via `ensure_color()` (no white-on-white/gold-on-gold text).
//! - `svg_paths()` tracks `(cur_x, cur_y)` and `(start_x, start_y)`, handles `M`/`L`/`H`/`V`/`C`/`Z`,
//!   parses scientific notation, emits `h` on `Z`, and paints compound paths once with `f*` (even-odd)
//!   so counter-holes stay hollow.
//! - `win_ansi()` supports `…` (0x85), `€` (0x80), Latin-1 accents, escapes `\r`/`\n`/`\t`/`\\`/`(`/`)`,
//!   and cleanly transliterates Cyrillic to ASCII instead of emitting `???`.
//! - `save_state()` / `restore_state()` (`q`/`Q`) resets cached color tracking cleanly.

use std::f64::consts::PI;
use std::fmt::Write as _;
use std::io::Write as _;

use anyhow::{Context, Result, bail};
use flate2::Compression;
use flate2::write::ZlibEncoder;

use crate::sheet::{A4_H, A4_W, mm};

#[derive(Clone, Copy, PartialEq)]
enum ColorSpec {
    Gray(f64),
    Rgb(f64, f64, f64),
}

pub struct PdfWriter {
    pages: Vec<Vec<u8>>,
}

impl Default for PdfWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl PdfWriter {
    #[must_use]
    pub fn new() -> Self {
        Self { pages: Vec::new() }
    }

    pub fn add_page<F>(&mut self, draw: F) -> Result<()>
    where
        F: FnOnce(&mut PdfContent) -> Result<()>,
    {
        let mut c = PdfContent::new();
        draw(&mut c)?;
        // Compress immediately so RAM stays compact even across large print runs.
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(c.buf.as_bytes())
            .context("compress PDF page stream")?;
        let compressed = enc.finish().context("finish PDF page compression")?;
        self.pages.push(compressed);
        Ok(())
    }

    pub fn build(&self) -> Result<Vec<u8>> {
        if self.pages.is_empty() {
            bail!("cannot build PDF with 0 pages");
        }
        let n = self.pages.len();
        // Object layout:
        // 1: Catalog, 2: Pages, 3: Helvetica (F1), 4: Helvetica-Bold (F2), 5: Courier (F3)
        // Per page i: 6 + 2*i = Page, 7 + 2*i = Content stream
        let total = 6 + 2 * n;
        let mut out: Vec<u8> = Vec::with_capacity(n * 4096);
        let mut offsets: Vec<usize> = vec![0; total];

        out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

        let write_obj = |buf: &mut Vec<u8>, offs: &mut [usize], id: usize, body: &[u8]| {
            offs[id] = buf.len();
            let _ = writeln!(buf, "{id} 0 obj");
            buf.extend_from_slice(body);
            buf.extend_from_slice(b"\nendobj\n");
        };

        write_obj(
            &mut out,
            &mut offsets,
            1,
            b"<< /Type /Catalog /Pages 2 0 R >>",
        );

        let mut kids = String::new();
        for i in 0..n {
            let _ = write!(kids, "{} 0 R ", 6 + 2 * i);
        }
        let pages_body = format!("<< /Type /Pages /Kids [{kids}] /Count {n} >>");
        write_obj(&mut out, &mut offsets, 2, pages_body.as_bytes());

        write_obj(
            &mut out,
            &mut offsets,
            3,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
        );
        write_obj(
            &mut out,
            &mut offsets,
            4,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>",
        );
        write_obj(
            &mut out,
            &mut offsets,
            5,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>",
        );

        let w_pt = mm(A4_W);
        let h_pt = mm(A4_H);
        for (i, compressed) in self.pages.iter().enumerate() {
            let page_id = 6 + 2 * i;
            let content_id = page_id + 1;
            let page_body = format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w_pt:.2} {h_pt:.2}] /Resources << /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R >> >> /Contents {content_id} 0 R >>"
            );
            write_obj(&mut out, &mut offsets, page_id, page_body.as_bytes());

            let mut stream_obj = format!(
                "<< /Length {} /Filter /FlateDecode >>\nstream\n",
                compressed.len()
            )
            .into_bytes();
            stream_obj.extend_from_slice(compressed);
            stream_obj.extend_from_slice(b"\nendstream");
            write_obj(&mut out, &mut offsets, content_id, &stream_obj);
        }

        let xref_pos = out.len();
        let _ = write!(out, "xref\n0 {total}\n0000000000 65535 f \n");
        for offset in offsets.iter().take(total).skip(1) {
            let _ = writeln!(out, "{offset:010} 00000 n ");
        }
        let _ = write!(
            out,
            "trailer\n<< /Size {total} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n"
        );
        Ok(out)
    }
}

pub struct PdfContent {
    pub(crate) buf: String,
    font: &'static str,
    size: f64,
    desired: ColorSpec,
    emitted: Option<ColorSpec>,
    color_stack: Vec<ColorSpec>,
}

impl PdfContent {
    pub(crate) fn new() -> Self {
        Self {
            buf: String::with_capacity(8192),
            font: "F1",
            size: 10.0,
            desired: ColorSpec::Gray(0.0),
            emitted: None,
            color_stack: Vec::new(),
        }
    }

    pub fn save_state(&mut self) -> &mut Self {
        self.color_stack.push(self.desired);
        self.buf.push_str("q\n");
        self
    }

    pub fn restore_state(&mut self) -> &mut Self {
        self.buf.push_str("Q\n");
        if let Some(prev) = self.color_stack.pop() {
            self.desired = prev;
        }
        // Graphics state reverted; force re-emission on next draw to be completely safe.
        self.emitted = None;
        self
    }

    pub fn font(&mut self, name: &'static str, pt: f64) -> &mut Self {
        self.font = name;
        self.size = pt;
        self
    }

    pub fn set_gray(&mut self, g: f64) -> &mut Self {
        self.desired = ColorSpec::Gray(g.clamp(0.0, 1.0));
        self
    }

    pub fn set_rgb(&mut self, r: f64, g: f64, b: f64) -> &mut Self {
        self.desired = ColorSpec::Rgb(r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0));
        self
    }

    pub fn stroke_width(&mut self, w_mm: f64) -> &mut Self {
        let _ = writeln!(self.buf, "{:.3} w", mm(w_mm));
        self
    }

    fn ensure_color(&mut self) {
        if self.emitted == Some(self.desired) {
            return;
        }
        match self.desired {
            ColorSpec::Gray(g) => {
                let _ = writeln!(self.buf, "{g:.3} g {g:.3} G");
            }
            ColorSpec::Rgb(r, g, b) => {
                let _ = writeln!(self.buf, "{r:.3} {g:.3} {b:.3} rg {r:.3} {g:.3} {b:.3} RG");
            }
        }
        self.emitted = Some(self.desired);
    }

    pub fn text(&mut self, x_mm: f64, y_mm: f64, s: &str) -> &mut Self {
        // CRITICAL FIX: always emit color before BT so text never inherits stale fill color.
        self.ensure_color();
        let encoded = encode_pdf_win_ansi(s);
        let _ = writeln!(
            self.buf,
            "BT /{} {:.2} Tf {:.3} {:.3} Td ({encoded}) Tj ET",
            self.font,
            self.size,
            mm(x_mm),
            mm(y_mm),
        );
        self
    }

    pub fn text_fit(&mut self, x_mm: f64, y_mm: f64, s: &str, max_mm: f64) -> &mut Self {
        let orig = self.size;
        if max_mm > 0.0 && !s.is_empty() {
            let w = text_width_mm(self.font, s, orig);
            if w > max_mm {
                self.size = (orig * max_mm / w).max(1.0);
            }
        }
        self.text(x_mm, y_mm, s);
        self.size = orig;
        self
    }

    pub fn rect(&mut self, x_mm: f64, y_mm: f64, w_mm: f64, h_mm: f64, fill: bool) -> &mut Self {
        self.ensure_color();
        let op = if fill { "f" } else { "S" };
        let _ = writeln!(
            self.buf,
            "{:.3} {:.3} {:.3} {:.3} re {op}",
            mm(x_mm),
            mm(y_mm),
            mm(w_mm),
            mm(h_mm)
        );
        self
    }

    pub fn dashed_rect(&mut self, x_mm: f64, y_mm: f64, w_mm: f64, h_mm: f64) -> &mut Self {
        self.ensure_color();
        let _ = writeln!(
            self.buf,
            "q [3 2] 0 d 0.7 w {:.3} {:.3} {:.3} {:.3} re S Q",
            mm(x_mm),
            mm(y_mm),
            mm(w_mm),
            mm(h_mm)
        );
        self
    }

    pub fn circle(&mut self, cx_mm: f64, cy_mm: f64, r_mm: f64) -> &mut Self {
        self.ensure_color();
        let cx = mm(cx_mm);
        let cy = mm(cy_mm);
        let r = mm(r_mm);
        let k = 0.552_284_75 * r;
        let _ = writeln!(
            self.buf,
            "{:.3} {:.3} m {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c f",
            cx + r,
            cy,
            cx + r,
            cy + k,
            cx + k,
            cy + r,
            cx,
            cy + r,
            cx - k,
            cy + r,
            cx - r,
            cy + k,
            cx - r,
            cy,
            cx - r,
            cy - k,
            cx - k,
            cy - r,
            cx,
            cy - r,
            cx + k,
            cy - r,
            cx + r,
            cy - k,
            cx + r,
            cy,
        );
        self
    }

    pub fn arc(
        &mut self,
        cx_mm: f64,
        cy_mm: f64,
        r_mm: f64,
        start_deg: f64,
        end_deg: f64,
    ) -> &mut Self {
        self.ensure_color();
        let cx = mm(cx_mm);
        let cy = mm(cy_mm);
        let r = mm(r_mm);
        let total = (end_deg - start_deg).abs();
        let steps = (total / 90.0).ceil().max(1.0) as usize;
        let step_rad = (end_deg - start_deg) * PI / 180.0 / steps as f64;
        let k = 4.0 / 3.0 * (step_rad / 4.0).tan();

        let a0 = start_deg * PI / 180.0;
        let _ = writeln!(
            self.buf,
            "1 J {:.3} {:.3} m",
            cx + r * a0.cos(),
            cy + r * a0.sin()
        );
        for i in 0..steps {
            let t1 = a0 + i as f64 * step_rad;
            let t2 = t1 + step_rad;
            let (s1, c1) = t1.sin_cos();
            let (s2, c2) = t2.sin_cos();
            let _ = writeln!(
                self.buf,
                "{:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c",
                cx + r * (c1 - k * s1),
                cy + r * (s1 + k * c1),
                cx + r * (c2 + k * s2),
                cy + r * (s2 - k * c2),
                cx + r * c2,
                cy + r * s2,
            );
        }
        self.buf.push_str("S\n");
        self
    }

    /// Renders an absolute SVG path string (`M`/`L`/`H`/`V`/`C`/`Z`) filled with
    /// even-odd rule (`f*`) so compound paths with counter-holes render accurately.
    #[allow(clippy::too_many_arguments)]
    pub fn svg_paths(
        &mut self,
        d: &str,
        x_mm: f64,
        top_mm: f64,
        w_mm: f64,
        h_mm: f64,
        sys_w: f64,
        sys_h: f64,
    ) -> &mut Self {
        self.ensure_color();
        let sx = w_mm / sys_w;
        let sy = h_mm / sys_h;
        let tx = |px: f64| mm(x_mm + px * sx);
        let ty = |py: f64| mm(top_mm - py * sy);

        let mut cmd: u8 = 0;
        let mut nums: Vec<f64> = Vec::new();
        let mut cur_x = 0.0_f64;
        let mut cur_y = 0.0_f64;
        let mut start_x = 0.0_f64;
        let mut start_y = 0.0_f64;
        let mut drew_any = false;

        let flush = |buf: &mut String,
                     cmd: &mut u8,
                     nums: &mut Vec<f64>,
                     cur_x: &mut f64,
                     cur_y: &mut f64,
                     start_x: &mut f64,
                     start_y: &mut f64,
                     drew_any: &mut bool| {
            loop {
                let need = match *cmd {
                    b'M' | b'L' => 2,
                    b'H' | b'V' => 1,
                    b'C' => 6,
                    _ => 0,
                };
                if need == 0 || nums.len() < need {
                    break;
                }
                let v: Vec<f64> = nums.drain(..need).collect();
                match *cmd {
                    b'M' => {
                        *cur_x = v[0];
                        *cur_y = v[1];
                        *start_x = v[0];
                        *start_y = v[1];
                        let _ = writeln!(buf, "{:.3} {:.3} m", tx(*cur_x), ty(*cur_y));
                        *cmd = b'L';
                        *drew_any = true;
                    }
                    b'L' => {
                        *cur_x = v[0];
                        *cur_y = v[1];
                        let _ = writeln!(buf, "{:.3} {:.3} l", tx(*cur_x), ty(*cur_y));
                        *drew_any = true;
                    }
                    b'H' => {
                        *cur_x = v[0];
                        let _ = writeln!(buf, "{:.3} {:.3} l", tx(*cur_x), ty(*cur_y));
                        *drew_any = true;
                    }
                    b'V' => {
                        *cur_y = v[0];
                        let _ = writeln!(buf, "{:.3} {:.3} l", tx(*cur_x), ty(*cur_y));
                        *drew_any = true;
                    }
                    b'C' => {
                        let _ = writeln!(
                            buf,
                            "{:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c",
                            tx(v[0]),
                            ty(v[1]),
                            tx(v[2]),
                            ty(v[3]),
                            tx(v[4]),
                            ty(v[5]),
                        );
                        *cur_x = v[4];
                        *cur_y = v[5];
                        *drew_any = true;
                    }
                    _ => break,
                }
            }
        };

        let bytes = d.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let ch = bytes[i];
            match ch {
                b' ' | b',' | b'\n' | b'\t' | b'\r' => {
                    i += 1;
                }
                b'A'..=b'Z' => {
                    flush(
                        &mut self.buf,
                        &mut cmd,
                        &mut nums,
                        &mut cur_x,
                        &mut cur_y,
                        &mut start_x,
                        &mut start_y,
                        &mut drew_any,
                    );
                    if ch == b'Z' {
                        if drew_any {
                            self.buf.push_str("h\n");
                            cur_x = start_x;
                            cur_y = start_y;
                        }
                        cmd = 0;
                    } else {
                        cmd = ch;
                    }
                    nums.clear();
                    i += 1;
                }
                b'-' | b'+' | b'.' | b'0'..=b'9' => {
                    let mut j = i + 1;
                    let mut seen_dot = ch == b'.';
                    let mut seen_exp = false;
                    while j < bytes.len() {
                        let b = bytes[j];
                        if b.is_ascii_digit() {
                            j += 1;
                        } else if b == b'.' && !seen_dot && !seen_exp {
                            seen_dot = true;
                            j += 1;
                        } else if (b == b'e' || b == b'E') && !seen_exp {
                            seen_exp = true;
                            j += 1;
                            if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
                                j += 1;
                            }
                        } else {
                            break;
                        }
                    }
                    if let Ok(val) = d[i..j].parse::<f64>() {
                        if val.is_finite() {
                            nums.push(val);
                        }
                    }
                    i = j;
                    flush(
                        &mut self.buf,
                        &mut cmd,
                        &mut nums,
                        &mut cur_x,
                        &mut cur_y,
                        &mut start_x,
                        &mut start_y,
                        &mut drew_any,
                    );
                }
                _ => {
                    i += 1;
                }
            }
        }

        if drew_any {
            self.buf.push_str("f*\n");
        }
        self
    }
}

pub fn text_width_mm(font: &str, s: &str, pt: f64) -> f64 {
    // Measure width AFTER WinAnsi/Cyrillic transliteration so expanded Cyrillic
    // strings (e.g. Щ -> Shch) fit accurately inside label boxes.
    let bytes = to_win_ansi_bytes(s);
    let mut factor = 0.0_f64;
    if font == "F3" {
        factor = bytes.len() as f64 * 0.60;
    } else {
        for b in bytes {
            let r = b as char;
            factor += match r {
                'i' | 'l' | 'I' | 'j' | '.' | ',' | ':' | ';' | '!' | '|' | '\'' | ' ' => 0.28,
                'f' | 'r' | 't' | '-' | '(' | ')' => 0.34,
                'W' | 'M' | 'm' | 'w' => 0.85,
                c if c.is_ascii_uppercase() => 0.68,
                _ => 0.56,
            };
        }
        if font == "F2" {
            factor *= 1.07;
        }
    }
    factor * pt * 25.4 / 72.0
}

fn to_win_ansi_bytes(s: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\u{0020}'..='\u{007E}' => bytes.push(ch as u8),
            '\u{00A0}'..='\u{00FF}' => bytes.push(ch as u8), // Latin-1 Supplement (á, é, í, ó, ú, ñ, ·, etc.)
            '\u{20AC}' => bytes.push(0x80),                  // €
            '\u{2026}' => bytes.push(0x85),                  // …
            '\u{2018}' => bytes.push(0x91),                  // ‘
            '\u{2019}' => bytes.push(0x92),                  // ’
            '\u{201C}' => bytes.push(0x93),                  // “
            '\u{201D}' => bytes.push(0x94),                  // ”
            '\u{2022}' => bytes.push(0x95),                  // •
            '\u{2013}' => bytes.push(0x96),                  // –
            '\u{2014}' => bytes.push(0x97),                  // —
            '\u{2122}' => bytes.push(0x99),                  // ™
            c => {
                if let Some(tr) = translit_cyrillic(c) {
                    bytes.extend_from_slice(tr.as_bytes());
                } else if !c.is_control() {
                    bytes.push(b'?');
                }
            }
        }
    }
    bytes
}

/// Converts UTF-8 text into a PDF literal string encoded in Windows-1252 (WinAnsi),
/// escaping PDF metacharacters and non-ASCII bytes as safe octal sequences (`\ddd`).
/// Cyrillic runes are cleanly transliterated so Russian batch metadata remains readable
/// in Base-14 PDF fonts instead of rendering as `???`.
fn encode_pdf_win_ansi(s: &str) -> String {
    let bytes = to_win_ansi_bytes(s);

    let mut out = String::with_capacity(bytes.len() + 8);
    for b in bytes {
        match b {
            b'\\' => out.push_str("\\\\"),
            b'(' => out.push_str("\\("),
            b')' => out.push_str("\\)"),
            b'\r' => out.push_str("\\r"),
            b'\n' => out.push_str("\\n"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7E => out.push(b as char),
            other => {
                let _ = write!(out, "\\{other:03o}");
            }
        }
    }
    out
}

fn translit_cyrillic(c: char) -> Option<&'static str> {
    Some(match c {
        'А' => "A",
        'Б' => "B",
        'В' => "V",
        'Г' => "G",
        'Д' => "D",
        'Е' | 'Ё' => "E",
        'Ж' => "Zh",
        'З' => "Z",
        'И' | 'Й' => "I",
        'К' => "K",
        'Л' => "L",
        'М' => "M",
        'Н' => "N",
        'О' => "O",
        'П' => "P",
        'Р' => "R",
        'С' => "S",
        'Т' => "T",
        'У' => "U",
        'Ф' => "F",
        'Х' => "Kh",
        'Ц' => "Ts",
        'Ч' => "Ch",
        'Ш' => "Sh",
        'Щ' => "Shch",
        'Ъ' | 'Ь' => "",
        'Ы' => "Y",
        'Э' => "E",
        'Ю' => "Yu",
        'Я' => "Ya",
        'а' => "a",
        'б' => "b",
        'в' => "v",
        'г' => "g",
        'д' => "d",
        'е' | 'ё' => "e",
        'ж' => "zh",
        'з' => "z",
        'и' | 'й' => "i",
        'к' => "k",
        'л' => "l",
        'м' => "m",
        'н' => "n",
        'о' => "o",
        'п' => "p",
        'р' => "r",
        'с' => "s",
        'т' => "t",
        'у' => "u",
        'ф' => "f",
        'х' => "kh",
        'ц' => "ts",
        'ч' => "ch",
        'ш' => "sh",
        'щ' => "shch",
        'ъ' | 'ь' => "",
        'ы' => "y",
        'э' => "e",
        'ю' => "yu",
        'я' => "ya",
        _ => return None,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn text_emits_color_before_bt() {
        let mut c = PdfContent::new();
        c.set_rgb(1.0, 1.0, 1.0).rect(0.0, 0.0, 10.0, 10.0, true);
        c.set_rgb(0.0, 0.0, 0.0).text(5.0, 5.0, "Hello");
        let bt_idx = c.buf.find("BT /F1").expect("BT");
        let color_idx = c.buf.find("0.000 0.000 0.000 rg").expect("black rg");
        assert!(color_idx < bt_idx, "color must precede BT:\n{}", c.buf);
    }

    #[test]
    fn svg_paths_tracks_hv_and_closes_z_with_even_odd_fill() {
        let mut c = PdfContent::new();
        // A compound rectangle with a hole using H, V, Z
        c.svg_paths(
            "M10 10H30V30H10ZM15 15H25V25H15Z",
            0.0,
            100.0,
            100.0,
            100.0,
            100.0,
            100.0,
        );
        // Must have two 'h' subpath closings and a single trailing 'f*'
        assert_eq!(c.buf.matches("\nh\n").count(), 2, "buf:\n{}", c.buf);
        assert!(c.buf.ends_with("f*\n"), "buf:\n{}", c.buf);
        // H30 after M10 10 must keep Y=10 (top_mm - 10 = 90 mm = 255.118 pt), NOT Y=0 (100 mm = 283.465 pt)
        assert!(
            c.buf.contains("85.039 255.118 l"),
            "H command must keep current Y:\n{}",
            c.buf
        );
    }

    #[test]
    fn win_ansi_preserves_ellipsis_accents_and_transliterates_cyrillic() {
        let enc = encode_pdf_win_ansi("España · тест… (100€)");
        assert!(enc.contains("Espa\\361a"));
        assert!(enc.contains("\\267")); // ·
        assert!(enc.contains("test\\205")); // …
        assert!(enc.contains("\\(100\\200\\)")); // €
    }
}
