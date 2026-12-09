//! A4 2x5 (90x54 mm) label sheet rendering in SVG and PDF.

use std::fmt::Write as _;

use anyhow::{Context, Result, bail};
use qrcode::{Color, EcLevel, QrCode};
use zeroize::Zeroizing;

use crate::brands::Brand;
use crate::logo_cantabria::{
    CANTABRIA_ICON, CANTABRIA_ICON_H, CANTABRIA_ICON_W, CANTABRIA_LOGO_H, CANTABRIA_LOGO_W,
    CANTABRIA_TAGLINE, CANTABRIA_WORDMARK, cantabria_icon_svg, cantabria_logo_svg,
};
use crate::pdf::{PdfContent, PdfWriter, text_width_mm};

pub const A4_W: f64 = 210.0;
pub const A4_H: f64 = 297.0;

pub const LABEL_W: f64 = 90.0;
pub const LABEL_H: f64 = 54.0;
pub const COLS: usize = 2;
pub const ROWS: usize = 5;
pub const PER_SHEET: usize = COLS * ROWS;
pub const MARGIN_X: f64 = 12.5;
pub const MARGIN_Y: f64 = 11.5;
pub const GAP_X: f64 = 5.0;
pub const GAP_Y: f64 = 2.5;

#[derive(Clone, Debug)]
pub struct Label {
    pub unit_id: String,
    pub claim_code: Zeroizing<String>,
    pub batch_name: String,
    pub serial: String,
    pub public_url: String,
    pub redeem_url: Zeroizing<String>,
    pub item: String,
    pub issue_address: String,
    pub recipient_name: String,
    pub recipient_address: String,
}

#[must_use]
pub fn sheets_count(n: usize) -> usize {
    n.div_ceil(PER_SHEET)
}

#[must_use]
pub fn mm(v: f64) -> f64 {
    v * 72.0 / 25.4
}

fn grid_pos_svg(idx: usize) -> (f64, f64) {
    let col = idx % COLS;
    let row = idx / COLS;
    let x = MARGIN_X + col as f64 * (LABEL_W + GAP_X);
    let y = MARGIN_Y + row as f64 * (LABEL_H + GAP_Y);
    (x, y)
}

fn grid_pos_pdf(idx: usize) -> (f64, f64) {
    let (x, yt) = grid_pos_svg(idx);
    (x, A4_H - yt)
}

pub fn format_recipient(name: &str, addr: &str) -> String {
    match (name.trim(), addr.trim()) {
        ("", "") => String::new(),
        (n, "") => n.to_string(),
        ("", a) => a.to_string(),
        (n, a) => format!("{n}, {a}"),
    }
}

fn issued_to(l: &Label) -> String {
    let mut parts = Vec::new();
    if !l.issue_address.trim().is_empty() {
        parts.push(format!("issued: {}", l.issue_address.trim()));
    }
    let rec = format_recipient(&l.recipient_name, &l.recipient_address);
    if !rec.is_empty() {
        parts.push(format!("to: {rec}"));
    }
    parts.join(" · ")
}

#[must_use]
pub fn svg_color(rgb: [f64; 3]) -> String {
    let ch = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", ch(rgb[0]), ch(rgb[1]), ch(rgb[2]))
}

/// XML 1.0-safe escaping for SVG text and attribute values (also strips illegal XML 1.0 control chars).
#[must_use]
pub fn svg_esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            // Strip illegal XML 1.0 control characters and noncharacters
            '\u{0000}'..='\u{0008}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000E}'..='\u{001F}'
            | '\u{FFFE}'
            | '\u{FFFF}' => {}
            other => out.push(other),
        }
    }
    out
}

fn auto_size(raw_text: &str, base: f64, max_mm: f64, per_char: f64) -> f64 {
    let count = raw_text.chars().count();
    if count == 0 || per_char <= 0.0 || max_mm <= 0.0 {
        return base;
    }
    let fit = max_mm / (count as f64 * per_char);
    fit.min(base)
}

