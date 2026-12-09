#!/usr/bin/env bash
# Mainnet-клиент GeoCoin (сеть degree, синхронизация без майнинга).
#
# Использование:
#   bash scripts/mainnet-client.sh start
#   bash scripts/mainnet-client.sh status
#   bash scripts/mainnet-client.sh address
#   bash scripts/mainnet-client.sh balance
#   bash scripts/mainnet-client.sh export-key [--force]
#   bash scripts/mainnet-client.sh stop
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
GEOCOIN_REPO="${GEOCOIN_REPO:-$ROOT/../GeoCoin}"
NODE_BIN="${GEOCOIN_NODE:-$GEOCOIN_REPO/out/build/linux-release-gui-gpu/geocoin-node}"
ACT_MANIFEST="${GEOCOIN_MAINNET_MANIFEST:-${GEOCOIN_MANIFEST:-$GEOCOIN_REPO/config/activation-manifest.production.json}}"
if [[ ! -f "$ACT_MANIFEST" && -f "$GEOCOIN_REPO/config/activation-manifest.mainnet.json" ]]; then
  ACT_MANIFEST="$GEOCOIN_REPO/config/activation-manifest.mainnet.json"
fi
DATA="$ROOT/data/mainnet"
PID_FILE="$DATA/node.pid"
RPC_PORT="${GEOCOIN_MAINNET_RPC_PORT:-3033}"
RPC_USER="admin"
RPC_PASS_FILE="$DATA/rpc-admin-pass"
WALLET_PASS_FILE="$DATA/wallet-pass"
ADDNODE="${GEOCOIN_ADDNODE:-seed1.geocoin.network:3030}"
OPS_BIN="$ROOT/target/release/parts-ops"

umask 077

ensure_ops() {
  if [[ ! -x "$OPS_BIN" || "$ROOT/crates/parts-ops/src/main.rs" -nt "$OPS_BIN" ]]; then
    cargo build --release --manifest-path "$ROOT/Cargo.toml" -p geocoin-parts-ops
  fi
}

RPC() {
  local payload="$1"
  [[ -r "$RPC_PASS_FILE" ]] || { echo "RPC-пароль не найден ($RPC_PASS_FILE) — сначала выполните start" >&2; return 1; }
  local pass pass_esc
  pass="$(tr -d '\r\n' < "$RPC_PASS_FILE")"
  pass_esc="${pass//\\/\\\\}"
  pass_esc="${pass_esc//\"/\\\"}"
  curl -sfS --config <(printf 'user = "%s:%s"\n' "$RPC_USER" "$pass_esc") \
    -H 'Content-Type: application/json' --data-binary @- "http://127.0.0.1:$RPC_PORT/" <<<"$payload"
}

is_running() {
  if [[ -f "$PID_FILE" ]]; then
    local pid
    pid="$(cat "$PID_FILE" 2>/dev/null || true)"
    if [[ "$pid" =~ ^[0-9]+$ && -r "/proc/$pid/cmdline" ]] \
      && tr '\0' '\n' < "/proc/$pid/cmdline" | grep -Fq -- "geocoin-node" \
      && tr '\0' '\n' < "/proc/$pid/cmdline" | grep -Fxq -- "$DATA"; then
      return 0
    fi
  fi
  return 1
}

ensure_secrets() {
  mkdir -p -m 700 "$DATA"
  chmod 700 "$DATA"
  [[ -s "$RPC_PASS_FILE" ]]    || openssl rand -hex 24 > "$RPC_PASS_FILE"
  [[ -s "$WALLET_PASS_FILE" ]] || openssl rand -hex 16 > "$WALLET_PASS_FILE"
  chmod 600 "$RPC_PASS_FILE" "$WALLET_PASS_FILE"
}

ensure_address() {
  if [[ -s "$DATA/mainnet-addr" ]]; then
    tr -d '\r\n' < "$DATA/mainnet-addr"
    return 0
  fi
  ensure_ops
  local a
  # Reuse an existing wallet address if present before minting a new one.
  a="$(RPC '{"jsonrpc":"2.0","id":1,"method":"listaddressbalances","params":{}}' \
    | "$OPS_BIN" json-get result --first-key --default "" 2>/dev/null || true)"
  if [[ -z "$a" ]]; then
    a="$(RPC '{"jsonrpc":"2.0","id":1,"method":"getnewaddress","params":{}}' \
      | "$OPS_BIN" json-get result --default "" 2>/dev/null || true)"
  fi
  if [[ -n "$a" ]]; then
    local tmp_addr
    tmp_addr="$(mktemp "$DATA/.mainnet-addr.XXXXXX")"
    printf '%s\n' "$a" > "$tmp_addr"
    chmod 600 "$tmp_addr"
    mv "$tmp_addr" "$DATA/mainnet-addr"
  fi
  printf '%s' "$a"
}

