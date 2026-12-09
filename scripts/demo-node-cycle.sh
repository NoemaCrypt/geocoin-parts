#!/usr/bin/env bash
# Демо полного цикла Фазы 0 НА РЕАЛЬНОЙ ИЗОЛИРОВАННОЙ НОДЕ degree-load:
#   батч N единиц (Rust provision) → учётный сайдчейн в L1 (genesis, LOCK_DEPOSIT,
#   REGISTER_ACCOUNTING) → batch_root закреплён чекпоинтом →
#   скан (Минск) → гео-аномалия (Алматы, 2 ч) → погашение →
#   погашение якорится очередным чекпоинтом в L1.
#
# Требует: scripts/bootstrap-node.sh (нода, ключ, miner, falcon-signer).
set -euo pipefail
umask 077

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
N="${1:-1000}"
[[ "$N" =~ ^[0-9]+$ && "$N" -ge 3 ]] || { echo "N должно быть целым >= 3" >&2; exit 1; }

API="http://127.0.0.1:8087"
SIGNER="$ROOT/target/release/falcon-signer"
OUT="$ROOT/demo-out/node-cycle"
TMPDIR_RUN="$(mktemp -d)"
BACK_PID=""

cleanup() {
  if [[ -n "$BACK_PID" ]] && kill -0 "$BACK_PID" 2>/dev/null; then
    kill "$BACK_PID" 2>/dev/null || true
    wait "$BACK_PID" 2>/dev/null || true
  fi
  rm -rf "$TMPDIR_RUN"
}
trap cleanup EXIT

OPS_BIN="$ROOT/target/release/parts-ops"
jget() { "$OPS_BIN" json-get "$1"; }

cd "$ROOT"
mkdir -p -m 700 "$OUT"

# Нода/кошелёк/ключ/signer — идемпотентный bootstrap (полный вывод при ошибке)
bash "$ROOT/scripts/bootstrap-node.sh"
[[ -x "$SIGNER" ]] || { echo "falcon-signer не собран" >&2; exit 1; }
[[ -f "$ROOT/data/node-key" ]] || { echo "нет data/node-key" >&2; exit 1; }
[[ -f "$ROOT/data/rpc-admin-pass" ]] || { echo "нет data/rpc-admin-pass" >&2; exit 1; }

echo "== Сборка Rust-бинарников (provision, backend, falcon-signer, parts-ops) =="
cargo build --release -p geocoin-parts-provisioning -p geocoin-parts-backend -p geocoin-falcon-signer -p geocoin-parts-ops
PROVISION_BIN="$ROOT/target/release/provision"
BACKEND_BIN="$ROOT/target/release/backend"

# 1. Тестовый батч (если нет batch.json или secrets.tsv)
BATCH_DIR="$OUT/batch-0001"
if [[ ! -f "$BATCH_DIR/batch.json" || ! -f "$BATCH_DIR/secrets.tsv" ]]; then
  echo "== Генерация тестового батча ($N единиц) =="
  "$PROVISION_BIN" --units "$N" --out "$BATCH_DIR" --label "PORSCHE-977-PILOT" --force
fi

# 2. Временный admin-токен (передаётся через 0600 curl-конфиг, не в argv)
ADMIN_TOKEN="$("$OPS_BIN" token --bytes 24)"
printf '%s\n' "$ADMIN_TOKEN" > "$TMPDIR_RUN/admin-token"
printf 'header = "Authorization: Bearer %s"\n' "$ADMIN_TOKEN" > "$TMPDIR_RUN/admin-auth.cfg"
chmod 600 "$TMPDIR_RUN/admin-token" "$TMPDIR_RUN/admin-auth.cfg"

# Сохраняем backend.sqlite между запусками, чтобы переиспользовать anchor_state (залог 8 GC),
# и очищаем прошлые демо-сканы/погашения/custody, чтобы повторный прогон был идемпотентным.
DB_PATH="$OUT/backend.sqlite"
"$OPS_BIN" db-reset-demo --db "$DB_PATH"

