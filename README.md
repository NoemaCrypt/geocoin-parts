# GeoCoin Parts — Anti-Counterfeit Registry & Financial Contour (Pure Rust)

## English

> **⚠ Prototype / Reference B2B Platform.** This repository is a working
> implementation of the issuance → verification → redemption → custody →
> settlement pipeline on top of the GeoCoin network. It is product-agnostic
> (pharma packaging, cosmetics, spare parts, electronics, tools, collectibles).

**GeoCoin Parts** is B2B application software built as a single **100% pure-Rust
Cargo workspace** (`edition = 2024`, MSRV `1.85`, `unsafe_code = "forbid"`,
bundled ACID SQLite WAL, zero C/C++/Python/Go files) that acts as a client of a
GeoCoin full node over JSON-RPC to anchor registry state (`batch_root`,
redemptions, custody events) on-chain. It is not part of L1 consensus and does
not modify the GeoCoin node codebase.

During development, the backend connects only to isolated dev-nets
(`degree-load`, `degree-test`) with their own data directories, leaving
mainnet (`degree`) untouched.

### Two Contours

| Contour | Crate / Binary | Responsibilities |
| --- | --- | --- |
| Accounting (Module 1) | `crates/backend` (`backend`) | Batch loading, unit verification, scan rate-limiting & HMAC scanner tokens, one-time redemption, custody transfers with geofences, risk engine, L1 anchoring, embedded multilingual web checker (`rust-embed`) |
| Finance (Module 2) | `crates/finance` (`finance`) | Escrow DvP, sell-through installment tranches, geo-fenced retro-bonuses, double-entry hash-chained SQLite WAL ledger with O(1) balances & indexed settlement reports (JSON + CSV), embedded multilingual factory panel |

### Cryptographic Model

- **The secret never leaves the label.** A 128-bit claim code (`OsRng`) is
  printed under a scratch layer (both as a `#fragment` QR URL
  `<origin>/r#u=<unit>&c=<code>` so the secret never hits HTTP logs or
  `Referer`, and as a 24-char Bitcoin Base58 code grouped 4×6 without
  `0/O/I/l`). Hyphens and spaces are stripped before hashing; only
  `claim_hash = SHA-256("geocoin:parts:claim:v1" || unit_id_32B || canonical_claim_code)`
  is stored in `units.csv` and verified in constant time.
- **Canonical 32-byte Merkle (`crates/merkle`).**
  `leaf = SHA-256("geocoin:parts:leaf:v1" || unit_id || claim_hash)`,
  `parent = SHA-256("geocoin:parts:node:v1" || min32(a, b) || max32(a, b))`,
  odd node promoted upward (immune to duplicate-leaf collisions), `MAX_PROOF_DEPTH = 64`.
- **Content-bound `batch_id`.**
  `batch_id = SHA-256("geocoin:parts:batch:v1" || batch_root || u32_be(len(label)) || label)`.
- **Full checkpoint commitment (`state_root`).** Every L1 checkpoint chains
  the previous `last_anchor_root`, hashes every pending redemption and custody
  event (`geocoin:parts:event:v1`), and commits all deterministically sorted
  `(batch_id, batch_root)` pairs.
- **Pure-Rust Falcon-512 L1 signing (`crates/falcon-signer`).** PQClean
  Falcon-512 CLEAN with self-contained `Zeroizing` FIPS-202 SHAKE256, 40 KiB
  pre-allocated sampling arena, `PR_SET_DUMPABLE=0`, `--key-stdin`/`--key-fd`,
  and full GeoCoin L1 transaction codec (all 7 owner-signed sidechain tx types).
- **Secondary risk signals (`crates/core/src/risk.rs`).** WGS84 great-circle
  geo-velocity (`> 900 km/h`, simultaneous clones `dt == 0`, plus a 200 s
  sliding burst window catching ping-pong baseline resets), unique ~1 km cells
  in 24 h, and dealer custody geofences (`custody_mismatch` /
  `custody_critical`). Pre-transfer factory scans are ignored after custody handoff.

### Repository Layout

