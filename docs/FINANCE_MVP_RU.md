# Финансовый контур MVP — эскроу, рассрочка, ретро-бонусы (демо для B2B)

> Назначение: демонстрация «Модуля 2» клиентского документа
> («B2B-платформа контроля фармацевтических поставок…») на живом стенде.
> Реализован на **Rust + SQLite WAL** (`crates/finance`, общий домен в `crates/core`).
> Опирается на протокол GeoCoin: финансовый профиль сайдчейнов реализован
> в ноде (профиль `financial`, checkpoint policy/version `2/2`, mint/redeem,
> SCP2) — см. главный репозиторий GeoCoin, `docs/BLOCKCHAIN_CAPABILITIES_RU.md`.

Связанные документы: [PARTS_REGISTRY_MVP_RU.md](PARTS_REGISTRY_MVP_RU.md),
[B2B_FOUNDATION_RU.md](B2B_FOUNDATION_RU.md),
[BLOCKCHAIN_CAPABILITIES_RU.md](BLOCKCHAIN_CAPABILITIES_RU.md).

## 1. Что это и чего это НЕ

Контур переводит **товарные события учётного реестра** (custody-переводы,
одноразовые погашения упаковок) в **финансовые обязательства**: проводки
двойной записи, статусы договоров, settlement-отчёты. Реальные платежи
остаются вне контура — отчёт является основанием для бухгалтерии/банка.

| Есть в MVP (`crates/finance`) | Roadmap под клиента |
| --- | --- |
| Договоры: эскроу DvP, рассрочка с траншами, ретро-бонусы | Финансовый сайдчейн на ноде (`ISSUE_SIDECHAIN`, SCP2-чекпоинты) |
| ACID SQLite WAL журнал двойной записи с хеш-цепочкой и чекпоинтами | L1-якорение журнала (сейчас — локальные чекпоинты высота/корень) |
| Интеграция с учётным контуром через REST (polling + Bearer-токен) | Подпись операций operations-quorum'ом / HSM |
| Мультиязычная панель завода в стиле GeoCoin (RU/EN/DE/ES/ZH) | Интеграция с банковскими/API-платёжными шлюзами |
| Settlement-отчёты JSON + CSV (Excel-совместимые, защита от CSV-инъекций) | Многосторонние договоры (3+ партии), налоговые поля |

## 2. Договоры и три сценария

Все договоры привязаны к партии учётного контура (`batch_id`). Сумма задаётся
**суммой контракта** в точных минорных единицах (`Money(i64)`) или десятичной
строкой (`"48000.00"`, парсится без `f64` — двоичный float в деньгах запрещён).

### 2.1 Сценарий А: эскроу Delivery-vs-Payment

```
draft ──lock──► locked ──custody (dealer_id + country)──► accepted ──► released
   │              │                                          │            │
   └──────────────┴────────cancel: возврат депозита──────────┘            └─ settlement-отчёт
```

- **Строгая статусная машина**: авто-приёмка (`accepted`) и выплата (`released`)
  возможны **только** из статуса `locked` (после блокировки депозита), с проверкой
  как `zone.dealer_id`, так и `zone.country` (если указана).
- Депозит дистрибьютора блокируется проводкой `ESCROW_DEPOSIT_LOCK`
  (`dist:<party>` → `escrow:<contract>`).
- «Приёмка» = custody-перевод партии в геозону договора **в учётном контуре**
  (`POST /api/custody/transfer`); `finance` фиксирует при сверке.
- `auto_release` (по умолчанию `true`): проводка `ESCROW_RELEASE` в пользу
  производителя выполняется **в одной SQLite-транзакции** со сменой статуса,
  что полностью исключает двойную выплату при рестарте.
- Отмена (`cancel`) запрещена для уже `released` и `cancelled` договоров.

### 2.2 Сценарий Б: рассрочка под подтверждённое выбытие

- Транши задаются парами «порог выбытия → доля суммы»:
  `[{"redeem_pct":25,"pay_pct":30},{"redeem_pct":50,"pay_pct":30},{"redeem_pct":75,"pay_pct":40}]`.
  Σ`pay_pct` = 100; целочисленное деление через `i128` (`split_by_percents`),
  остаток округления добавляется последнему траншу — сумма всегда сходится до цента.
- Порог считается по доле **погашенных в допустимой стране (`zone.country`) упаковок**
  (серый экспорт не приближает порог траншей дистрибьютора).
- `term_days`: транши с `redeem_pct == 0` и плановые остатки переходят в `payable`
  строго при наступлении срока договора (`now >= due_at`), а не через 24 часа.
