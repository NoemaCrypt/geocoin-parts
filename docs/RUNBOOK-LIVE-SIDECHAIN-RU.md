# RUNBOOK — работа с уже работающим учётным сайдчейном (боевой mainnet)

Обновлено: 2026-11-30. Статус: **сайдчейн `parts-units` зарегистрирован и
работает с 27.11.2026**. Регистрацию повторять НЕЛЬЗЯ — вся инструкция
использует уже существующие genesis/namespace/состояние.

---

## 0. Текущее состояние (запомнить эти константы)

| Константа | Значение |
| --- | --- |
| Сеть | GeoCoin mainnet (`degree`) |
| Сайдчейн (учётный) | namespace `parts-units`, genesis `80e6aea843ac79b7018209910c972d645f2b207e35f5f9e47631358dbd4b48bc` |
| Чекпоинты | #1–#6 якорены (состояние: `next_height: 7`) |
| Батчи в реестре | batch-0001 (PORSCHE-977-PILOT, root `f080571a…`), batch-0002 (root `81853e03…`) |
| Сервер | 31.57.17.207 — нода mainnet + чекер |
| Чекер | https://check.geocoin.network (nginx → 127.0.0.1:3000, Cloudflare proxy) |
| RPC ноды | 127.0.0.1:3033, пользователь `admin` (файл `/var/lib/geocoin/rpc.pass`) |
| Ключ владельца сайдчейна | сервер: `/var/lib/geocoin-parts/mainnet-key` (chmod 600); локально: `~/geocoin-parts/data/mainnet-key` |
| Состояние якорения | сервер: `/var/lib/geocoin-parts/mainnet-anchor-state.json`; локально: `data/mainnet-anchor-state.json` |
| Локальные данные ноды | `~/geocoin-parts/data/mainnet` (кошелёк, rpc-admin-pass) |

**Два критических правила:**
1. **Не терять файл `mainnet-anchor-state.json`** — это счётчик чекпоинтов
   (`next_height`). Если запустить с пустым/сброшенным состоянием —
   попытается якорить с высоты 1, дубликат будет отклонён консенсусом.
2. **Всегда `-unique-namespace=false`** на mainnet (dev-флаг добавляет
   суффикс к namespace и создал бы новый сайдчейн).

⚠ **Факт о текущей конфигурации сервера:** 27.11 в 12:33 чекер на сервере
переведён systemd drop-in'ом (`/etc/systemd/system/geocoin-parts.service.d/`)
в режим **readonly без якорения** (RPC `checker-readonly`, LoadCredential).
Это значит: чекер работает, погашения копятся в `scans.jsonl`, но чекпоинты
сайдчейна автоматически НЕ отправляются. Как вернуть якорение — раздел 5.
Батчи, добавленные после 27.11 12:33 (`porshe`, `porshe2`, `wertu`),
зарегистрированы в чекере, но их batch_root'ы ещё НЕ якорены.

---

## 1. Ежедневный цикл выпуска тиража (GUI, локальная машина)

Запуск:
```bash
~/geocoin-parts/tools/batch-studio/run.sh
```
(или ярлык «GeoCoin Parts — Выпуск тиража» в меню приложений; это
Python-приложение, бинарник не нужен — утилиты в `bin/` вызываются сами)

1. **Новый тираж**: метка партии (уникальная!), число единиц, URL QR
   (`https://check.geocoin.network/u/{unit}`), наименование имущества,
   адрес типографии, получатель (наименование + адрес).
2. **«Сгенерировать тираж»** → создаются `units.csv`, `batch.json`,
   `secrets.tsv` (единственный экземпляр кодов).
3. При включённой галочке и введённом SSH-пароле — **авто-деплой на сервер**
   (копируются ТОЛЬКО batch.json + units.csv, без secrets) и перезапуск
   чекера. В журнале GUI видно: «якорен батч … root …» — партия принята.
4. **«Этикетки»** (или автоматически после деплоя) → `labels.pdf` (листы A4),
   `preview.html`, `print-manifest.csv`.
5. Печать: скретч-зону закрыть при печати; **после печати уничтожить
   `secrets.tsv` и `print-manifest.csv`**.

Ручной деплой (без GUI), из `~/geocoin-parts`:
```bash
scp provisioning-out/<метка>/server-upload/batch.json \
    provisioning-out/<метка>/server-upload/units.csv \
    root@31.57.17.207:/var/lib/geocoin-parts/batches/<метка>/
ssh root@31.57.17.207 'systemctl restart geocoin-parts'
```
⚠ Метка партии = уникальный batch_id (sha256 от метки) — тот же label = тот же
батч, новые единицы в него не добавляются.

---

## 2. Проверка (чекер)

- Веб: https://check.geocoin.network — ввод unit_id (hex64) или клик по
  плашке «пример детали». В карточке: статус, сканы, risk, custody-путь,
  метаданные партии (имущество / типография / получатель).
- API:
```bash
curl -sS https://check.geocoin.network/api/unit/<hex64>          # статус
curl -sS https://check.geocoin.network/api/unit/<hex64>/proof    # Merkle-прут
```
- Погашение (кассир/владелец, после активации):
```bash
curl -sS -X POST https://check.geocoin.network/api/redeem \
  -H 'Content-Type: application/json' \
  -d '{"unit_id":"<hex64>","claim_code":"XXXXXX-XXXXXX-XXXXXX-XXXXXX"}'
```
Повторное погашение → HTTP 409 «already redeemed».

