# Памятка о ходе работ над GeoCoin Parts (реестр автозапчастей)

Последнее обновление: 2026-12-04

## Цель

MVP системы защиты автозапчастей от подделки на базе GeoCoin: модель «банкноты»
(UTXO / one-time claim), публичная проверка коробки, гео-аномалии, chain of
custody на учётном сайдчейне. GeoCoin Parts — B2B-прикладное ПО, работающее
клиентом сети GeoCoin (якорение по RPC к полному узлу; консенсус и софт ноды
не модифицируются). Разработка ведётся на изолированных dev-сетях
(`../GeoCoin` — соседний чекаут, используется только на чтение) — рабочий mainnet
не затрагивается; при внедрении тот же код направляется на клиентский узел
mainnet.

## Исходная точка

- Приватный репозиторий `NoemaCrypt/geocoin-parts` (SSH, аккаунт `matbar14`).
- План MVP: `docs/PARTS_REGISTRY_MVP_RU.md`; принятые решения — раздел 7
  (двойной формат кода, опциональные номера — только хеш с off-chain солью,
  backend завода,
  доказательный якорь, целевой профиль пилота: OEM automotive в масштабе
  Porsche (1 000 000 единиц)).
- Схемы: `schemas/parts-unit-v1.md` (`com.geocoin.parts.unit/v1`, custody-события,
  правила валидатора, минт батча через `batch_root`).
- Инструменты: Go 1.23.4 (`~/.local/go/bin`), ссылка на ноду из основного репозитория.

## Выполнено

- Создан приватный репозиторий, перенесены план и ссылочные документы
  (`B2B_FOUNDATION_RU.md`, `BLOCKCHAIN_CAPABILITIES_RU.md`), манифесты
  изолированных сетей в `config/`, каркас сервисов.
- Фаза 0 (коммит `5be8b0d`, Go):
  - `libs/merkle` — общий модуль Merkle-дерева: потоковая редукция уровней через
    файлы (bufio), canonical-паринг, офлайн-проверка пруфов; тесты на
    n = 1…1000, включая нечётные уровни (найден и исправлен баг «EOF на хвосте»).
  - `services/provisioning/cmd/provision` — потоковый генератор батчей:
    CSPRNG unit_id + 128-битный секрет, `claim_hash =
    SHA-256("geocoin:parts:claim:v1" || unit_id || code)`, Base58-код с
    группировкой по 6 без 0/O/I/l, QR-payload, экспорт `units.csv` /
    `secrets.tsv` / `batch.json`.
  - `services/backend` — verification backend + mock-цепь:
    - проверка погашения совпадает с будущей консенсусной: witness `claim_code`
      против `claim_hash` + Merkle-принадлежность `batch_root`;
    - счётчик сканов (уникальные ячейки ~1 км за 24 ч; сканы дилера не
      завышают), гео-скор 900 км/ч (ортодромия; на проде GeographicLib WGS84),
      JSONL-лог append-only;
    - API: `GET /api/unit/{id}`, `POST /api/scan`, `GET /api/unit/{id}/proof`,
      `POST /api/redeem`; web-checker вшит в бинарник (go:embed).
  - `scripts/demo-cycle.sh` — полный цикл на тестовом батче 1000 единиц:
    скан (Минск) → гео-аномалия (Алматы, 2 ч; risk 50, flag `geo_velocity`) →
    погашение → клоны получают HTTP 409 «Код уже был погашен».
    Цикл проверен, репозиторий запушен.
- Найденные и закрытые дефекты: Base58 регистрочувствителен (ранний ToUpper в
  redeem ломал код); web-checker переехал в `internal/api/web` (go:embed);
  детерминизм порядка листьев при якорении батча (LeafOrder из units.csv).

## Текущий этап: (a) привязка backend к изолированной ноде degree-load — ГОТОВО

- Нода: собранный бинарник основного репозитория
  (`out/build/linux-release-gui-gpu/geocoin-node`), сеть `degree-load`
  (RPC 23033), каталог `data/loadnet`, майнинг `setgenerate`. Mainnet не
  затрагивается; сборка L1 используется только на чтение.
