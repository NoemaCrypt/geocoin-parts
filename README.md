# GeoCoin Parts — Anti-Counterfeit Registry ("Banknote" UTXO / One-Time Claim)

## English

> **⚠ Prototype (demo) application.** This repository is a working prototype
> built for future business integrations: a reference implementation of the
> issuance → verification → redemption → custody pipeline on the GeoCoin
> network. It is deliberately product-agnostic — the same registry covers
> any serialized goods (electronics, tools, cosmetics, spare parts,
> collectibles, documents, pharma packaging). The current B2B pilot profile
> in the client document is pharmaceutical distribution.

**GeoCoin Parts is B2B application software** (verification backend, batch
provisioning, label printing, finance contour) that works as a **client of
the GeoCoin network**: it talks to a GeoCoin full node over RPC to anchor
registry state (batch roots, redemptions, custody events) on-chain. It is not
part of the consensus and does not modify the GeoCoin node software.

During development the backend connects to **isolated dev-nets**
(`degree-load`, `degree-test`) with their own data directories, so the
production mainnet (`degree`) is untouched. At deployment the same code
simply points its RPC at a mainnet client node.

## Two contours

| Contour | Service | What it records |
| --- | --- | --- |
| Accounting (Модуль 1) | `services/backend` | batch issuance, scans, one-time redemption, custody transfers with geofences, risk flags, L1 checkpoints |
| Finance (Модуль 2) | `services/finance` | escrow DvP, installment tranches tied to verified sell-through, retro-bonuses, double-entry ledger, settlement reports |

The finance service consumes the accounting contour over REST
(`GET /api/batch/{id}/finance`) and turns goods events into financial
obligations. Real payments stay outside the contour: a settlement report is
the basis for accounting/bank.

## Model

The core protection is cryptographic, not behavioral:

- **The secret never leaves the label.** A 128-bit claim code is printed
  under a scratch layer; on-chain there is only
  `claim_hash = SHA-256("geocoin:parts:claim:v1" || unit_id || code)`.
  A counterfeiter can copy the public QR, but cannot learn the secret
  without opening genuine packaging — and the factory prints each code once.
- **One-time redemption ("banknote").** Activation (first redemption by the
  genuine owner) burns the unit: the code is validated against `claim_hash`
  with a Merkle proof to `batch_root` and can never be used again. A cloned
  label fails the moment the genuine owner redeems it — every subsequent
  redemption attempt gets 409 "already redeemed".
- **Secondary anomaly signals** (risk engine): abnormal verification
  frequency and scan locations that contradict the custody geofences —
  useful for spotting clone farms early, but they only complement the
  hash-based core above.
- Batch minting via `batch_root` (Merkle); checkpoints of batches,
  redemptions and custody events are anchored to L1 through an accounting
  sidechain.

## Layout

| Path | Purpose |
| --- | --- |
| `docs/PARTS_REGISTRY_MVP_RU.md` | MVP plan: model, components, phases, threats (Russian) |
| `docs/FINANCE_MVP_RU.md` | Finance contour MVP: scenarios, API, threats, production path |
| `docs/B2B_FOUNDATION_RU.md` | B2B products ↔ L1 contract (policy, metadata hash, scope) |
| `docs/BLOCKCHAIN_CAPABILITIES_RU.md` | L1 capabilities: NFT, sidechains, multi-signature |
| `docs/CHECKPOINT_V3_ACTIVATION_RU.md` | Checkpoint v3 (registry metadata) activation plan — frozen until a coordinated network upgrade |
| `docs/checker-screenshot.png` | Web checker screenshot |
| `docs/finance-screenshot.png` | Finance contour panel screenshot (escrow / installments / bonuses, ledger) |
| `docs/GeoCoin-B2B-pharma-proposal-v3.{pdf,docx,md}` | Pharma B2B technical annex v3 (RU + ES), figures in `docs/proposal-figures/` |
| `docs/GeoCoin-Parts-{predlozhenie-RU,propuesta-ES}.pdf` | Client proposal, business edition: one document per language (sources in `docs/proposal/`) |
| `docs/cantabria-qr/` | Branded QR codes and ES presentation cards for the Cantabria Labs pilot |
| `docs/cantabria-labels/` | Cantabria Labs print-label profile previews (`labelgen -brand cantabria`) |
| `schemas/` | Metadata schemas (`com.geocoin.parts.unit/v1`, custody/v1, canonical CBOR) |
| `libs/merkle/` | Shared Merkle module: streaming reduction, canonical pairing, proofs, tests |
| `services/provisioning/` | Streaming batch generator: unit_id + claim_code (Base58), batch_root |
| `services/backend/` | Verification backend: check/scan/redeem/custody API, risk engine, L1 anchoring, built-in web checker |
| `services/finance/` | Finance contour (demo-MVP): escrow DvP, sell-through installments, retro-bonuses, ledger, factory panel, settlement reports |
| `services/labelgen/` | Print profile: PDF/SVG labels (public QR + scratch zone), print manifest |
| `tools/falcon-signer/` | C++ Falcon-512 signer for L1 transactions (links to GeoCoin static libs) |
| `tools/batch-studio/` | PySide6 GUI for a print run: wraps provision + labelgen, uploads a batch without secrets |
| `scripts/` | Node bootstrap, mainnet client, demo cycles, label printing |
| `config/` | Activation manifests for isolated networks |
| `web-checker/` | PWA checker plan/README (the shipping checker is embedded in the backend via `go:embed`) |

