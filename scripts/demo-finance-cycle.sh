#!/usr/bin/env bash
# Демо финансового контура GeoCoin Parts (Rust + SQLite WAL):
#   реальный батч → учётный контур → три договора:
#   эскроу DvP, рассрочка с траншами по выбытию, ретро-бонусы по геозонам →
#   блокировка депозита → приёмка партии (custody) → авто-выплата эскроу →
#   продажи упаковок (погашения через /api/redeem) → пороги траншей →
#   серый экспорт (MA) блокирует бонусы и не засчитывается в ES-рассрочку →
#   выплата транша + выплата бонусов + settlement-отчёты + чекпоинт журнала.
#
# Использование:
#   bash scripts/demo-finance-cycle.sh                # прогон + чистый останов
#   bash scripts/demo-finance-cycle.sh --keep-running # оставить панели 127.0.0.1:{8087,8091}
set -euo pipefail
umask 077

KEEP_RUNNING=0
case "${1:-}" in
  "") ;;
  --keep-running) KEEP_RUNNING=1 ;;
  *)
    echo "Неизвестный аргумент: $1 (поддерживается только --keep-running)" >&2
    exit 2
    ;;
esac

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
API="http://127.0.0.1:8087"
FIN="http://127.0.0.1:8091"
OUT="$ROOT/demo-out/finance"
TMPDIR_RUN="$(mktemp -d)"
BACK_PID=""
FIN_PID=""

mkdir -p -m 700 "$OUT"

stop_pid_if_matches() {
  local pid_file="$1" expected="$2"
  [[ -f "$pid_file" ]] || return 0
  local pid
  pid="$(cat "$pid_file" 2>/dev/null || true)"
  rm -f "$pid_file"
  [[ "$pid" =~ ^[0-9]+$ ]] || return 0
  if [[ -r "/proc/$pid/cmdline" ]] && tr '\0' ' ' < "/proc/$pid/cmdline" | grep -Fq -- "$expected"; then
    kill "$pid" 2>/dev/null || true
    for _ in $(seq 1 20); do
      kill -0 "$pid" 2>/dev/null || return 0
      sleep 0.1
    done
    if kill -0 "$pid" 2>/dev/null; then
      kill -9 "$pid" 2>/dev/null || true
      for _ in $(seq 1 10); do
        kill -0 "$pid" 2>/dev/null || break
        sleep 0.1
      done
    fi
  fi
}

DEMO_OK=0
cleanup() {
  if [[ "$KEEP_RUNNING" -eq 0 || "$DEMO_OK" -eq 0 ]]; then
    for p in "$FIN_PID" "$BACK_PID"; do
      if [[ -n "$p" ]] && kill -0 "$p" 2>/dev/null; then
        kill "$p" 2>/dev/null || true
        wait "$p" 2>/dev/null || true
      fi
    done
    rm -f "$OUT/backend.pid" "$OUT/finance.pid" "$OUT/backend-token"
  fi
  rm -rf "$TMPDIR_RUN"
}
trap cleanup EXIT

log() { printf '\n\033[1;33m== %s ==\033[0m\n' "$*"; }

OPS_BIN="$ROOT/target/release/parts-ops"
jget() { "$OPS_BIN" json-get "$1"; }

wait_contract_field() {
  local cid="$1" expr="$2" expected="$3"
  for _ in $(seq 1 30); do
    local val
    val="$(curl -sf "$FIN/api/finance/contract/$cid" "${FIN_CURL_AUTH[@]}" | jget "$expr" 2>/dev/null || true)"
    if [[ "$val" == "$expected" ]]; then
      return 0
    fi
    sleep 0.25
  done
  echo "таймаут ожидания $cid.$expr == $expected (последнее значение: ${val:-<empty>})" >&2
  return 1
}

cd "$ROOT"

