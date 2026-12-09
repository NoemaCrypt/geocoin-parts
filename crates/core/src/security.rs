//! Validation, sanitization, and atomic file-persistence helpers.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

use subtle::ConstantTimeEq;
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

/// Default upper bound for secret token/key files loaded at startup (64 KiB).
pub const MAX_SECRET_FILE_BYTES: usize = 64 * 1024;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ValidationError {
    #[error("batch label must match ^[A-Za-z0-9][A-Za-z0-9._-]{{0,63}}$")]
    InvalidBatchLabel,
    #[error("batch_id must match ^[A-Za-z0-9][A-Za-z0-9._-]{{0,127}}$")]
    InvalidBatchId,
    #[error("invalid identifier or party name: {0}")]
    InvalidName(&'static str),
    #[error("invalid report filename")]
    InvalidReportFilename,
}

/// Strictly validates a batch label used for directory/file naming and deployment.
/// Rejects path traversal (`..`, `/`, `\`), leading `-` (argument injection), spaces,
/// and shell metacharacters.
pub fn validate_batch_label(label: &str) -> Result<String, ValidationError> {
    let s = label.trim();
    if s.is_empty() || s.len() > 64 {
        return Err(ValidationError::InvalidBatchLabel);
    }
    let bytes = s.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(ValidationError::InvalidBatchLabel);
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(ValidationError::InvalidBatchLabel);
    }
    if s.contains("..") {
        return Err(ValidationError::InvalidBatchLabel);
    }
    Ok(s.to_string())
}

/// Validates a `batch_id` parameter used in REST URLs (64-hex or demo IDs like `DEMO-LOT-0001`).
/// Requires an ASCII alphanumeric first character so `"."`, `".hidden"`, and `"-flag"` are rejected.
pub fn validate_batch_id_param(id: &str) -> Result<String, ValidationError> {
    let s = id.trim();
    if s.is_empty() || s.len() > 128 || s.contains("..") {
        return Err(ValidationError::InvalidBatchId);
    }
    let bytes = s.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(ValidationError::InvalidBatchId);
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(ValidationError::InvalidBatchId);
    }
    Ok(s.to_string())
}

/// Validates party/dealer/chain names so ledger keys (`account|currency`) cannot suffer
/// delimiter injection (`|`), control-character smuggling, or unbounded memory growth.
pub fn validate_party_name(raw: &str, max_len: usize) -> Result<String, ValidationError> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(ValidationError::InvalidName("must not be empty"));
    }
    if s.chars().count() > max_len {
        return Err(ValidationError::InvalidName("exceeds maximum length"));
    }
    if s.contains('|') {
        return Err(ValidationError::InvalidName("must not contain '|'"));
    }
    if s.chars().any(|c| c.is_control()) {
        return Err(ValidationError::InvalidName(
            "must not contain control characters",
        ));
    }
    Ok(s.to_string())
}

/// Strictly validates settlement report filenames served from `/reports/{file}`.
/// Requires an ASCII alphanumeric first character to block leading `-` option injection.
pub fn validate_report_filename(name: &str) -> Result<&str, ValidationError> {
    if name.len() < 5 || name.len() > 128 {
        return Err(ValidationError::InvalidReportFilename);
    }
    let stem = name
        .strip_suffix(".json")
        .or_else(|| name.strip_suffix(".csv"))
        .ok_or(ValidationError::InvalidReportFilename)?;
    let bytes = stem.as_bytes();
    if bytes.is_empty()
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(ValidationError::InvalidReportFilename);
    }
    Ok(name)
}

/// Neutralizes CSV formula injection (Excel / LibreOffice Calc) on free-text cells:
/// replaces CR/LF/TAB with spaces, strips non-printable control chars and UTF-8 BOM, and prefixes
/// any cell starting (after optional leading whitespace) with `=`, `+`, `-`, or `@` with `'`.
#[must_use]
pub fn sanitize_csv_cell(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter_map(|c| match c {
            '\r' | '\n' | '\t' => Some(' '),
            '\u{FEFF}' => None,
            c if c.is_control() => None,
            other => Some(other),
        })
        .collect();
    let trimmed_start = cleaned.trim_start();
    let dangerous = trimmed_start
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '=' | '+' | '-' | '@'));
    if dangerous {
        format!("'{cleaned}")
    } else {
        cleaned
    }
}