## Quick start

```bash
# Go 1.23: ~/.local/go/bin
bash scripts/bootstrap-node.sh        # degree-load node + wallet + falcon-signer
bash scripts/demo-node-cycle.sh 1000  # full cycle on a real isolated node:
#   batch generation → accounting sidechain genesis → LOCK_DEPOSIT →
#   REGISTER_ACCOUNTING_SIDECHAIN → batch_root checkpoint → custody
#   "Factory → Minsk dealer" → scans (Minsk/Borisov/Almaty) →
#   redemption → checkpoint → clone verification
bash scripts/demo-cycle.sh 1000       # same on the mock chain, no node needed
bash scripts/demo-print.sh            # label print run (PDF/SVG) from a batch
bash scripts/demo-finance-cycle.sh    # accounting + finance contours:
#   200-unit lot → escrow / installment / bonus → acceptance → sales →
#   grey export → settlement reports (JSON + CSV)
```

Other scripts: `scripts/build-proposal.py` rebuilds the client document
(PDF + DOCX) from the Markdown source in `docs/`; `scripts/run-local-node.sh [load|test]` starts an isolated
node, `scripts/mainnet-client.sh {start|status|address|balance|stop}` runs a
mainnet client node.

### Web panels

- Checker: `http://127.0.0.1:8087/` — product verification, product journey
  (Factory → dealer), verdicts (genuine / grey import / critical anomaly /
  already redeemed), scratch-code redemption panel, batch page
  `/batch/{id}`. The "Demo scan" button appears only when the backend is
  started with `-demo-scan` (demo stands). The checker is multilingual
  (RU / EN / DE / ES / ZH), same switcher as the GeoCoin website; the choice
  is remembered in `localStorage`. `-brand <name>` re-skins the checker for a
  client from `services/backend/internal/api/web/brands/<name>/` (shipped
  profile: `cantabria` — Cantabria Labs palette, Cabin, Spanish by default).
  State (unit index, redemptions, scans) lives in Pebble — `-db <dir>`,
  default `<batches>/geocoin-db`; legacy `spent-state.json` and `scans.jsonl`
  are imported once on first start. Scans are limited per unit and per
  address (`-scan-limit-unit`, `-scan-limit-ip`); signed scanner tokens via
  `-scan-key`.
- Finance panel: `http://127.0.0.1:8091/` — KPIs, contracts (escrow /
  installments / bonuses), tranche progress, ledger with hash chain and
  checkpoints, settlement report downloads. `-demo` adds simulation buttons
  for batch `DEMO-LOT-0001`. The panel is multilingual on the same five
  locales and switcher as the checker (RU / EN / DE / ES / ZH, choice in
  `localStorage` under `geocoin-locale`); ledger and tranche notes travel
  as codes (`note_key` / `note_args`) so amounts, dates and reasons follow
  the selected locale while the canonical Russian text stays in exports.

![GeoCoin Parts web checker, Cantabria Labs pilot branding](docs/checker-screenshot.png)

![GeoCoin Parts finance contour panel — KPIs in EUR, contract balances and the ledger hash chain](docs/finance-screenshot.png)

## Backend API (summary)

| Method | Path | Description |
| --- | --- | --- |
| GET | `/api/unit/{id}` | status, scan counter, risk score, flags, custody path |
| GET | `/api/unit-by-code/{code}` | resolve a unit by public code |
| POST | `/api/scan` | record a scan `{unit_id, lat, lon, ts?, source?}`; rate limited per unit and per address (429 `SCAN_RATE_LIMITED`, `Retry-After`), `401 SCAN_TOKEN_REQUIRED` when `-scan-key` is set |
| POST | `/api/redeem` | redemption `{unit_id, claim_code}` |
| POST | `/api/custody/transfer` | batch transfer "Factory → Dealer" with a geofence |
| POST | `/api/anchor` | anchor pending redemptions with an L1 checkpoint |
| GET | `/api/batch/{id}` | batch summary |
| GET | `/api/batch/{id}/finance` | finance contour source: redemption counters, custody, per-unit redemption list (see `docs/FINANCE_MVP_RU.md`) |
| GET | `/api/unit/{id}/proof` | Merkle proof against `batch_root` |