---

## 3. Мониторинг сервера

```bash
ssh root@31.57.17.207 '
  systemctl is-active geocoin-node geocoin-parts
  curl -sS -u "admin:$(cat /var/lib/geocoin/rpc.pass)" -H "Content-Type: application/json" \
    --data "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"getblockchaininfo\",\"params\":{}}" \
    http://127.0.0.1:3033/ | grep -o "\"blocks\":[0-9]*"
  cat /var/lib/geocoin-parts/mainnet-anchor-state.json   # next_height = № следующего чекпоинта
  journalctl -u geocoin-parts -n 20 --no-pager
  tail -5 /var/lib/geocoin-parts/scans.jsonl
'
```

---

## 4. Локальный backend (демо/отладка БЕЗ якорения)

Запускать из корня репозитория (пути относительны):
```bash
cd ~/geocoin-parts
./provisioning-out/backend \
  -batches provisioning-out \
  -log provisioning-out/scans.jsonl \
  -addr 127.0.0.1:8087
```
Свежая сборка: `cd services/backend && ~/.local/go/bin/go build -o ../../provisioning-out/backend ./cmd/backend`

---

## 5. Якорение (два варианта)

Общие константы для ЛЮБОГО якоря (сайдчейн уже зарегистрирован):
```
-sidechain-namespace parts-units  -unique-namespace=false
-anchor-state <тот же файл состояния>          # НИКОГДА не сбрасывать
```

### Вариант А — вернуть якорение на сервере (простой)
Удалить readonly drop-in и восстановить исходный сервис:
```bash
ssh root@31.57.17.207 '
rm -rf /etc/systemd/system/geocoin-parts.service.d
# в ExecStart основного юнита уже есть полный набор флагов с -anchor;
systemctl daemon-reload && systemctl restart geocoin-parts
sleep 5; journalctl -u geocoin-parts -n 5 --no-pager   # ждать «(anchor=true)» и «чекпоинт L1 отправлен»
'
```
При этом: до первого чекпоинта backend дождётся ≥5 L1 блоков после состояния
(`next_height=7` → отправит #7 автоматически при появлении якоримых событий).

### Вариант Б — якорение с локальной машины (ключ не на сервере)
Туннель к RPC ноды сервера + локальные копии ключа и состояния:
```bash
# 1) туннель (держать в отдельном терминале)
ssh -N -L 3033:127.0.0.1:3033 root@31.57.17.207

# 2) локальная копия пароля RPC ноды сервера (один раз, chmod 600)
ssh root@31.57.17.207 'cat /var/lib/geocoin/rpc.pass' > ~/geocoin-parts/data/server-rpc.pass
chmod 600 ~/geocoin-parts/data/server-rpc.pass

# 3) якорящий backend (ключ и состояние — ЛОКАЛЬНЫЕ)
cd ~/geocoin-parts
./provisioning-out/backend \
  -anchor \
  -rpc-url http://127.0.0.1:3033/ \
  -rpc-user admin -rpc-pass-file data/server-rpc.pass \
  -node-key-file data/mainnet-key \
  -signer tools/falcon-signer/falcon-signer \
  -anchor-state data/mainnet-anchor-state.json \
  -batches provisioning-out \
  -log provisioning-out/scans.jsonl \
  -sidechain-namespace parts-units -unique-namespace=false \
  -addr 127.0.0.1:8087
```
⚠ При варианте Б серверный файл состояния (`/var/lib/geocoin-parts/
mainnet-anchor-state.json`) нужно синхронизировать локальным после каждой
сессии якорения (`scp` в обе стороны), иначе расхождение `next_height`.
Рекомендуется выбрать ОДИН вариант и держаться его.

---

## 6. Если что-то сломалось

| Симптом | Действие |
| --- | --- |
| Чекер отвечает «unknown» на валидный unit | батч не залит на сервер: см. раздел 1 (ручной деплой) |
| «checkpoint fee-too-low / duplicate» | сбито состояние якорения — НЕ перезапускать с пустым anchor-state; сверить `next_height` с эксплорером |
| Нода отстаёт | `journalctl -u geocoin-node -n 20`; проверить порт 3030 наружу и `addnode` |
| Сертификат/домен | DNS на Cloudflare (proxy on), ничего менять не нужно |
| Потерян ключ владельца | якорение невозможно — единственная копия `mainnet-key`; держать бэкап в оффлайн-хранилище |

---

## 7. Что НЕЛЬЗЯ делать (коротко)

1. Не запускать backend с `-unique-namespace=true` на mainnet.
2. Не сбрасывать/не править руками `mainnet-anchor-state.json`.
3. Не повторять `createsidechaingenesis` / `register` — уже в блокчейне.
4. Не оставлять `secrets.tsv` и `print-manifest.csv` после печати тиража.
5. Не переименовывать серверные пути: `/var/lib/geocoin-parts`,
   `/opt/geocoin-node` — они зашиты в systemd-юниты и GUI.
