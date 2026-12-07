# Брендовые этикетки тиража — Cantabria Labs

Профиль `-brand cantabria` в `services/labelgen`: та же тиражная этикетка
90×54 мм (сетка 2×5 на A4, векторный PDF), но в оформлении клиента.

Что изменилось против стандартной этикетки:

- шапка — бирюзовая плашка `#165c7d` с локапом **CANTABRIA LABS**, эмблемой и
  строкой линейки (`DERMATOLOGÍA · NUTRICIÓN`) справа;
- под шапкой — название продукта и «Escanee el QR exterior para verificar
  antes de comprar», ниже метка партии и публичный серийник;
- открытый QR 26 мм в этой же бирюзовой рамке, с эмблемой Cantabria Labs в
  центре (вырез ~19% площади на коррекции ошибок H), подпись
  `PUBLICO · verifique en check.geocoin.network`;
- скретч-зона — пунктирная рамка в фирменном цвете, заголовок
  «CÓDIGO DE ACTIVACIÓN — bajo la capa», QR активации, код Base58 группами
  по 6 и подсказка «o escriba el código, grupos de 6, sin 0/O/1/I/l».

## Файлы

| Файл | Что это |
| --- | --- |
| `label-preview.png` | одна этикетка, 300 dpi — как она выйдет из печати |
| `qr-with-logo.png` | публичный QR крупно: видна эмблема в центре |
| `activation-block.png` | блок активации крупно (заголовок, QR, код, подсказки) |
| `sheet-preview.png` | весь лист A4 (5 этикеток демо-партии) |

Коды на превью — из одноразовой демо-партии, которая уничтожена: они не
активируются ни на одном стенде. Боевой демо-тираж (10 этикеток, `HELIOCARE
360 FLUID CREAM SPF50`) с настоящими кодами лежит в
`provisioning-out/cantabria-demo/` (в `.gitignore`, содержит секреты) и
загружен на прод — его `labels.pdf` можно печатать и сканировать со сцены:
каждый QR открывает живую карточку товара на `check.geocoin.network`.

## Перегенерировать

```bash
# 1. партия
cd services/provisioning
go run ./cmd/provision -n 10 -out ../../provisioning-out/demo-batch \
  -label "HELIOCARE-360-LOTE-01" -item "HELIOCARE 360 FLUID CREAM SPF50" \
  -issue-address "CANTABRIA LABS SL, Cantabria" \
  -recipient "Farmacia Central, Madrid" -recipient-address "Madrid, ES"

# 2. этикетки
cd ../labelgen
go run ./cmd/labelgen -batch ../../provisioning-out/demo-batch \
  -out ../../provisioning-out/demo-labels -brand cantabria

# 3. превью (300 dpi)
pdftoppm -r 300 -png ../../provisioning-out/demo-labels/labels.pdf /tmp/page
```

## Проверено

- PDF, растр 300 и 400 dpi в двух рендерерах (poppler и Ghostscript):
  найдены **все 20 кодов** на листе — 10 открытых QR и 10 из скретч-зон;
- QR с эмблемой читается и после уменьшения до 110 px (экран, съёмка с расстояния);
- SVG-лист (просмотр в браузере) тоже декодируется;
- партия `heliocare-demo` загружена в прод, `/api/unit/{id}` отвечает
  `found: true`, страница `/u/{id}` открывается в брендовом чекере.

## Ограничения

- Текст в PDF — WinAnsi: латиница с диакритикой печатается, кириллица нет
  (базовые шрифты Helvetica/Courier не встраиваются). Для русских этикеток
  нужен встроенный TTF — это отдельная доработка.
- Скретч-зона не печатается как серая плашка: на тираже она закрывается
  скретч-наклейкой (рулонная пломба), так что подложка не нужна.