Web routes served by the same binary: `/u/{id}`, `/r/{code}`, `/batch/{id}`.

Risk engine (a secondary layer on top of the hash core): geo-velocity
900 km/h, counter of unique ~1 km cells in 24 h, dealer custody geofences
(radius 150–300 km + ISO-3166 country): `custody_mismatch` (yellow, grey
import) and `custody_critical` (red, combined with cloning signs → freeze
recommendation).

## Finance contour API (summary)

`POST /api/finance/escrow`, `.../escrow/{id}/lock|release|cancel`,
`POST /api/finance/installment`, `.../installment/{id}/pay`,
`POST /api/finance/bonus`, `.../bonus/{id}/payout`,
`POST /api/finance/checkpoint`, `GET /api/finance/state`,
`GET /api/finance/contract/{id}`, `GET /api/finance/reports`,
`GET /reports/{file}`. Demo-only: `POST /api/finance/demo/transfer`,
`POST /api/finance/demo/redeem`. Full table, states and threats in
`docs/FINANCE_MVP_RU.md`.

Money is integer minor units (no float); tranche split always converges
exactly to the contract sum. Ledger entries are chained with SHA-256
(`h_i = SHA-256(h_{i-1} || canonical(entry_i))`) and checkpointed locally in
the demo (production: `BATCH_SIDECHAIN_CHECKPOINT` with SCP2 proofs).

## Pharma B2B client document (v2, Dec 2026)

Two one-language client documents built on this repository (sources in
`docs/proposal/`, rebuild with `scripts/build-proposal.py`):

- [GeoCoin-Parts-predlozhenie-RU.pdf](docs/GeoCoin-Parts-predlozhenie-RU.pdf) — Russian, business edition;
- [GeoCoin-Parts-propuesta-ES.pdf](docs/GeoCoin-Parts-propuesta-ES.pdf) — Spanish, business edition.

A technical annex with the full protocol description and its limitations —
[GeoCoin-B2B-pharma-proposal-v3.pdf](docs/GeoCoin-B2B-pharma-proposal-v3.pdf)
(RU + ES, DOCX and Markdown source next to it). Key excerpts:

**Problem.** Pharma faces three risks at once: counterfeit entering pharmacy
chains, uncontrolled cross-region diversion ("grey" export), and long payment
deferrals between manufacturers and distributors. Today each is handled by a
separate, weakly connected tool: marking, manual audits, credit contracts.
GeoCoin connects physical serialization and settlement in one cryptographic
contour where a goods event automatically creates a financial obligation.

**Module 1 (accounting).** A batch is issued with a `batch_root` anchor; the
code under the scratch layer is redeemed once; a repeated redemption returns
409. Every custody change is recorded with a licensed geofence. Scans outside
the assigned territory raise `custody_mismatch` and stop bonus accrual
(`blocked_units` / `blocked_money`). Scan intake is rate limited per unit and
per client address (`-scan-limit-unit`, `-scan-limit-ip`, 429 with
`Retry-After`) and rejects out-of-range coordinates; a signed scanner token
(`-scan-key`, `X-Scan-Token` = HMAC-SHA256 over `unit_id|lat|lon|ts`, ±5 min)
can be required once pharmacy scanners are handed out. Impossible-travel
detection stays on the production roadmap.

**Module 2 (finance).** The financial sidechain protocol is implemented in the
GeoCoin node (two sidechain profiles, issuance limits, mint/redeem, operator
deposits LOCK/TOP_UP/UNLOCK/SLASH_DEPOSIT, SCP2 checkpoints). Business logic —
escrow, tranches, bonuses, reports — runs in `services/finance` as a demo
prototype with REST API, factory panel and automatic settlement reports.

**Control run on the stand** (200-unit lot, three contracts):

| Contract | Amount (EUR) | Result |
| --- | --- | --- |
| Escrow DvP (ESC) | 48 000,00 | paid automatically on acceptance in the licensed geofence "Madrid, ES" |
| Installment, 90 days (INS) | 24 000,00 | tranche 7 200,00 opened at 25 % verified sell-through (50 % → 7 200,00; 75 % → 9 600,00) |
| Retro-bonus pool (BON) | 2 400,00 | 960,00 accrued for 80 redemptions in the allowed country; 240,00 blocked for 20 "grey" redemptions |

**Works now / roadmap** (Section 5 of the document):

