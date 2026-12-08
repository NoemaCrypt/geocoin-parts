//! Safe operator workflow for GeoCoin Parts:
//! - In-process batch provisioning & label generation (no subprocess races)
//! - Explicit hash-only server staging (`batch.json` + `units.csv`, NEVER `secrets.tsv`)
//! - SSH public-key-only deployment via direct argv arrays (`StrictHostKeyChecking=yes`,
//!   `BatchMode=yes`, remote collision check, zero shell interpolation, zero passwords on disk)
//! - Guided secret shredder covering `secrets.tsv`, `print-manifest.csv`, `labels.pdf`,
//!   `sheet-*.svg`, and `preview.html`

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use geocoin_parts_core::{BatchMeta, validate_batch_label};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StageResult {
    pub stage_dir: PathBuf,
    pub files: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeployConfig {
    pub batch_dir: PathBuf,
    pub host: String,
    pub remote_dir: String,
    pub ssh_key: Option<PathBuf>,
    pub known_hosts: Option<PathBuf>,
    pub restart_service: Option<String>,
    pub allow_overwrite_remote: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeployResult {
    pub remote_batch_path: String,
    pub uploaded_files: Vec<String>,
    pub service_restarted: bool,
    pub output: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShredResult {
    pub shredded_files: Vec<String>,
    pub kept_public_files: Vec<String>,
}

/// Validates an SSH target (`[user@]host`) rejecting leading `-` on either user or host,
/// whitespace, and shell metacharacters.
pub fn validate_ssh_host(raw: &str) -> Result<String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 253 || s.starts_with('-') {
        bail!("invalid SSH host {s:?}");
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'@' | b'.' | b'-' | b'_'))
    {
        bail!("SSH host contains forbidden characters: {s:?}");
    }
    if s.matches('@').count() > 1 || s.starts_with('@') || s.ends_with('@') {
        bail!("malformed user@host in SSH host: {s:?}");
    }
    if let Some((user, host)) = s.split_once('@') {
        if user.starts_with('-') || host.starts_with('-') || host.is_empty() {
            bail!("malformed user@host in SSH host: {s:?}");
        }
    }
    Ok(s.to_string())
}

/// Ensures `path` exists as a real directory (rejecting symlinks and non-directories).
pub fn ensure_real_dir(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("directory does not exist: {}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        bail!("refusing non-directory or symlink path: {}", path.display());
    }
    Ok(())
}

fn expand_tilde(path: &Path) -> Result<PathBuf> {
    if let Some(s) = path.to_str() {
        if let Some(rest) = s.strip_prefix("~/") {
            let home = std::env::var_os("HOME")
                .ok_or_else(|| anyhow::anyhow!("cannot expand '~/' because HOME is unset"))?;
            return Ok(PathBuf::from(home).join(rest));
        }
    }
    Ok(path.to_path_buf())
}

fn validate_ssh_file_opt(path: &Path, label: &str) -> Result<String> {
    let expanded = expand_tilde(path)?;
    let s = expanded
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("{label} path must be valid UTF-8"))?;
    if s.is_empty()
        || s.chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '\\'))
    {
        bail!("{label} path contains whitespace, quotes, or control characters: {s:?}");
    }
    let meta = fs::metadata(&expanded).with_context(|| format!("{label} not found: {s}"))?;
    if !meta.is_file() {
        bail!("{label} is not a regular file: {s}");
    }
    Ok(s.to_string())
}

