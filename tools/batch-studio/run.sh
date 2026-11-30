#!/bin/bash
# Запуск batch-studio (выпуск тиража GeoCoin Parts) — двойной клик или из терминала.
# Ничего устанавливать не нужно: только PySide6 (см. README, один раз).
DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec python3 "$DIR/batch-studio.py"