/// Constant-time string comparison via `subtle::ConstantTimeEq`.
#[must_use]
pub fn ct_eq_str(a: &str, b: &str) -> bool {
    bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

/// Verifies an HTTP `Authorization` header value against `expected` Bearer token
/// in constant time (RFC 9110 case-insensitive `Bearer` scheme). Always returns `false`
/// when `expected` is empty.
#[must_use]
pub fn verify_bearer_header(auth_header: Option<&str>, expected: &str) -> bool {
    if expected.is_empty() {
        return false;
    }
    let Some(raw) = auth_header else {
        return false;
    };
    let trimmed = raw.trim();
    let Some((scheme, rest)) = trimmed.split_once(' ') else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("bearer") {
        return false;
    }
    let token = rest.trim_start_matches(' ');
    !token.is_empty() && ct_eq_str(token, expected)
}

/// Reads a UTF-8 secret file capped at `max_bytes`, trims surrounding whitespace,
/// and scrubs intermediate byte buffers before returning a `Zeroizing<String>`.
pub fn read_secret_file(path: &Path, max_bytes: usize) -> io::Result<Zeroizing<String>> {
    let f = File::open(path)?;
    let mut raw = Zeroizing::new(Vec::new());
    f.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut raw)?;
    if raw.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("secret file exceeds {max_bytes} bytes"),
        ));
    }
    let s = String::from_utf8(std::mem::take(&mut *raw)).map_err(|err| {
        let mut bytes = err.into_bytes();
        bytes.zeroize();
        io::Error::new(io::ErrorKind::InvalidData, "secret file is not valid UTF-8")
    })?;
    let trimmed = s.trim().to_string();
    drop(Zeroizing::new(s));
    Ok(Zeroizing::new(trimmed))
}

/// Loads a secret from `file_path` (preferred) or falls back to `env_name`.
/// Returns an error if `file_path` is provided but unreadable or empty after trimming.
pub fn load_secret_from_file_or_env(
    file_path: Option<&Path>,
    env_name: &str,
) -> io::Result<Option<Zeroizing<String>>> {
    if let Some(p) = file_path {
        let val = read_secret_file(p, MAX_SECRET_FILE_BYTES)?;
        if val.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "secret file is empty",
            ));
        }
        return Ok(Some(val));
    }
    if let Ok(raw) = std::env::var(env_name) {
        let trimmed = raw.trim().to_string();
        drop(Zeroizing::new(raw));
        if !trimmed.is_empty() {
            return Ok(Some(Zeroizing::new(trimmed)));
        }
    }
    Ok(None)
}