/// Validates a remote absolute directory path (rejects `..`, whitespace, quotes, and metacharacters).
pub fn validate_remote_dir(raw: &str) -> Result<String> {
    let s = raw.trim().trim_end_matches('/');
    if !s.starts_with('/') || s.len() < 2 || s.len() > 256 {
        bail!("remote_dir must be a clean absolute path: {raw:?}");
    }
    if s.contains("..") {
        bail!("remote_dir must not contain '..': {raw:?}");
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
    {
        bail!("remote_dir contains forbidden characters: {raw:?}");
    }
    Ok(s.to_string())
}

/// Validates a systemd unit name (`^[A-Za-z0-9@._-]{1,64}$`).
pub fn validate_service_name(raw: &str) -> Result<String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 64 || s.starts_with('-') {
        bail!("invalid systemd service name {raw:?}");
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@'))
    {
        bail!("invalid systemd service name {raw:?}");
    }
    Ok(s.to_string())
}

/// POSIX single-quote wrapper for passing validated operands safely to remote shells.
fn posix_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Validates `batch.json` and `units.csv` inside `batch_dir` (rejecting symlinks and secret files)
/// and copies ONLY those 2 public hash files into `target_dir`.
fn copy_validated_public_files(batch_dir: &Path, target_dir: &Path) -> Result<Vec<String>> {
    ensure_real_dir(batch_dir)?;
    let batch_json = batch_dir.join("batch.json");
    let units_csv = batch_dir.join("units.csv");

    let meta_stat = fs::symlink_metadata(&batch_json)
        .with_context(|| format!("missing {}", batch_json.display()))?;
    let units_stat = fs::symlink_metadata(&units_csv)
        .with_context(|| format!("missing {}", units_csv.display()))?;
    if !meta_stat.file_type().is_file() || !units_stat.file_type().is_file() {
        bail!(
            "batch.json and units.csv in {} must be regular files (symlinks rejected)",
            batch_dir.display()
        );
    }

    // Validate batch.json parses as BatchMeta and units.csv has the hash-only header.
    let raw_meta =
        fs::read(&batch_json).with_context(|| format!("read {}", batch_json.display()))?;
    let parsed: BatchMeta = serde_json::from_slice(&raw_meta)
        .with_context(|| format!("invalid BatchMeta in {}", batch_json.display()))?;
    let mut header_line = String::new();
    let mut rdr = BufReader::new(fs::File::open(&units_csv)?);
    rdr.read_line(&mut header_line)?;
    let hdr = header_line.trim();
    if hdr != "unit_id_hex,claim_hash_hex" {
        bail!(
            "refusing to stage {}: unexpected header {hdr:?} (expected hash-only units.csv)",
            units_csv.display()
        );
    }
    if parsed.units > 0 {
        let mut first_row = String::new();
        let n = rdr.read_line(&mut first_row)?;
        let row = first_row.trim();
        if n == 0 || row.contains('\t') || row.contains("geo:claim") || row.split(',').count() != 2
        {
            bail!(
                "refusing to stage {}: malformed first data row (expected 2-column hash-only CSV)",
                units_csv.display()
            );
        }
    }

    fs::copy(&batch_json, target_dir.join("batch.json")).context("copy batch.json")?;
    fs::copy(&units_csv, target_dir.join("units.csv")).context("copy units.csv")?;

    // Defense-in-depth invariant check: verify only exact 2 safe files exist.
    let mut staged = Vec::new();
    for entry in fs::read_dir(target_dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name != "batch.json" && name != "units.csv" {
            bail!("unexpected file in upload staging dir: {name}");
        }
        staged.push(name);
    }
    staged.sort();
    Ok(staged)
}

/// Explicitly stages ONLY `batch.json` and `units.csv` (hash-only public artifacts)
/// into `<batch_dir>/server-upload/`. Rejects symlinks, validates `batch.json` schema and
/// `units.csv` hash-only header, and NEVER copies `secrets.tsv` or label files.
pub fn stage_public_upload(batch_dir: &Path) -> Result<StageResult> {
    ensure_real_dir(batch_dir)?;
    let stage_dir = batch_dir.join("server-upload");
    match fs::symlink_metadata(&stage_dir) {
        Ok(m) if m.file_type().is_symlink() || !m.file_type().is_dir() => {
            bail!(
                "refusing to use non-directory or symlink staging path {}",
                stage_dir.display()
            );
        }
        Ok(_) => {
            fs::remove_dir_all(&stage_dir)
                .with_context(|| format!("clean {}", stage_dir.display()))?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(e).with_context(|| format!("stat {}", stage_dir.display()));
        }
    }
    fs::create_dir_all(&stage_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&stage_dir, fs::Permissions::from_mode(0o700))?;
    }

    let staged = copy_validated_public_files(batch_dir, &stage_dir)?;
    Ok(StageResult {
        stage_dir,
        files: staged,
    })
}

