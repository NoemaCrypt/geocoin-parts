# Финансовый контур MVP — эскроу, рассрочка, ретро-бонусы (демо для B2B)

> Назначение: демонстрация «Модуля 2» клиентского документа
> («B2B-платформа контроля фармацевтических поставок…») на живом стенде.
> Это **демо-MVP**: реальная разработка под клиента выполняется позже.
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

| Есть в демо | Нет в демо (roadmap под клиента) |
| --- | --- |
| Договоры: эскроу DvP, рассрочка с траншами, ретро-бонусы | Финансовый сайдчейн на ноде (ISSUE_SIDECHAIN, SCP2-чекпоинты) |
| Журнал двойной записи с хеш-цепочкой и чекпоинтами | L1-якорение журнала (сейчас — локальные записи высота/корень) |
| Интеграция с учётным контуром через REST (polling) | Подпись операций operations-quorum'ом |
| Панель завода/финансиста в стиле GeoCoin | Интеграция с банковскими/API-платёжными шлюзами |
| Settlement-отчёты JSON + CSV (Excel-совместимые) | Многосторонние договоры (3+ партии), налоговые поля |

## 2. Договоры и три сценария

Все договоры привязаны к партии учётного контура (`batch_id`). Сумма задаётся
**суммой контракта** (минорные единицы, целочисленная арифметика — float в
деньгах запрещён).

### 2.1 Сценарий А: эскроу Delivery-vs-Payment

```
draft ──lock──► locked ──custody в геозону дистрибьютора──► accepted ──► released
   │                                                     │                │
   └──────────cancel: возврат депозита──────────◄────────┘                └─ settlement-отчёт
```

- Депозит дистрибьютора блокируется проводкой `ESCROW_DEPOSIT_LOCK`
  (`dist:<party>` → `escrow:<contract>`).
- «Приёмка» = custody-перевод партии в геозону договора **в учётном контуре**
  (`POST /api/custody/transfer`); finance-сервис замечает при сверке.
- `auto_release` (по умолчанию on): проводка `ESCROW_RELEASE` в пользу
  производителя сразу после приёмки; иначе — ручная кнопка/`POST .../release`.
- Повторная выплата невозможна (статусная машина + идемпотентность).

### 2.2 Сценарий Б: рассрочка под подтверждённое выбытие

- Транши задаются парами «порог выбытия → доля суммы»:
  `[{"redeem_pct":25,"pay_pct":30},{"redeem_pct":50,"pay_pct":30},{"redeem_pct":75,"pay_pct":40}]`.
  Σpay_pct = 100; остаток округления добавляется последнему траншу
  (`SplitByPercents`), распределение всегда сходится точно в сумму договора.
- Порог считается по доле **погашенных покупателями упаковок** партии
  (источник: `GET /api/batch/{id}/finance` учётного контура).
- `term_days` (60–120): при наступлении срока транши переводятся в payable
  независимо от порога («плановая выплата по сроку»).
- Выплата транша: проводка `TRANCHE_PAYOUT` (`dist:` → `mfr:`) +
  settlement-отчёт; все транши закрыты → договор `completed`.

### 2.3 Сценарий В: ретро-бонусы за подтверждённую реализацию

- Договор: `pool` на партию + `allowed_countries` (ISO-3166) + аптечная сеть
  (`chain_id`). Бонус за единицу = `pool / units_total`.
- Каждое погашение упаковки в разрешённой стране → проводка
  `BONUS_ACCRUAL` (`bonus:pool:<c>` → `bonus:accrued:<chain>`), ref =
  `<contract>/<unit_id>` — по проводке видно, какая упаковка заработала бонус.
- Погашения **вне** разрешённых стран (серый экспорт) не начисляются:
  счётчики `blocked_units` / `blocked_money` видны в панели — это и есть
  «блокировка начисления бонусов недобросовестному дистрибьютору» из
  клиентского документа, только честно: без начисления, а не через
  отдельный бонусный движок.
- `POST /api/finance/bonus/{id}/payout` — выплата начисленного:
  проводка `BONUS_PAYOUT` (`bonus:accrued:` → `settlement:bank`) + отчёт.

## 3. Журнал расчётов и чекпоинты

- Двойная запись: каждая проводка двигает два счёта. Схема счетов плоская:
  `escrow:<contract>`, `dist:<party>`, `mfr:<party>`, `bonus:pool:<c>`,
  `bonus:accrued:<chain>`, `settlement:bank`. Балансы по счёту+валюте.
- Хеш-цепочка: `h_i = SHA-256(h_{i-1} || canonical(entry_i))`. Корень
  (`state_root` контура) отображается в панели.
- Чекпоинт: `POST /api/finance/checkpoint` — запись «высота + корень + число
  проводок». В демо чекпоинты локальные (`kind: demo`); в проде журнал живёт
  в финансовом сайдчейне, чекпоинты — `BATCH_SIDECHAIN_CHECKPOINT` с
  SCP2-доказательством (protocol 2/2), обеспечены депозитом и SLASH_DEPOSIT.

## 4. Интеграция с учётным контуром

```
verification backend (:8087)                    finance (:8091)
GET  /api/batch/{id}/finance  ◄────────────────── сверка каждые N сек
   {units_total, units_redeemed, custody{holder,zone,country}, redemptions[...]}
POST /api/custody/transfer ──── приёмка партии ──► эскроу: accepted → release
POST /api/redeem ────────────── продажи ────────► транши: пороги; бонусы: начисление
```

