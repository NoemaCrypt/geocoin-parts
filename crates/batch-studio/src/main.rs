mod web;

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use geocoin_parts_batch_studio::{
    DeployConfig, deploy_public_batch, shred_batch_secrets, stage_public_upload,
};
use geocoin_parts_core::validate_batch_label;
use geocoin_parts_labelgen::{Brand, LabelgenConfig, generate_labels, validate_public_url};
use geocoin_parts_provisioning::{ProvisionConfig, provision_batch};

#[derive(Parser, Debug)]
#[command(
    name = "batch-studio",
    about = "GeoCoin Parts operator studio (CLI + local web UI): provision, print labels, stage/deploy hashes without secrets, shred secrets"
)]
struct Args {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Generate a new batch, stage hash-only files, and optionally render print labels
    Generate {
        #[arg(long)]
        label: String,
        #[arg(short = 'n', long, default_value_t = 100)]
        units: usize,
        #[arg(long, default_value = "provisioning-out")]
        work_dir: PathBuf,
        #[arg(long, default_value = "")]
        item: String,
        #[arg(long, default_value = "")]
        issue_address: String,
        #[arg(long, default_value = "")]
        recipient: String,
        #[arg(long, default_value = "")]
        recipient_address: String,
        #[arg(long, default_value = "geocoin")]
        brand: String,
        #[arg(long, default_value = "https://check.geocoin.network/u/{unit}")]
        public_url: String,
        #[arg(long, default_value_t = 0)]
        limit: usize,
        #[arg(long, default_value_t = false)]
        no_labels: bool,
        #[arg(long, default_value_t = false)]
        allow_http: bool,
        #[arg(long, default_value_t = false)]
        force: bool,
    },
    /// Render PDF/SVG labels for an existing batch directory
    Labels {
        #[arg(long)]
        batch_dir: PathBuf,
        #[arg(long)]
        out_dir: Option<PathBuf>,
        #[arg(long, default_value = "geocoin")]
        brand: String,
        #[arg(long, default_value = "https://check.geocoin.network/u/{unit}")]
        public_url: String,
        #[arg(long, default_value_t = 0)]
        limit: usize,
        #[arg(long, default_value_t = false)]
        allow_http: bool,
    },
    /// Stage ONLY batch.json and units.csv into <batch_dir>/server-upload/
    Stage {
        #[arg(long)]
        batch_dir: PathBuf,
    },
    /// Deploy ONLY hash files (batch.json + units.csv) via SSH public-key auth
    Deploy {
        #[arg(long)]
        batch_dir: PathBuf,
        #[arg(long)]
        host: String,
        #[arg(long, default_value = "/var/lib/geocoin-parts/batches")]
        remote_dir: String,
        #[arg(long)]
        ssh_key: Option<PathBuf>,
        #[arg(long)]
        known_hosts: Option<PathBuf>,
        #[arg(long)]
        restart_service: Option<String>,
        #[arg(long, default_value_t = false)]
        allow_overwrite_remote: bool,
    },
    /// Overwrite and delete all secret print files (secrets.tsv, labels.pdf, sheet-*.svg, preview.html, print-manifest.csv)
    Shred {
        #[arg(long)]
        batch_dir: PathBuf,
        #[arg(long)]
        labels_dir: Option<PathBuf>,
    },
    /// Launch local operator web UI (loopback-only by default: 127.0.0.1:8095)
    Serve {
        #[arg(long, default_value = "127.0.0.1:8095")]
        addr: SocketAddr,
        #[arg(long, default_value = "provisioning-out")]
        work_dir: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let args = Args::parse();
    match args.cmd {
        Cmd::Generate {
            label,
            units,
            work_dir,
            item,
            issue_address,
            recipient,
            recipient_address,
            brand,
            public_url,
            limit,
            no_labels,
            allow_http,
            force,
        } => {
            let valid_label = validate_batch_label(&label)?;
            // Pre-validate label options BEFORE provisioning secrets to disk so bad options
            // never leave orphaned secret batches behind.
            if !no_labels {
                Brand::by_name(&brand)?;
                validate_public_url(&public_url, allow_http)?;
            }
            let out_dir = work_dir.join(&valid_label);
            let pr = provision_batch(&ProvisionConfig {
                units,
                out_dir: out_dir.clone(),
                label: valid_label,
                item,
                issue_address,
                recipient_name: recipient,
                recipient_address,
                force,
            })?;
            let st = stage_public_upload(&pr.out_dir)?;
            println!(
                "Provisioned {} ({}) -> {} units\n  batch_root: {}\n  staged: {:?} in {}",
                pr.meta.label,
                pr.meta.batch_id,
                pr.meta.units,
                pr.meta.batch_root,
                st.files,
                st.stage_dir.display()
            );
            if !no_labels {
                let lr = generate_labels(&LabelgenConfig {
                    batch_dir: pr.out_dir.clone(),
                    out_dir: pr.out_dir.join("labels"),
                    limit: if limit == 0 { None } else { Some(limit) },
                    public_url_template: public_url,
                    brand,
                    allow_http,
                })?;
                println!(
                    "Rendered {} labels ({} A4 sheets): {}",
                    lr.labels_count,
                    lr.sheets_count,
                    lr.pdf_path.display(),
                );
            }
            println!(
                "  IMPORTANT: run `batch-studio shred --batch-dir {}` after printing!",
                pr.out_dir.display()
            );
        }
        Cmd::Labels {
            batch_dir,
            out_dir,
            brand,
            public_url,
            limit,
            allow_http,
        } => {
            let target = out_dir.unwrap_or_else(|| batch_dir.join("labels"));
            let lr = generate_labels(&LabelgenConfig {
                batch_dir,
                out_dir: target,
                limit: if limit == 0 { None } else { Some(limit) },
                public_url_template: public_url,
                brand,
                allow_http,
            })?;
            println!(
                "Rendered {} labels ({} sheets): {}",
                lr.labels_count,
                lr.sheets_count,
                lr.pdf_path.display()
            );
        }
        Cmd::Stage { batch_dir } => {
            let st = stage_public_upload(&batch_dir)?;
            println!("Staged {:?} in {}", st.files, st.stage_dir.display());
        }
        Cmd::Deploy {
            batch_dir,
            host,
            remote_dir,
            ssh_key,
            known_hosts,
            restart_service,
            allow_overwrite_remote,
        } => {
            let dr = deploy_public_batch(&DeployConfig {
                batch_dir,
                host,
                remote_dir,
                ssh_key,
                known_hosts,
                restart_service,
                allow_overwrite_remote,
            })?;
            println!(
                "Deployed {:?} -> {} (restarted={})",
                dr.uploaded_files, dr.remote_batch_path, dr.service_restarted
            );
        }
        Cmd::Shred {
            batch_dir,
            labels_dir,
        } => {
            let sr = shred_batch_secrets(&batch_dir, labels_dir.as_deref())?;
            println!(
                "Shredded {} secret files:\n  {}\nKept public hash files:\n  {}",
                sr.shredded_files.len(),
                sr.shredded_files.join("\n  "),
                sr.kept_public_files.join("\n  ")
            );
        }
        Cmd::Serve { addr, work_dir } => {
            web::run_web_ui(addr, work_dir).await?;
        }
    }
    Ok(())
}