| Path | Purpose |
| --- | --- |
| `Cargo.toml` | Unified pure-Rust Cargo workspace (10 crates, `edition = 2024`, `unsafe_code = "forbid"`, strict clippy lints) |
| `crates/merkle/` | Streaming Merkle tree, 32-byte canonical pairing, inclusion proofs |
| `crates/core/` | Shared crypto, exact `Money(i64)`, WGS84 risk engine, DTOs, CSV/path/atomic-IO helpers, shared HTTP security & web assets (`server` feature + `assets/`) |
| `crates/provisioning/` | Streaming batch generator (`provision`): atomic publish of `batch.json`, `units.csv`, private `0600` `secrets.tsv` |
| `crates/labelgen/` | Vector PDF/SVG label generator (`labelgen`), brand profiles (`geocoin`, `cantabria`), zeroized secret buffers, sanitized `print-manifest.csv` |
| `crates/qr-studio/` | Branded SVG QR generator (`qr-studio`, auto-`0600` & redacted logs for `--stdin`/`--url-file`) |
| `crates/batch-studio/` | Print-run CLI & local web studio (`batch-studio` on `127.0.0.1:8095`): generate → labels → row-validated hash-only stage → SSH key-only deploy → zero-overwrite `shred` |
| `crates/backend/` | Accounting & verification backend (`backend`, SQLite WAL + L1 anchorer + embedded web checker) |
| `crates/finance/` | Financial contour (`finance`, modular SQLite WAL engine: `ledger`, `reconcile`, `reports` + embedded panel) |
| `crates/parts-ops/` | Pure-Rust scripting helper (`parts-ops`: JSON, CSPRNG tokens, ordered JSON-RPC builder, streaming redeem, bundled SQLite) |
| `crates/falcon-signer/` | Pure-Rust PQClean Falcon-512 CLEAN offline signer (`falcon-signer`) & GeoCoin L1 tx codec |
| `scripts/` | Isolated node bootstrap, mainnet client, E2E demo scripts, label print script (pure bash + `parts-ops`, zero Python/jq) |
| `config/` | Activation manifests for isolated networks (`testing-loadnet`, `testing-testnet`) |
| `schemas/` | `com.geocoin.parts.unit/v1` and custody schemas |
| `docs/` | Architecture, MVP plans, financial contour spec, Checkpoint v3 activation runbook, screenshots |

### Build, Test & Quick Start

Requires Rust `1.85+` (edition 2024). SQLite is compiled from bundled source
(`rusqlite` `bundled` feature) — no external database or build tools required.

```bash
# Format check, strict lints (all features), unit/integration tests, release build
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
cargo build --release --workspace

# End-to-end demos (all write to demo-out/ and clean up background processes)
bash scripts/demo-cycle.sh 1000                                    # provision + backend + geo-risk + redeem
bash scripts/demo-print.sh demo-out/cycle/batch-0001 12 cantabria  # vector PDF/SVG labels + manifest
bash scripts/demo-finance-cycle.sh                                 # backend + finance: escrow / installment / bonus / grey export
bash scripts/demo-finance-cycle.sh --keep-running                  # keep UIs open on 127.0.0.1:{8087,8091}

# Branded QR generator (auto-private 0600 on stdin)
printf 'https://check.geocoin.network\n' | cargo run --release -p geocoin-parts-qr-studio -- --stdin --out demo-out/qr.svg

# Print-run studio (CLI & local loopback web UI)
cargo run --release -p geocoin-parts-batch-studio -- serve
cargo run --release -p geocoin-parts-batch-studio -- shred --batch-dir <dir> --labels-dir <dir>

# Isolated GeoCoin dev-net (requires sibling ../GeoCoin checkout)
bash scripts/bootstrap-node.sh
bash scripts/demo-node-cycle.sh 1000
```

### Web Panels & Security Defaults

All HTTP services (`backend`, `finance`, `batch-studio`) share `geocoin_parts_core::server`:
hardened security headers (`CSP`, `X-Frame-Options: DENY`, `Permissions-Policy`,
`COOP`/`CORP`), strict `Content-Type: application/json` + `Sec-Fetch-Site` +
`Origin` CSRF checks, loopback `Host` allowlist guard against DNS rebinding on
unauthenticated dev/demo stands, and graceful `SIGINT`/`SIGTERM` shutdown.