Новый эндпоинт backend'а `GET /api/batch/{id}/finance` — источник истины о
товаре: счётчики погашений, текущая custody и список погашенных единиц со
страной custody-зоны на момент погашения. Без backend'а сервис работает с
демо-источником (`-demo`: партия `DEMO-LOT-0001`, 240 уп., кнопки симуляции
в панели — по аналогии с `-demo-scan` в web-checker, в проде не включается).

Ограничения интеграции (осознанные для MVP): polling, а не push; список
погашений отдаётся целиком (курсор — счётчик обработанных записей); custody
доверяется учётному контуру (спуфинг координат сканов — отдельная задача
защиты `/api/scan` — реализована: лимиты по упаковке и адресу, подписанный
токен сканера).

## 5. Компоненты

```
services/finance/
  cmd/finance/main.go            запуск: -addr -data -backend -poll -demo
  internal/finance/
    money.go       Money (int64, минорные), SplitByPercents, доли выбытия
    ledger.go      журнал двойной записи, хеш-цепочка, чекпоинты
    contract.go    договоры (ESC/INS/BON), статусы, транши, store (JSON)
    source.go      Source: BackendSource (REST) / DemoSource (синтетика)
    engine.go      сверка и триггеры: эскроу, транши, бонусы (идемпотентно)
    reports.go     settlement-отчёты JSON + CSV («;», BOM, мажорные)
    api.go         REST /api/finance/*, /reports/*
    web.go         go:embed панели
    web/           панель завода в стиле GeoCoin (RU), /assets — шрифты/mark
scripts/demo-finance-cycle.sh    полный прогон: партия → 3 договора →
                                 приёмка → продажи → серый экспорт → отчёты
```

Запуск:
```sh
# полный демо-прогон (поднимает оба контура и показывает сценарии в консоли)
bash scripts/demo-finance-cycle.sh

# или вручную
go run ./services/backend/cmd/backend -batches fin-demo -addr :8087
go run ./services/finance/cmd/finance -backend http://127.0.0.1:8087 -addr :8091
# стенд без backend'а: go run ./services/finance/cmd/finance -demo -addr :8091
```

## 6. API финансового контура

| Метод | Путь | Что делает |
| --- | --- | --- |
| POST | `/api/finance/escrow` | создать эскроу `{batch_id, sum_major, currency, manufacturer, distributor, zone{dealer_id,name,country}, auto_release}` |
| POST | `/api/finance/escrow/{id}/lock` | зафиксировать депозит (draft → locked) |
| POST | `/api/finance/escrow/{id}/release` | выплатить производителю |
| POST | `/api/finance/escrow/{id}/cancel` | отменить, вернуть депозит |
| POST | `/api/finance/installment` | создать рассрочку `{...как эскроу, term_days, tranches[{redeem_pct,pay_pct}]}` |
| POST | `/api/finance/installment/{id}/pay` | выплатить транш `{tranche: n}` |
| POST | `/api/finance/bonus` | создать ретро-бонусы `{batch_id, pool_major, chain_id, allowed_countries[]}` |
| POST | `/api/finance/bonus/{id}/payout` | выплатить начисленное сети |
| POST | `/api/finance/checkpoint` | чекпоинт журнала контура |
| GET | `/api/finance/state` | снимок для панели: KPI, договоры, балансы, журнал, отчёты |
| GET | `/api/finance/contract/{id}` | карточка договора + проводки |
| GET | `/api/finance/reports`, `/reports/{file}` | список/скачивание JSON/CSV |
| POST | `/api/finance/demo/transfer`, `/api/finance/demo/redeem` | только `-demo` |

Ошибки: `VALIDATION` (400), `NOT_PAYABLE`/`RELEASE_FAILED` (409) — статусная
машина не даёт выплатить дважды или раньше порога.

## 7. Угрозы и контрмеры (уровень MVP)

| Угроза | Контрмера в демо | На проде |
| --- | --- | --- |
| Двойная выплата / выплата до условия | статусная машина + мьютекс движка + идемпотентные триггеры; тесты | то же + consensus финансового сайдчейна |
| Расхождение балансов | двойная запись, тест `TestLedgerIntegrity` (Σдебет = Σкредит) | RocksDB + SCP2 проверка supply |
| Подмена истории журнала | хеш-цепочка проводок, чекпоинты | чекпоинты в L1 (Falcon-512), SLASH_DEPOSIT |
| Фиктивная приёмка (эскроу) | приёмка = custody-перевод учётного контура, а не флаг finance | operations quorum подписывает transfer |
| Серые начисления бонусов | геозона из custody, `blocked_units/money` в панели | риск-флаги `custody_mismatch/critical` в начислении |
| Спуфинг GPS проверок | вне scope MVP (см. TODO защиты `/api/scan`) | rate-limit + подписанный токен приложения-сканера |
| Произвольное изменение договоров | API без аутентификации — только для стенда | CorporateIssuerPolicy (M-of-N, 4 роли) на операции контура |

## 8. Ограничения демо и план перехода «под клиента»

1. Журнал/договоры — JSON-файлы (как custody Фазы 1); прод — RocksDB сайдчейна.
2. Чекпоинты контура — локальные; прод — `BATCH_SIDECHAIN_CHECKPOINT` (SCP2)
   финансового сайдчейна, залог и слэшинг через `LOCK/TOP_UP/UNLOCK_DEPOSIT`.
3. Валюта — код в договоре; курсы/FX не входят в MVP.
4. Settlement — ручной по отчётам; интеграция с банком/ERP — отдельный проект.
5. Аутентификация API и ролей — отсутствует (стенд), прод — issuance policy
   из `B2B_FOUNDATION_RU.md`.