/// Emits `textLength` ONLY when the estimated rendered width would exceed `max_mm`,
/// avoiding artificial stretching/compression of normal short strings.
fn svg_overflow_attr(raw_text: &str, size: f64, max_mm: f64, mode: &str) -> String {
    let natural = raw_text.chars().count() as f64 * size * 0.58;
    if natural > max_mm && max_mm > 0.0 {
        format!(" textLength=\"{max_mm:.1}\" lengthAdjust=\"{mode}\"")
    } else {
        String::new()
    }
}

fn encode_qr(data: &str, with_logo: bool) -> Result<QrCode> {
    // Outer QR with center logo needs High ECC (30% recovery); scratch QR is protected under
    // scratch foil and encodes `#u=<64>&c=<24>` (~125 chars), so Low ECC keeps Version 6 (41x41)
    // with larger physical module pitch for reliable 203-300 DPI thermal/offset print scanning.
    let ec = if with_logo { EcLevel::H } else { EcLevel::L };
    QrCode::with_error_correction_level(data.as_bytes(), ec)
        .with_context(|| format!("QR encode failed (len={})", data.len()))
}

fn logo_modules(n: usize, with_logo: bool) -> usize {
    if !with_logo || n <= 21 {
        return 0;
    }
    let mut k = (n as f64 * 0.19 + 0.5) as usize;
    if k % 2 != n % 2 {
        k += 1;
    }
    if k < 7 || n.saturating_sub(k) < 14 {
        return 0;
    }
    k
}

fn in_logo(i: usize, j: usize, k: usize, kx: usize) -> bool {
    k > 0 && i >= kx && i < kx + k && j >= kx && j < kx + k
}

fn in_finder(i: usize, j: usize, n: usize) -> bool {
    let top = j < 7;
    let left = i < 7;
    let right = i >= n - 7;
    let bottom = j >= n - 7;
    (top && (left || right)) || (bottom && left)
}

/// Renders one A4 SVG sheet containing `1..=10` labels.
pub fn svg_sheet(labels: &[Label], sheet_idx: usize, br: &Brand) -> Result<String> {
    if labels.is_empty() || labels.len() > PER_SHEET {
        bail!(
            "svg_sheet expects 1..={PER_SHEET} labels, got {}",
            labels.len()
        );
    }
    let mut b = String::with_capacity(labels.len() * 16_384);
    let _ = write!(
        b,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{A4_W:.1}mm\" height=\"{A4_H:.1}mm\" viewBox=\"0 0 {A4_W:.1} {A4_H:.1}\">"
    );
    let _ = write!(
        b,
        "<rect width=\"{A4_W:.1}\" height=\"{A4_H:.1}\" fill=\"white\"/>"
    );

    let iss_to = issued_to(&labels[0]);
    let mut raw_title = format!("{} · {} · sheet {sheet_idx}", br.name, labels[0].batch_name);
    if !iss_to.is_empty() {
        raw_title.push_str(" · ");
        raw_title.push_str(&iss_to);
    }
    // Measure raw text BEFORE XML escaping.
    let title_sz = auto_size(&raw_title, 3.2, A4_W - 12.0, 0.62);
    let _ = write!(
        b,
        "<text x=\"6.0\" y=\"6.5\" font-size=\"{title_sz:.2}\" fill=\"#888\" font-family=\"monospace\">{}</text>",
        svg_esc(&raw_title)
    );

    for (i, l) in labels.iter().enumerate() {
        let (x, y) = grid_pos_svg(i);
        draw_label_svg(&mut b, l, x, y, br)?;
    }
    b.push_str("</svg>");
    Ok(b)
}

