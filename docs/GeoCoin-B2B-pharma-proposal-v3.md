# B2B-платформа контроля фармацевтических поставок, защиты от фальсификата и расчётов на базе GeoCoin
# Plataforma B2B de Control de Suministros Farmacéuticos, Lucha contra la Falsificación y Pagos Programables basada en GeoCoin

> Версия 3 (декабрь 2026): финансовый контур переведён в евро, пилотные геозоны —
> Испания (Мадрид, Барселона), панели учётного и финансового контуров мультиязычные
> (RU / EN / DE / ES / ZH), чекер и этикетки брендированы под Cantabria Labs.
> Версия 2 (ревизия после код-ревью протокола и сборки демонстрационного стенда).
> Что изменилось: финансовые сценарии переведены из «заявленных» в «работающий демонстрационный
> прототип»; уточнена механика LOCK_DEPOSIT и эскроу; корректно описаны границы системы
> (агрегация в короба/паллеты, домен чекера, защита от спуфинга GPS); убраны абсолютные формулировки.

---

## 🇷🇺 РУССКАЯ ВЕРСИЯ

### 1. Суть решения для фармацевтической отрасли
Фармацевтический рынок сталкивается с критическими рисками: проникновением фальсификата в аптечные сети, неконтролируемым перетоком препаратов между регионами (параллельный/«серый» экспорт) и длительными циклами отсрочки платежей между производителями и дистрибьюторами.

Платформа на базе **GeoCoin** объединяет физическую сериализацию каждой упаковки лекарств и финансовые расчёты в единый криптографически защищённый контур:
* **Учётный сайдчейн (Accounting Sidechain):** неизменяемый цифровой паспорт каждой упаковки, одноразовое погашение кодов с мгновенной блокировкой клонов, custody-переводы партий с привязкой к лицензированным геозонам — этот контур работает в текущей версии (MVP) и проверен на живом стенде.
* **Финансовый контур (Financial Sidechain + сервис расчётов):** протокол финансового сайдчейна реализован в ноде GeoCoin (выпуск сайдчейна с лимитами, mint/redeem, залоги оператора и слэшинг, SCP2-чекпоинты). Расчётная бизнес-логика — эскроу поставки, рассрочки под подтверждённое выбытие, ретро-бонусы за реализацию — реализована отдельным сервисом финансового контура с REST API и веб-панелью; демонстрационный прототип уже связан с учётным контуром и проходит полный цикл на реальных событиях партии (см. раздел 5).
* **Базовый уровень GeoCoin (L1):** фиксирует контрольные криптографические слепки (`state_root` и чекпоинты) с постквантовой защитой **Falcon-512**, обеспечивая долгосрочную сохранность регуляторных данных без перегрузки заводских ERP/MES-систем.

---

### 2. Модуль 1: Сериализация, защита от фальсификата и контроль дистрибуции

#### Проблема фармрынка
Обычные коды DataMatrix или QR легко считываются и копируются злоумышленниками на партии поддельных лекарств. Кроме того, дистрибьюторы нередко перепродают субсидированные или региональные партии препаратов в другие страны/регионы с более высокой ценой, создавая дефицит на целевом рынке.

#### Как работает система
1. **Защищённая эмиссия серии («Модель банкноты»):**
   * При выпуске серии препаратов завод формирует криптографически связанные коды и макеты для фарм-типографии (`print-manifest`).
   * На вторичную упаковку наносится **открытый логистический код** (для приёмки на фармскладах) и **скрытый проверочный код под защитным скретч-слоем** (или контролем вскрытия) для конечного покупателя. Иерархическая агрегация «упаковка → короб → паллета» подключается на этапе пилота (в текущей MVP агрегация в открытом коде поддерживается на уровне приёмки партии).
   * Этикетка печатается профилем бренда клиента (для пилота Cantabria Labs) и содержит логотип внутри открытого QR.

![Рисунок 0 — печатный лист этикеток пилотной серии (Cantabria Labs): открытый QR с логотипом, скретч-зона активации и код упаковки](proposal-figures/label-sheet.jpg){width=8.5cm}

   * Цифровой слепок всей серии (`batch_root`) якорится в учётном сайдчейне: любая «допечатанная» партия типографией не имеет якоря и выявляется первым же сканом — дописать коды в легальную серию задним числом нельзя.