- Выплата транша: атомарная проводка `TRANCHE_PAYOUT` (`mfr:` ← `dist:`) +
  settlement-отчёт; когда все транши оплачены → договор `completed`.

### 2.3 Сценарий В: ретро-бонусы за подтверждённую реализацию

- Договор: `pool` на партию + `allowed_countries` (ISO-3166 alpha-2) + аптечная
  сеть (`chain_id`). Бонус за единицу = `pool / units_total`.
- Дедупликация ведётся по таблице `processed_redemptions(contract_id, unit_id)` в
  SQLite — не зависит от порядка записей и устойчива к рестартам.
- Каждое погашение упаковки в разрешённой стране без флагов `custody_mismatch` /
  `custody_critical` → проводка `BONUS_ACCRUAL`
  (Дебет `bonus:accrued:<chain>`, Кредит `bonus:pool:<id>`), `ref = <contract>/<unit_id>`.
- Погашения **вне** разрешённых стран (серый экспорт) или с риск-флагами custody
  не начисляются и фиксируются в `blocked_units` / `blocked_money`.
- `POST /api/finance/bonus/{id}/payout` — выплата начисленного:
  проводка `BONUS_PAYOUT` (Дебет `settlement:bank`, Кредит `bonus:accrued:<chain>`)
  обнуляет баланс `bonus:accrued:<chain>` (строго сходящаяся двойная запись) +
  settlement-отчёт.
- `POST /api/finance/bonus/{id}/close` — явное закрытие бонусной программы после
  выплаты всех начислений (`accrued_money == 0`).

## 3. Журнал расчётов и чекпоинты

- Двойная запись в SQLite WAL (`ledger_entries`): каждая проводка двигает ровно два
  разных счёта (`debit != credit`), запрещены неположительные суммы и `|` в именах.
- Каноническая хеш-цепочка (`hash_entry`):
  `SHA-256("geocoin:finance:ledger:v1" || prev_32B || seq_be || ts_be || lp(kind) || lp(debit) || lp(credit) || lp(currency) || lp(ref) || amount_be)`.
  Целостность всей цепочки проверяется автоматически при каждом старте сервиса.
- Чекпоинт: `POST /api/finance/checkpoint` — фиксирует высоту, корень журнала и
  число проводок в таблице `checkpoints`.

## 4. Интеграция с учётным контуром

```
verification backend (127.0.0.1:8087)           finance (127.0.0.1:8091)
GET  /api/batch/{id}/finance  ◄────────────────── сверка каждые N сек (Bearer token)
   {units_total, units_redeemed, custody{holder,zone,country}, redemptions[...]}
POST /api/custody/transfer ──── приёмка партии ──► эскроу (locked): accepted → release
POST /api/redeem ────────────── продажи ────────► транши: пороги; бонусы: начисление
```

- `BackendSource` использует строгое построение URL через `url::Url` (`path_segments_mut`),
  запрещает HTTP-редиректы (защита от утечки Bearer-токена) и никогда не удерживает
  мьютекс БД во время сетевых запросов.
- Без backend'а сервис работает с демо-источником (`--demo`: партия `DEMO-LOT-0001`,
  240 уп., кнопки симуляции в панели).

## 5. Компоненты (Rust)

```
crates/finance/
  src/
    main.rs        CLI: --addr --data --backend --backend-token-file --admin-token-file --poll --demo --allow-insecure-dev --allow-insecure-backend-http
    model.rs       Contract (ESC/INS/BON), статусы, транши, LedgerEntry, Checkpoint, KPI
    source.rs      BatchSource: BackendSource (REST) / DemoSource (синтетика)
    engine.rs      SQLite WAL ACID-движок, хеш-цепочка, сверка, settlement-отчёты JSON + CSV
    api.rs         Axum REST /api/finance/*, /reports/*, /healthz, Bearer-авторизация, CSP/CSRF-заголовки
  web/             Мультиязычная панель завода (RU/EN/DE/ES/ZH), вшита через rust-embed
scripts/demo-finance-cycle.sh    Полный E2E-прогон: партия → 3 договора →
                                 приёмка → продажи → серый экспорт → выплаты → отчёты
```

