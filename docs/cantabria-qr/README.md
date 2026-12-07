# QR-ассеты для презентации Cantabria Labs

Брендовый стиль: бирюзовый `#165c7d`, скруглённые модули, стилизованные «глаза»
поиска, градиент и эмблема в центре (коррекция ошибок H — вырез съедает 18%
площади, остаётся трёхкратный запас).

Все коды ведут на прод-чекер `https://check.geocoin.network`; `qr-product`
открывает конкретную единицу партии `porshe` и показывает карточку товара с
историей и вердиктом.

| Файл | Что это | Куда |
| --- | --- | --- |
| `qr-verify.svg` | QR на главную чекера, светлый (белая подложка, бирюзовый градиент) | слайды, печать, раздатка |
| `qr-verify-ink.svg` | тот же код, тёмно-синие модули с переходом в бирюзу | печать на белом, если нужен строгий вид |
| `qr-verify-dark.svg` | инверсия: белые модули на бирюзовой подложке | тёмные слайды, экран |
| `qr-product.svg` | QR на `/u/9f5b4c3a…` — живая карточка товара | живая демонстрация |
| `card-es-landscape.html/.png` | готовый слайд 1920×1080 (ES): заголовок, три шага, QR | вставка в презентацию |
| `card-es-portrait.html/.png` | вертикальная карточка 1080×1350 (ES) | раздатка, сторис, печать A5 |
| `png/*.png` | те же QR растеризованы в 2048×2048 | PowerPoint/Keynote, если SVG не принимают |

## Перегенерировать

```bash
cd tools/qr-studio
go run . -url https://check.geocoin.network -style light -out ../../docs/cantabria-qr/qr-verify.svg
go run . -url https://check.geocoin.network -style ink   -out ../../docs/cantabria-qr/qr-verify-ink.svg
go run . -url https://check.geocoin.network -style dark  -out ../../docs/cantabria-qr/qr-verify-dark.svg
```

Растр из SVG (Chrome уже есть на машине):

```bash
printf '<!doctype html><style>html,body{margin:0;background:transparent}img{display:block;width:2048px;height:2048px}</style><img src="qr-verify.svg">' > /tmp/qr.html
google-chrome --headless=new --hide-scrollbars --window-size=2048,2048 \
  --default-background-color=00000000 --screenshot=png/qr-verify.png /tmp/qr.html
```

Карточки — обычный HTML: откройте `card-es-*.html` и снимите экран в нужном
разрешении (шрифт Cabin вшит в файл как `data:` URI, внешние запросы не нужны).

## Проверка считываемости

Каждый файл проверен декодером zxing-cpp: `qr-verify*.png` и обе карточки
читаются, `qr-verify.png` декодируется даже после уменьшения до 160×160 px
(обычный экранный показ — 300–500 px).

## Ограничения

- Домен в QR зашит на момент генерации: после переезда чекера на `check.cantabrialabs.com`
  коды нужно перегенерировать той же командой.
- Центральная эмблема уменьшает полезную площадь. Для маленькой печати
  (≤ 20 мм) генерируйте с `-logo=false` — без выреза код устойчивее.
