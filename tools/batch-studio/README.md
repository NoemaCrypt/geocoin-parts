# batch-studio — выпуск тиража (GUI)

## Как запустить (самое главное)

**Вариант 1.** В меню приложений: **«GeoCoin Parts — Выпуск тиража»**
(ярлык появляется после первого запуска установки, см. ниже).

**Вариант 2.** В терминале:
```bash
~/geocoin-parts/tools/batch-studio/run.sh
```

Это НЕ бинарник — это Python-приложение (PySide6). Бинарники (provision,
labelgen) уже собраны в `bin/` и вызываются автоматически, вручную их
запускать не нужно.

### Установка (только один раз, если ещё не делали)

```bash
python3 -m pip install --user --break-system-packages PySide6
mkdir -p ~/.local/share/applications
cat > ~/.local/share/applications/batch-studio.desktop <<EOF
[Desktop Entry]
Type=Application
Name=GeoCoin Parts — Выпуск тиража
Exec=$HOME/geocoin-parts/tools/batch-studio/run.sh
Icon=$HOME/geocoin-parts/services/backend/internal/api/web/assets/geocoin-mark.png
Terminal=false
Categories=Utility;
EOF
update-desktop-database ~/.local/share/applications
```

## Что это

Прототип (демо) настольного приложения выпуска тиража в стиле GeoCoin —
заготовка для будущих бизнес-интеграций. Работает с **любыми сериализованными
товарами** (электроника, инструменты, косметика, документы…), не только
запчастями.

Под капотом вызывает две утилиты репозитория:
- `provision` — генерирует партию: unit_id + секреты, batch_root
- `labelgen` — печатные листы A4 с этикетками (открытый QR + скретч-зона).
  Бренд оформления выбирается в панели печати: `GeoCoin` (базовый золотой)
  или `Cantabria Labs` (профиль клиента); выбор запоминается в
  `~/.config/batch-studio/form.json` вместе с остальными полями формы

Секреты (`secrets.tsv`) никогда не покидают рабочую машину — на сервер
уходит только `server-upload/` (batch.json + units.csv без секретов).

## Порядок работы в окне (5 шагов)

1. **«Новый тираж»**: метка партии (уникальная!), число единиц, URL QR,
   наименование имущества, адрес типографии, получатель.
2. **«Сгенерировать тираж»** — батч создаётся и сам улетает на сервер
   чекера (нужен SSH-пароль; галочка «сразу заливать» включена по умолчанию).
3. **Этикетки** генерируются автоматически после деплоя → `labels.pdf`
   (листы A4 2×5), `preview.html` — предпросмотр. Бренд листа — в панели
   печати (GeoCoin / Cantabria Labs).
4. **Печать**: скретч-зону закрыть при печати; после печати **уничтожить
   `secrets.tsv` и `print-manifest.csv`**.
5. Проверка на чекере: https://check.geocoin.network — карта юнита покажет
   наименование, типографию, получателя, custody-путь.


## Пересборка Go-бинарников (редко нужно)

```sh
cd services/provisioning && go build -o ../../tools/batch-studio/bin/provision ./cmd/provision
cd services/labelgen    && go build -o ../../tools/batch-studio/bin/labelgen ./cmd/labelgen
```