fn draw_label_svg(b: &mut String, l: &Label, x: f64, y: f64, br: &Brand) -> Result<()> {
    let c = svg_color(br.rgb);
    let dark = svg_color(br.dark);

    let _ = write!(
        b,
        "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{LABEL_W:.1}\" height=\"{LABEL_H:.1}\" fill=\"none\" stroke=\"{c}\" stroke-width=\"0.3\"/>"
    );
    let _ = write!(
        b,
        "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{LABEL_W:.1}\" height=\"9\" fill=\"{c}\"/>"
    );

    if br.emblem {
        let sc = 5.0 / CANTABRIA_LOGO_H;
        let _ = write!(
            b,
            "<g transform=\"translate({:.2} {:.2}) scale({sc:.4})\">{}</g>",
            x + 2.8,
            y + 1.9,
            cantabria_logo_svg("#ffffff", "#cfe7f0", "#ffffff")
        );
    } else {
        let name_size = auto_size(br.name, 3.9, LABEL_W * 0.5, 0.62);
        let fit = svg_overflow_attr(br.name, name_size, LABEL_W * 0.5, "spacing");
        let _ = write!(
            b,
            "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"{name_size:.2}\" font-weight=\"bold\" letter-spacing=\"0.45\" font-family=\"sans-serif\" fill=\"#fff\"{fit}>{}</text>",
            x + 3.0,
            y + 6.0,
            svg_esc(br.name)
        );
    }

    if !br.line.is_empty() {
        let line_size = auto_size(br.line, 2.0, LABEL_W * 0.42, 0.55);
        let fit = svg_overflow_attr(br.line, line_size, LABEL_W * 0.42, "spacing");
        let _ = write!(
            b,
            "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"{line_size:.2}\" letter-spacing=\"0.2\" font-family=\"sans-serif\" fill=\"#e8f4f7\" text-anchor=\"end\"{fit}>{}</text>",
            x + LABEL_W - 2.5,
            y + 5.9,
            svg_esc(br.line)
        );
    }

    let title = if l.item.is_empty() {
        l.batch_name.as_str()
    } else {
        l.item.as_str()
    };
    let title_size = auto_size(title, 3.6, LABEL_W - 6.0, 0.56);
    let title_fit = svg_overflow_attr(title, title_size, LABEL_W - 6.0, "spacingAndGlyphs");
    let _ = write!(
        b,
        "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"{title_size:.2}\" font-weight=\"bold\" font-family=\"sans-serif\" fill=\"{dark}\"{title_fit}>{}</text>",
        x + 3.0,
        y + 14.6,
        svg_esc(title)
    );
    let hint_size = auto_size(br.texts.verify_hint, 2.3, LABEL_W - 6.0, 0.52);
    let hint_fit = svg_overflow_attr(
        br.texts.verify_hint,
        hint_size,
        LABEL_W - 6.0,
        "spacingAndGlyphs",
    );
    let _ = write!(
        b,
        "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"{hint_size:.2}\" font-family=\"sans-serif\" fill=\"#5a6f78\"{hint_fit}>{}</text>",
        x + 3.0,
        y + 18.4,
        svg_esc(br.texts.verify_hint)
    );
    let meta_line = format!("batch {} · unit {}…", l.batch_name, l.serial);
    let meta_sz = auto_size(&meta_line, 2.1, LABEL_W - 6.0, 0.60);
    let _ = write!(
        b,
        "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"{meta_sz:.2}\" font-family=\"monospace\" fill=\"#8b9ba1\">{}</text>",
        x + 3.0,
        y + 21.4,
        svg_esc(&meta_line)
    );

    // Outer public QR (with >=4-module quiet zone inside frame box 28x28 mm).
    let outer_data = if l.public_url.is_empty() {
        l.unit_id.as_str()
    } else {
        l.public_url.as_str()
    };
    draw_qr_svg(b, outer_data, x + 2.5, y + 23.0, 27.5, &c, br.emblem)?;

    let cap_size = auto_size(br.texts.public_cap, 2.15, LABEL_W * 0.5, 0.52);
    let _ = write!(
        b,
        "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"{cap_size:.2}\" letter-spacing=\"0.15\" font-family=\"sans-serif\" fill=\"{c}\">{}</text>",
        x + 3.0,
        y + 52.4,
        svg_esc(br.texts.public_cap)
    );

    // Scratch zone (right)
    let (sx, sy, sw, sh) = (x + 33.5, y + 23.0, LABEL_W - 33.5 - 3.0, 26.0);
    let _ = write!(
        b,
        "<rect x=\"{sx:.1}\" y=\"{sy:.1}\" width=\"{sw:.1}\" height=\"{sh:.1}\" rx=\"1.2\" fill=\"#f5f8f9\" stroke=\"{c}\" stroke-width=\"0.3\" stroke-dasharray=\"1.4 1\"/>"
    );
    let scratch_size = auto_size(br.texts.scratch, 2.05, sw - 4.0, 0.52);
    let _ = write!(
        b,
        "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"{scratch_size:.2}\" font-weight=\"bold\" font-family=\"sans-serif\" fill=\"{c}\">{}</text>",
        sx + 2.0,
        sy + 3.2,
        svg_esc(br.texts.scratch)
    );
    let scratch_data = Zeroizing::new(if l.redeem_url.is_empty() {
        l.claim_code.replace('-', "")
    } else {
        l.redeem_url.as_str().to_string()
    });
    draw_qr_svg(b, &scratch_data, sx + 1.8, sy + 4.8, 17.6, &c, false)?;

    let text_x = sx + 20.5;
    let text_w = sw - 22.0;
    let code_size = auto_size(&l.claim_code, 2.35, text_w, 0.62);
    let _ = write!(
        b,
        "<text x=\"{text_x:.1}\" y=\"{:.1}\" font-size=\"{code_size:.2}\" font-family=\"monospace\" fill=\"{dark}\">{}</text>",
        sy + 9.2,
        svg_esc(&l.claim_code)
    );
    let hint_sz = auto_size(br.texts.scratch_hint, 1.75, text_w, 0.50);
    let note_sz = auto_size(br.texts.scratch_note, 1.75, text_w, 0.50);
    let _ = write!(
        b,
        "<text x=\"{text_x:.1}\" y=\"{:.1}\" font-size=\"{hint_sz:.2}\" font-family=\"sans-serif\" fill=\"#5a6f78\">{}</text>",
        sy + 12.6,
        svg_esc(br.texts.scratch_hint)
    );
    let _ = write!(
        b,
        "<text x=\"{text_x:.1}\" y=\"{:.1}\" font-size=\"{note_sz:.2}\" font-family=\"sans-serif\" fill=\"#5a6f78\">{}</text>",
        sy + 15.1,
        svg_esc(br.texts.scratch_note)
    );
    if !br.texts.scratch_caption.is_empty() {
        let cap_sz = auto_size(br.texts.scratch_caption, 1.65, text_w, 0.50);
        let _ = write!(
            b,
            "<text x=\"{text_x:.1}\" y=\"{:.1}\" font-size=\"{cap_sz:.2}\" font-family=\"sans-serif\" fill=\"#8b9ba1\">{}</text>",
            sy + 23.4,
            svg_esc(br.texts.scratch_caption)
        );
    }

    if !br.texts.footer.is_empty() {
        let _ = write!(
            b,
            "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"1.8\" letter-spacing=\"0.12\" font-family=\"monospace\" fill=\"#9aa8ad\" text-anchor=\"end\">{}</text>",
            x + LABEL_W - 2.5,
            y + 52.6,
            svg_esc(br.texts.footer)
        );
    }
    Ok(())
}