- **Web Checker (`http://127.0.0.1:8087/`)**: product authenticity, custody
  journey, risk verdicts, `#fragment` scratch-code redemption, `/batch/{id}`.
  Multilingual (`RU / EN / DE / ES / ZH`), brandable with `--brand cantabria`.
  - Loopback binding by default (`--addr 127.0.0.1:8087`; refuses non-loopback
    binding when `--allow-insecure-dev-admin` is enabled without a token).
  - Admin/finance endpoints (`POST /api/custody/transfer`, `POST /api/anchor`,
    `GET /api/batch/{id}/finance`) require `Authorization: Bearer <token>` via
    `--admin-token-file` / `GEOCOIN_ADMIN_TOKEN`.
  - Scan & redeem protection: sliding-window limits (`--scan-limit-unit`,
    `--scan-limit-ip`, `--redeem-limit-ip`), optional HMAC replay-protected
    scanner tokens (`--scan-key-file`), fail-closed trusted proxy CIDR allowlist
    (`--trusted-proxies`).
- **Finance Panel (`http://127.0.0.1:8091/`)**: KPIs, escrow / installment /
  bonus contracts, double-entry hash-chained SQLite ledger, checkpoints,
  settlement reports (JSON + CSV).
  - Protected by `--admin-token-file` / `GEOCOIN_FINANCE_TOKEN` (or loopback-only
    `--demo` / `--allow-insecure-dev`). Rejects JSON floats for monetary amounts,
    fails closed (`502 SOURCE_UNAVAILABLE`) on `bonus/{id}/close` if the backend
    is unreachable, and requires HTTPS for non-loopback backend URLs with a
    Bearer token unless `--allow-insecure-backend-http` is explicitly set.

![GeoCoin Parts web checker](docs/checker-screenshot.png)

![GeoCoin Parts finance contour panel — KPIs in EUR, contract balances and the ledger hash chain](docs/finance-screenshot.png)

### License

Proprietary, all rights reserved — see [LICENSE](LICENSE). Third-party
components retain their respective licenses (Rust crate dependencies; MIT for
the PQClean Falcon-512 CLEAN reference tables/algorithms ported in `crates/falcon-signer`).

---

## Русский

> **⚠ Прототип / референсная B2B-платформа.** Репозиторий содержит рабочую
> реализацию конвейера выпуск → проверка → погашение → custody → расчёты
> поверх сети GeoCoin. Архитектура универсальна для любых сериализованных
> товаров (фармацевтика, косметика, автозапчасти, электроника, инструмент).

**GeoCoin Parts** — единый **100% pure-Rust Cargo workspace** (`edition = 2024`,
MSRV `1.85`, `unsafe_code = "forbid"`, встроенный ACID SQLite WAL, без C/C++/Python/Go),
работающий как клиент полного узла GeoCoin по JSON-RPC для якорения корней
партий, погашений и custody-событий в L1. Код ноды GeoCoin при этом не модифицируется.

### Два контура

| Контур | Крейт / бинарник | Функции |
| --- | --- | --- |
| Учётный (Модуль 1) | `crates/backend` (`backend`) | Загрузка партий, проверка упаковок, лимиты сканов и HMAC-токены сканера, одноразовое погашение, custody-геозоны, risk engine, якорение в L1, встроенный мультиязычный web-checker (`rust-embed`) |
| Финансовый (Модуль 2) | `crates/finance` (`finance`) | Эскроу DvP, рассрочка с траншами по выбытию, ретро-бонусы с блокировкой серого экспорта, журнал двойной записи с хеш-цепочкой в SQLite WAL, O(1)-балансы и индекс settlement-отчётов (JSON + CSV), встроенная панель завода |

### Структура репозитория

