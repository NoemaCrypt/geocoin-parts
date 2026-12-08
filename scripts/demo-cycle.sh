#!/usr/bin/env bash
# Демо полного цикла (без L1-ноды): provision -> backend (SQLite WAL) ->
# скан (Минск) -> гео-аномалия (Алматы, 2 ч) -> погашение -> клон 409 -> Merkle-пруф.
# Использование: bash scripts/demo-cycle.sh [100]
set -euo pipefail
umask 077

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
N="${1:-100}"
[[ "$N" =~ ^[0-9]+$ && "$N" -ge 3 ]] || { echo "N должно быть целым >= 3" >&2; exit 1; }

API="http://127.0.0.1:8087"
OUT="$ROOT/demo-out/cycle"
TMP_DIR="$(mktemp -d)"
BACK_PID=""
cleanup() {
  if [[ -n "$BACK_PID" ]] && kill -0 "$BACK_PID" 2>/dev/null; then
    kill "$BACK_PID" 2>/dev/null || true
    wait "$BACK_PID" 2>/dev/null || true
  fi
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

cd "$ROOT"
echo "== Сборка Rust workspace (provision, backend, parts-ops) =="
cargo build --release -p geocoin-parts-provisioning -p geocoin-parts-backend -p geocoin-parts-ops
OPS_BIN="$ROOT/target/release/parts-ops"

rm -rf "$OUT"
mkdir -p -m 700 "$OUT"
BATCH_DIR="$OUT/batch-0001"

echo "== Генерация тестового батча ($N единиц) =="
"$ROOT/target/release/provision" -n "$N" --out "$BATCH_DIR" --label "PILOT-DEMO-0001" --item "Demo Serialized Part"

echo "== Запуск verification backend (SQLite WAL, demo-scan) =="
"$ROOT/target/release/backend" \
  --batches "$OUT" \
  --db "$OUT/backend.sqlite" \
  --addr 127.0.0.1:8087 \
  --demo-scan \
  --allow-insecure-dev-admin \
  >"$OUT/backend.log" 2>&1 &
BACK_PID=$!

ready=0
for _ in $(seq 1 40); do
  kill -0 "$BACK_PID" 2>/dev/null || { echo "backend завершился раньше старта, см. $OUT/backend.log" >&2; exit 1; }
  if curl -sf "$API/healthz" >/dev/null 2>&1; then ready=1; break; fi
  sleep 0.2
done
[[ "$ready" -eq 1 ]] || { echo "backend не запустился, см. $OUT/backend.log" >&2; exit 1; }

UNIT="$(sed -n '1p' "$BATCH_DIR/secrets.tsv" | cut -f1)"
CODE="$(sed -n '1p' "$BATCH_DIR/secrets.tsv" | cut -f2)"
jget() { "$OPS_BIN" json-get "$1" --default ""; }

echo "== Тестовая единица: $UNIT =="
TS_PAST=$(( $(date +%s) - 7200 ))

echo "== Шаг 1: скан в Минске =="
curl -sf "$API/api/scan" -H 'Content-Type: application/json' \
  -d "{\"unit_id\":\"$UNIT\",\"lat\":53.9,\"lon\":27.56,\"ts\":$TS_PAST}" | jget message

echo "== Шаг 2: клон в Алматы через 2 ч =="
curl -sf "$API/api/scan" -H 'Content-Type: application/json' \
  -d "{\"unit_id\":\"$UNIT\",\"lat\":43.24,\"lon\":76.92}" > "$TMP_DIR/geo.json"
echo "  message:    $(jget message < "$TMP_DIR/geo.json")"
echo "  risk_score: $(jget risk_score < "$TMP_DIR/geo.json"), flags: $(jget flags < "$TMP_DIR/geo.json")"

echo "== Шаг 2b: публичная проверка GET /api/unit/$UNIT до покупки =="
curl -sf "$API/api/unit/$UNIT" | jget message

echo "== Шаг 3: погашение подлинным владельцем =="
curl -sf "$API/api/redeem" -H 'Content-Type: application/json' \
  --data-binary @- <<<"{\"unit_id\":\"$UNIT\",\"claim_code\":\"$CODE\"}" | jget message

echo "== Шаг 4: повторное погашение клона -> HTTP 409 =="
HTTP_CODE="$(curl -s -o "$TMP_DIR/clone.json" -w '%{http_code}' "$API/api/redeem" \
  -H 'Content-Type: application/json' \
  --data-binary @- <<<"{\"unit_id\":\"$UNIT\",\"claim_code\":\"$CODE\"}")"
echo "  HTTP $HTTP_CODE: $(jget message < "$TMP_DIR/clone.json")"
[[ "$HTTP_CODE" == "409" ]] || { echo "ожидался HTTP 409, получен $HTTP_CODE" >&2; exit 1; }

echo "== Шаг 4b: статус GET /api/unit/$UNIT после погашения =="
curl -sf "$API/api/unit/$UNIT" | jget message

echo "== Шаг 5: Merkle-пруф против batch_root =="
curl -sf "$API/api/unit/$UNIT/proof" > "$TMP_DIR/proof.json"
echo "  batch_root: $("$OPS_BIN" json-get batch_root --file "$TMP_DIR/proof.json")"
echo "  proof len: $("$OPS_BIN" json-get proof --len --file "$TMP_DIR/proof.json")"
