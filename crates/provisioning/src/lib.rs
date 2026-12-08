//! Streaming batch generator ("banknote" one-time claim units) for GeoCoin Parts.

use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use geocoin_parts_core::{
    BatchMeta, Hash32, atomic_write_file, canonicalize_claim_code, compute_batch_id,
    compute_claim_hash, encode_claim_code, validate_batch_label,
};
use geocoin_parts_merkle::{LEAF_DOMAIN, NODE_DOMAIN, leaf, streaming_root};
use rand::RngCore;
use rand::rngs::OsRng;
use zeroize::Zeroizing;

pub const MAX_BATCH_UNITS: usize = 10_000_000;

#[derive(Clone, Debug)]
pub struct ProvisionConfig {
    pub units: usize,
    pub out_dir: PathBuf,
    pub label: String,
    pub item: String,
    pub issue_address: String,
    pub recipient_name: String,
    pub recipient_address: String,
    pub force: bool,
}

#[derive(Clone, Debug)]
pub struct ProvisionResult {
    pub meta: BatchMeta,
    pub out_dir: PathBuf,
    pub units_csv: PathBuf,
    pub secrets_tsv: PathBuf,
    pub batch_json: PathBuf,
}

/// Generates a new serialized batch streaming in O(1) RAM:
/// - `units.csv` (`unit_id_hex,claim_hash_hex`, safe to upload to backend)
/// - `batch.json` (metadata + `batch_root` + `batch_id` bound to `batch_root`)
/// - `secrets.tsv` (`0600`, `unit_id_hex\tclaim_code\tqr_payload` — destroy after printing!)
pub fn provision_batch(cfg: &ProvisionConfig) -> Result<ProvisionResult> {
    if cfg.units == 0 || cfg.units > MAX_BATCH_UNITS {
        bail!("units must be in 1..={MAX_BATCH_UNITS}, got {}", cfg.units);
    }
    let label = validate_batch_label(&cfg.label)
        .with_context(|| format!("invalid batch label {:?}", cfg.label))?;

    let out_meta = match fs::symlink_metadata(&cfg.out_dir) {
        Ok(m) => {
            if m.file_type().is_symlink() || !m.file_type().is_dir() {
                bail!(
                    "output path {} exists and is not a real directory",
                    cfg.out_dir.display()
                );
            }
            Some(m)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(e).with_context(|| format!("stat {}", cfg.out_dir.display()));
        }
    };
    let out_exists = out_meta.is_some();

    if out_exists {
        let mut entries = fs::read_dir(&cfg.out_dir)
            .with_context(|| format!("read_dir {}", cfg.out_dir.display()))?;
        if entries.next().is_some() && !cfg.force {
            bail!(
                "output directory {} is not empty (refusing to overwrite existing batch; pass --force only if intentional)",
                cfg.out_dir.display()
            );
        }
    }

    // Prefer staging in the parent directory so BOTH fresh creation and --force overwrite
    // publish atomically via directory rename (preventing torn 3-file overwrites and stale labels).
    let parent_opt = cfg
        .out_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| {
            if cfg.out_dir != Path::new("/") && cfg.out_dir != Path::new(".") {
                Some(Path::new("."))
            } else {
                None
            }
        });

    let mut stage_builder = tempfile::Builder::new();
    stage_builder.prefix(".provision-stage-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        stage_builder.permissions(fs::Permissions::from_mode(0o700));
    }

    let (stage, stage_in_parent, stage_parent) = if !out_exists {
        let parent = parent_opt.unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).with_context(|| format!("mkdir {}", parent.display()))?;
        let s = stage_builder
            .tempdir_in(parent)
            .context("create staging directory")?;
        (s, true, parent.to_path_buf())
    } else if let Some(parent) = parent_opt {
        match stage_builder.tempdir_in(parent) {
            Ok(s) => (s, true, parent.to_path_buf()),
            Err(_) => {
                // Fallback when parent is read-only (e.g. mount point): stage inside out_dir.
                let s = stage_builder
                    .tempdir_in(&cfg.out_dir)
                    .context("create staging directory")?;
                (s, false, cfg.out_dir.clone())
            }
        }
    } else {
        let s = stage_builder
            .tempdir_in(&cfg.out_dir)
            .context("create staging directory")?;
        (s, false, cfg.out_dir.clone())
    };

    let stage_units = stage.path().join("units.csv");
    let stage_secrets = stage.path().join("secrets.tsv");
    let stage_leaves = stage.path().join("leaves.bin");

    generate_streams(cfg.units, &stage_units, &stage_secrets, &stage_leaves)?;

    let root_bytes =
        streaming_root(&stage_leaves, stage.path()).context("compute streaming Merkle root")?;
    fs::remove_file(&stage_leaves)
        .with_context(|| format!("remove temporary {}", stage_leaves.display()))?;

    let batch_root = Hash32(root_bytes);
    let batch_id = compute_batch_id(&batch_root, &label);

    let meta = BatchMeta {
        schema_id: "com.geocoin.parts.unit".into(),
        schema_version: 1,
        batch_id,
        label: label.clone(),
        units: cfg.units,
        batch_root,
        leaf_domain: String::from_utf8_lossy(LEAF_DOMAIN).into_owned(),
        node_domain: String::from_utf8_lossy(NODE_DOMAIN).into_owned(),
        item: clean_meta_field(&cfg.item),
        issue_address: clean_meta_field(&cfg.issue_address),
        recipient_name: clean_meta_field(&cfg.recipient_name),
        recipient_address: clean_meta_field(&cfg.recipient_address),
    };

    let mut batch_json_bytes = serde_json::to_vec_pretty(&meta).context("serialize batch.json")?;
    batch_json_bytes.push(b'\n');
    let stage_meta = stage.path().join("batch.json");
    atomic_write_file(&stage_meta, &batch_json_bytes, 0o600).context("write batch.json")?;

    let final_units = cfg.out_dir.join("units.csv");
    let final_secrets = cfg.out_dir.join("secrets.tsv");
    let final_meta = cfg.out_dir.join("batch.json");

    if !out_exists {
        let stage_path = stage.keep();
        if let Err(e) = fs::rename(&stage_path, &cfg.out_dir) {
            let _ = fs::remove_dir_all(&stage_path);
            return Err(e).with_context(|| format!("publish {}", cfg.out_dir.display()));
        }
    } else if stage_in_parent {
        // Atomic directory swap for --force overwrite: move old dir aside, rename staged dir in,
        // then remove the old directory (restoring on rename failure).
        let backup_holder = tempfile::Builder::new()
            .prefix(".provision-old-")
            .tempdir_in(&stage_parent)
            .context("reserve backup directory slot")?;
        let backup_path = backup_holder.keep();
        fs::remove_dir(&backup_path)
            .with_context(|| format!("prepare backup slot {}", backup_path.display()))?;

        let stage_path = stage.keep();
        if let Err(e) = fs::rename(&cfg.out_dir, &backup_path) {
            let _ = fs::remove_dir_all(&stage_path);
            return Err(e).with_context(|| format!("move old {} aside", cfg.out_dir.display()));
        }
        if let Err(e) = fs::rename(&stage_path, &cfg.out_dir) {
            let _ = fs::rename(&backup_path, &cfg.out_dir);
            let _ = fs::remove_dir_all(&stage_path);
            return Err(e).with_context(|| format!("publish {}", cfg.out_dir.display()));
        }
        fs::remove_dir_all(&backup_path)
            .with_context(|| format!("remove replaced batch backup {}", backup_path.display()))?;
    } else {
        // Fallback when parent is read-only: strictly remove stale artifacts (propagating errors),
        // then publish the three files in place.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&cfg.out_dir, fs::Permissions::from_mode(0o700))
                .with_context(|| format!("chmod 0700 {}", cfg.out_dir.display()))?;
        }
        for stale in ["labels", "server-upload"] {
            let p = cfg.out_dir.join(stale);
            match fs::symlink_metadata(&p) {
                Ok(m) if m.file_type().is_dir() && !m.file_type().is_symlink() => {
                    fs::remove_dir_all(&p)
                        .with_context(|| format!("remove stale {}", p.display()))?;
                }
                Ok(_) => {
                    fs::remove_file(&p).with_context(|| format!("remove stale {}", p.display()))?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("stat stale {}", p.display())),
            }
        }
        fs::rename(&stage_units, &final_units)
            .with_context(|| format!("publish {}", final_units.display()))?;
        fs::rename(&stage_secrets, &final_secrets)
            .with_context(|| format!("publish {}", final_secrets.display()))?;
        fs::rename(&stage_meta, &final_meta)
            .with_context(|| format!("publish {}", final_meta.display()))?;
    }

    if let Ok(dir) = OpenOptions::new().read(true).open(&cfg.out_dir) {
        let _ = dir.sync_all();
    }
    if stage_in_parent {
        if let Ok(pdir) = OpenOptions::new().read(true).open(&stage_parent) {
            let _ = pdir.sync_all();
        }
    }

    Ok(ProvisionResult {
        meta,
        out_dir: cfg.out_dir.clone(),
        units_csv: final_units,
        secrets_tsv: final_secrets,
        batch_json: final_meta,
    })
}