# 0. Останов прошлых демо-процессов (с проверкой /proc/$pid/cmdline) и чистка состояния
stop_pid_if_matches "$OUT/backend.pid" "target/release/backend"
stop_pid_if_matches "$OUT/finance.pid" "target/release/finance"
rm -rf "$OUT/finance-data" "$OUT/backend.sqlite" "$OUT/backend.sqlite-wal" "$OUT/backend.sqlite-shm" "$OUT/batch-0001"
mkdir -p -m 700 "$OUT/finance-data"

# 1. Сборка Rust-бинарников
log "Сборка Rust-бинарников (provision, backend, finance, parts-ops)"
cargo build --release -p geocoin-parts-provisioning -p geocoin-parts-backend -p geocoin-parts-finance -p geocoin-parts-ops
PROVISION_BIN="$ROOT/target/release/provision"
BACKEND_BIN="$ROOT/target/release/backend"
FINANCE_BIN="$ROOT/target/release/finance"

# 2. Батч фармацевтической партии (200 упаковок)
BATCH_DIR="$OUT/batch-0001"
log "Генерация партии (provision, 200 упаковок)"
"$PROVISION_BIN" --units 200 --out "$BATCH_DIR" \
  --label "HELIOCARE-360-LOTE-2026-12" \
  --item "HELIOCARE 360 FLUID CREAM SPF50" \
  --issue-address "CANTABRIA LABS SL, Cantabria" \
  --recipient "Distribuidor oficial, Madrid"

BATCH_ID="$("$OPS_BIN" json-get batch_id --file "$BATCH_DIR/batch.json")"
log "Партия: batch_id=$BATCH_ID"

# 3. Временные токены (Bearer-заголовки передаются через 0600 curl-конфиги, не через argv)
BACKEND_TOKEN="$("$OPS_BIN" token --bytes 24)"
FINANCE_TOKEN="$("$OPS_BIN" token --bytes 24)"
BACKEND_TOK_FILE="$OUT/backend-token"
FINANCE_TOK_FILE="$TMPDIR_RUN/finance-token"
BACK_CURL_CFG="$TMPDIR_RUN/back-auth.cfg"
FIN_CURL_CFG="$TMPDIR_RUN/fin-auth.cfg"

printf '%s\n' "$BACKEND_TOKEN" > "$BACKEND_TOK_FILE"
printf '%s\n' "$FINANCE_TOKEN" > "$FINANCE_TOK_FILE"
printf 'header = "Authorization: Bearer %s"\n' "$BACKEND_TOKEN" > "$BACK_CURL_CFG"
printf 'header = "Authorization: Bearer %s"\n' "$FINANCE_TOKEN" > "$FIN_CURL_CFG"
chmod 600 "$BACKEND_TOK_FILE" "$FINANCE_TOK_FILE" "$BACK_CURL_CFG" "$FIN_CURL_CFG"

BACK_CURL_AUTH=(--config "$BACK_CURL_CFG")
FIN_AUTH_ARGS=(--admin-token-file "$FINANCE_TOK_FILE")
FIN_CURL_AUTH=(--config "$FIN_CURL_CFG")
if [[ "$KEEP_RUNNING" -eq 1 ]]; then
  FIN_AUTH_ARGS=(--allow-insecure-dev)
  FIN_CURL_AUTH=()
fi

# 4. Запуск учётного и финансового контуров строго на 127.0.0.1
log "Запуск backend (127.0.0.1:8087) и finance (127.0.0.1:8091)"
"$BACKEND_BIN" \
  --batches "$OUT" \
  --db "$OUT/backend.sqlite" \
  --admin-token-file "$BACKEND_TOK_FILE" \
  --redeem-limit-ip 500 \
  --brand cantabria \
  --addr 127.0.0.1:8087 > "$OUT/backend.log" 2>&1 &
BACK_PID=$!
echo "$BACK_PID" > "$OUT/backend.pid"