| Works now (demo-MVP on the stand) | Roadmap (production for a client) |
| --- | --- |
| Batch issuance, print-manifest, scratch codes, one-time redemption (409) | Hierarchical aggregation "pack → carton → pallet" in open codes |
| Custody transfers with geofences, `custody_mismatch` flags, WGS84 geodesic zones | Signed scanner fleet rollout, impossible-travel detection |
| Finance contour: escrow DvP, installments, retro-bonuses; no double payouts | Moving the settlement ledger into the node's financial sidechain (RocksDB, consensus) |
| Double-entry ledger with SHA-256 hash chain and checkpoints | L1 anchoring of ledger checkpoints: `BATCH_SIDECHAIN_CHECKPOINT` + SCP2 (protocol ready, activation per network upgrade plan) |
| REST integration accounting ↔ finance (accounting is the source of truth) | Operations quorum (M-of-N, HSM), API authentication |
| Settlement reports JSON + CSV (Excel-compatible), factory/finance panels | Bank/payment gateway and ERP integration; multilateral contracts (3+ parties) |
| Authenticity web checker (stand) | Public checker domain `check.geocoin.network`, mobile scenarios |

**Pilot phases (2–3 weeks).** (1) pick one or two SKUs (50 000–100 000
packs) with high counterfeit or diversion risk; (2) generate protected labels
and hand variable-print data to the client's pharma printer (labelgen /
print-manifest); (3) deploy both contours, distributor geofences, public
checker domain, personalize the factory panel; (4) launch and monitor —
shipments, scan panel, territorial alerts, settlement reports. Success
criterion: full traceability from printer to pharmacy, the first
automatically calculated settlement report, and documented "grey" redemption
blocks.

Linked docs: [FINANCE_MVP_RU.md](docs/FINANCE_MVP_RU.md),
[PARTS_REGISTRY_MVP_RU.md](docs/PARTS_REGISTRY_MVP_RU.md).

## Isolated node

**Dev-nets are a development-time safety measure only.** The `load`
(`degree-load`) network has its own P2P port 23030, RPC 23033 and data
directory `./data/loadnet`; nothing ever connects to the mainnet `degree`
during development. On deployment the backend attaches to a mainnet client
node via RPC (same API). The node binary and static libraries are taken from
the main repository (`GEOCOIN_REPO`, default `../GeoCoin` — a sibling checkout)
read-only — GeoCoin itself is never modified: this is B2B software built
*on top of* the chain, not a fork or a consensus participant.

## Status

The three accounting-contour stages of the MVP pilot are **closed**:

1. **(a)** Anchoring to a real degree-load node: accounting sidechain
   (genesis → LOCK_DEPOSIT → REGISTER), batch/redemption checkpoints with
   SCA1 proofs, falcon-signed transactions.
2. **(б)** Custody chain: dealer geofences, "Factory → Dealer" transfers,
   custody_mismatch/custody_critical risk levels, custody events in the
   state_root of L1 checkpoints.
3. **(в)** Print profile: labelgen (vector PDF/SVG, public QR + scratch zone
   with the install code), print manifest for the print run.

On top of that, the **finance contour demo-MVP** (`services/finance`) is
closed: escrow DvP, sell-through installments, geo retro-bonuses, double-entry
ledger with checkpoints, factory panel and settlement reports, with tests.

A public showcase is deployed on mainnet: the `parts-units` accounting
sidechain is registered (`owner GEO1NVcbME…`), batch `batch-0001` is anchored,
and the checker runs in production mode with anchoring enabled (server
details and DNS TODOs live in the working memo, which is kept local and is
not part of the repository).

Target profile: **large manufacturers and brands of serialized products**
(prototype scale: 1,000,000 units); the backend is operated by the
manufacturer. Optional product-specific identifiers are hashed only with an
off-chain salt. Next steps — the "Дальше" section of the working memo
(print partner, Android wallet, freeze quorum, RocksDB, `/api/scan`
protection) and the finance roadmap in `docs/FINANCE_MVP_RU.md`.

---

## License

Proprietary, all rights reserved — see [LICENSE](LICENSE). Use, copying and
distribution require written permission from NoemaCrypt. Third-party
components keep their own licenses (Go module dependencies, MIT for
GeographicLib and liboqs).

## Русский

> **⚠ Прототип (демо-приложение).** Репозиторий — рабочий прототип для будущих
> бизнес-интеграций: референсная реализация конвейера выпуск → проверка →
> погашение → custody в сети GeoCoin. Регистр намеренно не привязан к отрасли:
> тот же реестр покрывает любые сериализованные товары (электроника, инструменты,
> косметика, запчасти, коллекционные предметы, документы, фармупаковка).
> Текущий B2B-профиль в клиентском документе — фармацевтическая дистрибуция.

