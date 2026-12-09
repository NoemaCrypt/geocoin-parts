//! Safe operator workflow for GeoCoin Parts:
//! - In-process batch provisioning & label generation (no subprocess races)
//! - Explicit hash-only server staging (`batch.json` + `units.csv`, NEVER `secrets.tsv`)
//! - SSH public-key-only deployment via direct argv arrays (`StrictHostKeyChecking=yes`,
//!   `BatchMode=yes`, remote collision check, zero shell interpolation, zero passwords on disk)
//! - Guided secret shredder covering `secrets.tsv`, `print-manifest.csv`, `labels.pdf`,
//!   `sheet-*.svg`, and `preview.html`

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use anyhow::{Context, Result, bail};
use geocoin_parts_core::{BatchMeta, Hash32, validate_batch_label};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};

const MAX_META_BYTES: usize = 2 * 1024 * 1024;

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

fn open_regular_file(path: &Path) -> Result<File> {
    let lmeta =
        fs::symlink_metadata(path).with_context(|| format!("missing {}", path.display()))?;
    if lmeta.file_type().is_symlink() || !lmeta.file_type().is_file() {
        bail!("refusing symlink or non-regular file: {}", path.display());
    }
    let f = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let fmeta = f
        .metadata()
        .with_context(|| format!("fstat {}", path.display()))?;
    if !fmeta.is_file() {
        bail!("refusing non-regular file: {}", path.display());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if lmeta.dev() != fmeta.dev() || lmeta.ino() != fmeta.ino() {
            bail!("file replaced during open: {}", path.display());
        }
    }
    Ok(f)
}

fn create_private_file(path: &Path) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
        .with_context(|| format!("create {}", path.display()))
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

