use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use geocoin_parts_provisioning::{ProvisionConfig, provision_batch};

#[derive(Parser, Debug)]
#[command(
    name = "provision",
    about = "Streaming batch generator for GeoCoin Parts"
)]
struct Args {
    /// Number of serialized units in the batch
    #[arg(short = 'n', long = "units", default_value_t = 1000)]
    units: usize,

    /// Output directory (must be empty unless --force is passed)
    #[arg(long = "out", default_value = "provisioning-out/batch")]
    out: PathBuf,

    /// Batch label (^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$)
    #[arg(long = "label", default_value = "batch-0001")]
    label: String,

    /// Product / item name printed on labels
    #[arg(long = "item", default_value = "")]
    item: String,

    /// Issue address (factory / print house)
    #[arg(long = "issue-address", default_value = "")]
    issue_address: String,

    /// Recipient organization name
    #[arg(long = "recipient", default_value = "")]
    recipient: String,

    /// Recipient address
    #[arg(long = "recipient-address", default_value = "")]
    recipient_address: String,

    /// Allow overwriting an existing non-empty output directory
    #[arg(long = "force", default_value_t = false)]
    force: bool,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let res = provision_batch(&ProvisionConfig {
        units: args.units,
        out_dir: args.out,
        label: args.label,
        item: args.item,
        issue_address: args.issue_address,
        recipient_name: args.recipient,
        recipient_address: args.recipient_address,
        force: args.force,
    })?;

    println!(
        "batch {} ({}): {} units\n  batch_root: {}\n  units.csv:  {}\n  secrets:    {} (DESTROY after printing!)",
        res.meta.label,
        res.meta.batch_id,
        res.meta.units,
        res.meta.batch_root,
        res.units_csv.display(),
        res.secrets_tsv.display()
    );
    Ok(())
}