**GeoCoin Parts — это B2B-прикладное ПО** (verification backend, генерация
батчей, печать этикеток, финансовый контур), работающее **как клиент сети
GeoCoin**: оно подключается к полному узлу GeoCoin по RPC, чтобы якорить
состояние реестра (batch_root, погашения, custody-события) на-цепи. Это не
часть консенсуса и не модификация софта ноды GeoCoin.

На этапе разработки backend подключается к **изолированным dev-сетям**
(`degree-load`, `degree-test`) со своими каталогами данных — рабочий mainnet
(`degree`) не затрагивается. При внедрении тот же код просто направляет RPC
на клиентский узел mainnet.

## Два контура

| Контур | Сервис | Что фиксирует |
| --- | --- | --- |
| Учётный (Модуль 1) | `services/backend` | выпуск партий, сканы, одноразовое погашение, custody-переводы с геозонами, риск-флаги, чекпоинты в L1 |
| Финансовый (Модуль 2) | `services/finance` | эскроу DvP, транши рассрочки по подтверждённому выбытию, ретро-бонусы, журнал двойной записи, settlement-отчёты |

Финансовый сервис читает учётный контур по REST
(`GET /api/batch/{id}/finance`) и превращает товарные события в финансовые
обязательства. Реальные платежи остаются вне контура: settlement-отчёт —
основание для бухгалтерии/банка.

## Модель

Основа защиты — криптография, а не поведенческие сигналы:

- **Секрет не покидает этикетку.** 128-битный код напечатан под скретч-слоем;
  на-цепи только `claim_hash = SHA-256("geocoin:parts:claim:v1" || unit_id ||
  code)`. Подделщик может скопировать публичный QR, но не узнает секрет, не
  вскрыв подлинную упаковку, — а завод печатает каждый код ровно один раз.
- **Одноразовое погашение («банкнота»).** Активация (первое погашение
  подлинным владельцем) сжигает единицу:
  код проверяется против `claim_hash` с Merkle-пруфом к `batch_root` и больше
  никогда не используется. Клонированная этикетка «умирает» в момент, когда
  владелец подлинника гасит свой код, — каждая следующая попытка погашения
  получает 409 «код уже был погашен».
- **Дополнительные аномалии** (risk engine): аномальная частота проверок и
  сканы вне геозон custody — помогают рано заметить фермы клонов, но лишь
  дополняют описанную хэш-основу.
- Минт партии через `batch_root` (Merkle), чекпоинты батчей/погашений/
  custody-событий якорятся в L1 через учётный сайдчейн.

## Содержание

| Путь | Назначение |
| --- | --- |
| `docs/PARTS_REGISTRY_MVP_RU.md` | План MVP: модель, компоненты, фазы, угрозы |
| `docs/FINANCE_MVP_RU.md` | Финансовый контур MVP: сценарии, API, угрозы, путь в прод |
| `docs/B2B_FOUNDATION_RU.md` | Контракт B2B-продуктов с L1 (policy, metadata hash, scope) |
| `docs/BLOCKCHAIN_CAPABILITIES_RU.md` | Возможности L1: NFT, сайдчейны, мультиподписи |
| `docs/CHECKPOINT_V3_ACTIVATION_RU.md` | План включения чекпоинтов v3 (metadata реестра) — заморожен до координированного обновления сети |
| `docs/checker-screenshot.png` | Скриншот web-checker |
| `docs/finance-screenshot.png` | Скриншот панели финансового контура (эскроу / рассрочки / бонусы, журнал) |
| `docs/cantabria-qr/` | Брендовые QR и ES-карточки презентации для пилота Cantabria Labs |
| `docs/cantabria-labels/` | Превью тиражных этикеток Cantabria Labs (`labelgen -brand cantabria`) |
| `schemas/` | Схемы метаданных (`com.geocoin.parts.unit/v1`, custody/v1, canonical CBOR) |
| `libs/merkle/` | Общий Merkle-модуль: потоковая редукция, canonical-паринг, пруфы, тесты |
| `services/provisioning/` | Потоковый генератор батчей: unit_id + claim_code (Base58), batch_root |
| `services/backend/` | Verification backend: API проверки/сканов/погашения/custody, risk engine, якорение в L1, встроенный web-checker |
| `services/finance/` | Финансовый контур (демо-MVP): эскроу DvP, рассрочка с траншами, ретро-бонусы, журнал двойной записи, панель завода, settlement-отчёты — [docs/FINANCE_MVP_RU.md](docs/FINANCE_MVP_RU.md) |
| `services/labelgen/` | Тиражный профиль печати: этикетки PDF/SVG (открытый QR + скретч-зона), print-manifest |
| `tools/falcon-signer/` | C++ подпись Falcon-512 для транзакций L1 (линкуется к стат. библиотекам GeoCoin) |
| `tools/batch-studio/` | GUI выпуска тиража (PySide6): обёртка над provision + labelgen, выгрузка партии на сервер без секретов |
| `scripts/` | Bootstrap ноды, mainnet-клиент, демо-циклы, печать этикеток |
| `config/` | Activation-манифесты изолированных сетей |
| `web-checker/` | План/README PWA-чекера (рабочий чекер вшит в backend через `go:embed`) |