fn clean_meta_field(s: &str) -> String {
    s.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(256)
        .collect()
}

fn open_private_file(path: &Path) -> Result<fs::File> {
    let mut opts = OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
        .with_context(|| format!("open {}", path.display()))
}

fn generate_streams(
    n: usize,
    units_path: &Path,
    secrets_path: &Path,
    leaves_path: &Path,
) -> Result<()> {
    let units_f = open_private_file(units_path)?;
    let mut secrets_f = open_private_file(secrets_path)?;
    let leaves_f = open_private_file(leaves_path)?;

    let mut ub = BufWriter::with_capacity(1 << 20, units_f);
    // Use an explicitly zeroized buffer for secrets.tsv so plaintext claim codes never remain
    // in freed heap memory after flushing.
    const SECRETS_BUF_CAP: usize = 64 * 1024;
    let mut sb = Zeroizing::new(Vec::<u8>::with_capacity(SECRETS_BUF_CAP));
    let mut lb = BufWriter::with_capacity(1 << 20, leaves_f);

    writeln!(ub, "unit_id_hex,claim_hash_hex")?;

    let mut unit_id_bytes = [0u8; 32];
    let mut secret = Zeroizing::new([0u8; 16]);

    for _ in 0..n {
        OsRng
            .try_fill_bytes(&mut unit_id_bytes)
            .context("OS CSPRNG failed for unit_id")?;
        OsRng
            .try_fill_bytes(secret.as_mut())
            .context("OS CSPRNG failed for secret")?;

        let unit_id = Hash32(unit_id_bytes);
        let code = Zeroizing::new(encode_claim_code(&secret));
        let canonical = Zeroizing::new(canonicalize_claim_code(&code));
        let claim_hash = compute_claim_hash(&unit_id, &canonical);
        let leaf_hash = leaf(unit_id.as_bytes(), claim_hash.as_bytes());

        let uid_hex = unit_id.to_hex();
        let ch_hex = claim_hash.to_hex();

        writeln!(ub, "{uid_hex},{ch_hex}")?;
        writeln!(
            &mut *sb,
            "{uid_hex}\t{}\tgeo:claim?u={uid_hex}&c={}",
            code.as_str(),
            code.as_str()
        )?;
        if sb.len() >= SECRETS_BUF_CAP - 512 {
            secrets_f.write_all(&sb).context("write secrets.tsv")?;
            sb.fill(0);
            sb.clear();
        }
        lb.write_all(&leaf_hash)?;
    }

    // Explicitly flush & fsync all three streams — never swallow I/O or ENOSPC errors.
    let units_f = ub.into_inner().context("flush units.csv")?;
    units_f.sync_all().context("sync units.csv")?;

    if !sb.is_empty() {
        secrets_f.write_all(&sb).context("flush secrets.tsv")?;
        sb.fill(0);
        sb.clear();
    }
    secrets_f.sync_all().context("sync secrets.tsv")?;

    let leaves_f = lb.into_inner().context("flush leaves.bin")?;
    leaves_f.sync_all().context("sync leaves.bin")?;

    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use geocoin_parts_core::verify_claim_hash;
    use geocoin_parts_merkle::{Tree, verify_unit_proof};

    #[test]
    fn provision_generates_valid_merkle_and_refuses_overwrite() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let out = tmp.path().join("batch-test-01");
        let cfg = ProvisionConfig {
            units: 25,
            out_dir: out.clone(),
            label: "batch-test-01".into(),
            item: "Test Product 50ml".into(),
            issue_address: "Madrid, ES".into(),
            recipient_name: "Dist Madrid".into(),
            recipient_address: "Calle 1".into(),
            force: false,
        };
        let res = provision_batch(&cfg).expect("provision");
        assert_eq!(res.meta.units, 25);
        assert_eq!(res.meta.schema_version, 1);

        // Must refuse overwriting non-empty directory without --force
        assert!(provision_batch(&cfg).is_err());

        // Cross-check units.csv, secrets.tsv, and Merkle tree
        let units_txt = fs::read_to_string(&res.units_csv).expect("read units");
        let secrets_txt = fs::read_to_string(&res.secrets_tsv).expect("read secrets");
        let u_lines: Vec<&str> = units_txt.lines().skip(1).collect();
        let s_lines: Vec<&str> = secrets_txt.lines().collect();
        assert_eq!(u_lines.len(), 25);
        assert_eq!(s_lines.len(), 25);

        let mut leaves = Vec::with_capacity(25);
        let mut pairs = Vec::with_capacity(25);
        for (ul, sl) in u_lines.iter().zip(s_lines.iter()) {
            let (u_hex, ch_hex) = ul.split_once(',').expect("csv pair");
            let uid = Hash32::from_hex(u_hex).expect("uid");
            let ch = Hash32::from_hex(ch_hex).expect("ch");
            let cols: Vec<&str> = sl.split('\t').collect();
            assert_eq!(cols[0], u_hex);
            let canon = canonicalize_claim_code(cols[1]);
            assert!(verify_claim_hash(&uid, &canon, &ch));
            leaves.push(leaf(uid.as_bytes(), ch.as_bytes()));
            pairs.push((uid, ch));
        }
        let tree = Tree::new(leaves.clone()).expect("tree");
        assert_eq!(tree.root(), *res.meta.batch_root.as_bytes());

        let proof0 = tree.proof(&leaves[0]).expect("proof");
        assert!(verify_unit_proof(
            pairs[0].0.as_bytes(),
            pairs[0].1.as_bytes(),
            res.meta.batch_root.as_bytes(),
            &proof0
        ));
    }
}
