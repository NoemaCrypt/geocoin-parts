//! Print-run label generator (vector PDF/SVG sheets + print-manifest.csv) for GeoCoin Parts.

pub mod brands;
pub mod logo_cantabria;
pub mod pdf;
pub mod sheet;

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use geocoin_parts_core::{
    BatchMeta, Hash32, atomic_write_file, crypto::validate_claim_code, sanitize_csv_cell,
};
use url::Url;

pub use crate::brands::Brand;
use crate::pdf::PdfWriter;
use crate::sheet::{
    Label, PER_SHEET, format_recipient, pdf_sheet, sheets_count, svg_color, svg_esc, svg_sheet,
};

#[derive(Clone, Debug)]
pub struct LabelgenConfig {
    pub batch_dir: PathBuf,
    pub out_dir: PathBuf,
    pub limit: Option<usize>,
    pub public_url_template: String,
    pub brand: String,
    pub allow_http: bool,
}

#[derive(Clone, Debug)]
pub struct LabelgenResult {
    pub labels_count: usize,
    pub sheets_count: usize,
    pub pdf_path: PathBuf,
    pub preview_path: PathBuf,
    pub manifest_path: PathBuf,
    pub svg_paths: Vec<PathBuf>,
}

/// Validates `--public-url` template and extracts the base URL (`scheme://host[:port][prefix]`)
/// for constructing fragment-based scratch redeem links (`<base>/r#u=<unit>&c=<code>`).
/// Preserves reverse-proxy sub-path prefixes (e.g. `/parts/u/{unit}` -> `/parts/r#...`),
/// rejects embedded URL credentials (`user:pass@`), and keeps secrets strictly in fragments.
pub fn validate_public_url(tmpl: &str, allow_http: bool) -> Result<String> {
    if !tmpl.contains("{unit}") {
        bail!("--public-url must contain the {{unit}} placeholder");
    }
    if tmpl
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        bail!("--public-url must not contain whitespace, control characters, or backslashes");
    }
    if let Some((_, after_scheme)) = tmpl.split_once("://") {
        let authority = after_scheme
            .split(['/', '?', '#'])
            .next()
            .unwrap_or(after_scheme);
        if authority.contains('@') {
            bail!("--public-url must not contain '@' or userinfo credentials");
        }
    }
    // Use a non-numeric 64-hex sentinel so `{unit}` in the TCP port slot is always rejected.
    let sentinel = "0123456789abcdef".repeat(4);
    if tmpl.contains(&sentinel) {
        bail!("--public-url contains reserved sentinel sequence");
    }
    let probe = tmpl.replace("{unit}", &sentinel);
    let parsed = Url::parse(&probe).with_context(|| format!("invalid --public-url {tmpl:?}"))?;
    match parsed.scheme() {
        "https" => {}
        "http" if allow_http => {}
        "http" => bail!("--public-url must use https:// (pass --allow-http only for local dev)"),
        other => bail!("unsupported URL scheme {other:?} in --public-url"),
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("--public-url must not contain embedded userinfo credentials");
    }
    if !parsed.path().contains(&sentinel) {
        bail!("--public-url {{unit}} placeholder must appear in the URL path");
    }
    if parsed.as_str() != probe {
        bail!("--public-url must be in canonical URL form (no hidden normalization)");
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("--public-url must include a host"))?;
    let mut base = format!("{}://{host}", parsed.scheme());
    if let Some(port) = parsed.port() {
        let _ = write!(base, ":{port}");
    }
    // Preserve optional sub-path prefix before `/u/{unit}` (e.g., `/parts/u/{unit}` -> `/parts`).
    let path = parsed.path();
    let unit_suffix = format!("/u/{sentinel}");
    let prefix = if let Some(p) = path.strip_suffix(&unit_suffix) {
        p
    } else if let Some(idx) = path.find(&unit_suffix) {
        &path[..idx]
    } else {
        ""
    };
    let prefix = prefix.trim_end_matches('/');
    if !prefix.is_empty() {
        base.push_str(prefix);
    }
    Ok(base)
}

