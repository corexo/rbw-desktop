#!/bin/sh
# Makes and uses passkeys in Chromium with the extension's two page scripts,
# through the app and rbw-ng, against a throwaway Vaultwarden in Docker:
#
#     RBW_NG=~/src/rbw-ng CHROMIUM=/usr/bin/chromium browser/test/passkeys.sh
#
# It needs Python with `playwright` and `cryptography` ($PYTHON to name
# another), and runs in a HOME of its own. What it can't show is Firefox
# itself: background.js, native messaging and the MAIN world are stand-ins.
set -eu
: "${RBW_NG:?set RBW_NG to an rbw-ng checkout}"
: "${CHROMIUM:?set CHROMIUM to a Chromium}"
export CHROMIUM
python=${PYTHON:-python3}
root=$(cd "$(dirname "$0")/../.." && pwd)
RBW_NG=$(cd "$RBW_NG" && pwd)
(cd "$root" && cargo build --quiet -p rbw-desktop)
(cd "$RBW_NG" && cargo build --quiet --bins)
name="rbw-desktop-passkeys-$$"
port=$((20000 + $$ % 20000))
home=$(mktemp -d /tmp/rbwpk.XXXXXX)
cleanup() {
  docker rm -f "$name" >/dev/null 2>&1 || true
  for pidfile in "$home"/run/rbw*/pidfile; do
    if [ -f "$pidfile" ]; then kill "$(cat "$pidfile")" 2>/dev/null || true; fi
  done
  rm -rf "$home"
}
trap cleanup EXIT INT TERM
docker run -d --name "$name" -p "127.0.0.1:$port:80" -e SIGNUPS_ALLOWED=true -e I_REALLY_WANT_VOLATILE_STORAGE=true vaultwarden/server:latest >/dev/null
server="http://127.0.0.1:$port"
tries=0
until curl -sf "$server/alive" >/dev/null; do
  tries=$((tries + 1))
  [ "$tries" -lt 60 ] || { echo "Vaultwarden didn't start" >&2; exit 1; }
  sleep 1
done
PYTHONDONTWRITEBYTECODE=1 "$python" - "$RBW_NG/tools/scripting-check" "$server" <<'PY'
import importlib.machinery, importlib.util, sys
loader = importlib.machinery.SourceFileLoader("scripting_check", sys.argv[1])
check = importlib.util.module_from_spec(importlib.util.spec_from_loader("scripting_check", loader))
loader.exec_module(check)
check.register(sys.argv[2], "pk@example.com", "correct horse battery staple")
PY
mkdir -m 700 "$home/run"
export HOME="$home" XDG_RUNTIME_DIR="$home/run" XDG_CONFIG_HOME="$home/.config" XDG_CACHE_HOME="$home/.cache" XDG_DATA_HOME="$home/.local/share"
export RBW="$RBW_NG/target/debug/rbw" RBW_DESKTOP_RBW="$RBW_NG/target/debug/rbw" APP="$root/target/debug/rbw-desktop" EXT="$root/browser/zen"
"$RBW" config set base_url "$server"; "$RBW" config set email pk@example.com
printf 'correct horse battery staple' | "$RBW" login --password-stdin
printf 'correct horse battery staple' | "$RBW" unlock --password-stdin
"$python" "$root/browser/test/passkeys.py"