2. **Контроль цепочки поставок (`Manufacturer → Distributor → Pharmacy`):**
   * Каждая смена владельца партии регистрируется в учётном сайдчейне с привязкой к лицензированной геозоне дистрибьютора или аптечной сети (custody-переводы).
   * Поддерживается проверка соблюдения условий транспортировки (чекпоинты приёмки по времени и маршруту).
3. **Одноразовое погашение и мгновенная блокировка фальсификата:**
   * Пациент или провизор в аптеке стирает защитный слой и проверяет подлинность упаковки через веб-чекер (домен вида `check.geocoin.network` настраивается при развёртывании пилота) прямо в браузере смартфона без установки приложений.
   * Код гасится **один раз**. Если преступники нанесли скопированный код на 10 000 поддельных упаковок, после первого же сканирования оригинала все клоны мгновенно получают красный статус **«Код уже погашен / Риск фальсификата»** (повторное погашение отклоняется кодом 409).
4. **Автоматический радар «серого» реэкспорта (Risk Engine):**
   * Система сравнивает регион дистрибьютора, которому была отгружена серия, с реальной геолокацией проверок пациентами.
   * При проверках серии в другой стране или регионе система фиксирует нарушение (`custody_mismatch`) и не начисляет бонусы недобросовестному дистрибьютору (в финансовом контуре такие погашения попадают в счётчики `blocked_units` / `blocked_money`).
   * Честное ограничение: система доверяет координатам скана. Защита от подмены GPS (rate-limit, подписанный токен приложения-сканера, аномалии «невозможных перемещений») входит в план продакшн-этапа.

---

### 3. Модуль 2: Отсрочки платежей (рассрочки), эскроу и фарм-факторинг

> **Что уже существует.** Протокол финансового сайдчейна реализован в ноде GeoCoin (сайдчейны двух профилей, выпускаемые лимиты, mint/redeem, депозиты `LOCK/TOP_UP/UNLOCK/SLASH`, чекпоинты партий с SCP2-доказательствами). Расчётная логика (эскроу, транши, бонусы, отчёты) — в сервисе финансового контура: **демонстрационный прототип работает**, включая REST API, панель завода и автоматические settlement-отчёты. Продакшн-интеграция под клиента выполняется по дорожной карте (раздел 5).

#### Сценарий А: Безопасная поставка по модели эскроу (Delivery-vs-Payment)
* **Задача:** Производитель отгружает дорогостоящие препараты новому региональному дистрибьютору и хочет исключить риск неплатежа.
* **Механика:**
  1. Стороны создают договор эскроу в финансовом контуре: депозит дистрибьютора блокируется на счёте договора (двойная проводка `ESCROW_DEPOSIT_LOCK`). *(Примечание: `LOCK_DEPOSIT` на уровне L1 — это другой механизм: залог оператора сайдчейна перед сетью, гарантирующий целостность реестра; торговый эскроу живёт в контуре расчётов.)*
  2. Производитель отгружает серию препаратов, передавая права custody-переводом в учётном контуре.
  3. Финансовый сервис отслеживает приёмку: custody-перевод партии в геозону договора (лицензированный склад дистрибьютора в целевом регионе) автоматически переводит статус договора `locked → accepted → released` и выплачивает производителю (`ESCROW_RELEASE`). Повторная выплата невозможна — статусная машина и идемпотентные триггеры.
  4. По факту выпускается settlement-отчёт (JSON + Excel-совместимый CSV) — основание для бухгалтерии/банка.
* **Демо-цифры прогона:** партия 200 уп., эскроу на 48 000,00 EUR выплачен автоматически при приёмке в геозоне «Мадрид, ES».

![Рисунок 1 — карточка эскроу в панели финансового контура: депозит дистрибьютора, приёмка в геозоне и автоплата производителю](proposal-figures/panel-escrow.jpg){width=15.5cm}