"$FINANCE_BIN" \
  --backend "$API" \
  --backend-token-file "$BACKEND_TOK_FILE" \
  --data "$OUT/finance-data" \
  --addr 127.0.0.1:8091 \
  --poll 1 \
  "${FIN_AUTH_ARGS[@]}" > "$OUT/finance.log" 2>&1 &
FIN_PID=$!
echo "$FIN_PID" > "$OUT/finance.pid"

for _ in $(seq 1 40); do
  kill -0 "$BACK_PID" 2>/dev/null || { echo "backend упал при старте (см. $OUT/backend.log)" >&2; exit 1; }
  curl -sf "$API/healthz" >/dev/null 2>&1 && break
  sleep 0.25
done
curl -sf "$API/healthz" >/dev/null || { echo "backend не стартовал (см. $OUT/backend.log)" >&2; exit 1; }

for _ in $(seq 1 40); do
  kill -0 "$FIN_PID" 2>/dev/null || { echo "finance упал при старте (см. $OUT/finance.log)" >&2; exit 1; }
  curl -sf "$FIN/healthz" >/dev/null 2>&1 && break
  sleep 0.25
done
curl -sf "$FIN/healthz" >/dev/null || { echo "finance не стартовал (см. $OUT/finance.log)" >&2; exit 1; }

# 5. Три договора финансового контура
log "Сценарий А: эскроу DvP (сумма контракта 48 000,00 EUR)"
ESC="$(curl -sf -X POST "$FIN/api/finance/escrow" \
  "${FIN_CURL_AUTH[@]}" \
  -H 'Content-Type: application/json' \
  -d '{
    "batch_id": "'"$BATCH_ID"'", "sum_major": "48000.00", "currency": "EUR",
    "manufacturer": "Cantabria Labs SL", "distributor": "Distribuidor oficial, Madrid",
    "zone": {"dealer_id": "dist-madrid", "name": "Madrid", "country": "ES"},
    "auto_release": true}' | jget 'contract.id')"
echo "  эскроу: $ESC (статус draft)"

log "Сценарий Б: рассрочка 90 дней, транши 25%→30% / 50%→30% / 75%→40% (ES)"
INS="$(curl -sf -X POST "$FIN/api/finance/installment" \
  "${FIN_CURL_AUTH[@]}" \
  -H 'Content-Type: application/json' \
  -d '{
    "batch_id": "'"$BATCH_ID"'", "sum_major": "24000.00", "currency": "EUR", "term_days": 90,
    "manufacturer": "Cantabria Labs SL", "distributor": "Distribuidor oficial, Madrid",
    "zone": {"dealer_id": "dist-madrid", "name": "Madrid", "country": "ES"},
    "tranches": [{"redeem_pct": 25, "pay_pct": 30}, {"redeem_pct": 50, "pay_pct": 30}, {"redeem_pct": 75, "pay_pct": 40}]}' \
  | jget 'contract.id')"
echo "  рассрочка: $INS"

log "Сценарий В: ретро-бонусы сети «Farmacias de Madrid» (пул 2 400,00 EUR, только ES)"
BON="$(curl -sf -X POST "$FIN/api/finance/bonus" \
  "${FIN_CURL_AUTH[@]}" \
  -H 'Content-Type: application/json' \
  -d '{
    "batch_id": "'"$BATCH_ID"'", "pool_major": "2400.00", "currency": "EUR",
    "chain_id": "farmacias-madrid", "chain_name": "Farmacias de Madrid",
    "allowed_countries": ["ES"], "manufacturer": "Cantabria Labs SL"}' \
  | jget 'contract.id')"
echo "  бонусы: $BON (пул/упаковку: 2 400/200 = 12,00 EUR)"

# 6. Депозит дистрибьютора → отгрузка → приёмка в геозоне → авто-выплата
log "Эскроу: блокируем депозит дистрибьютора (draft → locked)"
ESC_STATUS="$(curl -sf -X POST "$FIN/api/finance/escrow/$ESC/lock" \
  "${FIN_CURL_AUTH[@]}" -H 'Content-Type: application/json' -d '{}' | jget 'contract.status')"