fn push_ssh_opts(cmd: &mut Command, cfg: &DeployConfig, is_ssh: bool) -> Result<()> {
    // Public-key auth ONLY, strict host key verification enforced, bounded keepalive timeout,
    // and stdin detached so ssh/scp never drains parent shell loops.
    cmd.stdin(Stdio::null());
    if is_ssh {
        cmd.arg("-n");
    }
    cmd.args([
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        "PasswordAuthentication=no",
        "-o",
        "KbdInteractiveAuthentication=no",
        "-o",
        "ConnectTimeout=15",
        "-o",
        "ServerAliveInterval=10",
        "-o",
        "ServerAliveCountMax=3",
    ]);
    if let Some(key) = &cfg.ssh_key {
        let valid_key = validate_ssh_file_opt(key, "ssh_key")?;
        cmd.arg("-i")
            .arg(valid_key)
            .args(["-o", "IdentitiesOnly=yes"]);
    }
    if let Some(kh) = &cfg.known_hosts {
        let valid_kh = validate_ssh_file_opt(kh, "known_hosts")?;
        cmd.arg("-o").arg(format!("UserKnownHostsFile={valid_kh}"));
    }
    Ok(())
}

/// Uploads ONLY validated `{batch.json,units.csv}` over SSH public-key authentication
/// using isolated per-deploy staging directories and unique remote temp paths (safe under
/// concurrent `batch-studio serve` deploys, no local `/bin/bash -c`, no `SSH_ASKPASS`).
pub fn deploy_public_batch(cfg: &DeployConfig) -> Result<DeployResult> {
    let host = validate_ssh_host(&cfg.host)?;
    let remote_base = validate_remote_dir(&cfg.remote_dir)?;
    ensure_real_dir(&cfg.batch_dir)?;
    let canonical_batch = fs::canonicalize(&cfg.batch_dir)
        .with_context(|| format!("resolve batch_dir {}", cfg.batch_dir.display()))?;
    let batch_name = canonical_batch
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow::anyhow!("cannot determine batch directory name"))?;
    let batch_name = validate_batch_label(batch_name)
        .with_context(|| format!("invalid batch directory name {batch_name:?}"))?;

    // Isolated per-deploy private staging dir prevents races between concurrent deploys.
    let mut tmp_builder = tempfile::Builder::new();
    tmp_builder.prefix(".deploy-stage-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp_builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let stage_holder = tmp_builder
        .tempdir_in(&canonical_batch)
        .context("create isolated deploy staging dir")?;
    let staged_files = copy_validated_public_files(&canonical_batch, stage_holder.path())?;

    let mut rand_bytes = [0u8; 8];
    OsRng.fill_bytes(&mut rand_bytes);
    let rand_hex = hex::encode(rand_bytes);

    let remote_batch_path = format!("{remote_base}/{batch_name}");
    let remote_tmp_path = format!(
        "{remote_base}/.{batch_name}.uploading.{}.{rand_hex}",
        std::process::id()
    );
    let quoted_remote = posix_quote(&remote_batch_path);
    let quoted_tmp = posix_quote(&remote_tmp_path);

    // Step 1: check collision (unless allowed) and prepare unique remote temp staging dir.
    let remote_mkdir = if cfg.allow_overwrite_remote {
        format!("rm -rf -- {quoted_tmp} && mkdir -p -- {quoted_tmp}")
    } else {
        format!(
            "if [ -e {quoted_remote} ]; then echo 'REMOTE_BATCH_EXISTS' >&2; exit 42; fi; rm -rf -- {quoted_tmp} && mkdir -p -- {quoted_tmp}"
        )
    };
    let mut ssh_mk = Command::new("ssh");
    push_ssh_opts(&mut ssh_mk, cfg, true)?;
    ssh_mk.arg("--").arg(&host).arg(&remote_mkdir);
    let out_mk = ssh_mk.output().context("execute ssh mkdir")?;
    if !out_mk.status.success() {
        let stderr = String::from_utf8_lossy(&out_mk.stderr);
        bail!(
            "remote mkdir failed (code {:?}): {}",
            out_mk.status.code(),
            stderr.trim()
        );
    }

    // Step 2: scp ONLY the 2 explicitly staged hash files into the remote temp directory.
    let mut scp = Command::new("scp");
    push_ssh_opts(&mut scp, cfg, false)?;
    scp.arg("--")
        .arg(stage_holder.path().join("batch.json"))
        .arg(stage_holder.path().join("units.csv"))
        .arg(format!("{host}:{remote_tmp_path}/"));
    let out_scp = scp.output().context("execute scp")?;
    if !out_scp.status.success() {
        let mut ssh_clean = Command::new("ssh");
        if push_ssh_opts(&mut ssh_clean, cfg, true).is_ok() {
            let _ = ssh_clean
                .arg("--")
                .arg(&host)
                .arg(format!("rm -rf -- {quoted_tmp}"))
                .output();
        }
        let stderr = String::from_utf8_lossy(&out_scp.stderr);
        bail!(
            "scp upload failed (code {:?}): {}",
            out_scp.status.code(),
            stderr.trim()
        );
    }

    // Step 2b: atomically publish remote temp dir to final path (clean up temp dir on any failure).
    let remote_publish = if cfg.allow_overwrite_remote {
        format!(
            "(rm -rf -- {quoted_remote} && mv -- {quoted_tmp} {quoted_remote}) || {{ rm -rf -- {quoted_tmp}; exit 1; }}"
        )
    } else {
        format!(
            "if [ -e {quoted_remote} ]; then rm -rf -- {quoted_tmp}; echo 'REMOTE_BATCH_EXISTS' >&2; exit 42; fi; mv -T -- {quoted_tmp} {quoted_remote} 2>/dev/null || (if [ -e {quoted_remote} ]; then rm -rf -- {quoted_tmp}; echo 'REMOTE_BATCH_EXISTS' >&2; exit 42; fi; mv -- {quoted_tmp} {quoted_remote}) || {{ rm -rf -- {quoted_tmp}; exit 1; }}"
        )
    };
    let mut ssh_pub = Command::new("ssh");
    push_ssh_opts(&mut ssh_pub, cfg, true)?;
    ssh_pub.arg("--").arg(&host).arg(&remote_publish);
    let out_pub = ssh_pub.output().context("execute ssh publish")?;
    if !out_pub.status.success() {
        let stderr = String::from_utf8_lossy(&out_pub.stderr);
        bail!(
            "remote publish failed (code {:?}): {}",
            out_pub.status.code(),
            stderr.trim()
        );
    }

    let mut log_out = String::new();
    let mut restarted = false;

    // Step 3: optional systemd service restart (supports direct root or passwordless sudo -n).
    if let Some(svc) = &cfg.restart_service {
        if !svc.trim().is_empty() {
            let valid_svc = validate_service_name(svc)?;
            let qsvc = posix_quote(&valid_svc);
            let remote_cmd = format!(
                "(systemctl restart -- {qsvc} || sudo -n systemctl restart -- {qsvc}) && systemctl is-active -- {qsvc}"
            );
            let mut ssh_rs = Command::new("ssh");
            push_ssh_opts(&mut ssh_rs, cfg, true)?;
            ssh_rs.arg("--").arg(&host).arg(&remote_cmd);
            let out_rs = ssh_rs.output().context("execute ssh restart")?;
            if !out_rs.status.success() {
                let stderr = String::from_utf8_lossy(&out_rs.stderr);
                bail!("remote restart of {valid_svc} failed: {}", stderr.trim());
            }
            log_out.push_str(&String::from_utf8_lossy(&out_rs.stdout));
            restarted = true;
        }
    }

    Ok(DeployResult {
        remote_batch_path,
        uploaded_files: staged_files,
        service_restarted: restarted,
        output: log_out.trim().to_string(),
    })
}