#### Сценарий Б: Управляемая отсрочка платежа (рассрочка) под верифицированный остаток
* **Задача:** Дистрибьюторам и аптечным сетям требуются отсрочки платежа на 60–120 дней, но производитель не видит реальную скорость выбытия препаратов с полок.
* **Механика:**
  1. Партия отгружается с отсрочкой: договор рассрочки привязан к партии и задаёт пары «порог выбытия → доля суммы» (например, 25% → 30%, 50% → 30%, 75% → 40%) и срок `term_days`.
  2. По мере того как упаковки погашаются покупателями (одноразовое погашение учётного контура — источник истины), система в реальном времени фиксирует объём реализованного товара и подтверждённый остаток.
  3. Достижение порога открывает транш; выплата транша — проводка `TRANCHE_PAYOUT` + settlement-отчёт. К наступлению срока договорённые транши подлежат оплате независимо от порога («плановая выплата по сроку»), что защищает обе стороны.
  4. Целочисленная арифметика (без float): распределение траншей всегда сходится точно в сумму договора.
* **Демо-цифры прогона:** рассрочка 24 000,00 EUR на 90 дней; при 25% выбытия выплачен транш 1 — 7 200,00 EUR, при 50% открыт транш 2 — 7 200,00 EUR (ожидает выплаты), транш 3 — 9 600,00 EUR при 75%.

![Рисунок 2 — карточка рассрочки: прогресс подтверждённого выбытия и транши по порогам](proposal-figures/panel-tranches.jpg){width=15.5cm}

#### Сценарий В: Автоматические ретро-бонусы и маркетинговые выплаты аптечным сетям
* **Задача:** Исключить ручные сверки отчётов аптечных сетей и не выплачивать бонусы за упаковки, ушедшие в «серый» канал.
* **Механика:**
  * Договор задаёт пул бонусов (`pool`) на партию, разрешённые страны (`allowed_countries`, ISO-3166) и аптечную сеть (`chain_id`). Бонус за единицу = пул / количество упаковок партии.
  * Каждое погашение упаковки покупателем **в разрешённой стране** автоматически начисляет бонус (проводка `BONUS_ACCRUAL` с ссылкой на конкретную упаковку — по журналу видно, какая упаковка заработала бонус).
  * Погашения **вне разрешённых стран** («серый» экспорт) не начисляются: в панели видны `blocked_units` / `blocked_money` — доказуемое основание для коммерческих санкций.
* **Демо-цифры прогона:** пул 2 400,00 EUR на партию (12,00 EUR/уп., разрешена ES); начислено 960,00 EUR за 80 погашений в зоне; 240,00 EUR заблокировано по 20 «серым» погашениям.

![Рисунок 3 — обзор контура: эскроу под защитой, суммы к выплате, начисленные ретро-бонусы и счётчик серых погашений](proposal-figures/panel-overview.jpg){width=15.5cm}

---

### 4. Преимущества для фармпроизводителей

| Критерий | Традиционная схема (ERP + QR/DataMatrix) | Платформа GeoCoin |
| :--- | :--- | :--- |
| **Защита от клонирования этикеток** | Низкая (QR копируется вместе с партией) | **Высокая**: одноразовое погашение + якорь серии — массовое клонирование выявляется первым же сканом оригинала |
| **Защита от внутренних fraud'ов / типографий** | Изменяемые записи в БД | Неизменяемый журнал, якоренный в L1 (Falcon-512); допечатка без якоря серии выявляется |
| **Контроль территорий и «серого» экспорта** | Ручные аудиты и контрольные закупки | Автоматическая сверка геозон custody и погашений; серые погашения блокируются без начислений |
| **Отсрочки платежей и кредитование** | Медленные сверки, риск неплатежа | Эскроу DvP и транши, привязанные к подтверждённому выбытию; settlement-отчёты автоматически |
| **Интеграция в производство** | Долгие проекты в ERP | REST API, файлы для типографии (`print-manifest`), панель завода |

---

### 5. Статус реализации: что уже работает и что в roadmap

Честная граница — обязательное условие доверия в B2B. Текущее состояние (декабрь 2026):