- Подписи: `tools/falcon-signer` (C++), линкуется к готовым статическим
  библиотекам L1 (`libgeocoin_core/crypto/...`), исходники L1 не модифицируются.
  Режимы: `payload` (recoverable message, для finalize...), `tx` (полная
  обработка: sidechain_signature → затем witness входов — порядок критичен,
  т.к. hash входа включает sidechain_signature), `addr`, `roundtrip`.
- Проверенный вручную конвейер учётного сайдчейна (policy 3/1):
  `createsidechaingenesis` (sidechain_kind=accounting, schema_hash в genesis
  v2) → `LOCK_DEPOSIT` (fee = input − amount − change; обязательно наличие
  network fee, иначе fee-too-low; owner + witness) →
  `REGISTER_ACCOUNTING_SIDECHAIN` (namespace глобально уникален — в dev
  добавляется суффикс; депозит должен подтвердиться до регистрации) →
  чекпоинты ТОЛЬКО через `createbatchsidechaincheckpointpayload` (одиночный
  SIDECHAIN_CHECKPOINT — легаси и отклоняется) с `proof_hex` SCA1 от
  `createaccountingcheckpointproofv1`; `checkpoint_height` — внутренний счётчик
  сайдчейна (1,2,3…), НЕ высота L1; интервал ≥ 5 блоков L1; fee из депозита
  (5000 angles); высота обязана расти (дубликат отклонён — проверено).
- Интеграция в backend (`services/backend/internal/node`):
  - `-anchor` режим: EnsureRegistered (идемпотентно, состояние в
    `anchor-state.json`) + якорение batch_root чекпоинтом #1;
  - погашения копятся в очередь; `POST /api/anchor` и фоновый retry (10 c)
    якорят их чекпоинтом: state_root =
    SHA-256("geocoin:parts:state:v1" || batch_root || N || SHA-256(последнего
    погашения));
  - предфлайт `testmempoolaccept` перед отправкой LOCK.
- `scripts/bootstrap-node.sh` — нода + кошелёк + майнинг + ключ владельца
  (`data/node-key`) + сборка falcon-signer; `scripts/demo-node-cycle.sh` —
  полный цикл на реальной ноде: батч → genesis/LOCK/REGISTER → чекпоинт
  batch_root → скан → гео-аномалия → погашение → чекпоинт погашения.
  Проверено: чекпоинты приняты консенсусом, `anchor-state.next_height` растёт.

## Текущий этап: (б) custody-mismatch — ГОТОВО

- Модель геозон (`services/backend/internal/chain/custody.go`): дилер/склад —
  не точка, а допустимый регион (радиус 150–300 км + ISO-3166). История
  custody по партиям и unit-override, персистентность `custody-state.json`.
- API: `POST /api/custody/transfer` (batch по batch_id/label или unit) →
  custody-событие добавляется в state_root чекпоинта L1
  ("geocoin:parts:custody:v1"); `GET /api/unit/{id}` отдаёт путь детали
  (Завод → дилер, страны, время) и зону текущего владельца.
- Risk engine (`internal/risk`): скан вне радиуса зоны custodian →
  `custody_mismatch` (жёлтый, +30: «серый импорт», с указанием дилера и
  страны); mismatch + geo_velocity/аномальный счётчик → `custody_critical`
  (красный, +60, рекомендация freeze). Сканы дилера (source=dealer) не
  проверяются против собственной зоны.
- Демо (`scripts/demo-node-cycle.sh`) дополнен: перевод партии
  «Завод Вайссах → Официальный дилер Минск» (300 км, BY); сканы Минск и
  Борисов (~105 км) — без ложных срабатываний; Алматы с гео-скор → красный
  (risk 100, custody_critical); одиночный скан Алматы другой единицы →
  жёлтый (risk 30, custody_mismatch); custody-событие + погашение якорятся
  одним чекпоинтом L1. Проверено.

## Текущий этап: (в) тиражный профиль печати — ГОТОВО (проект закрыт)