## Быстрый старт

```bash
# Go 1.23: ~/.local/go/bin
bash scripts/bootstrap-node.sh        # нода degree-load + кошелёк + falcon-signer
bash scripts/demo-node-cycle.sh 1000  # полный цикл на реальной изолированной ноде:
#   генерация батча → genesis учётного сайдчейна → LOCK_DEPOSIT →
#   REGISTER_ACCOUNTING_SIDECHAIN → чекпоинт batch_root → custody
#   «Завод → Дилер Минск» → сканы (Минск/Борисов/Алматы) →
#   погашение → чекпоинт → проверка клонов
bash scripts/demo-cycle.sh 1000       # то же на mock-цепи, без ноды
bash scripts/demo-print.sh            # тираж этикеток (PDF/SVG) из батча
bash scripts/demo-finance-cycle.sh    # учётный + финансовый контуры:
#   партия 200 упаковок → эскроу / рассрочка / бонусы → приёмка → продажи →
#   серый экспорт → settlement-отчёты (JSON + CSV)
```

Остальные скрипты: `scripts/run-local-node.sh [load|test]` — изолированная
нода, `scripts/mainnet-client.sh {start|status|address|balance|stop}` —
mainnet-клиент (синхронизация без майнинга).

### Веб-панели

- Чекер: `http://127.0.0.1:8087/` — проверка товара, путь товара
  (Завод → дилер), вердикты (оригинал / серый импорт / критическая аномалия /
  уже погашена), панель погашения кодом под скретчем, страница партии
  `/batch/{id}`. Кнопка «Демо-скан» появляется только при запуске backend с
  `-demo-scan` (стенды). Флаг `-brand <имя>` переодевает чекер под клиента
  профилем из `services/backend/internal/api/web/brands/<имя>/` (вшит профиль
  `cantabria` — палитра Cantabria Labs, Cabin, испанский по умолчанию).
  Состояние (индекс единиц, погашения, сканы) лежит в Pebble — `-db <каталог>`,
  по умолчанию `<batches>/geocoin-db`; старые `spent-state.json` и
  `scans.jsonl` переносятся один раз при первом старте. Сканы ограничены
  окном на упаковку и адрес (`-scan-limit-unit`, `-scan-limit-ip`), подпись
  сканера включается флагом `-scan-key`.
- Панель финансового контура: `http://127.0.0.1:8091/` — KPI, договоры
  (эскроу / рассрочки / бонусы), прогресс траншей, журнал с хеш-цепочкой и
  чекпоинтами, скачивание settlement-отчётов. `-demo` добавляет кнопки
  симуляции для партии `DEMO-LOT-0001`.

## API backend (кратко)

| Метод | Путь | Описание |
| --- | --- | --- |
| GET | `/api/unit/{id}` | статус, счётчик сканов, risk score, флаги, custody-путь |
| GET | `/api/unit-by-code/{code}` | найти единицу по публичному коду |
| POST | `/api/scan` | фиксация скана `{unit_id, lat, lon, ts?, source?}`; лимиты по упаковке и адресу (429 `SCAN_RATE_LIMITED`, `Retry-After`), `401 SCAN_TOKEN_REQUIRED` при включённом `-scan-key` |
| POST | `/api/redeem` | погашение `{unit_id, claim_code}` |
| POST | `/api/custody/transfer` | передача партии «Завод → Дилер» с геозоной |
| POST | `/api/anchor` | якорение очереди погашений чекпоинтом L1 |
| GET | `/api/batch/{id}` | сводка по партии |
| GET | `/api/batch/{id}/finance` | источник для финансового контура: счётчики погашений, custody, список погашений (см. `docs/FINANCE_MVP_RU.md`) |
| GET | `/api/unit/{id}/proof` | Merkle-пруф против `batch_root` |

Веб-страницы того же бинарника: `/u/{id}`, `/r/{code}`, `/batch/{id}`.

Risk engine (дополнительный слой поверх хэш-основы): гео-скор 900 км/ч,
счётчик уникальных ячеек ~1 км за 24 ч, custody-геозоны дилеров (радиус
150–300 км + ISO-3166): `custody_mismatch` (жёлтый, серый импорт) и
`custody_critical` (красный, совмещён с признаками клонирования →
рекомендация freeze).

## API финансового контура (кратко)