| Работает сейчас (демо-MVP на стенде) | В roadmap (продакшн под клиента) |
| :--- | :--- |
| Эмиссия партий, print-manifest, скретч-коды, одноразовое погашение (409 на повторе) | Иерархическая агрегация «упаковка → короб → паллета» в открытых кодах |
| Custody-переводы с геозонами, risk-флаги `custody_mismatch` | Защита от спуфинга GPS сканов (подписанный сканер, rate-limit) |
| Финансовый контур: эскроу DvP, рассрочка с траншами, ретро-бонусы; статусные машины, запрет двойных выплат | Перенос журнала расчётов в финансовый сайдчейн ноды (RocksDB, консенсус) |
| Журнал двойной записи с SHA-256 хеш-цепочкой и чекпоинтами | L1-якорение чекпоинтов журнала: `BATCH_SIDECHAIN_CHECKPOINT` + SCP2 (протокол готов, включение по плану обновления сети) |
| REST-интеграция финансового и учётного контуров (источник истины о товаре — учётный контур) | Operations quorum (M-of-N, HSM) на операции контура, аутентификация API |
| Settlement-отчёты JSON + CSV (Excel-совместимые), панель завода/финансиста | Интеграция с банковскими/платёжными шлюзами и ERP; многосторонние договоры (3+ партии) |
| Веб-чекер подлинности (стенд) | Публичный домен чекера `check.geocoin.network`, мобильные сценарии |

Демонстрация: полный прогон сценария «партия 200 уп. → 3 договора → приёмка → продажи → серый экспорт → отчёты» выполняется одной командой (`scripts/demo-finance-cycle.sh`); артефакты прогона (снимки панели, settlement-отчёты) прилагаются к этому документу.

Пилотная серия для очной демонстрации выпущена и работает вживую: два тиража HELIOCARE 360° FLUID CREAM SPF50 по 200 упаковок (Cantabria Labs) с custody-переводами дистрибьюторам в Мадриде и Барселоне; QR с печатных этикеток открывает карточку упаковки на публичном чекере `check.geocoin.network`, интерфейс чекера и финансовой панели переключается между пятью языками (RU / EN / DE / ES / ZH).

![Рисунок 4 — журнал двойной записи: проводки в EUR, ссылки на договоры, хеш-цепочка и чекпоинты](proposal-figures/panel-ledger.jpg){width=15.5cm}

![Рисунок 5 — проверка упаковки на публичном чекере (испанский интерфейс): вердикт, маршрут партии и дистрибьютор](proposal-figures/checker-unit.jpg){width=15.5cm}

---

### 6. Фазы реализации пилота (2–3 недели)
1. **Выбор пилотной линии:** 1–2 presentations (50 000–100 000 упаковок) с высоким риском фальсификации или территориального перетока.
2. **Генерация защищённых этикеток:** передача в фарм-типографию клиента файлов данных переменной печати со скретч-слоем (`labelgen` / `print-manifest`).
3. **Развёртывание окружения:** учётный и финансовый контуры, геозоны дистрибьюторов, публичный домен чекера, персонализация панели.
4. **Запуск и мониторинг:** отгрузки с онлайн-панелью сканов, территориальными алертами и расчётными отчётами по трём сценариям.

---

## 🇪🇸 VERSIÓN EN ESPAÑOL

### 1. Resumen de la solución para la industria farmacéutica
El sector farmacéutico enfrenta riesgos críticos: la infiltración de medicamentos falsificados en las cadenas de farmacias, el desvío no controlado de fármacos entre regiones o países (comercio paralelo / exportación «gris») y los largos ciclos de pago aplazado entre laboratorios fabricantes y distribuidores.

La plataforma basada en **GeoCoin** integra la serialización física de cada envase de medicamento y las liquidaciones financieras en un único entorno criptográficamente protegido:
* **Sidechain Contable (Accounting Sidechain):** pasaporte digital inmutable para cada envase, canje único de códigos con bloqueo instantáneo de clones y transferencias de custodia (custody) vinculadas a geocercas autorizadas. Este contorno funciona en la versión actual (MVP) y está probado en un banco de pruebas en vivo.
* **Contorno Financiero (Financial Sidechain + servicio de liquidaciones):** el protocolo de la sidechain financiera está implementado en el nodo GeoCoin (emisión con límites, mint/redeem, depósitos de garantía y slashing, checkpoints SCP2). La lógica de negocio — escrow de suministro, pagos a plazos ligados a la venta verificada y rappels — está implementada en un servicio financiero con API REST y panel web; el prototipo de demostración ya está conectado al contorno contable y ejecuta el ciclo completo sobre eventos reales de un lote (ver sección 5).
* **Capa Base GeoCoin (L1):** ancla las huellas criptográficas de control (`state_root` y puntos de control) con seguridad post-cuántica **Falcon-512**, garantizando la integridad regulatoria a largo plazo sin sobrecargar los sistemas ERP/MES del laboratorio.