echo "  статус после lock: $ESC_STATUS"

log "Отгрузка: custody-перевод партии дистрибьютору (приёмка на складе Мадрид, ES)"
curl -sf -X POST "$API/api/custody/transfer" \
  -H 'Content-Type: application/json' \
  "${BACK_CURL_AUTH[@]}" \
  -d '{
    "batch_id": "'"$BATCH_ID"'",
    "zone": {"dealer_id": "dist-madrid", "name": "Madrid", "country": "ES", "lat": 40.4168, "lon": -3.7038, "radius_km": 600}}' \
  | jget 'ok' >/dev/null

wait_contract_field "$ESC" "contract.status" "released"
curl -sf "$FIN/api/finance/contract/$ESC" "${FIN_CURL_AUTH[@]}" > "$TMPDIR_RUN/esc.json"
ESC_ST="$("$OPS_BIN" json-get contract.status --file "$TMPDIR_RUN/esc.json")"
ESC_REL_AT="$("$OPS_BIN" json-get contract.released_at --default 0 --file "$TMPDIR_RUN/esc.json")"
ESC_REL_OK="False"
(( ESC_REL_AT > 0 )) && ESC_REL_OK="True"
echo "  статус эскроу: $ESC_ST · выплата: $ESC_REL_OK"
[[ "$ESC_ST" == "released" && "$ESC_REL_OK" == "True" ]] || { echo "expected released escrow, got $ESC_ST ($ESC_REL_AT)" >&2; exit 1; }

# 7. Продажи: погашения упаковок через веб-чекер API (claim-коды из secrets.tsv)
redeem_slice() {
  local start_idx="$1" count="$2"
  "$OPS_BIN" redeem-slice --url "$API" --secrets "$BATCH_DIR/secrets.tsv" --start "$start_idx" --count "$count"
}

log "Продажи: 50 упаковок погашены в Мадриде (ES, разрешённая зона)"
redeem_slice 0 50
wait_contract_field "$INS" "contract.tranches.0.status" "payable"
wait_contract_field "$BON" "contract.accrued_money" "60000"
curl -sf "$FIN/api/finance/contract/$INS" "${FIN_CURL_AUTH[@]}" > "$TMPDIR_RUN/ins1.json"
INS_RED="$("$OPS_BIN" json-get contract.units_redeemed --file "$TMPDIR_RUN/ins1.json")"
INS_TOT="$("$OPS_BIN" json-get contract.units_total --file "$TMPDIR_RUN/ins1.json")"
INS_T0_ST="$("$OPS_BIN" json-get contract.tranches.0.status --file "$TMPDIR_RUN/ins1.json")"
INS_PCT=$(( 100 * INS_RED / INS_TOT ))
echo "  рассрочка: доля ES-выбытия ${INS_PCT}%, транш 1: $INS_T0_ST"
[[ "$INS_T0_ST" == "payable" ]] || { echo "expected tranche 0 payable, got $INS_T0_ST" >&2; exit 1; }

curl -sf "$FIN/api/finance/contract/$BON" "${FIN_CURL_AUTH[@]}" > "$TMPDIR_RUN/bon1.json"
BON_ACC="$("$OPS_BIN" json-get contract.accrued_money --default 0 --file "$TMPDIR_RUN/bon1.json")"
echo "  бонусы: начислено $(( BON_ACC / 100 )) EUR"
[[ "$BON_ACC" == "60000" ]] || { echo "expected 60000 cents, got $BON_ACC" >&2; exit 1; }

log "Выплата транша 1 рассрочки (settlement-отчёт)"
curl -sf -X POST "$FIN/api/finance/installment/$INS/pay" \
  "${FIN_CURL_AUTH[@]}" -H 'Content-Type: application/json' -d '{"tranche": 0}' > "$TMPDIR_RUN/pay1.json"