`POST /api/finance/escrow`, `.../escrow/{id}/lock|release|cancel`,
`POST /api/finance/installment`, `.../installment/{id}/pay`,
`POST /api/finance/bonus`, `.../bonus/{id}/payout`,
`POST /api/finance/checkpoint`, `GET /api/finance/state`,
`GET /api/finance/contract/{id}`, `GET /api/finance/reports`,
`GET /reports/{file}`. Только для демо: `POST /api/finance/demo/transfer`,
`POST /api/finance/demo/redeem`. Полная таблица, статусные машины и угрозы —
в `docs/FINANCE_MVP_RU.md`.

Деньги — целочисленные минорные единицы (float запрещён); распределение
траншей всегда сходится точно в сумму договора. Проводки связаны хеш-цепочкой
(`h_i = SHA-256(h_{i-1} || canonical(entry_i))`); в демо чекпоинты локальные,
в проде — `BATCH_SIDECHAIN_CHECKPOINT` с SCP2-доказательствами.

## Клиентский документ: фарма B2B (v2, декабрь 2026)

Два клиентских документа на одном языке (исходники в `docs/proposal/`,
сборка — `scripts/build-proposal.py`):

- [GeoCoin-Parts-predlozhenie-RU.pdf](docs/GeoCoin-Parts-predlozhenie-RU.pdf) — русская деловая версия;
- [GeoCoin-Parts-propuesta-ES.pdf](docs/GeoCoin-Parts-propuesta-ES.pdf) — испанская деловая версия.

Техническое приложение с полным описанием протокола и его ограничений —
[GeoCoin-B2B-pharma-proposal-v3.pdf](docs/GeoCoin-B2B-pharma-proposal-v3.pdf)
(RU + ES; рядом исходник .md, DOCX и скриншоты стенда). Ключевые выписки:

**Проблема.** У фармрынка три риска сразу: фальсификат в аптечных сетях,
неконтролируемый переток препаратов между регионами («серый» экспорт) и
длинные циклы отсрочки платежей между производителями и дистрибьюторами.
Сегодня каждый закрывается отдельным, слабо связанным инструментом:
маркировкой, ручными аудитами, кредитными договорами. GeoCoin объединяет
физическую сериализацию и расчёты в один криптографический контур, где
товарное событие автоматически порождает финансовое обязательство.

**Модуль 1 (учётный).** Серия выпускается с якорем `batch_root`; код под
скретч-слоем гасится один раз; повторное погашение — 409. Каждая смена
владельца партии фиксируется с привязкой к лицензированной геозоне. Сканы
вне закреплённой территории поднимают `custody_mismatch` и прекращают
начисление бонусов (`blocked_units` / `blocked_money`). Приём сканов ограничен
скользящим окном по упаковке и по адресу сканера (`-scan-limit-unit`,
`-scan-limit-ip`, ответ 429 с `Retry-After`), координаты вне диапазона
отклоняются; подписанный токен сканера (`-scan-key`, заголовок `X-Scan-Token` —
HMAC-SHA256 от `unit_id|lat|lon|ts`, окно ±5 минут) включается, когда сканеры
выдаются аптекам. Детекция «невозможных перемещений» остаётся в дорожной карте.

**Модуль 2 (финансовый).** Протокол финансового сайдчейна реализован в ноде
GeoCoin (два профиля сайдчейнов, лимиты эмиссии, mint/redeem, депозиты
оператора LOCK/TOP_UP/UNLOCK/SLASH_DEPOSIT, чекпоинты с SCP2). Расчётная
логика — эскроу, транши, бонусы, отчёты — работает в `services/finance` как
демо-прототип с REST API, панелью завода и автоматическими
settlement-отчётами.

**Контрольный прогон на стенде** (партия 200 упаковок, три договора):

| Договор | Сумма (EUR) | Результат |
| --- | --- | --- |
| Эскроу DvP (ESC) | 48 000,00 | выплачен автоматически при приёмке в лицензированной геозоне «Мадрид, ES» |
| Рассрочка, 90 дней (INS) | 24 000,00 | транш 7 200,00 открыт при 25 % подтверждённого выбытия (50 % → 7 200,00; 75 % → 9 600,00) |
| Пул ретро-бонусов (BON) | 2 400,00 | начислено 960,00 за 80 погашений в разрешённой стране; заблокировано 240,00 по 20 «серым» погашениям |

**«Работает сейчас / в дорожной карте»** (раздел 5 документа):