---

### 2. Módulo 1: Serialización, lucha contra la falsificación y control de distribución

#### El problema del mercado farmacéutico
Los códigos DataMatrix o QR convencionales pueden ser leídos y replicados fácilmente por falsificadores en lotes de medicamentos adulterados. Asimismo, ciertos distribuidores desvían lotes destinados a programas institucionales o mercados específicos hacia otras regiones con precios más altos, provocando desabastecimiento.

#### Cómo funciona el sistema
1. **Emisión segura del lote («Modelo Billete»):**
   * Al fabricar un lote de medicamentos, el laboratorio genera códigos vinculados criptográficamente y archivos de impresión segura (`print-manifest`).
   * Cada envase secundario lleva un **código logístico abierto** (para recepción en almacenes) y un **código secreto bajo capa raspable (scratch-off)** o sello de seguridad para el paciente final. La agregación jerárquica «envase → caja → palé» se habilita en la fase piloto (en el MVP actual, la agregación del código abierto opera a nivel de recepción del lote).
   * La huella digital de todo el lote (`batch_root`) se registra en la sidechain contable: cualquier lote impreso «de más» no tiene ancla y se detecta en el primer escaneo; no es posible añadir códigos a un lote legítimo a posteriori.
2. **Trazabilidad integral de custodia (`Manufacturer → Distributor → Pharmacy`):**
   * Cada transferencia de propiedad del lote se registra en la sidechain contable vinculada a la geocerca autorizada del distribuidor o cadena de farmacias (transferencias custody).
   * Permite auditar tiempos de tránsito y puntos de control logístico en cada etapa.
3. **Canje único y bloqueo inmediato de falsificaciones:**
   * El paciente o el farmacéutico raspa la capa protectora y verifica la autenticidad del envase mediante el verificador web (el dominio tipo `check.geocoin.network` se configura al desplegar el piloto) desde el navegador de su teléfono móvil, sin instalar aplicaciones.
   * El código se canjea **una sola vez**. Si los falsificadores copiaron una etiqueta en 10.000 envases adulterados, tras el primer escaneo del producto original todos los clones muestran al instante la alerta roja: **«Código ya canjeado / Riesgo de falsificación»** (el segundo canje se rechaza con código 409).
4. **Radar automático de comercio paralelo / mercado gris (Risk Engine):**
   * El sistema compara la región asignada al distribuidor original con la geolocalización real donde los pacientes verifican el medicamento.
   * Ante escaneos fuera del territorio autorizado, el motor de riesgos emite una alerta (`custody_mismatch`) y no acredita bonificaciones al distribuidor infractor (en el contorno financiero, esos canjes se contabilizan en `blocked_units` / `blocked_money`).
   * Límite honesto: el sistema confía en las coordenadas del escaneo. La protección frente a suplantación de GPS (rate-limit, token firmado de la app escáner, anomalías de «desplazamientos imposibles») está planificada para la fase de producción.

---

### 3. Módulo 2: Pagos a plazos, Escrow y Financiamiento Farmacéutico

> **Qué existe ya.** El protocolo de la sidechain financiera está implementado en el nodo GeoCoin (sidechains de dos perfiles, límites de emisión, mint/redeem, depósitos `LOCK/TOP_UP/UNLOCK/SLASH`, checkpoints de lote con pruebas SCP2). La lógica de liquidación (escrow, tramos, rappels, informes) reside en el servicio financiero: **el prototipo de demostración funciona**, con API REST, panel del laboratorio e informes de liquidación automáticos. La integración de producción se ejecuta según la hoja de ruta (sección 5).