/// Lists all secret print-run files currently present in `batch_dir` and `labels_dir`
/// (`secrets.tsv`, `print-manifest.csv`, `labels.pdf`, `preview.html`, `sheet-*.svg`).
/// Never traverses symlinked `batch_dir` or `labels_dir` directories.
#[must_use]
pub fn list_secret_artifacts(batch_dir: &Path, labels_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut found = Vec::new();
    if ensure_real_dir(batch_dir).is_err() {
        return found;
    }
    let secrets_tsv = batch_dir.join("secrets.tsv");
    if fs::symlink_metadata(&secrets_tsv).is_ok() {
        found.push(secrets_tsv);
    }
    let ldir = labels_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| batch_dir.join("labels"));
    if ensure_real_dir(&ldir).is_ok() {
        if let Ok(entries) = fs::read_dir(&ldir) {
            for entry in entries.flatten() {
                let p = entry.path();
                let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                let is_secret_artifact = name == "print-manifest.csv"
                    || name == "labels.pdf"
                    || name == "preview.html"
                    || (name.starts_with("sheet-") && name.ends_with(".svg"));
                if is_secret_artifact && fs::symlink_metadata(&p).is_ok() {
                    found.push(p);
                }
            }
        }
    }
    found.sort();
    found
}

/// Overwrites with zeros, fsyncs, and removes a single regular secret file (refuses symlinks
/// and non-regular files such as directories or FIFOs).
fn shred_file(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        bail!("refusing to shred symlink {}", path.display());
    }
    if !meta.file_type().is_file() {
        bail!("refusing to shred non-regular file {}", path.display());
    }
    let len = meta.len();
    if len > 0 {
        let mut f = OpenOptions::new().write(true).open(path)?;
        let zeros = [0u8; 65_536];
        let mut rem = len;
        while rem > 0 {
            let chunk = (rem as usize).min(zeros.len());
            f.write_all(&zeros[..chunk])?;
            rem -= chunk as u64;
        }
        f.sync_all()?;
    }
    fs::remove_file(path)?;
    Ok(())
}