/// Returns `true` if `path` is a safe relative embedded-asset path (no traversal,
/// backslashes, leading slashes, NUL, or control characters).
#[must_use]
pub fn is_safe_asset_path(path: &str) -> bool {
    if path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path.chars().any(char::is_control)
    {
        return false;
    }
    path.split('/')
        .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

/// Canonical `Content-Type` header value for embedded static web assets.
#[must_use]
pub fn mime_for_asset_path(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("");
    if ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm") {
        "text/html; charset=utf-8"
    } else if ext.eq_ignore_ascii_case("js") || ext.eq_ignore_ascii_case("mjs") {
        "application/javascript; charset=utf-8"
    } else if ext.eq_ignore_ascii_case("css") {
        "text/css; charset=utf-8"
    } else if ext.eq_ignore_ascii_case("svg") {
        "image/svg+xml"
    } else if ext.eq_ignore_ascii_case("json") {
        "application/json; charset=utf-8"
    } else if ext.eq_ignore_ascii_case("png") {
        "image/png"
    } else if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
        "image/jpeg"
    } else if ext.eq_ignore_ascii_case("webp") {
        "image/webp"
    } else if ext.eq_ignore_ascii_case("ico") {
        "image/x-icon"
    } else if ext.eq_ignore_ascii_case("woff2") {
        "font/woff2"
    } else if ext.eq_ignore_ascii_case("txt") {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

/// Atomically writes `data` to `path` via a sibling temp file with explicit `fchmod` permissions
/// (`mode`, e.g. `0o600`), `sync_all`, and atomic rename. Never exposes a world-readable
/// TOCTOU window or follows a post-rename symlink on Unix.
pub fn atomic_write_file(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let mut builder = tempfile::Builder::new();
    builder.prefix(".tmp-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(mode));
    }
    let mut tmp = builder.tempfile_in(parent)?;
    // Narrow private modes (e.g. 0o600) via fchmod BEFORE persist so they are immune to umask 000,
    // without widening non-private modes (e.g. 0o644) when the process runs under a stricter umask.
    #[cfg(unix)]
    if mode & 0o077 == 0 {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(mode))?;
    }
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;

    // Persist atomically; if target already exists, rename replaces it cleanly.
    tmp.persist(path).map_err(|e| e.error)?;

    // Best-effort parent directory fsync for crash durability.
    if let Ok(dir) = OpenOptions::new().read(true).open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn batch_label_validation_blocks_injection_and_traversal() {
        assert!(validate_batch_label("batch-0001").is_ok());
        assert!(validate_batch_label("PHARMA_2026.01").is_ok());
        assert!(validate_batch_label("").is_err());
        assert!(validate_batch_label("-oProxyCommand=id").is_err());
        assert!(validate_batch_label("../etc").is_err());
        assert!(validate_batch_label("a/b").is_err());
        assert!(validate_batch_label("batch;id").is_err());
        assert!(validate_batch_label("batch $(whoami)").is_err());
        assert!(validate_batch_label("a..b").is_err());
    }

    #[test]
    fn csv_sanitization_neutralizes_formulas() {
        assert_eq!(
            sanitize_csv_cell("=CMD|' /C calc'!A0"),
            "'=CMD|' /C calc'!A0"
        );
        assert_eq!(sanitize_csv_cell("  +1+1"), "'  +1+1");
        assert_eq!(sanitize_csv_cell("-2+3"), "'-2+3");
        assert_eq!(sanitize_csv_cell("@SUM(A1)"), "'@SUM(A1)");
        assert_eq!(sanitize_csv_cell("\u{FEFF}=1+1"), "'=1+1");
        assert_eq!(sanitize_csv_cell("normal\ntext"), "normal text");
        // Tab smuggling after leading space must be neutralized completely
        assert_eq!(sanitize_csv_cell(" \tfoo"), "  foo");
        assert_eq!(sanitize_csv_cell(" \t=1+1"), "'  =1+1");
        assert_eq!(sanitize_csv_cell("\t=CMD"), "' =CMD");
    }

    #[test]
    fn batch_id_param_and_report_filename_validation() {
        assert!(validate_batch_id_param("batch-0001").is_ok());
        assert!(validate_batch_id_param(".").is_err());
        assert!(validate_batch_id_param("..").is_err());
        assert!(validate_batch_id_param("-flag").is_err());
        assert!(validate_report_filename("a.csv").is_ok());
        assert!(validate_report_filename("ESC-0001-release-seq1-20261208.json").is_ok());
        assert!(validate_report_filename("BON-0001-payout-seq5-20261208.csv").is_ok());
        assert!(validate_report_filename("-leading.json").is_err());
        assert!(validate_report_filename(".json").is_err());
        assert!(validate_report_filename("../ledger.json").is_err());
        assert!(validate_report_filename("foo.txt").is_err());
    }

    #[test]
    fn verify_bearer_header_is_strict_and_case_insensitive() {
        assert!(verify_bearer_header(
            Some("Bearer secret-123"),
            "secret-123"
        ));
        assert!(verify_bearer_header(
            Some("bearer   secret-123"),
            "secret-123"
        ));
        assert!(!verify_bearer_header(Some("Bearer "), ""));
        assert!(!verify_bearer_header(Some("Bearer secret-123"), ""));
        assert!(!verify_bearer_header(
            Some("Basic secret-123"),
            "secret-123"
        ));
        assert!(!verify_bearer_header(Some("Bearer wrong"), "secret-123"));
        assert!(!verify_bearer_header(None, "secret-123"));
    }

    #[test]
    fn read_secret_file_enforces_size_limit_and_trims() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("tok");
        fs::write(&p, "  my-secret-token \n").unwrap();
        let got = read_secret_file(&p, 64).unwrap();
        assert_eq!(got.as_str(), "my-secret-token");

        let big = dir.path().join("big");
        fs::write(&big, vec![b'a'; 128]).unwrap();
        assert!(read_secret_file(&big, 64).is_err());
    }

    #[test]
    fn safe_asset_path_blocks_traversal() {
        assert!(is_safe_asset_path("brands/cantabria/brand.js"));
        assert!(!is_safe_asset_path(""));
        assert!(!is_safe_asset_path("/etc/passwd"));
        assert!(!is_safe_asset_path("brands/../secret"));
        assert!(!is_safe_asset_path("brands\\cantabria"));
    }
}
