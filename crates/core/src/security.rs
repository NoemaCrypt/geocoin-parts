//! Validation, sanitization, and atomic file-persistence helpers.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ValidationError {
    #[error("batch label must match ^[A-Za-z0-9][A-Za-z0-9._-]{{0,63}}$")]
    InvalidBatchLabel,
    #[error("batch_id must match ^[A-Za-z0-9._-]{{1,128}}$")]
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
pub fn validate_report_filename(name: &str) -> Result<&str, ValidationError> {
    if name.len() < 5 || name.len() > 128 {
        return Err(ValidationError::InvalidReportFilename);
    }
    let stem = name
        .strip_suffix(".json")
        .or_else(|| name.strip_suffix(".csv"))
        .ok_or(ValidationError::InvalidReportFilename)?;
    if stem.is_empty()
        || !stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(ValidationError::InvalidReportFilename);
    }
    Ok(name)
}

/// Neutralizes CSV formula injection (Excel / LibreOffice Calc) on free-text cells:
/// replaces CR/LF with spaces, strips non-printable control chars and UTF-8 BOM, and prefixes
/// any cell starting (after optional leading whitespace) with `=`, `+`, `-`, `@`, or `\t` with `'`.
#[must_use]
pub fn sanitize_csv_cell(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter_map(|c| match c {
            '\r' | '\n' => Some(' '),
            '\u{FEFF}' => None,
            c if c.is_control() && c != '\t' => None,
            other => Some(other),
        })
        .collect();
    let trimmed_start = cleaned.trim_start();
    let dangerous = trimmed_start
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '=' | '+' | '-' | '@' | '\t'))
        || cleaned.starts_with('\t');
    if dangerous {
        format!("'{cleaned}")
    } else {
        cleaned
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
        assert!(validate_report_filename(".json").is_err());
        assert!(validate_report_filename("../ledger.json").is_err());
        assert!(validate_report_filename("foo.txt").is_err());
    }
}