| Путь | Назначение |
| --- | --- |
| `Cargo.toml` | Единый pure-Rust workspace (10 крейтов, `edition = 2024`, `unsafe_code = "forbid"`, строгие clippy-линты) |
| `crates/merkle/` | Потоковый Меркл (32-байтовый канонический парер, защита от duplicate-leaf, пруфы) |
| `crates/core/` | Общая криптография, точные деньги `Money(i64)`, WGS84 risk engine (с 200-секундным окном burst-защиты), DTO, санитайзеры CSV/путей, общий HTTP security-слой и общие UI-ассеты (`server` + `assets/`) |
| `crates/provisioning/` | Потоковый генератор партий (`provision`): атомарная публикация `batch.json`, `units.csv` и приватного `0600` `secrets.tsv` |
| `crates/labelgen/` | Векторный генератор PDF/SVG-этикеток (`labelgen`), профили брендов (`geocoin`, `cantabria`), zeroize секретных буферов, `print-manifest.csv` |
| `crates/qr-studio/` | Генератор брендированных SVG-QR (`qr-studio`, авто-`0600` и скрытие URL в логах для `--stdin`/`--url-file`) |
| `crates/batch-studio/` | CLI и локальный веб-интерфейс выпуска тиража (`batch-studio`, `127.0.0.1:8095`): генерация → этикетки → построчная валидация и hash-only staging → SSH-деплой по ключам → зануляющий шредер `shred` |
| `crates/backend/` | Учётный backend (`backend`, SQLite WAL + L1-якорение + встроенный web-checker) |
| `crates/finance/` | Финансовый контур (`finance`, модульный движок SQLite WAL `ledger`/`reconcile`/`reports` + встроенная панель) |
| `crates/parts-ops/` | Pure-Rust утилита для операционных и демо-скриптов (`parts-ops`: JSON, CSPRNG-токены, RPC-конструктор, потоковый redeem, встроенный SQLite) |
| `crates/falcon-signer/` | Офлайн-подписант Falcon-512 на чистом Rust (`falcon-signer`: PQClean CLEAN, собственный `Zeroizing` FIPS-202 SHAKE256, 40 KiB арена без аллокаций, `--key-stdin`/`--key-fd`, `PR_SET_DUMPABLE=0`, кодек всех 7 owner-signed типов транзакций GeoCoin L1) |
| `scripts/` | Bootstrap изолированной ноды, mainnet-клиент, E2E-демо, печать этикеток (чистый bash + `parts-ops`, без Python/jq) |
| `config/`, `schemas/`, `docs/` | Манифесты тестовых сетей, схемы данных, документация MVP и план активации Checkpoint v3 |

### Сборка и быстрый старт

Требуется Rust `1.85+` (edition 2024). SQLite компилируется встроенно
(`rusqlite` с фичей `bundled`) — внешние БД и сборочные утилиты не нужны.

```bash
# Форматирование, строгий clippy (все фичи), тесты и release-сборка
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
cargo build --release --workspace

# Сквозные демо-сценарии (пишут в demo-out/ и чисто останавливают процессы)
bash scripts/demo-cycle.sh 1000
bash scripts/demo-print.sh demo-out/cycle/batch-0001 12 cantabria
bash scripts/demo-finance-cycle.sh
bash scripts/demo-finance-cycle.sh --keep-running   # оставить панели на 127.0.0.1:{8087,8091}

# Генерация брендированного QR (авто-приватный режим 0600 со stdin)
printf 'https://check.geocoin.network\n' | cargo run --release -p geocoin-parts-qr-studio -- --stdin --out demo-out/qr.svg

# Студия выпуска тиражей (веб-UI на 127.0.0.1:8095 + CLI)
cargo run --release -p geocoin-parts-batch-studio -- serve
cargo run --release -p geocoin-parts-batch-studio -- shred --batch-dir <dir> --labels-dir <dir>

# Изолированная dev-нода GeoCoin (требует соседний чекаут ../GeoCoin)
bash scripts/bootstrap-node.sh
bash scripts/demo-node-cycle.sh 1000
```

### Основные API-эндпоинты

- **Backend (`127.0.0.1:8087`)**: `GET /healthz`, `GET /api/unit/{id}`,
  `GET /api/unit/{id}/proof`, `GET /api/unit-by-code/{code}`,
  `POST /api/scan`, `POST /api/redeem`, `GET /api/batch/{id}`,
  `GET /api/batch/{id}/finance` *(Bearer)*, `POST /api/custody/transfer` *(Bearer)*,
  `POST /api/anchor` *(Bearer)*.
  Веб-маршруты: `/`, `/u/{id}`, `/r#u=<unit>&c=<code>`, `/batch/{id}`.
- **Finance (`127.0.0.1:8091`)**: `GET /healthz`, `GET /api/finance/state`,
  `GET /api/finance/contract/{id}`, `POST /api/finance/escrow`,
  `POST /api/finance/escrow/{id}/lock|release|cancel`,
  `POST /api/finance/installment`, `POST /api/finance/installment/{id}/pay`,
  `POST /api/finance/bonus`, `POST /api/finance/bonus/{id}/payout|close`,
  `POST /api/finance/checkpoint`, `GET /api/finance/reports`, `GET /reports/{file}`.
  Подробности — в [docs/FINANCE_MVP_RU.md](docs/FINANCE_MVP_RU.md).

### Лицензия

Проприетарная, все права сохранены — см. [LICENSE](LICENSE). Сторонние
компоненты сохраняют собственные лицензии (зависимости Rust; MIT для
таблиц и алгоритмов PQClean Falcon-512 CLEAN, портированных в `crates/falcon-signer`).
