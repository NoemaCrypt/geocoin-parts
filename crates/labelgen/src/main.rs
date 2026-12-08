use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use geocoin_parts_labelgen::sheet::{COLS, LABEL_H, LABEL_W, ROWS};
use geocoin_parts_labelgen::{LabelgenConfig, generate_labels};

#[derive(Parser, Debug)]
#[command(
    name = "labelgen",
    about = "Vector PDF/SVG label sheet generator for GeoCoin Parts"
)]
struct Args {
    /// Batch directory containing batch.json and secrets.tsv
    #[arg(long = "batch", default_value = "provisioning-out/batch")]
    batch: PathBuf,

    /// Output directory for labels.pdf, sheet-*.svg, preview.html, print-manifest.csv
    #[arg(long = "out", default_value = "provisioning-out/labels")]
    out: PathBuf,

    /// Optional maximum number of labels to print (0 = all)
    #[arg(long = "limit", default_value_t = 0)]
    limit: usize,

    /// Public verification URL template containing {unit}
    #[arg(
        long = "public-url",
        default_value = "https://check.geocoin.network/u/{unit}"
    )]
    public_url: String,

    /// Brand profile: geocoin | cantabria
    #[arg(long = "brand", default_value = "geocoin")]
    brand: String,

    /// Allow http:// URLs in --public-url (dev/local demos only)
    #[arg(long = "allow-http", default_value_t = false)]
    allow_http: bool,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let res = generate_labels(&LabelgenConfig {
        batch_dir: args.batch,
        out_dir: args.out,
        limit: if args.limit == 0 {
            None
        } else {
            Some(args.limit)
        },
        public_url_template: args.public_url,
        brand: args.brand,
        allow_http: args.allow_http,
    })?;

    println!(
        "labels: {} pcs -> {} A4 sheets ({COLS}x{ROWS}, {LABEL_W}x{LABEL_H} mm)\n  {}\n  {}\n  {}\n  IMPORTANT: DESTROY secrets.tsv, print-manifest.csv, labels.pdf, sheet-*.svg, and preview.html after printing!",
        res.labels_count,
        res.sheets_count,
        res.pdf_path.display(),
        res.preview_path.display(),
        res.manifest_path.display()
    );
    Ok(())
}