/// Draws a QR code inside `box_size x box_size` mm, reserving an ISO/IEC 18004
/// compliant 4-module white quiet zone inside the decorative frame.
fn draw_qr_svg(
    b: &mut String,
    data: &str,
    box_x: f64,
    box_y: f64,
    box_size: f64,
    frame: &str,
    with_logo: bool,
) -> Result<()> {
    let qr = encode_qr(data, with_logo)?;
    let n = qr.width();
    const QUIET_MODS: f64 = 4.0;
    let step = box_size / (n as f64 + 2.0 * QUIET_MODS);
    let x = box_x + QUIET_MODS * step;
    let y = box_y + QUIET_MODS * step;

    // White quiet zone backdrop + thin brand frame outside the 4-module quiet zone.
    let _ = write!(
        b,
        "<rect x=\"{box_x:.2}\" y=\"{box_y:.2}\" width=\"{box_size:.2}\" height=\"{box_size:.2}\" rx=\"1.0\" fill=\"#fff\" stroke=\"{frame}\" stroke-width=\"0.28\"/>"
    );

    let k = logo_modules(n, with_logo);
    let kx = (n - k) / 2;

    let overlap = (step * 0.04).min(0.015);
    b.push_str("<g fill=\"#000\">");
    for j in 0..n {
        for i in 0..n {
            if qr[(i, j)] != Color::Dark || in_finder(i, j, n) || in_logo(i, j, k, kx) {
                continue;
            }
            if with_logo {
                let _ = write!(
                    b,
                    "<circle cx=\"{:.3}\" cy=\"{:.3}\" r=\"{:.3}\"/>",
                    x + (i as f64 + 0.5) * step,
                    y + (j as f64 + 0.5) * step,
                    step * 0.46
                );
            } else {
                // High-precision coordinates + slight overlap eliminate hairline white gaps
                // between adjacent square modules in SVG viewers and RIP rasterizers.
                let _ = write!(
                    b,
                    "<rect x=\"{:.4}\" y=\"{:.4}\" width=\"{:.4}\" height=\"{:.4}\"/>",
                    x + i as f64 * step,
                    y + j as f64 * step,
                    step + overlap,
                    step + overlap
                );
            }
        }
    }
    b.push_str("</g><g stroke=\"#000\" fill=\"none\">");
    for (fx_i, fy_i) in [(0usize, 0usize), (n - 7, 0), (0, n - 7)] {
        let fx = x + fx_i as f64 * step;
        let fy = y + fy_i as f64 * step;
        let _ = write!(
            b,
            "<rect x=\"{:.2}\" y=\"{:.2}\" width=\"{:.2}\" height=\"{:.2}\" rx=\"{:.2}\" stroke-width=\"{:.2}\"/>",
            fx + step * 0.5,
            fy + step * 0.5,
            step * 6.0,
            step * 6.0,
            step * 1.4,
            step
        );
    }
    b.push_str("</g><g fill=\"#000\">");
    for (fx_i, fy_i) in [(0usize, 0usize), (n - 7, 0), (0, n - 7)] {
        let fx = x + fx_i as f64 * step;
        let fy = y + fy_i as f64 * step;
        let _ = write!(
            b,
            "<circle cx=\"{:.2}\" cy=\"{:.2}\" r=\"{:.2}\"/>",
            fx + step * 3.5,
            fy + step * 3.5,
            step * 1.4
        );
    }
    b.push_str("</g>");

    if k > 0 {
        let lx = x + kx as f64 * step;
        let ly = y + kx as f64 * step;
        let ls = k as f64 * step;
        let _ = write!(
            b,
            "<rect x=\"{lx:.2}\" y=\"{ly:.2}\" width=\"{ls:.2}\" height=\"{ls:.2}\" rx=\"{:.2}\" fill=\"#fff\"/>",
            ls * 0.22
        );
        let sc = (ls * 0.72) / CANTABRIA_ICON_W;
        let _ = write!(
            b,
            "<g transform=\"translate({:.2} {:.2}) scale({sc:.4})\">{}</g>",
            lx + (ls - CANTABRIA_ICON_W * sc) / 2.0,
            ly + (ls - CANTABRIA_ICON_H * sc) / 2.0,
            cantabria_icon_svg(frame)
        );
    }
    Ok(())
}

