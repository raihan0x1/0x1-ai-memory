#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT_DIR"

PORT="${OX1_MEMORY_PORT:-10101}"
BIN_HOME="${HOME}/.0x1-memory/bin/0x1-memory"
BIN_LOCAL="${HOME}/.local/bin/0x1-memory"

echo "==> Building embedded Web UI"
(cd ui && pnpm build)

echo "==> Building release binary (0x1-memory)"
cargo build --release --bin 0x1-memory

if [[ -x "$BIN_HOME" ]]; then
  echo "==> Stopping existing daemon on port ${PORT}"
  "$BIN_HOME" stop --port "$PORT" || true
fi

install_atomic() {
  local src="$1"
  local dst="$2"
  local dir base tmp
  dir="$(dirname "$dst")"
  base="$(basename "$dst")"
  mkdir -p "$dir"
  tmp="${dir}/.${base}.ox1-tmp.$$"
  install -m 755 "$src" "$tmp"
  mv -f "$tmp" "$dst"
}

echo "==> Atomically installing 0x1-memory to ${BIN_HOME} and ${BIN_LOCAL}"
install_atomic "target/release/0x1-memory" "$BIN_HOME"
install_atomic "target/release/0x1-memory" "$BIN_LOCAL"

INSTALLED_VER="$("$BIN_HOME" --version | awk '{print $NF}')"
if [[ -n "$INSTALLED_VER" ]]; then
  ver_tmp="$(dirname "$BIN_HOME")/.version.ox1-tmp.$$"
  printf '%s\n' "$INSTALLED_VER" > "$ver_tmp"
  chmod 600 "$ver_tmp"
  mv -f "$ver_tmp" "$(dirname "$BIN_HOME")/.version"
fi

echo "==> Starting daemon on port ${PORT}"
"$BIN_HOME" start --port "$PORT"

echo "==> Verifying http://127.0.0.1:${PORT}/health"
python3 - "$PORT" <<'PY'
import json, os, sys, time, urllib.request

port = sys.argv[1]
url = f"http://127.0.0.1:{port}/health"
plist_path = os.path.expanduser("~/Library/LaunchAgents/com.0x1.memory.plist")
expect_launchd = (
    sys.platform == "darwin"
    and os.path.exists(plist_path)
    and f"<string>{port}</string>" in open(plist_path, encoding="utf-8").read()
)
last_err = None
for _ in range(15):
    try:
        with urllib.request.urlopen(url, timeout=2) as r:
            body = json.loads(r.read().decode())
            if body.get("ok"):
                if expect_launchd and body.get("supervisor") != "launchd":
                    raise SystemExit(
                        f"Daemon responded OK but is unmanaged (expected supervisor='launchd'): {body}"
                    )
                print("Health OK:", body)
                raise SystemExit(0)
    except SystemExit:
        raise
    except Exception as exc:
        last_err = exc
        time.sleep(0.2)
raise SystemExit(f"Daemon health check failed at {url}: {last_err}")
PY
