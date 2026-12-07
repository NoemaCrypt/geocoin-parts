# qr-studio — брендовые QR-коды

Векторный генератор QR в фирменном стиле: скруглённые модули, стилизованные
«глаза» поиска, градиент и эмблема в центре с вырезом (коррекция ошибок H).

```bash
go run . -url https://check.geocoin.network -out qr.svg                 # light
go run . -url https://check.geocoin.network -style ink -out qr-ink.svg  # тёмно-синий
go run . -url https://check.geocoin.network -style dark -out qr-d.svg   # инверсия
go run . -url https://check.geocoin.network -logo=false -out qr-min.svg # без эмблемы
```

Флаги: `-url` (данные), `-style` (`light` / `ink` / `dark`), `-out`,
`-logo` (по умолчанию `true`), `-quiet` (тихая зона в модулях, 4).

Палитры лежат в `palettes`: меняются одной строкой под нового клиента.
Результат — SVG без внешних ссылок, годится и для слайдов, и для печати;
растр собирается любым рендерером (см. `docs/cantabria-qr/README.md`).

Зависимость одна — `github.com/boombuler/barcode` (та же, что у `services/labelgen`).