#### Escenario A: Suministro seguro bajo modelo Escrow (Entrega contra Pago)
* **Desafío:** El laboratorio suministra medicamentos de alto costo a un nuevo distribuidor regional y necesita eliminar el riesgo de impago.
* **Mecánica:**
  1. Las partes crean un contrato de escrow en el contorno financiero: el depósito del distribuidor se bloquea en la cuenta del contrato (asiento doble `ESCROW_DEPOSIT_LOCK`). *(Nota: `LOCK_DEPOSIT` a nivel L1 es otro mecanismo: la garantía del operador de la sidechain ante la red, que asegura la integridad del registro; el escrow comercial vive en el contorno de liquidaciones.)*
  2. El laboratorio despacha el lote transfiriendo su custodia digital en la sidechain contable.
  3. El servicio financiero supervisa la recepción: la transferencia custody del lote a la geocerca del contrato (almacén autorizado del distribuidor en la región destino) cambia automáticamente el estado `locked → accepted → released` y paga al fabricante (`ESCROW_RELEASE`). Un doble pago es imposible: máquina de estados y disparadores idempotentes.
  4. Se emite un informe de liquidación (JSON + CSV compatible con Excel) — soporte para contabilidad/banco.
* **Cifras de la demo:** lote de 200 envases; escrow de 48 000,00 EUR pagado automáticamente al confirmarse la recepción en la geocerca «Madrid, ES».

![Figura 1 — tarjeta de escrow en el panel financiero: depósito del distribuidor, recepción en la geocerca y pago automático al fabricante](proposal-figures/panel-escrow.jpg){width=15.5cm}

#### Escenario B: Pago a plazos (crédito comercial) respaldado por inventario verificado
* **Desafío:** Los distribuidores y cadenas de farmacias requieren plazos de pago de 60 a 120 días, pero el laboratorio desconoce la velocidad real de rotación del producto en el punto de venta.
* **Mecánica:**
  1. El lote se entrega a plazos: el contrato de pago aplazado se vincula al lote y define pares «umbral de venta → porción del importe» (p. ej., 25% → 30%, 50% → 30%, 75% → 40%) y un plazo `term_days`.
  2. A medida que los envases son canjeados por los pacientes (el canje único del contorno contable es la fuente de verdad), el sistema registra en tiempo real las unidades vendidas y el inventario remanente certificado.
  3. Al alcanzarse un umbral se habilita el tramo; su pago genera el asiento `TRANCHE_PAYOUT` + informe de liquidación. Al vencer el plazo, los tramos pactados son exigibles con independencia del umbral («pago programado por plazo»), protegiendo a ambas partes.
  4. Aritmética entera (sin float): la distribución de tramos siempre converge exactamente al importe del contrato.
* **Cifras de la demo:** financiación de 24 000,00 EUR a 90 días; al 25% de venta se pagó el tramo 1 — 7 200,00 EUR; al 50% quedó habilitado el tramo 2 — 7 200,00 EUR (pendiente de pago); tramo 3 — 9 600,00 EUR al 75%.

![Figura 2 — tarjeta de pago aplazado: avance de la venta confirmada y tramos por umbral](proposal-figures/panel-tranches.jpg){width=15.5cm}

#### Escenario C: Cálculo automático de rappels y bonificaciones comerciales
* **Desafío:** Eliminar las conciliaciones manuales trimestrales y evitar el pago de incentivos comerciales por medicamentos desviados al mercado gris.
* **Mecánica:**
  * El contrato define el pool de bonificación (`pool`) por lote, los países autorizados (`allowed_countries`, ISO-3166) y la cadena de farmacias (`chain_id`). Bonificación por unidad = pool / número de envases del lote.
  * Cada canje por un paciente **dentro de un país autorizado** acredita automáticamente el rappel (asiento `BONUS_ACCRUAL` con referencia al envase concreto: el registro muestra qué envase generó la bonificación).
  * Los canjes **fuera de los países autorizados** (exportación gris) no se acreditan: el panel muestra `blocked_units` / `blocked_money` — base demostrable para sanciones comerciales.
* **Cifras de la demo:** pool de 2 400,00 EUR por lote (12,00 EUR/envase, autorizado ES); acreditados 960,00 EUR por 80 canjes en zona; bloqueados 240,00 EUR por 20 canjes «grises».

![Figura 3 — visión general del contorno: escrow protegido, importe a pagar, rappels devengados y contador de canjes grises](proposal-figures/panel-overview.jpg){width=15.5cm}

---

### 4. Ventajas clave para laboratorios farmacéuticos