/// Validates a remote absolute directory path (rejects `.`/`..`/empty segments, whitespace,
/// quotes, and shell metacharacters).
pub fn validate_remote_dir(raw: &str) -> Result<String> {
    let s = raw.trim().trim_end_matches('/');
    if !s.starts_with('/') || s.len() < 2 || s.len() > 256 {
        bail!("remote_dir must be a clean absolute path: {raw:?}");
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
    {
        bail!("remote_dir contains forbidden characters: {raw:?}");
    }
    if s.split('/')
        .skip(1)
        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        bail!("remote_dir must not contain '.', '..', or empty path segments: {raw:?}");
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

/// Validates `batch.json` and EVERY row (`1..=units`) of `units.csv` inside `batch_dir` from
/// single opened regular-file handles (no symlinks, no TOCTOU re-open) and writes ONLY those
/// 2 validated public hash files into `target_dir`.
fn copy_validated_public_files(batch_dir: &Path, target_dir: &Path) -> Result<Vec<String>> {
    ensure_real_dir(batch_dir)?;
    let batch_json = batch_dir.join("batch.json");
    let units_csv = batch_dir.join("units.csv");

    let mut raw_meta = Vec::new();
    open_regular_file(&batch_json)?
        .take((MAX_META_BYTES + 1) as u64)
        .read_to_end(&mut raw_meta)
        .with_context(|| format!("read {}", batch_json.display()))?;
    if raw_meta.len() > MAX_META_BYTES {
        bail!("{} exceeds {MAX_META_BYTES} bytes", batch_json.display());
    }
    let parsed: BatchMeta = serde_json::from_slice(&raw_meta)
        .with_context(|| format!("invalid BatchMeta in {}", batch_json.display()))?;
    if parsed.units == 0 {
        bail!(
            "refusing to stage {}: batch.json declares 0 units",
            batch_json.display()
        );
    }

    let units_in = open_regular_file(&units_csv)?;
    let mut rdr = BufReader::new(units_in);
    let mut header_line = String::new();
    rdr.read_line(&mut header_line)?;
    let hdr = header_line.trim();
    if hdr != "unit_id_hex,claim_hash_hex" {
        bail!(
            "refusing to stage {}: unexpected header {hdr:?} (expected hash-only units.csv)",
            units_csv.display()
        );
    }

    let mut out_units = BufWriter::new(create_private_file(&target_dir.join("units.csv"))?);
    writeln!(out_units, "unit_id_hex,claim_hash_hex")?;

    let mut row_buf = String::new();
    let mut row_count: usize = 0;
    let mut line_no: usize = 1;
    loop {
        row_buf.clear();
        let n = rdr.read_line(&mut row_buf)?;
        if n == 0 {
            break;
        }
        line_no += 1;
        let row = row_buf.trim();
        if row.is_empty() {
            continue;
        }
        if row.contains('\t') || row.contains("geo:claim") {
            bail!(
                "refusing to stage {}: suspicious secret-like content at line {line_no}",
                units_csv.display()
            );
        }
        let Some((u_hex, ch_hex)) = row.split_once(',') else {
            bail!(
                "refusing to stage {}: malformed CSV row at line {line_no}",
                units_csv.display()
            );
        };
        if ch_hex.contains(',') {
            bail!(
                "refusing to stage {}: extra CSV column at line {line_no}",
                units_csv.display()
            );
        }
        let uid = Hash32::from_hex(u_hex).with_context(|| {
            format!(
                "refusing to stage {}: invalid unit_id at line {line_no}",
                units_csv.display()
            )
        })?;
        let ch = Hash32::from_hex(ch_hex).with_context(|| {
            format!(
                "refusing to stage {}: invalid claim_hash at line {line_no}",
                units_csv.display()
            )
        })?;
        row_count += 1;
        if row_count > parsed.units {
            bail!(
                "refusing to stage {}: row count exceeds batch.json units ({})",
                units_csv.display(),
                parsed.units
            );
        }
        writeln!(out_units, "{},{}", uid.to_hex(), ch.to_hex())?;
    }
    if row_count != parsed.units {
        bail!(
            "refusing to stage {}: expected {} unit rows, found {row_count}",
            units_csv.display(),
            parsed.units
        );
    }
    let out_units_f = out_units.into_inner().context("flush staged units.csv")?;
    out_units_f.sync_all().context("sync staged units.csv")?;

    let mut out_meta_f = create_private_file(&target_dir.join("batch.json"))?;
    out_meta_f
        .write_all(&raw_meta)
        .context("write staged batch.json")?;
    out_meta_f.sync_all().context("sync staged batch.json")?;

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
/// every row of `units.csv`, and NEVER copies `secrets.tsv` or label files.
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

struct ValidatedSshOpts {
    ssh_key: Option<String>,
    known_hosts: Option<String>,
}

fn push_ssh_opts(cmd: &mut Command, opts: &ValidatedSshOpts, is_ssh: bool) {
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
    if let Some(ref valid_key) = opts.ssh_key {
        cmd.arg("-i")
            .arg(valid_key)
            .args(["-o", "IdentitiesOnly=yes"]);
    }
    if let Some(ref valid_kh) = opts.known_hosts {
        cmd.arg("-o").arg(format!("UserKnownHostsFile={valid_kh}"));
    }
}

fn run_ssh(opts: &ValidatedSshOpts, host: &str, remote_cmd: &str, step: &str) -> Result<Output> {
    let mut ssh = Command::new("ssh");
    push_ssh_opts(&mut ssh, opts, true);
    ssh.arg("--").arg(host).arg(remote_cmd);
    ssh.output().with_context(|| format!("execute ssh {step}"))
}

/// Uploads ONLY validated `{batch.json,units.csv}` over SSH public-key authentication
/// using isolated per-deploy temp staging directories and unique remote temp paths (safe under
/// concurrent `batch-studio serve` deploys and read-only batch directories; no local `/bin/bash -c`,
/// no `SSH_ASKPASS`).
pub fn deploy_public_batch(cfg: &DeployConfig) -> Result<DeployResult> {
    // Pre-validate ALL parameters before making any SSH connection or touching remote host.
    let host = validate_ssh_host(&cfg.host)?;
    let remote_base = validate_remote_dir(&cfg.remote_dir)?;
    let ssh_opts = ValidatedSshOpts {
        ssh_key: match &cfg.ssh_key {
            Some(p) => Some(validate_ssh_file_opt(p, "ssh_key")?),
            None => None,
        },
        known_hosts: match &cfg.known_hosts {
            Some(p) => Some(validate_ssh_file_opt(p, "known_hosts")?),
            None => None,
        },
    };
    let valid_service = match &cfg.restart_service {
        Some(svc) if !svc.trim().is_empty() => Some(validate_service_name(svc)?),
        _ => None,
    };

    ensure_real_dir(&cfg.batch_dir)?;
    let canonical_batch = fs::canonicalize(&cfg.batch_dir)
        .with_context(|| format!("resolve batch_dir {}", cfg.batch_dir.display()))?;
    let batch_name = canonical_batch
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow::anyhow!("cannot determine batch directory name"))?;
    let batch_name = validate_batch_label(batch_name)
        .with_context(|| format!("invalid batch directory name {batch_name:?}"))?;

    // Stage in system temp_dir (0700) so deploying works even from read-only batch directories
    // and never collides across concurrent deploys.
    let mut tmp_builder = tempfile::Builder::new();
    tmp_builder.prefix("geocoin-deploy-stage-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp_builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let stage_holder = tmp_builder
        .tempdir()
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
    let remote_bak_path = format!(
        "{remote_base}/.{batch_name}.backup.{}.{rand_hex}",
        std::process::id()
    );
    let quoted_remote = posix_quote(&remote_batch_path);
    let quoted_tmp = posix_quote(&remote_tmp_path);
    let quoted_bak = posix_quote(&remote_bak_path);

    // Step 1: check collision (including dangling symlinks) and prepare unique remote temp staging dir.
    let remote_mkdir = if cfg.allow_overwrite_remote {
        format!("rm -rf -- {quoted_tmp} && mkdir -p -- {quoted_tmp}")
    } else {
        format!(
            "if [ -e {quoted_remote} ] || [ -L {quoted_remote} ]; then echo 'REMOTE_BATCH_EXISTS' >&2; exit 42; fi; rm -rf -- {quoted_tmp} && mkdir -p -- {quoted_tmp}"
        )
    };
    let out_mk = run_ssh(&ssh_opts, &host, &remote_mkdir, "mkdir")?;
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
    push_ssh_opts(&mut scp, &ssh_opts, false);
    scp.arg("--")
        .arg(stage_holder.path().join("batch.json"))
        .arg(stage_holder.path().join("units.csv"))
        .arg(format!("{host}:{remote_tmp_path}/"));
    let out_scp = scp.output().context("execute scp")?;
    if !out_scp.status.success() {
        let _ = run_ssh(
            &ssh_opts,
            &host,
            &format!("rm -rf -- {quoted_tmp}"),
            "cleanup",
        );
        let stderr = String::from_utf8_lossy(&out_scp.stderr);
        bail!(
            "scp upload failed (code {:?}): {}",
            out_scp.status.code(),
            stderr.trim()
        );
    }

    // Step 2b: atomically publish remote temp dir to final path.
    // - On overwrite: backup-swap so failed mv restores the previous batch instead of deleting it.
    // - On non-overwrite: preserve exit code 42 without clobbering it via trailing `||`, and check
    //   both `[ -e ]` and `[ -L ]` (rejecting existing empty dirs or dangling symlinks too).
    let remote_publish = if cfg.allow_overwrite_remote {
        format!(
            "if [ -e {quoted_remote} ] || [ -L {quoted_remote} ]; then \
               rm -rf -- {quoted_bak} && mv -- {quoted_remote} {quoted_bak} && \
               (mv -- {quoted_tmp} {quoted_remote} && rm -rf -- {quoted_bak} || {{ mv -- {quoted_bak} {quoted_remote} 2>/dev/null; rm -rf -- {quoted_tmp}; exit 1; }}); \
             else \
               mv -- {quoted_tmp} {quoted_remote} || {{ rm -rf -- {quoted_tmp}; exit 1; }}; \
             fi"
        )
    } else {
        format!(
            "if [ -e {quoted_remote} ] || [ -L {quoted_remote} ]; then \
               rm -rf -- {quoted_tmp}; echo 'REMOTE_BATCH_EXISTS' >&2; exit 42; \
             fi; \
             if mv -T -- {quoted_tmp} {quoted_remote} 2>/dev/null; then exit 0; fi; \
             if [ -e {quoted_remote} ] || [ -L {quoted_remote} ]; then \
               rm -rf -- {quoted_tmp}; echo 'REMOTE_BATCH_EXISTS' >&2; exit 42; \
             fi; \
             mv -- {quoted_tmp} {quoted_remote} || {{ rm -rf -- {quoted_tmp}; exit 1; }}"
        )
    };
    let out_pub = run_ssh(&ssh_opts, &host, &remote_publish, "publish")?;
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
    if let Some(valid_svc) = valid_service {
        let qsvc = posix_quote(&valid_svc);
        let remote_cmd = format!(
            "(systemctl restart -- {qsvc} || sudo -n systemctl restart -- {qsvc}) && systemctl is-active -- {qsvc}"
        );
        let out_rs = run_ssh(&ssh_opts, &host, &remote_cmd, "restart")?;
        if !out_rs.status.success() {
            let stderr = String::from_utf8_lossy(&out_rs.stderr);
            bail!("remote restart of {valid_svc} failed: {}", stderr.trim());
        }
        log_out.push_str(&String::from_utf8_lossy(&out_rs.stdout));
        restarted = true;
    }

    Ok(DeployResult {
        remote_batch_path,
        uploaded_files: staged_files,
        service_restarted: restarted,
        output: log_out.trim().to_string(),
    })
}

/// Shared predicate identifying secret label/print artifacts (including crashed atomic temp files).
fn is_secret_label_artifact(name: &str) -> bool {
    name == "print-manifest.csv"
        || name == "labels.pdf"
        || name == "preview.html"
        || (name.starts_with("sheet-") && name.ends_with(".svg"))
        || name.starts_with(".tmp-")
}

/// Checks whether `<batch_dir>/labels` is a symlink or non-directory (suspicious hygiene state).
#[must_use]
pub fn labels_dir_warning(batch_dir: &Path) -> Option<String> {
    let ldir = batch_dir.join("labels");
    match fs::symlink_metadata(&ldir) {
        Ok(m) if m.file_type().is_symlink() => {
            Some("labels/ is a symlink — inspect before shredding".into())
        }
        Ok(m) if !m.file_type().is_dir() => {
            Some("labels is not a directory — inspect manually".into())
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Some(format!("cannot stat labels/: {e}"))
        }
        _ => None,
    }
}

/// Lists all secret print-run files currently present in `batch_dir` and `labels_dir`
/// (`secrets.tsv`, `print-manifest.csv`, `labels.pdf`, `preview.html`, `sheet-*.svg`, `.tmp-*`).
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
                if is_secret_label_artifact(name) && fs::symlink_metadata(&p).is_ok() {
                    found.push(p);
                }
            }
        }
    }
    found.sort();
    found
}

