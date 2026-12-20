#!/bin/bash
# Launch locally from a macOS bundle or a source checkout. The user still
# opts in to internet access in the dashboard.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
binary="$here/ace"
if [[ ! -x "$binary" ]]; then
  cd "$here/.."
  command -v cargo >/dev/null || { echo "Install Rust and the Xcode command line tools to build from source." >&2; exit 1; }
  cargo build --locked --profile release-min --bin ace
  binary="${CARGO_TARGET_DIR:-target}/release-min/ace"
fi
port=${ACE_PORT:-7070}
if [[ ! $port =~ ^[1-9][0-9]{0,4}$ ]] || ((port > 65535)); then
  echo "Invalid port" >&2
  exit 2
fi
url="http://127.0.0.1:$port/"
echo "Open ${url}?setup=phone for phone setup. Keep this Terminal open while using ACE."
"$binary" daemon --host 127.0.0.1 --port "$port" --workspace "${ACE_WORKSPACE:-$HOME}" --no-qr &
daemon=$!
trap 'kill "$daemon" 2>/dev/null || true' EXIT
for ((i=0; i<60; i++)); do
  sleep .2
  kill -0 "$daemon" 2>/dev/null || break
  if curl --noproxy '*' --max-time 1 -fs "${url}api/health" >/dev/null; then
    open "${url}?setup=phone" || echo "Open the setup link above in your browser."
    break
  fi
done
wait "$daemon"
