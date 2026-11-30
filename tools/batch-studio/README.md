# batch-studio — выпуск тиража GeoCoin Parts (GUI)

Настольное приложение (PySide6) в фирменном стиле GeoCoin: обёртка над
`services/provisioning` (генерация батча) и `services/labelgen` (печать
этикеток). Секреты (`secrets.tsv`) никогда не покидают рабочую машину —
на сервер уходит только `server-upload/` (batch.json + units.csv без secrets).

## Запуск

```sh
cd tools/batch-studio
python3 batch-studio.py            # рабочий каталог — корень geocoin-parts
```

Требования: python3 + PySide6 (`pip install --user --break-system-packages PySide6`),
Go-бинарники в `bin/` (пересборка: `go build` из `services/provisioning` и
`services/labelgen` — см. команды в PROGRESS_MEMO).

## Поток

1. «Новый тираж»: метка, число единиц, шаблон URL QR → `provision`
   (units.csv / batch.json / secrets.tsv).
2. «Этикетки»: `labelgen` → labels.pdf (A4 2×5, 90×54 мм), preview.html,
   print-manifest.csv.
3. Скретч-зону закрывать при печати; secrets.tsv и print-manifest.csv
   уничтожить после печати.
4. Деплой на сервер чекера: `scp server-upload/{batch.json,units.csv}`
   в `/var/lib/geocoin-parts/batches/<batch>/` на 31.57.17.207, затем
   перезапустить geocoin-parts.service.