/// Appends one A4 sheet page (`1..=10` labels) into `pdf`.
pub fn pdf_sheet(
    pdf: &mut PdfWriter,
    labels: &[Label],
    sheet_idx: usize,
    br: &Brand,
) -> Result<()> {
    if labels.is_empty() || labels.len() > PER_SHEET {
        bail!(
            "pdf_sheet expects 1..={PER_SHEET} labels, got {}",
            labels.len()
        );
    }
    pdf.add_page(|c| {
        let iss_to = issued_to(&labels[0]);
        let mut sheet_title = format!("{} · {} · sheet {sheet_idx}", br.name, labels[0].batch_name);
        if !iss_to.is_empty() {
            sheet_title.push_str(" · ");
            sheet_title.push_str(&iss_to);
        }
        let mut title_pt = 7.0;
        let w = text_width_mm("F1", &sheet_title, title_pt);
        if w > A4_W - 12.0 {
            title_pt *= (A4_W - 12.0) / w;
        }
        c.font("F1", title_pt)
            .set_gray(0.5)
            .text(6.0, A4_H - 6.0, &sheet_title)
            .set_gray(0.0);

        for (i, l) in labels.iter().enumerate() {
            let (x, y) = grid_pos_pdf(i);
            draw_label_pdf(c, l, x, y, br)?;
        }
        Ok(())
    })
}