- `services/labelgen` (go, единственная внешняя зависимость — boombuler/qr):
  печатные листы A4 из каталога батча provisioning. Этикетка 90×54 мм, сетка
  2×5; выход: векторный PDF (base-14 шрифты, QR прямоугольниками — печать
  любой плотности), постраничные SVG, preview.html и print-manifest.csv
  (лист/позиция ↔ unit ↔ код, 0600, уничтожается после печати).
- На этикетке: шапка (бренд/партия/публичный серийник), открытый QR с URL
  проверки (`-public-url`, по умолчанию https://check.geocoin.network/u/{unit}),
  скретч-зона (пунктирная рамка) с QR инсталляционного кода и текстовым
  дублем Base58 по 6 символов, подпись «PUBLIC · verify».
- Манифест включает batch_root — лист привязан к партии на-chain.
- Проверено: 24 этикетки из batch-0001 → 3 листа A4, PDF структурно валиден,
  превью в браузере — компоненты на местах (см. скриншот в memo).
- `scripts/demo-print.sh` — обёртка для тиража (batch_dir, n).

## Итог пилота (все три этапа закрыты)

1. (a) Якорение в реальную ноду degree-load: учётный сайдчейн, чекпоинты
   батчей и погашений с SCA1-доказательствами, falcon-подпись.
2. (б) Custody-цепочка: геозоны дилеров (радиус + ISO-страна), переходы
   «Завод → Дилер», риск-уровни custody_mismatch/custody_critical, путь
   детали в web-checker, события в state_root чекпоинтов L1.
3. (в) Тиражный профиль печати: labelgen (PDF/SVG, открытый QR + скретч-зона
   с кодом установки), print-manifest для сверки тиража.

## Дальше (когда решите продолжать)

Порядок — по практической ценности для пилота:

1. **Пилотная типография**: выдать labelgen на реальный тираж (рулонная печать,
   скретч-лента), согласовать домен проверки и заменить
   `https://check.geocoin.network/u/{unit}` на боевой URL.
2. **Кошелёк кассира / мобильное приложение (Android, фаза 2)**: скан QR
   покупателем и кассиром, погашение с подписью устройства, оффлайн-очередь.
3. **Freeze-кворум**: реакция на `custody_critical` — приостановка проверки
   партии по решению завода + разбор инцидента (серый импорт/подделка).
4. **География продакшн-уровня**: GeographicLib WGS84 вместо ортодромии;
   параметризация геозон (регионы, таможенные союзы).
5. **RocksDB-состояние backend**: батчи/погашения/custody вместо in-memory +
   JSON (пор进去 к 1 000 000 единиц и пиковой нагрузке проверки).
6. **Фаза 2–3 по плану MVP**: учётный сайдчейн с комитетом и депозитами
   (operations quorum вместо dev-маркера), полная цепочка custody в
   консенсусе сайдчейна, соль хеша серийных номеров в HSM завода.

- Web-checker многоязычный (RU/EN/DE/ES/ZH): переключатель как на сайте,
  custody-имена дилеров локализуются через zone.names (ru/en/de/es/zh),
  «Завод» — по префиксу from=factory*, даты в формате локали.
  выбор в localStorage["geocoin-locale"] (общий ключ с сайтом); вердикты и
  статические строки — из словаря i18n; имена дилеров — данные завода.
- README двуязычный: один файл README.md — русская часть + раздел English (якорные ссылки в шапке).
- Web-checker переоформлен в продакшен-стиль сайта GeoCoin (палитра, хедер
  с логотипом и уголками, hero с топографией, панели со срезанными углами,
  светлый/тёмный themes; шрифты и логотип вшиты и раздаются из /assets).
- Кнопка «Демо-скан» — только по флагу `-demo-scan`: в прод-режиме она
  вырезается из HTML (публичный чекер не должен уметь фальсифицировать
  сканы, по которым risk engine считает риск).

- TODO (прод): защита `/api/scan` — rate-limit по unit_id и подписанный токен
  приложения-сканера (клиентские сканы с GPS), чтобы нельзя было подбрасывать
  чужим деталям ложные координаты для искажения risk score.

## Финансовый контур (демо-MVP для B2B-презентации) — 2026-12-04

Отдельный сервис `services/finance` — прототип «Модуля 2» клиентского
документа (фарма): эскроу DvP, рассрочка с траншами по подтверждённому
выбытию, ретро-бонусы за реализацию в разрешённых геозонах. Ставка: показать
клиенту живую панель, а не слайды; реальная разработка под клиента — позже.

- Договоры ESC/INS/BON привязаны к партии учётного контура; суммы — сумма
  контракта (int64 минорные единицы, без float). Транши: пороги
  «% погашенных упаковок → % суммы», остаток округления — последнему траншу.
- Журнал двойной записи с хеш-цепочкой (state_root контура) и локальными
  чекпоинтами (в проде — финансовый сайдчейн ноды: профиль `financial`,
  policy 2/2, SCP2 — реализован в главном репо GeoCoin).
- Интеграция: новый эндпоинт backend'а `GET /api/batch/{id}/finance`
  (счётчики погашений, custody, список погашений со страной custody-зоны);
  finance сверяется по таймеру, приёмка партии = custody-перевод.
- Серый экспорт: погашения вне allowed_countries → blocked_units/money,
  начисления нет («блокировка бонусов» из документа — честно, без бонусного
  движка).
- Панель завода в стиле web-checker (та же палитра/шрифты): KPI, договоры,
  транши с прогрессом выбытия, бонусы, журнал, отчёты; `-demo` включает
  кнопки симуляции (партия DEMO-LOT-0001) — в проде не включается.
- Settlement-отчёты JSON+CSV (разделитель «;», BOM, мажорные) — основание
  для платежа вне контура.
- Тесты: транши/эскроу/бонусы/журнал (идемпотентность, сходимость балансов,
  детерминизм цепочки). Демо-прогон: `bash scripts/demo-finance-cycle.sh`.
- Документ: `docs/FINANCE_MVP_RU.md` (в т.ч. «чего это НЕ» и план перехода
  под клиента).

## Публичная витрина (mainnet) — развёрнута

- Учётный сайдчейн `parts-units` зарегистрирован в mainnet (owner GEO1NVcbME…):
  genesis `80e6aea8…`, LOCK_DEPOSIT `64159233…`, REGISTER `52b3d8dd…`,
  чекпоинт #1 (batch_root партии) `5b67a753…` — всё в эксплорере.
- Web-checker был развёрнут на сервере 31.57.106.113 (nginx → systemd
  geocoin-parts.service, порт 3000): прод-режим, 5 локалей, партия batch-0001
  (units.csv/batch.json БЕЗ secrets), custody-путь; якорение было отключено.
  При деплое удалён старый демо-сайт (pm2 usg, /opt/usg).
  Сервер 31.57.106.113 заменён (недоступен) — всё переехало на
  31.57.17.207, см. ниже.

## Сервер 31.57.17.207 — нода + чекер + якорение в одном месте

- Нода mainnet: `/opt/geocoin-node/geocoin-node` (systemd geocoin-node.service,
  кэш БД 384 МБ, RPC 127.0.0.1:3033 admin + /var/lib/geocoin/rpc.pass,
  wallet-pass в /var/lib/geocoin/wallet.pass). Полностью синхронизирована
  (7554/7554). P2P 3030 слушает на всех интерфейсах и доступен извне —
  раздаёт блоки как пир. Addnode на 4 сид-пиры.
- Чекер: `/opt/geocoin-parts-backend` (systemd geocoin-parts.service,
  127.0.0.1:3000), nginx proxy. Прод-режим, 5 локалей, партия batch-0001
  (БЕЗ secrets), custody в batches/custody-state.json.
- **Якорение включено на сервере**: `-anchor` через локальную ноду по RPC;
  ключ владельца `/var/lib/geocoin-parts/mainnet-key` (chmod 600),
  состояние якорения `/var/lib/geocoin-parts/mainnet-anchor-state.json`
  (next_height=2). Локальные процессы на dev-машине погашены
  (mainnet-нода, loadnet-нода, backend с якорением); данные data/mainnet*,
  ключ и anchor-state сохранены локально.
- falcon-signer: `/opt/geocoin-node/falcon-signer`.
- GUI выпуска тиража: `tools/batch-studio` (PySide6, стиль GeoCoin) — обёртка
  над provision + labelgen; деплой батча на сервер через
  `server-upload/` (без secrets). Секреты остаются на рабочей машине.
- **TODO DNS (Cloudflare, зона geocoin.network)**: (1) добавить A
  `31.57.17.207` в набор `seed` (DNS only) — чтобы ноду находили как пир;
  (2) создать A `check` → `31.57.17.207` (DNS only) — привязка чекера.
  После — certbot (HTTPS) и правка `-public-url` чекера на боевой URL
  (placeholder `https://check.geocoin.network/u/{unit}` до согласования домена).

## Пересборка Go-бинарников batch-studio

```sh
cd services/provisioning && go build -o ../../tools/batch-studio/bin/provision ./cmd/provision
cd services/labelgen    && go build -o ../../tools/batch-studio/bin/labelgen ./cmd/labelgen
```

## Ограничения

- Sidechain-роутинг (учётный сайдчейн с комитетом и депозитами) — фаза 2–3 по
  плану; сейчас якорение в L1 напрямую из изолированной ноды.
- Гео-скор — сфера; замена на GeographicLib WGS84 в фазе 1.
- Состояние батчей в backend — в памяти (тестовые объёмы); на проде RocksDB.
- Custody Фазы 1 — в runtime backend (dev: JSON-файл); на проде — таблица
  custody в RocksDB сайдчейна + operations quorum вместо dev-маркера.
- Геозона — евклидов радиус по ортодромии; городские структуры (EPA-регионы,
  таможенные союзы) — параметризация в фазе 3.

## Пилот Cantabria Labs (2026-12-07)

- **Чекер под клиента**: `-brand cantabria` (профили в
  `services/backend/internal/api/web/brands/`): палитра логотипа `#165c7d`,
  Cabin, светлая тема, испанский по умолчанию, локап и эмблема. Прод на
  `check.geocoin.network` переведён на этот профиль.
- **Чистка демо-данных**: с сервера убраны демонстрационные партии
  (porshe, porshe2, wertu, batch1313, Coca-Cola, Matwey, 12, meta-smoke,
  batch-0001/0002) и custody «Официальный дилер Минск» — всё в
  `/var/lib/geocoin-parts/archive-20261207-demo/`. Чип «пример товара» и
  демо-скан теперь вырезаются в прод-режиме (только `-demo-scan`).
- **Партия пилота**: `HELIOCARE-360-LOTE-01`, 10 единиц, `HELIOCARE 360 FLUID
  CREAM SPF50`, изготовитель CANTABRIA LABS SL (Cantabria), получатель
  «Farmacia Central, Madrid».
- **Геозоны ES**: партия переведена «Distribuidor oficial, Madrid»
  (ES, 600 км), две единицы — «Farmacia, Barcelona» (ES, 80 км). Путь товара
  три звена; unit-override наследует историю партии (раньше терялось звено
  дистрибьютора и состояние unit-переводов не сохранялось на диск — обе
  ошибки исправлены). Custody-события встают в очередь чекпоинта L1 и
  уходят при следующем интервале ≥5 блоков.
- **Этикетки**: `labelgen -brand cantabria` — бирюзовая шапка с эмблемой,
  эмблема в центре публичного QR (коррекция H, вырез 19%), WinAnsi для
  испанской диакритики, исправлен невалидный поток PDF (Td вне BT/ET ломал
  раскладку в Okular/Evince). Превью — `docs/cantabria-labels/`.
- **QR для презентации**: `tools/qr-studio` (SVG, стили light/ink/dark,
  эмблема в центре) и готовые ES-слайды — `docs/cantabria-qr/`.
