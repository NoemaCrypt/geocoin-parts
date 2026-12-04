#!/usr/bin/env bash
# Демо финансового контура GeoCoin Parts (Модуль 2 клиентского документа):
#   реальный батч → учётный контур (mock-цепь) → три договора:
#   эскроу DvP, рассрочка с траншами по выбытию, ретро-бонусы по геозонам →
#   приёмка партии (custody) → авто-выплата эскроу → продажи упаковок
#   (погашения через /api/redeem) → пороги траншей → серый экспорт (PL)
#   блокирует бонусы → settlement-отчёты.
#
# Использование: bash scripts/demo-finance-cycle.sh
# Панель финансового контура: http://127.0.0.1:8091/
# Панель учётного контура:    http://127.0.0.1:8087/
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="$ROOT/../toolchain/go/bin:$PATH"
API="http://127.0.0.1:8087"
FIN="http://127.0.0.1:8091"
OUT="$ROOT/fin-demo"
mkdir -p "$OUT"

log() { printf '\n\033[1;33m== %s ==\033[0m\n' "$*"; }
# py — python-хелпер для извлечения полей JSON
py() { python3 -c "import sys,json;d=json.load(sys.stdin);print(eval(sys.argv[1]))" "$1"; }

cd "$ROOT"

# 0. Останов прошлых процессов демо (если живы) и чистка состояния контуров
for f in "$OUT"/*.pid; do [[ -f "$f" ]] && kill "$(cat "$f")" 2>/dev/null || true; done
sleep 0.5
# custody/spent/seals прошлых прогонов: batch_id у provision воспроизводимый,
# иначе приёмка «сработает» ещё на создании договоров
rm -f "$OUT/custody-state.json" "$OUT/spent-state.json" "$OUT/seal-state.json" "$OUT/scans.jsonl"

# 1. Батч фармацевтической партии (реальный provision, 200 упаковок)
BATCH_DIR="$OUT/batch-0001"
if [[ ! -f "$BATCH_DIR/batch.json" ]]; then
  log "Генерация партии (provision, 200 упаковок)"
  (cd services/provisioning && go run ./cmd/provision -n 200 -out "$BATCH_DIR" \
    -label "PHARMA-INSULIN-LOT-2026-12" \
    -item "Инсулин гларгин 100 МЕ/мл, 3 мл" \
    -issue-address "Типография №2, см. print-manifest" \
    -recipient "АО «ФармДистр», Минск")
fi
BATCH_ID=$(python3 -c "import json;print(json.load(open('$BATCH_DIR/batch.json'))['batch_id'])")
log "Партия: batch_id=$BATCH_ID"

# 2. Сборка сервисов
log "Сборка backend и finance"
(cd services/backend && go build -o "$OUT/backend" ./cmd/backend)
(cd services/finance && go build -o "$OUT/finance" ./cmd/finance)

# 3. Запуск учётного контура и финансового контура
log "Запуск backend (:8087) и finance (:8091)"
rm -rf "$OUT/finance-data"; mkdir -p "$OUT/finance-data"
"$OUT/backend" -batches "$OUT" -log "$OUT/scans.jsonl" -addr ":8087" > "$OUT/backend.log" 2>&1 &
echo $! > "$OUT/backend.pid"
"$OUT/finance" -backend "$API" -data "$OUT/finance-data" -addr ":8091" -poll 2 > "$OUT/finance.log" 2>&1 &
echo $! > "$OUT/finance.pid"
for i in $(seq 1 30); do
  curl -sf "$API/api/batch/$BATCH_ID/finance" >/dev/null 2>&1 && break; sleep 0.3
done
for i in $(seq 1 30); do
  curl -sf "$FIN/api/finance/state" >/dev/null 2>&1 && break; sleep 0.3
done

# 4. Три договора финансового контура
log "Сценарий А: эскроу DvP (сумма контракта 4 800 000 RUB)"
curl -sf -X POST "$FIN/api/finance/escrow" -H 'Content-Type: application/json' -d '{
  "batch_id": "'"$BATCH_ID"'", "sum_major": 4800000, "currency": "RUB",
  "manufacturer": "АО «ФармЗавод»", "distributor": "АО «ФармДистр»",
  "zone": {"dealer_id": "dist-minsk", "name": "Минск", "country": "BY"},
  "auto_release": true}' | py 'd["contract"]["id"]' > "$OUT/esc.id"
ESC=$(cat "$OUT/esc.id"); echo "  эскроу: $ESC (статус draft)"

log "Сценарий Б: рассрочка 90 дней, транши 25%→30% / 50%→30% / 75%→40%"
curl -sf -X POST "$FIN/api/finance/installment" -H 'Content-Type: application/json' -d '{
  "batch_id": "'"$BATCH_ID"'", "sum_major": 2400000, "currency": "RUB", "term_days": 90,
  "manufacturer": "АО «ФармЗавод»", "distributor": "АО «ФармДистр»",
  "zone": {"dealer_id": "dist-minsk", "name": "Минск", "country": "BY"},
  "tranches": [{"redeem_pct": 25, "pay_pct": 30}, {"redeem_pct": 50, "pay_pct": 30}, {"redeem_pct": 75, "pay_pct": 40}]}' \
  | py 'd["contract"]["id"]' > "$OUT/ins.id"
INS=$(cat "$OUT/ins.id"); echo "  рассрочка: $INS"

log "Сценарий В: ретро-бонусы сети «Аптеки Здоровье» (пул 240 000 RUB, только BY)"
curl -sf -X POST "$FIN/api/finance/bonus" -H 'Content-Type: application/json' -d '{
  "batch_id": "'"$BATCH_ID"'", "pool_major": 240000, "currency": "RUB",
  "chain_id": "pharm-minsk-north", "chain_name": "Аптеки «Здоровье»",
  "allowed_countries": ["BY"], "manufacturer": "АО «ФармЗавод»"}' \
  | py 'd["contract"]["id"]' > "$OUT/bon.id"
BON=$(cat "$OUT/bon.id"); echo "  бонусы: $BON (пул/упаковку: 240 000/200 = 1 200 RUB)"

# 5. Депозит дистрибьютора → отгрузка → приёмка в геозоне → авто-выплата
log "Эскроу: блокируем депозит дистрибьютора"
curl -sf -X POST "$FIN/api/finance/escrow/$ESC/lock" -d '{}' | py 'd["contract"]["status"]'

log "Отгрузка: custody-перевод партии дистрибьютору (приёмка на складе Минск)"
curl -sf -X POST "$API/api/custody/transfer" -H 'Content-Type: application/json' -d '{
  "batch_id": "'"$BATCH_ID"'",
  "zone": {"dealer_id": "dist-minsk", "name": "Минск", "country": "BY", "lat": 53.9, "lon": 27.56, "radius_km": 300}}' | py 'd["ok"]'

sleep 3  # сверка finance → приёмка → авто-выплата + settlement-отчёт
curl -sf "$FIN/api/finance/contract/$ESC" | py '"  статус эскроу: "+d["contract"]["status"]+" · выплата: "+str(d["contract"]["released_at"]>0)'

# 6. Продажи: погашения упаковок через веб-чекер API (claim-коды из secrets.tsv)
redeem() { # redeem N CODES_FILE — погашает первые N непогашенных по порядку
  local n="$1" cc="$2"
  python3 - "$n" "$cc" <<'PYEOF'
import sys, json, urllib.request
n, path = int(sys.argv[1]), sys.argv[2]
ok = fail = 0
with open(path) as f:
    for line in f:
        if ok >= n: break
        parts = line.rstrip("\n").split("\t")
        if len(parts) < 2 or parts[0] == "unit_id_hex": continue
        body = json.dumps({"unit_id": parts[0], "claim_code": parts[1]}).encode()
        req = urllib.request.Request("http://127.0.0.1:8087/api/redeem", data=body,
                                     headers={"Content-Type": "application/json"})
        try:
            r = urllib.request.urlopen(req, timeout=5)
            ok += 1 if json.load(r).get("ok") else 0
        except Exception:
            fail += 1
print(f"  погашено {ok} (пропущено уже погашенных/ошибок: {fail})")
PYEOF
}

log "Продажи: 50 упаковок погашены в Минске (BY, разрешённая зона)"
redeem 50 "$BATCH_DIR/secrets.tsv"
sleep 3
curl -sf "$FIN/api/finance/contract/$INS" | py '"  рассрочка: доля выбытия "+str(100*d["contract"]["units_redeemed"]//d["contract"]["units_total"])+"%, транш 1: "+d["contract"]["tranches"][0]["status"]'
curl -sf "$FIN/api/finance/contract/$BON" | py '"  бонусы: начислено "+str(d["contract"].get("accrued_money",0)//100)+" RUB"'

log "Выплата транша 1 рассрочки (settlement-отчёт)"
curl -sf -X POST "$FIN/api/finance/installment/$INS/pay" -H 'Content-Type: application/json' -d '{"tranche": 0}' | py '"  проводка seq "+str(d["entry"]["seq"])+": "+d["entry"]["kind"]+" "+str(d["entry"]["amount"]//100)+" RUB"'

log "Серый экспорт: следующие 20 НЕпроданных упаковок уходят в зону Варшавы (PL)"
# юниты 51..70 (после 50 проданных) — переводим на склад dist-warsaw ДО погашения
PL_UNITS=$(head -n 71 "$BATCH_DIR/units.csv" | tail -n 20 | cut -d, -f1)
for u in $PL_UNITS; do
  curl -sf -X POST "$API/api/custody/transfer" -H 'Content-Type: application/json' \
    -d '{"unit_id": "'"$u"'", "zone": {"dealer_id": "dist-warsaw", "name": "Варшава", "country": "PL", "lat": 52.23, "lon": 21.01, "radius_km": 150}}' >/dev/null
done
redeem 20 "$BATCH_DIR/secrets.tsv"
sleep 3
curl -sf "$FIN/api/finance/contract/$BON" | py '"  бонусы: заблокировано серых "+str(d["contract"].get("blocked_units",0))+" уп. ("+str(d["contract"].get("blocked_money",0)//100)+" RUB не начислено)"'

log "Продажи: 30 упаковок в Минске (итого 100/200 = 50%) — транш 2 открыт"
redeem 30 "$BATCH_DIR/secrets.tsv"
sleep 3
curl -sf "$FIN/api/finance/contract/$INS" | py '"  транш 2: "+d["contract"]["tranches"][1]["status"]+" (порог 50%)"'

log "Чекпоинт журнала контура"
curl -sf -X POST "$FIN/api/finance/checkpoint" -d '{}' | py '"  чекпоинт #"+str(d["checkpoint"]["height"])+", корень "+d["checkpoint"]["root"][:24]+"…"'

# 7. Итоги
log "Итог: KPI контура"
curl -sf "$FIN/api/finance/state" | python3 -c "
import sys, json
d = json.load(sys.stdin)
k = d['kpi']
print(f\"  договоров: {k['contracts']}\")
print(f\"  эскроу под защитой: {k['escrow_locked']/100:,.0f} RUB\")
print(f\"  к выплате: {k['payable_now']/100:,.0f} RUB\")
print(f\"  бонусы начислены: {k['bonuses_accrued']/100:,.0f} RUB, серых: {k['blocked_units']} уп.\")
print(f\"  корень журнала: {d['ledger_root'][:32]}…\")
print(f\"  settlement-отчётов: {len(d['reports'])}\")
"
log "Панели для презентации"
echo "  Финансовый контур:  $FIN/           (эскроу, транши, бонусы, журнал, отчёты)"
echo "  Учётный контур:     $API/           (проверка упаковки, custody, risk)"
echo "  Логи: $OUT/{backend,finance}.log · состояние: $OUT/finance-data/"
echo "  Останов: kill \$(cat $OUT/backend.pid) \$(cat $OUT/finance.pid)"
