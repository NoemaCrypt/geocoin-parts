# backend — verification backend + mock-цепь (Фаза 0)

Публичный API проверки по `unit_id`, relay погашения, счётчик сканов,
гео-скор, Merkle-пруфы против `batch_root`.

## Запуск

```bash
# батч (если ещё не сгенерирован) — см. ../provisioning
go build -o ../../provisioning-out/backend ./cmd/backend
../../provisioning-out/backend \
  -batches ../../provisioning-out \
  -log ../../provisioning-out/scans.jsonl \
  -addr 127.0.0.1:8087
# web-checker: http://127.0.0.1:8087/
```

Флаг `-demo-scan` включает кнопку «Демо-скан» в web-checker (стенды и
показы). В прод-режиме кнопка вырезается из HTML на сервере: публичный
чекер не должен уметь фальсифицировать сканы, по которым risk engine
считает риск.

Либо полный цикл разом: `bash scripts/demo-cycle.sh` из корня репозитория.

## Бренд-профили чекера

`-brand <имя>` переодевает web-checker под клиента: подключает
`web/brands/<имя>/brand.css` и `brand.js` (раздаются по `/brand/…`).
Бренд задаёт палитру, шрифты, логотип-локап, дефолтную локаль/тему и
переформулировки текстов; логика проверки, API и i18n-ключи общие.

```bash
./backend -batches ../../provisioning-out -brand cantabria -addr 127.0.0.1:8087
```

Вшитый профиль — `cantabria` (Cantabria Labs: бирюзовая корпоративная
палитра `#165c7d`, Cabin, светлая тема, испанский по умолчанию).
Новый профиль = каталог `web/brands/<имя>/` с `brand.css`, `brand.js`,
`favicon.svg` (и своими шрифтами); без `-brand` чекер остаётся в
исходном оформлении GeoCoin Parts.

## API

| Метод | Путь | Описание |
| --- | --- | --- |
| GET | `/api/unit/{id}` | статус, счётчик сканов, risk score, флаги |
| POST | `/api/scan` | `{unit_id, lat, lon, ts?, source?}` — фиксация скана |
| GET | `/api/unit/{id}/proof` | Merkle-прут против `batch_root` |
| POST | `/api/redeem` | `{unit_id, claim_code}` — погашение |

## Что mock, что прод

- Состояние батчей — в памяти, лог сканов — JSONL-файл. На проде — RocksDB
  сайдчейна и индексы, а `batch_root` якорится чекпоинтами в L1.
- Погашение проверяет `claim_code` против `claim_hash` и Merkle-принадлежность
  батчу — логика совпадает с будущей консенсусной (вариант «А»).
- Гео-скор — ортодромия на сфере; на проде заменить на GeographicLib WGS84.