/// Overwrites with zeros, fsyncs, and removes a single regular secret file (refuses symlinks
/// and non-regular files, verifies `(dev, ino)` on opened handle before overwriting, and
/// temporarily restores owner write permission on read-only `0400` secret files).
fn shred_file(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        bail!("refusing to shred symlink {}", path.display());
    }
    if !meta.file_type().is_file() {
        bail!("refusing to shred non-regular file {}", path.display());
    }

    if meta.permissions().readonly() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = meta.permissions().mode() | 0o200;
            fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
        }
        #[cfg(not(unix))]
        {
            let mut perms = meta.permissions();
            perms.set_readonly(false);
            fs::set_permissions(path, perms)?;
        }
    }

    let mut f = OpenOptions::new().write(true).open(path)?;
    let fmeta = f.metadata()?;
    if !fmeta.is_file() {
        bail!("refusing to shred non-regular file {}", path.display());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.dev() != fmeta.dev() || meta.ino() != fmeta.ino() {
            bail!("file replaced during shred open: {}", path.display());
        }
    }
    let len = fmeta.len();
    if len > 0 {
        let zeros = [0u8; 65_536];
        let mut rem = len;
        while rem > 0 {
            let chunk = (rem as usize).min(zeros.len());
            f.write_all(&zeros[..chunk])?;
            rem -= chunk as u64;
        }
        f.sync_all()?;
    }
    drop(f);
    fs::remove_file(path)?;
    Ok(())
}