fn draw_label_pdf(c: &mut PdfContent, l: &Label, x: f64, top: f64, br: &Brand) -> Result<()> {
    c.save_state();
    c.stroke_width(0.3);
    c.set_rgb(br.rgb[0], br.rgb[1], br.rgb[2]);
    c.rect(x, top - LABEL_H, LABEL_W, LABEL_H, false);
    c.rect(x, top - 9.0, LABEL_W, 9.0, true);

    if br.emblem {
        const LOGO_H: f64 = 5.0;
        let logo_w = LOGO_H * CANTABRIA_LOGO_W / CANTABRIA_LOGO_H;
        c.set_rgb(1.0, 1.0, 1.0);
        for d in CANTABRIA_WORDMARK {
            c.svg_paths(
                d,
                x + 2.8,
                top - 1.9,
                logo_w,
                LOGO_H,
                CANTABRIA_LOGO_W,
                CANTABRIA_LOGO_H,
            );
        }
        c.set_rgb(0.812, 0.906, 0.941);
        for d in CANTABRIA_TAGLINE {
            c.svg_paths(
                d,
                x + 2.8,
                top - 1.9,
                logo_w,
                LOGO_H,
                CANTABRIA_LOGO_W,
                CANTABRIA_LOGO_H,
            );
        }
        c.set_rgb(1.0, 1.0, 1.0);
        for d in CANTABRIA_ICON {
            c.svg_paths(
                d,
                x + 2.8,
                top - 1.9,
                logo_w,
                LOGO_H,
                CANTABRIA_LOGO_W,
                CANTABRIA_LOGO_H,
            );
        }
    } else {
        c.set_rgb(1.0, 1.0, 1.0).font("F2", 10.4);
        c.text_fit(x + 3.0, top - 6.0, br.name, LABEL_W * 0.5);
    }

    if !br.line.is_empty() {
        const LINE_PT: f64 = 5.2;
        let max_w = LABEL_W * 0.42;
        let w = text_width_mm("F1", br.line, LINE_PT).min(max_w);
        c.set_rgb(0.910, 0.957, 0.969).font("F1", LINE_PT).text_fit(
            x + LABEL_W - 2.5 - w,
            top - 5.9,
            br.line,
            max_w,
        );
    }

    let title = if l.item.is_empty() {
        l.batch_name.as_str()
    } else {
        l.item.as_str()
    };
    c.set_rgb(br.dark[0], br.dark[1], br.dark[2])
        .font("F2", 10.2)
        .text_fit(x + 3.0, top - 14.6, title, LABEL_W - 6.0);
    c.set_gray(0.42).font("F1", 6.4).text_fit(
        x + 3.0,
        top - 18.3,
        br.texts.verify_hint,
        LABEL_W - 6.0,
    );
    c.set_gray(0.55).font("F3", 5.8).text_fit(
        x + 3.0,
        top - 21.2,
        &format!("batch {} · unit {}…", l.batch_name, l.serial),
        LABEL_W - 6.0,
    );

    // Outer public QR (with 4-module quiet zone inside 27.5x27.5 mm box)
    let outer_data = if l.public_url.is_empty() {
        l.unit_id.as_str()
    } else {
        l.public_url.as_str()
    };
    draw_qr_pdf(c, outer_data, x + 2.5, top - 50.5, 27.5, br, br.emblem)?;
    c.set_rgb(br.rgb[0], br.rgb[1], br.rgb[2])
        .font("F1", 5.8)
        .text_fit(x + 3.0, top - 52.9, br.texts.public_cap, LABEL_W * 0.52);

    // Scratch zone
    let (sx, sw, sh) = (x + 33.5, LABEL_W - 33.5 - 3.0, 26.0);
    c.set_rgb(br.rgb[0], br.rgb[1], br.rgb[2]);
    c.dashed_rect(sx, top - 23.0 - sh, sw, sh);
    c.font("F2", 5.8)
        .text_fit(sx + 2.0, top - 26.2, br.texts.scratch, sw - 4.0);

    let scratch_data = Zeroizing::new(if l.redeem_url.is_empty() {
        l.claim_code.replace('-', "")
    } else {
        l.redeem_url.as_str().to_string()
    });
    draw_qr_pdf(c, &scratch_data, sx + 1.8, top - 45.4, 17.6, br, false)?;

    let text_x = sx + 20.5;
    let text_w = sw - 22.0;
    c.set_rgb(br.dark[0], br.dark[1], br.dark[2])
        .font("F3", 6.2)
        .text_fit(text_x, top - 32.2, &l.claim_code, text_w);
    c.set_gray(0.42)
        .font("F1", 5.4)
        .text_fit(text_x, top - 35.6, br.texts.scratch_hint, text_w)
        .text_fit(text_x, top - 38.4, br.texts.scratch_note, text_w);
    if !br.texts.scratch_caption.is_empty() {
        c.set_gray(0.55).font("F1", 4.8).text_fit(
            text_x,
            top - 46.6,
            br.texts.scratch_caption,
            text_w,
        );
    }

    if !br.texts.footer.is_empty() {
        let fw = text_width_mm("F3", br.texts.footer, 5.2);
        c.set_gray(0.58)
            .font("F3", 5.2)
            .text(x + LABEL_W - 2.5 - fw, top - 52.8, br.texts.footer);
    }
    c.restore_state();
    Ok(())
}