Запуск:
```sh
# полный E2E демо-прогон (собирает Rust-бинарники, прогоняет все сценарии и чисто останавливает серверы)
bash scripts/demo-finance-cycle.sh

# оставить панели открытыми на 127.0.0.1:8087 и 127.0.0.1:8091 для презентации
bash scripts/demo-finance-cycle.sh --keep-running

# или вручную
cargo run --release -p geocoin-parts-backend -- --batches demo-out/finance --admin-token-file data/backend-token --addr 127.0.0.1:8087
cargo run --release -p geocoin-parts-finance -- --backend http://127.0.0.1:8087 --backend-token-file data/backend-token --admin-token-file data/finance-token --addr 127.0.0.1:8091
# стенд без backend'а:
cargo run --release -p geocoin-parts-finance -- --demo --addr 127.0.0.1:8091
```

## 6. API финансового контура

По умолчанию все мутирующие и служебные ручки защищены `Authorization: Bearer <token>`
(`--admin-token-file` / `GEOCOIN_FINANCE_TOKEN`); для локальных стендов предусмотрены
`--demo` или `--allow-insecure-dev`.

| Метод | Путь | Что делает |
| --- | --- | --- |
| GET | `/healthz` | liveness-проверка |
| POST | `/api/finance/escrow` | создать эскроу `{batch_id, sum_minor\|sum_major, currency, manufacturer, distributor, zone{dealer_id,name,country}, auto_release}` |
| POST | `/api/finance/escrow/{id}/lock` | зафиксировать депозит (`draft → locked`) |
| POST | `/api/finance/escrow/{id}/release` | выплатить производителю (`accepted → released`) |
| POST | `/api/finance/escrow/{id}/cancel` | отменить (`draft\|locked\|accepted → cancelled`), вернуть депозит |
| POST | `/api/finance/installment` | создать рассрочку `{...как эскроу, term_days, tranches[{redeem_pct,pay_pct}]}` |
| POST | `/api/finance/installment/{id}/pay` | выплатить транш `{tranche: n}` |
| POST | `/api/finance/bonus` | создать ретро-бонусы `{batch_id, pool_minor\|pool_major, chain_id, allowed_countries[], manufacturer?}` (`manufacturer` по умолчанию `"manufacturer"`) |
| POST | `/api/finance/bonus/{id}/payout` | выплатить начисленное сети |
| POST | `/api/finance/bonus/{id}/close` | закрыть бонусный договор при нулевом остатке начислений |
| POST | `/api/finance/checkpoint` | чекпоинт журнала контура |
| GET | `/api/finance/state` | снимок для панели: KPI, договоры, балансы, журнал, отчёты |
| GET | `/api/finance/contract/{id}` | карточка договора + проводки |
| GET | `/api/finance/reports`, `/reports/{file}` | список и скачивание JSON/CSV (с защитой от path traversal) |
| POST | `/api/finance/demo/transfer`, `/api/finance/demo/redeem` | только `--demo` |

Ошибки: `VALIDATION` / `BAD_JSON` (400), `AUTH_REQUIRED` (401),
`AUTH_NOT_CONFIGURED` / `CSRF_BLOCKED` (403), `NOT_FOUND` (404),
`NOT_PAYABLE` (409), `BAD_CONTENT_TYPE` (415).

## 7. Угрозы и контрмеры

| Угроза | Контрмера в `crates/finance` | На проде |
| --- | --- | --- |
| Двойная выплата / рестарт между записями | строгая статусная машина + единая ACID-транзакция SQLite (договор + проводка) | то же + consensus финансового сайдчейна |
| Расхождение балансов / ошибки float | `Money(i64)` + `i128` доли + двойная запись (Σдебет = Σкредит) + `bonus:accrued` обнуляется при выплате | RocksDB + SCP2 проверка supply |
| Подмена истории журнала | каноническая хеш-цепочка с проверкой всей цепи при старте, чекпоинты | чекпоинты в L1 (Falcon-512), `SLASH_DEPOSIT` |
| Фиктивная приёмка (эскроу) | только из `locked`, сверка `dealer_id` + `country` с custody учётного контура | operations quorum подписывает transfer |
| Серые начисления бонусов / траншей | `processed_redemptions(contract_id, unit_id)`, учёт страны и риск-флагов custody | риск-флаги + freeze quorum |
| CSV/formula injection в отчётах | нейтрализация `=`, `+`, `-`, `@`, `\t`, `\r` в текстовых ячейках; права `0600`; атомарная запись | то же |
| Несанкционированный доступ к API | loopback по умолчанию (`127.0.0.1`), Bearer-токен, CSRF-проверки `Origin`/`Sec-Fetch-Site` | `CorporateIssuerPolicy` (M-of-N, 4 роли) + mTLS |
