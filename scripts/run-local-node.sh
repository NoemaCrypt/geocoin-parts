#!/usr/bin/env bash
# Запуск изолированной ноды GeoCoin для разработки Parts Registry.
# Использование: bash scripts/run-local-node.sh [load|test] [extra-args...]
set -euo pipefail
umask 077

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
GEOCOIN_REPO="${GEOCOIN_REPO:-$REPO_ROOT/../GeoCoin}"
GEOCOIN_NODE="${GEOCOIN_NODE:-$GEOCOIN_REPO/out/build/linux-release-headless/geocoin-node}"

if [[ ! -x "$GEOCOIN_NODE" ]]; then
  echo "geocoin-node не найден: $GEOCOIN_NODE" >&2
  echo "Соберите его в основном репозитории GeoCoin и задайте GEOCOIN_NODE." >&2
  exit 1
fi

MODE="${1:-load}"
if [[ $# -gt 0 ]]; then
  shift
fi

case "$MODE" in
  load)
    NETWORK="degree-load"
    MANIFEST="$REPO_ROOT/config/activation-manifest.testing-loadnet.json"
    RPC_PORT=23033
    ;;
  test)
    NETWORK="degree-test"
    MANIFEST="$REPO_ROOT/config/activation-manifest.testing-testnet.json"
    RPC_PORT=13033
    ;;
  *)
    echo "Неизвестная сеть: $MODE (доступно: load, test)" >&2
    exit 1
    ;;
esac

# Safety guard: disallow overriding isolation / network flags via extra arguments.
for arg in "$@"; do
  case "$arg" in
    --network|--network=*|-network|-network=*|--mainnet|-mainnet|--chain|--chain=*|-chain|-chain=*|--data-dir|--data-dir=*|-data-dir|-data-dir=*|--datadir|--datadir=*|-datadir|-datadir=*|--activation-manifest|--activation-manifest=*|-activation-manifest|-activation-manifest=*|--config|--config=*|--conf|--conf=*|-conf|-conf=*|-c*|--addnode|--addnode=*|-addnode|-addnode=*|--connect|--connect=*|-connect|-connect=*)
      echo "ОШИБКА: запрещено переопределять $arg в run-local-node.sh (защита mainnet)" >&2
      exit 1
      ;;
  esac
done

if [[ ! -f "$MANIFEST" ]]; then
  echo "ОШИБКА: файл манифеста активации не найден: $MANIFEST" >&2
  exit 1
fi

DATA_DIR="$REPO_ROOT/data/${MODE}net"
mkdir -p -m 700 "$DATA_DIR"
chmod 700 "$DATA_DIR"

echo "Сеть:       $NETWORK"
echo "RPC:        $RPC_PORT"
echo "Каталог:    $DATA_DIR"
echo "Манифест:   $MANIFEST"
echo

exec "$GEOCOIN_NODE" \
  --network "$NETWORK" \
  --data-dir "$DATA_DIR" \
  --activation-manifest "$MANIFEST" \
  "$@"