echo "== Запуск backend (Rust + SQLite WAL, demo-scan) с якорением в L1 =="
"$BACKEND_BIN" \
  --anchor \
  --demo-scan \
  --batches "$OUT" \
  --db "$DB_PATH" \
  --admin-token-file "$TMPDIR_RUN/admin-token" \
  --rpc-pass-file "$ROOT/data/rpc-admin-pass" \
  --node-key-file "$ROOT/data/node-key" \
  --signer "$SIGNER" \
  --addr 127.0.0.1:8087 >"$OUT/backend.log" 2>&1 &
BACK_PID=$!

ready=0
for _ in $(seq 1 60); do
  kill -0 "$BACK_PID" 2>/dev/null || { echo "backend завершился раньше старта (см. $OUT/backend.log)" >&2; exit 1; }
  if curl -sf "$API/healthz" >/dev/null 2>&1; then
    ready=1
    break
  fi
  sleep 0.5
done
[[ "$ready" -eq 1 ]] || { echo "backend не стартовал (см. $OUT/backend.log)" >&2; exit 1; }
grep -E "genesis|LOCK|REGISTER|checkpoint|batch_root" "$OUT/backend.log" | head -6 || true

# 3. Первые две тестовые единицы headerless secrets.tsv
UNIT="$(sed -n '1p' "$BATCH_DIR/secrets.tsv" | cut -f1)"
CODE="$(sed -n '1p' "$BATCH_DIR/secrets.tsv" | cut -f2)"
UNIT2="$(sed -n '2p' "$BATCH_DIR/secrets.tsv" | cut -f1)"

echo
echo "== Тестовые единицы =="
echo "  unit_id:  $UNIT"
echo "  unit_id2: $UNIT2 (сценарий custody)"

PREV_STATUS="$("$OPS_BIN" db-anchor-status --db "$DB_PATH" --field status 2>/dev/null || echo "0:0:0")"
IFS=':' read -r _ PREV_HEIGHT _ <<< "$PREV_STATUS"
PREV_HEIGHT="${PREV_HEIGHT:-0}"

echo
echo "== Шаг 0: custody: Завод (Вайссах) → Официальный дилер Минск (геозона 300 км, BY) =="
curl -sf "$API/api/custody/transfer" \
  -H 'Content-Type: application/json' \
  --config "$TMPDIR_RUN/admin-auth.cfg" \
  -d '{"label":"PORSCHE-977-PILOT","from":"factory-weissach","zone":{"dealer_id":"dealer-minsk-01","country":"BY","name":{"ru":"Официальный дилер Минск","en":"Official Minsk Dealer","de":"Offizieller Händler Minsk","es":"Concesionario oficial de Minsk","zh":"明斯克官方经销商"},"lat":53.9,"lon":27.56,"radius_km":300}}' \
  | jget 'holder'

echo
echo "== Шаг 1: скан в Минске (у дилера, внутри геозоны) =="
curl -sf "$API/api/scan" -H 'Content-Type: application/json' \
  -d "{\"unit_id\":\"$UNIT\",\"lat\":53.9,\"lon\":27.56,\"ts\":$(( $(date +%s) - 7200 ))}" | jget 'message'

echo
echo "== Шаг 1b: скан в Борисове (~105 км, внутри зоны 300 км) — без ложного срабатывания =="
curl -sf "$API/api/scan" -H 'Content-Type: application/json' \
  -d "{\"unit_id\":\"$UNIT\",\"lat\":53.05,\"lon\":28.37,\"ts\":$(( $(date +%s) - 3600 ))}" | jget 'message'

echo
echo "== Шаг 2: клонированная этикетка в Алматы через 2 ч (вне зоны + гео-скор → красный) =="
curl -sf "$API/api/scan" -H 'Content-Type: application/json' \
  -d "{\"unit_id\":\"$UNIT\",\"lat\":43.24,\"lon\":76.92}" > "$TMPDIR_RUN/geo.json"
jget 'message' < "$TMPDIR_RUN/geo.json"
echo "  risk_score: $(jget 'risk_score' < "$TMPDIR_RUN/geo.json"), flags: $(jget 'flags' < "$TMPDIR_RUN/geo.json")"

echo
echo "== Шаг 2b: одиночный скан в Алматы другой единицы — только custody-mismatch (жёлтый) =="
curl -sf "$API/api/scan" -H 'Content-Type: application/json' \
  -d "{\"unit_id\":\"$UNIT2\",\"lat\":43.24,\"lon\":76.92}" > "$TMPDIR_RUN/yellow.json"
