#!/usr/bin/env bash
# Демо тиражного профиля печати (Rust labelgen): этикетки для первых N единиц батча.
# Использование: bash scripts/demo-print.sh [batch_dir] [n] [brand]
set -euo pipefail
umask 077

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BATCH_IN="${1:-$ROOT/demo-out/cycle/batch-0001}"
N="${2:-24}"
BRAND="${3:-geocoin}"

[[ "$N" =~ ^[0-9]+$ ]] || { echo "N должно быть неотрицательным целым" >&2; exit 1; }
[[ -d "$BATCH_IN" ]] || { echo "каталог батча не найден: $BATCH_IN" >&2; exit 1; }
BATCH="$(cd -- "$BATCH_IN" && pwd -P)"
[[ -f "$BATCH/batch.json" && -f "$BATCH/secrets.tsv" ]] || {
  echo "в $BATCH должны существовать batch.json и secrets.tsv" >&2
  exit 1
}

NAME="$(basename -- "$BATCH")"
OUT="$ROOT/demo-out/labels-$NAME"

cd "$ROOT"
cargo build --release -p geocoin-parts-labelgen
"$ROOT/target/release/labelgen" \
  --batch "$BATCH" \
  --out "$OUT" \
  --limit "$N" \
  --brand "$BRAND"

echo
echo "Готово: $OUT/labels.pdf, $OUT/sheet-*.svg, $OUT/preview.html, $OUT/print-manifest.csv"
echo "ВАЖНО: уничтожьте ВСЕ тиражные секреты после печати: secrets.tsv, print-manifest.csv, labels.pdf, sheet-*.svg, preview.html"
echo "       (или запустите: target/release/batch-studio shred --batch-dir \"$BATCH\" --labels-dir \"$OUT\")"