pub fn generate_labels(cfg: &LabelgenConfig) -> Result<LabelgenResult> {
    let brand = Brand::by_name(&cfg.brand)?;
    let origin = validate_public_url(&cfg.public_url_template, cfg.allow_http)?;

    let batch_json_path = cfg.batch_dir.join("batch.json");
    let raw_meta = fs::read(&batch_json_path)
        .with_context(|| format!("read {}", batch_json_path.display()))?;
    let meta: BatchMeta = serde_json::from_slice(&raw_meta)
        .with_context(|| format!("parse {}", batch_json_path.display()))?;

    let secrets_path = cfg.batch_dir.join("secrets.tsv");
    let secrets_file =
        File::open(&secrets_path).with_context(|| format!("open {}", secrets_path.display()))?;
    let reader = BufReader::new(secrets_file);

    let mut labels = Vec::new();
    for (line_no, line_res) in reader.lines().enumerate() {
        let line = line_res
            .with_context(|| format!("read {} line {}", secrets_path.display(), line_no + 1))?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(lim) = cfg.limit {
            if lim > 0 && labels.len() >= lim {
                break;
            }
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 2 {
            bail!(
                "malformed row at {}:{} (expected tab-separated unit_id and claim_code)",
                secrets_path.display(),
                line_no + 1
            );
        }
        let unit_id = Hash32::from_hex(cols[0]).with_context(|| {
            format!(
                "invalid 64-hex unit_id at {}:{}",
                secrets_path.display(),
                line_no + 1
            )
        })?;
        let canonical = validate_claim_code(cols[1]).with_context(|| {
            format!(
                "invalid Base58 claim_code at {}:{}",
                secrets_path.display(),
                line_no + 1
            )
        })?;
        let uid_hex = unit_id.to_hex();
        let serial = uid_hex[..16].to_string();

        // Scratch QR uses URL FRAGMENT (#u=...&c=...) so the bearer claim_code is NEVER
        // transmitted in HTTP GET request lines, proxy logs, CDN logs, or Referer headers,
        // while carrying unit_id for O(1) lookup without linear registry scans.
        let redeem_url = format!("{origin}/r#u={uid_hex}&c={canonical}");
        let public_url = cfg.public_url_template.replace("{unit}", &uid_hex);

        labels.push(Label {
            unit_id: uid_hex,
            claim_code: cols[1].trim().to_string(),
            batch_name: meta.label.clone(),
            serial,
            public_url,
            redeem_url,
            item: meta.item.clone(),
            issue_address: meta.issue_address.clone(),
            recipient_name: meta.recipient_name.clone(),
            recipient_address: meta.recipient_address.clone(),
        });
    }

    if labels.is_empty() {
        bail!("no labels found in {}", secrets_path.display());
    }

    fs::create_dir_all(&cfg.out_dir).with_context(|| format!("mkdir {}", cfg.out_dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&cfg.out_dir, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("chmod 0700 {}", cfg.out_dir.display()))?;
    }

    // Clean up any stale sheet-*.svg from a previous larger render in cfg.out_dir.
    if let Ok(entries) = fs::read_dir(&cfg.out_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if s.starts_with("sheet-") && s.ends_with(".svg") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    let total_sheets = sheets_count(labels.len());
    let width = total_sheets.to_string().len().max(2);
    let accent = svg_color(brand.rgb);
    let brand_html = svg_esc(brand.name);

    let mut html = String::with_capacity(2048 + total_sheets * 96);
    let _ = writeln!(
        html,
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{brand_html} — print preview</title>\
         <style>body{{background:#080b10;margin:0;font-family:sans-serif}}\
         header{{padding:18px 28px 14px;border-bottom:1px solid {accent}}}\
         header h1{{color:#fff;font-size:18px;margin:0;letter-spacing:2px}}\
         header p{{color:#b8c0cc;font-size:12px;margin:5px 0 0}}\
         .sheet{{background:#fff;margin:16px auto;width:210mm;display:block;box-shadow:0 0 0 1px {accent},0 2px 14px rgba(0,0,0,.65)}}\
         h2{{color:{accent};font-size:13px;margin:18px 0 4px 28px;letter-spacing:1px;text-transform:uppercase}}</style></head><body>\
         <header><h1>{brand_html} · PRINT PREVIEW</h1><p>{} labels · {total_sheets} A4 sheets — CONTAINS SECRETS, DESTROY AFTER PRINTING</p></header>",
        labels.len()
    );

    let mut pdf = PdfWriter::new();
    let mut svg_paths = Vec::with_capacity(total_sheets);

    for s in 0..total_sheets {
        let start = s * PER_SHEET;
        let end = (start + PER_SHEET).min(labels.len());
        let slice = &labels[start..end];

        let svg_data = svg_sheet(slice, s + 1, brand)?;
        let svg_name = format!("sheet-{:0width$}.svg", s + 1, width = width);
        let svg_path = cfg.out_dir.join(&svg_name);
        atomic_write_file(&svg_path, svg_data.as_bytes(), 0o600)
            .with_context(|| format!("write {}", svg_path.display()))?;
        svg_paths.push(svg_path);

        let _ = writeln!(
            html,
            "<h2>Sheet {} / {total_sheets}</h2><img class=\"sheet\" src=\"{svg_name}\" alt=\"Sheet {}\">",
            s + 1,
            s + 1
        );

        pdf_sheet(&mut pdf, slice, s + 1, brand)?;
    }
    html.push_str("</body></html>\n");

    let preview_path = cfg.out_dir.join("preview.html");
    atomic_write_file(&preview_path, html.as_bytes(), 0o600)
        .with_context(|| format!("write {}", preview_path.display()))?;

    let pdf_bytes = pdf.build()?;
    let pdf_path = cfg.out_dir.join("labels.pdf");
    atomic_write_file(&pdf_path, &pdf_bytes, 0o600)
        .with_context(|| format!("write {}", pdf_path.display()))?;

    // print-manifest.csv: sanitized against CSV formula injection, written atomically with 0600.
    let mut csv_buf = Vec::new();
    {
        let mut wtr = csv::Writer::from_writer(&mut csv_buf);
        wtr.write_record([
            "sheet",
            "pos",
            "unit_id_hex",
            "claim_code",
            "batch_root",
            "item",
            "issued_at",
            "recipient",
        ])?;
        let batch_root_hex = meta.batch_root.to_hex();
        let safe_item = sanitize_csv_cell(&meta.item);
        let safe_issued = sanitize_csv_cell(&meta.issue_address);
        let safe_recipient = sanitize_csv_cell(&format_recipient(
            &meta.recipient_name,
            &meta.recipient_address,
        ));
        for (idx, l) in labels.iter().enumerate() {
            let sheet_num = idx / PER_SHEET + 1;
            let pos_num = idx % PER_SHEET + 1;
            wtr.write_record([
                sheet_num.to_string(),
                pos_num.to_string(),
                l.unit_id.clone(),
                sanitize_csv_cell(&l.claim_code),
                batch_root_hex.clone(),
                safe_item.clone(),
                safe_issued.clone(),
                safe_recipient.clone(),
            ])?;
        }
        wtr.flush()?;
    }

    let manifest_path = cfg.out_dir.join("print-manifest.csv");
    atomic_write_file(&manifest_path, &csv_buf, 0o600)
        .with_context(|| format!("write {}", manifest_path.display()))?;

    Ok(LabelgenResult {
        labels_count: labels.len(),
        sheets_count: total_sheets,
        pdf_path,
        preview_path,
        manifest_path,
        svg_paths,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn validate_public_url_rejects_port_placeholder_userinfo_and_controls() {
        assert_eq!(
            validate_public_url("https://check.geocoin.network/u/{unit}", false).unwrap(),
            "https://check.geocoin.network"
        );
        assert_eq!(
            validate_public_url("https://check.geocoin.network/parts/u/{unit}", false).unwrap(),
            "https://check.geocoin.network/parts"
        );
        assert!(validate_public_url("https://check.geocoin.network:{unit}/", false).is_err());
        assert!(validate_public_url("https://@check.geocoin.network/u/{unit}", false).is_err());
        assert!(validate_public_url("https://u:p@check.geocoin.network/u/{unit}", false).is_err());
        assert!(validate_public_url("https://check.geocoin.network/u/{unit}\n", false).is_err());
        assert!(validate_public_url("https://check.geocoin.network\\u/{unit}", false).is_err());
        assert_eq!(svg_esc("A\u{FFFE}B\u{FFFF}C"), "ABC");
    }
}