PAY1_SEQ="$("$OPS_BIN" json-get entry.seq --file "$TMPDIR_RUN/pay1.json")"
PAY1_KIND="$("$OPS_BIN" json-get entry.kind --file "$TMPDIR_RUN/pay1.json")"
PAY1_AMT="$("$OPS_BIN" json-get entry.amount --file "$TMPDIR_RUN/pay1.json")"
echo "  проводка seq $PAY1_SEQ: $PAY1_KIND $(( PAY1_AMT / 100 )) EUR"

log "Серый экспорт: следующие 20 упаковок уходят в зону Касабланки (MA)"
MA_UNITS="$(tail -n +2 "$BATCH_DIR/units.csv" | sed -n '51,70p' | cut -d, -f1)"
for u in $MA_UNITS; do
  curl -sf -X POST "$API/api/custody/transfer" \
    -H 'Content-Type: application/json' \
    "${BACK_CURL_AUTH[@]}" \
    -d '{"unit_id": "'"$u"'", "zone": {"dealer_id": "dist-casablanca", "name": "Casablanca", "country": "MA", "lat": 33.5731, "lon": -7.5898, "radius_km": 150}}' >/dev/null
done
redeem_slice 50 20
wait_contract_field "$BON" "contract.blocked_units" "20"
curl -sf "$FIN/api/finance/contract/$BON" "${FIN_CURL_AUTH[@]}" > "$TMPDIR_RUN/bon2.json"
BON_BU="$("$OPS_BIN" json-get contract.blocked_units --default 0 --file "$TMPDIR_RUN/bon2.json")"
BON_BM="$("$OPS_BIN" json-get contract.blocked_money --default 0 --file "$TMPDIR_RUN/bon2.json")"
echo "  бонусы: заблокировано серых $BON_BU уп. ($(( BON_BM / 100 )) EUR не начислено)"
[[ "$BON_BU" == "20" ]] || { echo "expected 20 blocked units, got $BON_BU" >&2; exit 1; }

log "Продажи: ещё 50 упаковок в Мадриде (итого 100/200 ES = 50%, серые MA не засчитаны) — транш 2 открыт"
redeem_slice 70 50
wait_contract_field "$INS" "contract.tranches.1.status" "payable"
curl -sf "$FIN/api/finance/contract/$INS" "${FIN_CURL_AUTH[@]}" > "$TMPDIR_RUN/ins2.json"
INS2_T1_ST="$("$OPS_BIN" json-get contract.tranches.1.status --file "$TMPDIR_RUN/ins2.json")"
INS2_RED="$("$OPS_BIN" json-get contract.units_redeemed --file "$TMPDIR_RUN/ins2.json")"
INS2_TOT="$("$OPS_BIN" json-get contract.units_total --file "$TMPDIR_RUN/ins2.json")"
echo "  транш 2: $INS2_T1_ST (порог 50%, ES-выбытие $INS2_RED/$INS2_TOT)"
[[ "$INS2_T1_ST" == "payable" ]] || { echo "expected tranche 1 payable, got $INS2_T1_ST" >&2; exit 1; }
[[ "$INS2_RED" == "100" ]] || { echo "expected 100 ES-eligible redemptions (20 MA excluded), got $INS2_RED" >&2; exit 1; }

log "Выплата накопленных ретро-бонусов (проверка двойной записи)"
curl -sf -X POST "$FIN/api/finance/bonus/$BON/payout" \
  "${FIN_CURL_AUTH[@]}" -H 'Content-Type: application/json' -d '{}' > "$TMPDIR_RUN/bonpay.json"
BP_SEQ="$("$OPS_BIN" json-get entry.seq --file "$TMPDIR_RUN/bonpay.json")"
BP_KIND="$("$OPS_BIN" json-get entry.kind --file "$TMPDIR_RUN/bonpay.json")"
BP_AMT="$("$OPS_BIN" json-get entry.amount --file "$TMPDIR_RUN/bonpay.json")"
echo "  проводка seq $BP_SEQ: $BP_KIND $(( BP_AMT / 100 )) EUR"

