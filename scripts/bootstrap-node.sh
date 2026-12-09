#!/usr/bin/env bash
# Bootstrap изолированной ноды degree-load для якорения Parts Registry.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
GEOCOIN_REPO="${GEOCOIN_REPO:-$ROOT/../GeoCoin}"
NODE_BIN="${GEOCOIN_NODE:-$GEOCOIN_REPO/out/build/linux-release-gui-gpu/geocoin-node}"
DATA_DIR="$ROOT/data/loadnet"
PID_FILE="$DATA_DIR/node.pid"
RPC_PASS_FILE="$ROOT/data/rpc-admin-pass"
RPC_MINER_PASS_FILE="$ROOT/data/rpc-miner-pass"
WALLET_PASS_FILE="$ROOT/data/wallet-pass"
OPS_BIN="$ROOT/target/release/parts-ops"
SIGNER_BIN="$ROOT/target/release/falcon-signer"

cd "$ROOT"
umask 077
mkdir -p -m 700 "$ROOT/data" "$DATA_DIR"
chmod 700 "$ROOT/data" "$DATA_DIR"

echo "== Сборка Rust-утилит (parts-ops, falcon-signer) =="
cargo build --release -p geocoin-parts-ops -p geocoin-falcon-signer

RPC() {
  local payload="$1"
  local pass pass_esc
  pass="$(tr -d '\r\n' < "$RPC_PASS_FILE")"
  pass_esc="${pass//\\/\\\\}"
  pass_esc="${pass_esc//\"/\\\"}"
  curl -sfS --config <(printf 'user = "admin:%s"\n' "$pass_esc") \
    -H 'Content-Type: application/json' --data-binary @- http://127.0.0.1:23033/ <<<"$payload"
}

is_node_running() {
  if [[ -f "$PID_FILE" ]]; then
    local pid
    pid="$(cat "$PID_FILE" 2>/dev/null || true)"
    if [[ "$pid" =~ ^[0-9]+$ && -r "/proc/$pid/cmdline" ]] \
      && tr '\0' '\n' < "/proc/$pid/cmdline" | grep -Fq -- "geocoin-node" \
      && tr '\0' '\n' < "/proc/$pid/cmdline" | grep -Fxq -- "$DATA_DIR"; then
      return 0
    fi
  fi
  return 1
}

[[ -x "$SIGNER_BIN" ]] || { echo "falcon-signer не собран: $SIGNER_BIN" >&2; exit 1; }

# --- random dev secrets (created with umask 077 -> 0600 immediately) ---
[[ -s "$RPC_PASS_FILE" ]]       || openssl rand -hex 24 > "$RPC_PASS_FILE"
[[ -s "$RPC_MINER_PASS_FILE" ]] || openssl rand -hex 24 > "$RPC_MINER_PASS_FILE"
[[ -s "$WALLET_PASS_FILE" ]]    || openssl rand -hex 16 > "$WALLET_PASS_FILE"
chmod 600 "$RPC_PASS_FILE" "$RPC_MINER_PASS_FILE" "$WALLET_PASS_FILE"

# --- нода ---
if ! is_node_running; then
  [[ -x "$NODE_BIN" ]] || { echo "geocoin-node не найден: $NODE_BIN" >&2; exit 1; }
  echo "== Запуск ноды degree-load =="
  nohup "$NODE_BIN" \
    --network degree-load \
    --data-dir "$DATA_DIR" \
    --activation-manifest "$ROOT/config/activation-manifest.testing-loadnet.json" \
    --rpc --rpc-user admin --rpc-pass-file "$RPC_PASS_FILE" \
    --rpc-miner-user miner --rpc-miner-pass-file "$RPC_MINER_PASS_FILE" \
    --wallet-password-file "$WALLET_PASS_FILE" \
    > "$DATA_DIR/node.log" 2>&1 &
  echo $! > "$PID_FILE"
  echo "нода: PID $(cat "$PID_FILE")"
fi

# Дождаться RPC
ready=0
for _ in $(seq 1 60); do
  if ! is_node_running; then
    rm -f "$PID_FILE"
    echo "geocoin-node завершилась раньше готовности RPC (см. $DATA_DIR/node.log)" >&2
    exit 1
  fi
  if RPC '{"jsonrpc":"2.0","id":1,"method":"getblockcount","params":{}}' \
    | "$OPS_BIN" rpc-check >/dev/null 2>&1; then
    ready=1
    break
  fi
  sleep 0.5
done
[[ "$ready" -eq 1 ]] || { echo "RPC ноды недоступен" >&2; exit 1; }

echo "== Кошелёк и майнинг =="
RPC '{"jsonrpc":"2.0","id":1,"method":"getnewaddress","params":{}}' >/dev/null 2>&1 || true
RPC '{"jsonrpc":"2.0","id":2,"method":"setgenerate","params":[true,4]}' >/dev/null 2>&1 || true

ADDR="$(RPC '{"jsonrpc":"2.0","id":1,"method":"listaddressbalances","params":{}}' \
  | "$OPS_BIN" json-get result --first-key --default "")"
if [[ -z "$ADDR" ]]; then
  echo "кошелёк пуст — дождитесь созревания монет и перезапустите скрипт" >&2
  exit 1
fi

DUMP_REQ="$("$OPS_BIN" rpc-req dumpprivkey --param "$ADDR" --param-file "$WALLET_PASS_FILE")"
PK="$(RPC "$DUMP_REQ" | "$OPS_BIN" rpc-privkey)"

TMP_KEY="$(mktemp "$ROOT/data/.node-key.XXXXXX")"
trap 'rm -f "${TMP_KEY:-}"' EXIT
printf '%s\n' "$PK" > "$TMP_KEY"
chmod 600 "$TMP_KEY"
mv "$TMP_KEY" "$ROOT/data/node-key"
TMP_KEY=""
echo "владелец/комитет: $ADDR"
echo
echo "Сборка Rust-сервисов: cargo build --release"
echo "Демо полного цикла:   bash scripts/demo-node-cycle.sh"