| Criterio | Trazabilidad tradicional (ERP + QR estándar) | Plataforma Farmacéutica GeoCoin |
| :--- | :--- | :--- |
| **Protección contra clonación de etiquetas** | Baja (el código QR se copia fácilmente) | **Alta**: canje único + ancla del lote; la clonación masiva se detecta con el primer escaneo del original |
| **Seguridad frente a fraudes internos / imprentas** | Registros modificables en bases de datos | Registro inmutable anclado en L1 con firma Falcon-512; la impresión sin ancla de lote se detecta |
| **Control de territorios y exportación gris** | Auditorías manuales y compras de prueba | Conciliación automática de geocercas custody y canjes; los canjes grises no generan incentivos |
| **Pagos a plazos y crédito comercial** | Conciliaciones lentas y riesgo de impago | Escrow programable (DvP) y tramos ligados a la venta verificada; informes de liquidación automáticos |
| **Integración industrial** | Proyectos largos y costosos en ERP | API REST rápida y archivos listos para imprenta (`print-manifest`) |

---

### 5. Estado de implementación: qué funciona ya y qué está en la hoja de ruta

La frontera honesta es condición de confianza en B2B. Estado actual (diciembre 2026):

| Funciona hoy (demo-MVP en banco de pruebas) | Hoja de ruta (producción por cliente) |
| :--- | :--- |
| Emisión de lotes, print-manifest, códigos scratch, canje único (409 en repetición) | Agregación jerárquica «envase → caja → palé» en códigos abiertos |
| Transferencias custody con geocercas, alertas `custody_mismatch` | Protección frente a suplantación de GPS (escáner firmado, rate-limit) |
| Contorno financiero: escrow DvP, plazos con tramos, rappels; máquinas de estado sin doble pago | Migración del registro de liquidaciones a la sidechain financiera del nodo (RocksDB, consenso) |
| Registro de doble asiento con cadena de hash SHA-256 y checkpoints | Anclaje en L1 de checkpoints: `BATCH_SIDECHAIN_CHECKPOINT` + SCP2 (protocolo listo, activación por plan de actualización de red) |
| Integración REST contorno financiero ↔ contable (la verdad sobre el mercadería la da el contorno contable) | Quorum de operaciones (M-of-N, HSM) y autenticación de API |
| Informes de liquidación JSON + CSV (compatibles con Excel), panel del laboratorio/financiero | Integración con pasarelas bancarias y ERP; contratos multilaterales (3+ partes) |
| Verificador web de autenticidad (banco de pruebas) | Dominio público del verificador `check.geocoin.network`, escenarios móviles |

Demostración: el ciclo completo «lote de 200 envases → 3 contratos → recepción → ventas → exportación gris → informes» se ejecuta con un solo comando (`scripts/demo-finance-cycle.sh`); los artefactos (capturas del panel, informes de liquidación) se adjuntan a este documento.

La serie piloto para la demostración presencial ya está emitida y funcionando: dos tiradas de HELIOCARE 360° FLUID CREAM SPF50 de 200 envases cada una (Cantabria Labs), con transferencias custody a distribuidores en Madrid y Barcelona; el QR de las etiquetas impresas abre la ficha del envase en el verificador público `check.geocoin.network`, y tanto el verificador como el panel financiero cambian entre cinco idiomas (RU / EN / DE / ES / ZH).

![Figura 4 — registro de doble asiento: asientos en EUR, referencias a contratos, cadena de hash y checkpoints](proposal-figures/panel-ledger.jpg){width=15.5cm}

![Figura 5 — verificación de un envase en el verificador público (interfaz en español): veredicto, ruta del lote y distribuidor](proposal-figures/checker-unit.jpg){width=15.5cm}

---

### Fases de implementación del proyecto piloto (2–3 semanas)
1. **Selección de línea piloto:** elección de 1 o 2 presentaciones farmacéuticas (de 50.000 a 100.000 envases) con alto riesgo de falsificación o desvío territorial.
2. **Generación de etiquetas seguras:** entrega a la imprenta farmacéutica del cliente de los archivos de datos variables con capa raspable generados por `labelgen`.
3. **Configuración del entorno:** despliegue de los contornos contable y financiero con las geocercas de los distribuidores, el dominio público del verificador y la personalización del portal.
4. **Lanzamiento y monitoreo:** inicio de despachos con seguimiento en tiempo real de escaneos, alertas territoriales y liquidaciones financieras según los tres escenarios.