/// Securely shreds ALL print-run secret artifacts in `batch_dir` (and optional `labels_dir`):
/// `secrets.tsv` FIRST, followed by `print-manifest.csv`, `labels.pdf`, `sheet-*.svg`,
/// `preview.html`, and any leftover `.tmp-*` files in `labels_dir`.
/// Rejects symlinked `batch_dir` / `labels_dir`, propagates `read_dir` errors, continues through
/// all remaining files if one fails, and keeps public hash-only files intact.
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
        match fs::read_dir(&ldir) {
            Ok(entries) => {
                for entry_res in entries {
                    match entry_res {
                        Ok(entry) => {
                            let p = entry.path();
                            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                                continue;
                            };
                            if is_secret_label_artifact(name) && fs::symlink_metadata(&p).is_ok() {
                                label_targets.push(p);
                            }
                        }
                        Err(e) => {
                            errors.push(format!("read_dir entry {}: {e}", ldir.display()));
                        }
                    }
                }
            }
            Err(e) => {
                errors.push(format!("read_dir {}: {e}", ldir.display()));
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
        assert!(validate_remote_dir("/var/./batches").is_err());
        assert!(validate_remote_dir("/.").is_err());
        assert!(validate_remote_dir("/tmp/a;id").is_err());
        assert!(validate_remote_dir("relative/path").is_err());
    }

    #[test]
    fn stage_validates_all_csv_rows_and_shred_handles_readonly_and_tmp_files() {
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

        // Simulate a crashed atomic_write_file temp artifact in labels/ and read-only secrets.tsv
        fs::write(ldir.join(".tmp-stale123"), b"secret-temp").expect("tmp artifact");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(bdir.join("secrets.tsv"), fs::Permissions::from_mode(0o400))
                .expect("chmod 0400");
        }

        let staged = stage_public_upload(&bdir).expect("stage");
        assert_eq!(staged.files, vec!["batch.json", "units.csv"]);
        assert!(!staged.stage_dir.join("secrets.tsv").exists());

        // Corrupt row 2 of units.csv -> stage_public_upload MUST reject it
        let mut bad_csv = fs::read_to_string(bdir.join("units.csv")).unwrap();
        let mut lines: Vec<String> = bad_csv.lines().map(String::from).collect();
        lines[2] = format!("{}\tSECRET_CLAIM\tgeo:claim?u=x", "a".repeat(64));
        bad_csv = lines.join("\n") + "\n";
        let orig_csv = fs::read(bdir.join("units.csv")).unwrap();
        fs::write(bdir.join("units.csv"), bad_csv).unwrap();
        assert!(stage_public_upload(&bdir).is_err());
        fs::write(bdir.join("units.csv"), orig_csv).unwrap();

        let shredded = shred_batch_secrets(&bdir, Some(&ldir)).expect("shred");
        assert!(!bdir.join("secrets.tsv").exists());
        assert!(!ldir.join("labels.pdf").exists());
        assert!(!ldir.join("print-manifest.csv").exists());
        assert!(!ldir.join("preview.html").exists());
        assert!(!ldir.join("sheet-01.svg").exists());
        assert!(!ldir.join("sheet-02.svg").exists());
        assert!(!ldir.join(".tmp-stale123").exists());
        assert!(bdir.join("batch.json").is_file());
        assert!(bdir.join("units.csv").is_file());
        assert!(shredded.shredded_files.len() >= 7);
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
        assert!(labels_dir_warning(&bdir).is_some());

        // Must error on symlinked labels dir, leave outside/preview.html untouched,
        // AND still destroy batch_dir/secrets.tsv!
        assert!(shred_batch_secrets(&bdir, None).is_err());
        assert_eq!(fs::read(&innocent).expect("still intact"), b"do-not-delete");
        assert!(!bdir.join("secrets.tsv").exists());
    }
}