log "Чекпоинт журнала контура"
curl -sf -X POST "$FIN/api/finance/checkpoint" \
  "${FIN_CURL_AUTH[@]}" -H 'Content-Type: application/json' -d '{}' > "$TMPDIR_RUN/cp.json"
CP_H="$("$OPS_BIN" json-get checkpoint.height --file "$TMPDIR_RUN/cp.json")"
CP_ROOT="$("$OPS_BIN" json-get checkpoint.root --file "$TMPDIR_RUN/cp.json")"
echo "  чекпоинт #$CP_H, корень ${CP_ROOT:0:24}…"

# 8. Итоги
log "Итог: KPI контура"
curl -sf "$FIN/api/finance/state" "${FIN_CURL_AUTH[@]}" > "$TMPDIR_RUN/state.json"
KPI_CNT="$("$OPS_BIN" json-get kpi.contracts --file "$TMPDIR_RUN/state.json")"
KPI_LOCKED="$("$OPS_BIN" json-get kpi.escrow_locked --file "$TMPDIR_RUN/state.json")"
KPI_PAY="$("$OPS_BIN" json-get kpi.payable_now --file "$TMPDIR_RUN/state.json")"
KPI_ACC="$("$OPS_BIN" json-get kpi.bonuses_accrued --file "$TMPDIR_RUN/state.json")"
KPI_BLK="$("$OPS_BIN" json-get kpi.blocked_units --file "$TMPDIR_RUN/state.json")"
LEDGER_ROOT="$("$OPS_BIN" json-get ledger_root --file "$TMPDIR_RUN/state.json")"
REPORTS_CNT="$("$OPS_BIN" json-get reports --len --file "$TMPDIR_RUN/state.json")"
BAL_ACCRUED="$("$OPS_BIN" json-get balances --key 'bonus:accrued:farmacias-madrid|EUR' --default 0 --file "$TMPDIR_RUN/state.json")"

echo "  договоров: $KPI_CNT"
echo "  эскроу под защитой: $("$OPS_BIN" fmt-minor "$KPI_LOCKED") EUR"
echo "  к выплате: $("$OPS_BIN" fmt-minor "$KPI_PAY") EUR"
echo "  бонусы начислены (остаток к выплате): $("$OPS_BIN" fmt-minor "$KPI_ACC") EUR, серых: $KPI_BLK уп."
echo "  корень журнала: ${LEDGER_ROOT:0:32}…"
echo "  settlement-отчётов: $REPORTS_CNT"
echo "  баланс bonus:accrued:farmacias-madrid|EUR после выплаты: $BAL_ACCRUED"
[[ "$BAL_ACCRUED" == "0" ]] || { echo "expected zero accrued balance after payout, got $BAL_ACCRUED" >&2; exit 1; }
[[ "$KPI_BLK" == "20" ]] || { echo "expected 20 blocked units, got $KPI_BLK" >&2; exit 1; }
(( REPORTS_CNT >= 3 )) || { echo "expected >= 3 settlement reports, got $REPORTS_CNT" >&2; exit 1; }

DEMO_OK=1
if [[ "$KEEP_RUNNING" -eq 1 ]]; then
  log "Панели для презентации (режим --keep-running)"
  echo "  Финансовый контур:  $FIN/           (эскроу, транши, бонусы, журнал, отчёты)"
  echo "  Учётный контур:     $API/           (проверка упаковки, custody, risk)"
  echo "  Логи: $OUT/{backend,finance}.log · БД: $OUT/finance-data/finance.sqlite"
  echo "  Останов: kill \$(cat $OUT/backend.pid) \$(cat $OUT/finance.pid)"
else
  log "Демо-цикл финансового контура успешно завершён (серверы будут остановлены)"
fi