case "${1:-}" in
  start)
    [[ -x "$NODE_BIN" ]] || { echo "geocoin-node не найден: $NODE_BIN" >&2; exit 1; }
    [[ -f "$ACT_MANIFEST" ]] || { echo "манифест не найден: $ACT_MANIFEST" >&2; exit 1; }
    ensure_secrets
    if is_running; then
      echo "нода mainnet уже запущена (PID $(cat "$PID_FILE"))"
    else
      echo "== Запуск mainnet-клиента (degree) =="
      nohup "$NODE_BIN" \
        --network degree \
        --data-dir "$DATA" \
        --activation-manifest "$ACT_MANIFEST" \
        --rpc --rpc-port "$RPC_PORT" --rpc-user "$RPC_USER" --rpc-pass-file "$RPC_PASS_FILE" \
        --addnode "$ADDNODE" \
        --wallet-password-file "$WALLET_PASS_FILE" \
        --status-interval 60 \
        > "$DATA/node.log" 2>&1 &
      echo $! > "$PID_FILE"
      echo "нода: PID $(cat "$PID_FILE")"
    fi
    ensure_ops
    ready=0
    for _ in $(seq 1 120); do
      if ! is_running; then
        rm -f "$PID_FILE"
        echo "mainnet-нода завершилась раньше готовности RPC (см. $DATA/node.log)" >&2
        exit 1
      fi
      if RPC '{"jsonrpc":"2.0","id":1,"method":"getblockcount","params":{}}' \
        | "$OPS_BIN" rpc-check >/dev/null 2>&1; then
        ready=1
        break
      fi
      sleep 0.5
    done
    [[ "$ready" -eq 1 ]] || { echo "таймаут ожидания RPC mainnet-ноды" >&2; exit 1; }
    bash "$0" status
    ;;
  status)
    ensure_ops
    HEIGHT="$(RPC '{"jsonrpc":"2.0","id":1,"method":"getblockcount","params":{}}' | "$OPS_BIN" json-get result)"
    PEERS="$(RPC '{"jsonrpc":"2.0","id":1,"method":"getpeerinfo","params":{}}' | "$OPS_BIN" json-get result --len)"
    echo "высота:      $HEIGHT"
    echo "peers:       $PEERS"
    echo "адрес:       $(ensure_address)"
    ;;
  address)
    a="$(ensure_address)"
    [[ -n "$a" ]] || { echo "кошелёк не готов" >&2; exit 1; }
    echo "$a"
    ;;
  balance)
    ensure_ops
    a="$(ensure_address)"
    [[ -n "$a" ]] || { echo "кошелёк не готов" >&2; exit 1; }
    REQ="$("$OPS_BIN" rpc-req getaddressbalance --param "$a")"
    RPC "$REQ" | "$OPS_BIN" json-pretty
    ;;
  export-key)
    ensure_ops
    KEY_OUT="$ROOT/data/mainnet-key"
    if [[ -s "$KEY_OUT" && "${2:-}" != "--force" ]]; then
      echo "файл $KEY_OUT уже существует; передайте --force для перезаписи" >&2
      exit 1
    fi
    a="$(ensure_address)"
    [[ -n "$a" ]] || { echo "кошелёк не готов" >&2; exit 1; }
    REQ="$("$OPS_BIN" rpc-req dumpprivkey --param "$a" --param-file "$WALLET_PASS_FILE")"
    PK="$(RPC "$REQ" | "$OPS_BIN" rpc-privkey)"
    TMP_KEY="$(mktemp "$ROOT/data/.mainnet-key.XXXXXX")"
    trap 'rm -f "${TMP_KEY:-}"' EXIT
    printf '%s\n' "$PK" > "$TMP_KEY"
    chmod 600 "$TMP_KEY"
    mv "$TMP_KEY" "$KEY_OUT"
    TMP_KEY=""
    echo "privkey сохранён: $KEY_OUT (0600). Внимание: в проде изолируйте подпись в отдельный signer-сервис/HSM."
    ;;
  stop)
    if is_running; then
      pid="$(cat "$PID_FILE")"
      kill "$pid"
      for _ in $(seq 1 30); do
        kill -0 "$pid" 2>/dev/null || break
        sleep 0.5
      done
      if kill -0 "$pid" 2>/dev/null; then
        echo "ПРЕДУПРЕЖДЕНИЕ: процесс PID $pid не завершился за 15с; PID-файл сохранён" >&2
        exit 1
      fi
      rm -f "$PID_FILE"
      echo "остановлено"
    else
      rm -f "$PID_FILE"
      echo "не запущена"
    fi
    ;;
  *)
    grep '^#   bash' "$0" | sed 's/^#   //'
    ;;
esac