/// Securely shreds ALL print-run secret artifacts in `batch_dir` (and optional `labels_dir`):
/// `secrets.tsv` FIRST, followed by `print-manifest.csv`, `labels.pdf`, `sheet-*.svg`, and `preview.html`.
/// Rejects symlinked `batch_dir` / `labels_dir`, continues through all remaining files if one fails,
/// and keeps public hash-only files (`batch.json`, `units.csv`, `server-upload/`) intact.
pub fn shred_batch_secrets(batch_dir: &Path, labels_dir: Option<&Path>) -> Result<ShredResult> {
    ensure_real_dir(batch_dir)?;
    let ldir = labels_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| batch_dir.join("labels"));
    let mut errors: Vec<String> = Vec::new();

    // Check labels dir for symlink attack explicitly so it fails loudly while still shredding secrets.tsv.
    let ldir_ok = match fs::symlink_metadata(&ldir) {
        Ok(m) if m.file_type().is_symlink() || !m.file_type().is_dir() => {
            errors.push(format!(
                "refusing to traverse symlink/non-directory labels path {}",
                ldir.display()
            ));
            false
        }
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            errors.push(format!("stat {}: {e}", ldir.display()));
            false
        }
    };

    // Always prioritize secrets.tsv FIRST so a read-only or hostile labels/ entry never blocks it.
    let mut targets: Vec<PathBuf> = Vec::new();
    let secrets_tsv = batch_dir.join("secrets.tsv");
    if fs::symlink_metadata(&secrets_tsv).is_ok() {
        targets.push(secrets_tsv);
    }
    if ldir_ok {
        let mut label_targets = Vec::new();
        if let Ok(entries) = fs::read_dir(&ldir) {
            for entry in entries.flatten() {
                let p = entry.path();
                let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                let is_secret_artifact = name == "print-manifest.csv"
                    || name == "labels.pdf"
                    || name == "preview.html"
                    || (name.starts_with("sheet-") && name.ends_with(".svg"));
                if is_secret_artifact && fs::symlink_metadata(&p).is_ok() {
                    label_targets.push(p);
                }
            }
        }
        label_targets.sort();
        targets.extend(label_targets);
    }

    let mut shredded = Vec::new();
    for p in targets {
        match shred_file(&p) {
            Ok(()) => shredded.push(p.display().to_string()),
            Err(e) => errors.push(format!("{}: {e}", p.display())),
        }
    }

    if !errors.is_empty() {
        bail!(
            "shred completed with {} error(s) ({} file(s) shredded): {}",
            errors.len(),
            shredded.len(),
            errors.join("; ")
        );
    }

    let mut kept = Vec::new();
    for public_name in ["batch.json", "units.csv"] {
        let p = batch_dir.join(public_name);
        if fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_file()) {
            kept.push(p.display().to_string());
        }
    }
    shredded.sort();
    Ok(ShredResult {
        shredded_files: shredded,
        kept_public_files: kept,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use geocoin_parts_labelgen::{LabelgenConfig, generate_labels};
    use geocoin_parts_provisioning::{ProvisionConfig, provision_batch};

    #[test]
    fn validators_reject_shell_and_argument_injection() {
        assert!(validate_ssh_host("deploy@checker.example.com").is_ok());
        assert!(validate_ssh_host("-oProxyCommand=id").is_err());
        assert!(validate_ssh_host("root@1.2.3.4;id").is_err());
        assert!(validate_remote_dir("/var/lib/geocoin-parts/batches").is_ok());
        assert!(validate_remote_dir("/var/lib/../etc").is_err());
        assert!(validate_remote_dir("/tmp/a;id").is_err());
        assert!(validate_remote_dir("relative/path").is_err());
    }

    #[test]
    fn stage_excludes_secrets_and_shred_removes_all_secret_copies() {
        let tmp = tempfile::tempdir().expect("tmp");
        let bdir = tmp.path().join("lot-2026-01");
        let ldir = bdir.join("labels");

        provision_batch(&ProvisionConfig {
            units: 12,
            out_dir: bdir.clone(),
            label: "lot-2026-01".into(),
            item: "Heliocare 360".into(),
            issue_address: "Madrid".into(),
            recipient_name: "Pharmacy".into(),
            recipient_address: "ES".into(),
            force: false,
        })
        .expect("provision");

        generate_labels(&LabelgenConfig {
            batch_dir: bdir.clone(),
            out_dir: ldir.clone(),
            limit: None,
            public_url_template: "https://check.geocoin.network/u/{unit}".into(),
            brand: "cantabria".into(),
            allow_http: false,
        })
        .expect("labelgen");

        let staged = stage_public_upload(&bdir).expect("stage");
        assert_eq!(staged.files, vec!["batch.json", "units.csv"]);
        assert!(!staged.stage_dir.join("secrets.tsv").exists());

        let shredded = shred_batch_secrets(&bdir, Some(&ldir)).expect("shred");
        assert!(!bdir.join("secrets.tsv").exists());
        assert!(!ldir.join("labels.pdf").exists());
        assert!(!ldir.join("print-manifest.csv").exists());
        assert!(!ldir.join("preview.html").exists());
        assert!(!ldir.join("sheet-01.svg").exists());
        assert!(!ldir.join("sheet-02.svg").exists());
        assert!(bdir.join("batch.json").is_file());
        assert!(bdir.join("units.csv").is_file());
        assert!(shredded.shredded_files.len() >= 6);
    }

    #[cfg(unix)]
    #[test]
    fn shred_blocks_symlink_labels_dir_and_still_shreds_secrets_tsv() {
        let tmp = tempfile::tempdir().expect("tmp");
        let bdir = tmp.path().join("lot-sym");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).expect("outside");
        let innocent = outside.join("preview.html");
        fs::write(&innocent, b"do-not-delete").expect("write innocent");

        provision_batch(&ProvisionConfig {
            units: 3,
            out_dir: bdir.clone(),
            label: "lot-sym".into(),
            item: String::new(),
            issue_address: String::new(),
            recipient_name: String::new(),
            recipient_address: String::new(),
            force: false,
        })
        .expect("provision");
        std::os::unix::fs::symlink(&outside, bdir.join("labels")).expect("symlink");

        // Must error on symlinked labels dir, leave outside/preview.html untouched,
        // AND still destroy batch_dir/secrets.tsv!
        assert!(shred_batch_secrets(&bdir, None).is_err());
        assert_eq!(fs::read(&innocent).expect("still intact"), b"do-not-delete");
        assert!(!bdir.join("secrets.tsv").exists());
    }
}
