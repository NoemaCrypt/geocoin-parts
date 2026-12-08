# Schema: com.geocoin.parts.unit / v1

Статус: ACTIVE (фаза 1–2, Rust workspace). Канонизация on-chain метаданных —
deterministic CBOR (см. `docs/B2B_FOUNDATION_RU.md`, раздел 3). Изменение смысла
поля → новая версия схемы; опубликованные версии не меняются.

## Поля единицы

| Поле | Тип | Описание |
| --- | --- | --- |
| `unit_id` | bytes (32) | Публичный идентификатор единицы (256 бит, 32 байта / 64 строчных hex-символа, `OsRng`); в QR и в цепи |
| `claim_hash` | bytes (32) | `SHA-256("geocoin:parts:claim:v1" \|\| unit_id_32B \|\| canonical_claim_code_utf8)` (дефисы и пробелы удалены; каноническая длина 24 символа Base58, 128 бит энтропии); единственное хранимое представление секрета |
| `batch_id` | bytes (32) | `SHA-256("geocoin:parts:batch:v1" \|\| batch_root_32B \|\| u32_be(len(label)) \|\| label_utf8)` — криптографически привязан к `batch_root` и метке партии (`batch.json` содержит `"schema_version": 1`) |
| `status` | enum | `draft, issued, in_transit, in_stock, redeemed, flagged, frozen, void` |
| `custodian` | bytes (32) | GEO-адрес текущего звена custody |
| `issued_at` | uint64 | Unix-время минта |
| `redeemed_at` | uint64, optional | Время погашения |

## Дерево Меркла партии (`crates/merkle`)

- Лист:
  `leaf = SHA-256("geocoin:parts:leaf:v1" || unit_id_bytes || claim_hash_32B)`
- Внутренний узел (каноническое лексикографическое упорядочение по всем **32 байтам**):
  `parent(a, b) = SHA-256("geocoin:parts:node:v1" || min32(a, b) || max32(a, b))`
- Нечётный узел на уровне поднимается на следующий уровень без дублирования
  (защита от CVE-2012-2459 / duplicate-leaf collision).
- Максимальная глубина доказательства при верификации: `MAX_PROOF_DEPTH = 64`.
- Корень чекпоинта состояния (`state_root` в `crates/backend`):
  `SHA-256("geocoin:parts:state:v1" || lp(prev_anchor_root) || u64_be(len(events)) || event_hash_0 || ... || u64_be(len(batches)) || ("geocoin:parts:batch:v1" || batch_id_32B || batch_root_32B)*)`,
  где `lp(x) = u32_be(len(x)) || x`, партии отсортированы детерминированно по `batch_id`,
  а для каждого накопленного события (погашения или custody-перевода):
  `event_hash = SHA-256("geocoin:parts:event:v1" || lp(kind) || lp(target) || lp(payload_json) || i64_be(ts))`.

## Хеш метаданных

Формат кодирования согласно `docs/B2B_FOUNDATION_RU.md` (раздел 3): все UTF-8 строки и
`canonical_payload` предваряются длиной `CompactSize`, а `schema_version` кодируется как `uint32 LE`:

`metadata_hash = SHA-256("geocoin:b2b:metadata:v1" || network_id || tenant_id ||
object_type || schema_id || schema_version || canonical_payload)`
— `schema_id = com.geocoin.parts.unit`.

## Схема custody-события: com.geocoin.parts.custody / v1

| Поле | Тип | Описание |
| --- | --- | --- |
| `unit_batch` | bytes (32) | `unit_id` или `batch_id` (передача партией) |
| `from_addr` | bytes (32) | Отправитель |
| `to_addr` | bytes (32) | Получатель |
| `dealer_id` | string | Идентификатор дилера/склада |
| `country` | string (2) | ISO-3166 alpha-2 страны региона |
| `geo_hash` | bytes (32) | Хеш координат склада (координаты — off-chain) |
| `radius_km` | uint32 | Допустимый регион: радиус 150–300 км вокруг склада |
| `ts` | uint64 | Время передачи |

Геозона вместо точки: покупатель в соседнем городе не получает ложного
срабатывания; скан вне радиуса — `custody_mismatch` (жёлтый «серый импорт»),
совмещённый с гео-скоростью/аномальным счётчиком — `custody_critical` (красный,
рекомендация freeze). Реализация — `crates/backend` (runtime реестра, ACID-хранилище
SQLite WAL `geocoin-backend.sqlite`), все события включаются в `state_root` чекпоинтов.

## Валидатор (сайдчейн)

- `unit_id` уникален в сети.
- Переходы статуса: `issued→in_transit→in_stock→redeemed`;
  `any→flagged|frozen|void` — только по авторизации policy (freeze quorum).
- Burn: witness содержит `claim_code`, валидатор канонизирует его (удаляет дефисы и пробелы) и проверяет
  `SHA-256("geocoin:parts:claim:v1" || unit_id_32B || canonical_claim_code_utf8) == claim_hash`
  (сравнение за постоянное время).
- Минт батча: подпись mint quorum, проверка Membership в `batch_root`,
  `batch_size ≤ MAX_BATCH` (цель ~10 000).