| Работает сейчас (демо-MVP на стенде) | В дорожной карте (продакшн под клиента) |
| --- | --- |
| Эмиссия партий, print-manifest, скретч-коды, одноразовое погашение (409) | Иерархическая агрегация «упаковка → короб → паллета» в открытых кодах |
| Custody-переводы с геозонами, флаги `custody_mismatch`, геодезия WGS84 | Раскатка подписанных сканеров, детекция «невозможных перемещений» |
| Финансовый контур: эскроу DvP, рассрочка с траншами, ретро-бонусы; запрет двойных выплат | Перенос журнала расчётов в финансовый сайдчейн ноды (RocksDB, консенсус) |
| Журнал двойной записи с хеш-цепочкой SHA-256 и локальными чекпоинтами | L1-якорение чекпоинтов журнала: `BATCH_SIDECHAIN_CHECKPOINT` и SCP2 (протокол готов, включение — по плану обновления сети) |
| REST-интеграция финансового и учётного контуров (источник истины — учётный контур) | Operations quorum (M-of-N, HSM), аутентификация API |
| Settlement-отчёты JSON и CSV (Excel-совместимые), панели завода и финансиста | Интеграция с банковскими/платёжными шлюзами и ERP; многосторонние договоры (3+ стороны) |
| Веб-чекер подлинности (стенд) | Публичный домен чекера `check.geocoin.network`, мобильные сценарии |

**Фазы пилота (2–3 недели).** (1) выбрать одну-две товарные позиции
(50 000–100 000 упаковок) с высоким риском фальсификации или перетока;
(2) сгенерировать защищённые этикетки и передать в фарм-типографию клиента
данные переменной печати (labelgen / print-manifest); (3) развернуть оба
контура, геозоны дистрибьюторов, публичный домен чекера, персонализировать
панель завода; (4) запуск и мониторинг: отгрузки, панель сканов,
территориальные алерты, расчётные отчёты. Критерий готовности: полная
трассируемость позиции от типографии до аптеки, первый автоматически
рассчитанный settlement-отчёт и зафиксированные кейсы блокировки «серых»
погашений.

Связанные документы: [FINANCE_MVP_RU.md](docs/FINANCE_MVP_RU.md),
[PARTS_REGISTRY_MVP_RU.md](docs/PARTS_REGISTRY_MVP_RU.md).

## Изолированная нода

**Изолированные сети — только мера безопасности разработки.** Сеть `load`
(`degree-load`) имеет собственные P2P-порт 23030, RPC 23033 и каталог данных
`./data/loadnet`; в процессе разработки ничего не подключается к mainnet
`degree`. При внедрении backend подключается к клиентскому узлу mainnet по
RPC (тот же API). Бинарник ноды и статические библиотеки берутся из основного
репозитория (`GEOCOIN_REPO`, по умолчанию `../GeoCoin` — соседний чекаут) только
на чтение — GeoCoin не модифицируется: это B2B-ПО *поверх* цепи, не форк и
не участник консенсуса.

## Статус

Три этапа учётного контура MVP **закрыты**:

1. **(a)** Якорение в реальную ноду degree-load: учётный сайдчейн
   (genesis → LOCK_DEPOSIT → REGISTER), чекпоинты батчей/погашений с
   SCA1-доказательствами, falcon-подпись транзакций.
2. **(б)** Custody-цепочка: геозоны дилеров, переходы «Завод → Дилер»,
   риск-уровни custody_mismatch/custody_critical, custody-события в
   state_root чекпоинтов L1.
3. **(в)** Тиражный профиль печати: labelgen (векторный PDF/SVG, открытый QR
   + скретч-зона с кодом установки), print-manifest для сверки тиража.

Поверх этого закрыт **демо-MVP финансового контура** (`services/finance`):
эскроу DvP, рассрочка с траншами по выбытию, гео-ретро-бонусы, журнал двойной
записи с чекпоинтами, панель завода и settlement-отчёты, с тестами.

Публичная витрина развёрнута в mainnet: учётный сайдчейн `parts-units`
зарегистрирован (owner `GEO1NVcbME…`), партия `batch-0001` заякорена, чекер
работает в прод-режиме с включённым якорением (детали сервера и TODO по DNS —
в рабочем мемо, он хранится локально и в репозиторий не входит).

Целевой профиль: **крупные производители и бренды сериализованных товаров**
(масштаб прототипа: 1 000 000 единиц); backend эксплуатирует производитель.
Опциональные отраслевые идентификаторы (серийный номер, номер агрегата) -
только хеш с off-chain солью. Следующие шаги — раздел «Дальше» в рабочем мемо
(типография, Android-кошелёк, freeze-кворум, RocksDB, защита `/api/scan`) и
дорожная карта финансового контура в `docs/FINANCE_MVP_RU.md`.

## Лицензия

Проприетарная, все права сохранены — см. [LICENSE](LICENSE). Использование,
копирование и распространение — только с письменного разрешения NoemaCrypt.
Сторонние компоненты остаются на своих лицензиях (зависимости Go, MIT для
GeographicLib и liboqs).