fn draw_qr_pdf(
    c: &mut PdfContent,
    data: &str,
    box_x: f64,
    box_y: f64,
    box_size: f64,
    br: &Brand,
    with_logo: bool,
) -> Result<()> {
    let qr = encode_qr(data, with_logo)?;
    let n = qr.width();
    const QUIET_MODS: f64 = 4.0;
    let step = box_size / (n as f64 + 2.0 * QUIET_MODS);
    let px = box_x + QUIET_MODS * step;
    let py = box_y + QUIET_MODS * step;

    c.save_state();
    // White quiet zone + thin brand border
    c.set_gray(1.0).rect(box_x, box_y, box_size, box_size, true);
    c.stroke_width(0.28)
        .set_rgb(br.rgb[0], br.rgb[1], br.rgb[2])
        .rect(box_x, box_y, box_size, box_size, false);

    c.set_gray(0.0);
    let k = logo_modules(n, with_logo);
    let kx = (n - k) / 2;
    let overlap = (step * 0.02).min(0.01);

    for j in 0..n {
        for i in 0..n {
            if qr[(i, j)] != Color::Dark || in_logo(i, j, k, kx) || in_finder(i, j, n) {
                continue;
            }
            if with_logo {
                c.circle(
                    px + (i as f64 + 0.5) * step,
                    py + ((n - 1 - j) as f64 + 0.5) * step,
                    step * 0.46,
                );
            } else {
                c.rect(
                    px + i as f64 * step,
                    py + (n - 1 - j) as f64 * step,
                    step + overlap,
                    step + overlap,
                    true,
                );
            }
        }
    }

    for (fx, fy) in [(0usize, 0usize), (n - 7, 0), (0, n - 7)] {
        let x = px + fx as f64 * step;
        let top = py + (n - fy) as f64 * step;
        c.set_gray(0.0)
            .rect(x, top - 7.0 * step, 7.0 * step, 7.0 * step, true);
        c.set_gray(1.0)
            .rect(x + step, top - 6.0 * step, 5.0 * step, 5.0 * step, true);
        c.set_gray(0.0).rect(
            x + 2.0 * step,
            top - 5.0 * step,
            3.0 * step,
            3.0 * step,
            true,
        );
    }

    if k > 0 && br.emblem {
        let ls = k as f64 * step;
        let lx = px + kx as f64 * step;
        let ly = py + (n - kx - k) as f64 * step;
        c.set_gray(1.0).rect(lx, ly, ls, ls, true);
        // Render exact Cantabria Labs vector icon matching SVG preview.
        let draw_w = ls * 0.72;
        let draw_h = draw_w * CANTABRIA_ICON_H / CANTABRIA_ICON_W;
        let ix = lx + (ls - draw_w) / 2.0;
        let iy_top = ly + ls - (ls - draw_h) / 2.0;
        c.set_rgb(br.rgb[0], br.rgb[1], br.rgb[2]);
        for d in CANTABRIA_ICON {
            c.svg_paths(
                d,
                ix,
                iy_top,
                draw_w,
                draw_h,
                CANTABRIA_ICON_W,
                CANTABRIA_ICON_H,
            );
        }
    }
    c.restore_state();
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::brands::{CANTABRIA_BRAND, DEFAULT_BRAND};

    fn sample_label() -> Label {
        Label {
            unit_id: "a".repeat(64),
            claim_code: Zeroizing::new("112233-445566-778899-AABBCC".into()),
            batch_name: "batch-0001".into(),
            serial: "aaaaaaaaaaaaaaaa".into(),
            public_url: format!("https://check.geocoin.network/u/{}", "a".repeat(64)),
            redeem_url: Zeroizing::new(format!(
                "https://check.geocoin.network/r#u={}&c=112233445566778899AABBCC",
                "a".repeat(64)
            )),
            item: "Heliocare & <Test>".into(),
            issue_address: "Madrid, España".into(),
            recipient_name: "Farmacia".into(),
            recipient_address: "".into(),
        }
    }

    #[test]
    fn geocoin_brand_has_no_cantabria_leak_and_escapes_svg() {
        let mut l = sample_label();
        l.serial = "<script>alert(1)</script>".into();
        let svg = svg_sheet(&[l], 1, &DEFAULT_BRAND).expect("svg");
        assert!(!svg.contains("Cantabria"));
        assert!(!svg.contains("<script>"));
        assert!(svg.contains("&lt;script&gt;"));
        assert!(svg.contains("no 0/O/I/l"));
        assert!(!svg.contains("no 0/O/1/I/l"));
    }

    #[test]
    fn pdf_builds_cleanly_for_both_brands() {
        for br in [&DEFAULT_BRAND, &CANTABRIA_BRAND] {
            let mut pdf = PdfWriter::new();
            pdf_sheet(&mut pdf, &[sample_label()], 1, br).expect("page");
            let bytes = pdf.build().expect("build");
            assert!(bytes.starts_with(b"%PDF-1.4\n"));
            assert!(bytes.ends_with(b"%%EOF\n"));
        }
    }

    #[test]
    fn rejects_empty_and_oversized_sheets() {
        assert!(svg_sheet(&[], 1, &DEFAULT_BRAND).is_err());
        let eleven: Vec<Label> = (0..11).map(|_| sample_label()).collect();
        assert!(svg_sheet(&eleven, 1, &DEFAULT_BRAND).is_err());
    }
}