jget 'message' < "$TMPDIR_RUN/yellow.json"
echo "  risk_score: $(jget 'risk_score' < "$TMPDIR_RUN/yellow.json"), flags: $(jget 'flags' < "$TMPDIR_RUN/yellow.json")"

echo
echo "== Шаг 3: погашение мастером =="
curl -sf "$API/api/redeem" -H 'Content-Type: application/json' \
  --data-binary @- <<<"{\"unit_id\":\"$UNIT\",\"claim_code\":\"$CODE\"}" | jget 'message'

echo
echo "== Шаг 4: клоны видят красный экран (HTTP 409) =="
HTTP_CODE="$(curl -s -o "$TMPDIR_RUN/clone.json" -w '%{http_code}' "$API/api/redeem" \
  -H 'Content-Type: application/json' \
  --data-binary @- <<<"{\"unit_id\":\"$UNIT\",\"claim_code\":\"$CODE\"}")"
echo "  HTTP $HTTP_CODE"
[[ "$HTTP_CODE" == "409" ]] || { echo "ожидался HTTP 409, получен $HTTP_CODE" >&2; exit 1; }
jget 'message' < "$TMPDIR_RUN/clone.json"
curl -sf "$API/api/unit/$UNIT" | jget 'message'

echo
echo "== Шаг 5: ожидание чекпоинта custody + погашения в L1 =="
ANCHORED=0
PENDING=""
for _ in $(seq 1 90); do
  kill -0 "$BACK_PID" 2>/dev/null || { echo "backend завершился во время ожидания чекпоинта (см. $OUT/backend.log)" >&2; exit 1; }
  PENDING="$("$OPS_BIN" db-anchor-status --db "$DB_PATH" --field status 2>/dev/null || echo "0:0:1")"
  IFS=':' read -r CUR_REG CUR_HEIGHT CUR_PEND <<< "$PENDING"
  if [[ "$CUR_REG" == "1" && "$CUR_PEND" == "0" && "$CUR_HEIGHT" =~ ^[0-9]+$ ]] \
    && (( CUR_HEIGHT > PREV_HEIGHT && CUR_HEIGHT >= 2 )); then
    ANCHORED=1
    break
  fi
  sleep 1
done
[[ "$ANCHORED" -eq 1 ]] || { echo "таймаут ожидания L1-чекпоинта (anchor_state=$PENDING, prev_height=$PREV_HEIGHT; см. $OUT/backend.log)" >&2; exit 1; }
grep -E "L1 checkpoint" "$OUT/backend.log" | tail -3 || true

SCID="$("$OPS_BIN" db-anchor-status --db "$DB_PATH" --field genesis)"

RPC_PASS="$(tr -d '\r\n' < "$ROOT/data/rpc-admin-pass")"
RPC_PASS_ESC="${RPC_PASS//\\/\\\\}"
RPC_PASS_ESC="${RPC_PASS_ESC//\"/\\\"}"
SC_REQ="$("$OPS_BIN" rpc-req getsidechaingenesis --param "$SCID")"
curl -sfS --config <(printf 'user = "admin:%s"\n' "$RPC_PASS_ESC") \
  -H 'Content-Type: application/json' \
  --data-binary @- \
  http://127.0.0.1:23033/ <<<"$SC_REQ" \
  > "$TMPDIR_RUN/sc.json"
SC_KIND="$("$OPS_BIN" json-get result.sidechain_kind --file "$TMPDIR_RUN/sc.json")"
SC_STATUS="$("$OPS_BIN" json-get result.status --file "$TMPDIR_RUN/sc.json")"
SC_NS="$("$OPS_BIN" json-get result.namespace --file "$TMPDIR_RUN/sc.json")"
SC_SCHEMA="$("$OPS_BIN" json-get result.schema_hash --file "$TMPDIR_RUN/sc.json")"
echo "  sidechain: $SC_KIND $SC_STATUS namespace: $SC_NS"
echo "  schema_hash: ${SC_SCHEMA:0:16}..."
echo "  anchor_state: $("$OPS_BIN" db-anchor-status --db "$DB_PATH" --field json)"

echo
echo "Демо завершено (логи: $OUT/backend.log)."
