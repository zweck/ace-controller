#!/usr/bin/env bash
# Optional local Qwen3-TTS 0.6B CustomVoice onboarding installer for ACE Controller.
# Reuses an already-running local Qwen3-TTS or Kokoro endpoint if present, or
# builds qwen-tts-cpp-server + downloads Q4_K_M GGUF weights (~860 MB) into
# ~/.local/share/ace-controller/qwen-tts with a user systemd unit on 127.0.0.1:8881.
set -euo pipefail
umask 077

ACE_URL="${ACE_URL:-http://127.0.0.1:7070}"
TTS_PORT="${ACE_TTS_PORT:-8881}"
TTS_VOICE="${ACE_TTS_VOICE:-}"
INSTALL_DIR="${ACE_HOME:-$HOME/.local/share/ace-controller}/qwen-tts"
CONFIG_ENV="$HOME/.config/ace-controller/config.env"
FORCE_INSTALL=false

while (($#)); do
  case "$1" in
    --port) TTS_PORT="${2:?Expected port}"; shift 2 ;;
    --voice) TTS_VOICE="${2:?Expected speaker name}"; shift 2 ;;
    --ace-url) ACE_URL="${2:?Expected ACE daemon URL}"; shift 2 ;;
    --force-install) FORCE_INSTALL=true; shift ;;
    -h|--help)
      echo "Usage: $0 [--port 8881] [--voice Serena] [--ace-url http://127.0.0.1:7070] [--force-install]"
      exit 0
      ;;
    *) echo "Unknown argument $1. Use --help." >&2; exit 2 ;;
  esac
done

wire_ace_tts() {
  local endpoint="$1"
  local voice="$2"
  local model="${3:-qwen-talker-0.6b-customvoice-Q4_K_M.gguf}"
  mkdir -p "$(dirname "$CONFIG_ENV")"
  if [[ -f "$CONFIG_ENV" ]]; then
    grep -v -E '^(ACE_TTS_ENDPOINT|ACE_TTS_VOICE|ACE_TTS_MODEL)=' "$CONFIG_ENV" > "$CONFIG_ENV.next" || true
  else
    : > "$CONFIG_ENV.next"
  fi
  printf 'ACE_TTS_ENDPOINT="%s"\nACE_TTS_VOICE="%s"\nACE_TTS_MODEL="%s"\n' \
    "$endpoint" "$voice" "$model" >> "$CONFIG_ENV.next"
  mv "$CONFIG_ENV.next" "$CONFIG_ENV"

  if curl -fsS --max-time 2 "$ACE_URL/api/voice/config" >/dev/null 2>&1; then
    local cur
    cur=$(curl -fsS --max-time 2 "$ACE_URL/api/voice/config")
    python3 - "$cur" "$endpoint" "$voice" "$model" <<'PY' | curl -fsS -X PUT \
      -H "Content-Type: application/json" --data-binary @- "$ACE_URL/api/voice/config" >/dev/null 2>&1 || true
import json, sys
cfg = json.loads(sys.argv[1])
cfg["tts_endpoint"] = sys.argv[2]
cfg["tts_voice"] = sys.argv[3]
cfg["tts_engine"] = sys.argv[4]
print(json.dumps(cfg))
PY
  fi
  echo "Configured ACE TTS: $endpoint (voice: $voice)"
}

if [[ "$FORCE_INSTALL" != "true" ]]; then
  for candidate in "8880:bf_emma" "8881:Serena" "8882:Serena"; do
    p="${candidate%%:*}"
    v="${candidate##*:}"
    if models=$(curl -fsS --max-time 1 "http://127.0.0.1:$p/v1/models" 2>/dev/null); then
      if grep -qiE 'qwen|kokoro|tts|speech' <<<"$models"; then
        model_id=$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]).get("data") or []; print(d[0].get("id","") if d else "")' "$models" 2>/dev/null || true)
        echo "Detected running local TTS server at http://127.0.0.1:$p (${model_id:-local}). Reusing it."
        if [[ "${model_id,,}" == *kokoro* ]]; then v=bf_emma; fi
        if [[ "${model_id,,}" == *qwen* ]]; then v=Serena; fi
        wire_ace_tts "http://127.0.0.1:$p" "${TTS_VOICE:-$v}" "${model_id:-tts-1}"
        exit 0
      fi
    fi
  done
fi

for cmd in git cmake curl; do
  command -v "$cmd" >/dev/null 2>&1 || {
    echo "Missing required tool '$cmd'. Install it first, then re-run $0." >&2
    exit 1
  }
done

mkdir -p "$INSTALL_DIR/models"
if [[ ! -d "$INSTALL_DIR/engine/.git" ]]; then
  echo "Cloning qwen-tts-cpp-server into $INSTALL_DIR/engine..."
  git clone --depth 1 https://github.com/fr4j4/qwen-tts-cpp-server.git "$INSTALL_DIR/engine"
fi

cmake_args=(-S "$INSTALL_DIR/engine" -B "$INSTALL_DIR/engine/build" -DCMAKE_BUILD_TYPE=Release -DGGML_BLAS=OFF -DGGML_NATIVE=ON)
if command -v nvcc >/dev/null 2>&1; then
  echo "CUDA detected — building Qwen3-TTS server with CUDA acceleration..."
  cmake_args+=(-DGGML_CUDA=ON)
else
  echo "Building Qwen3-TTS server (CPU backend)..."
  cmake_args+=(-DGGML_CUDA=OFF)
fi
cmake "${cmake_args[@]}"
cmake --build "$INSTALL_DIR/engine/build" --target tts-server -j "$(nproc 2>/dev/null || echo 4)"

BASE_HF="https://huggingface.co/Serveurperso/Qwen3-TTS-GGUF/resolve/main"
for file in qwen-talker-0.6b-customvoice-Q4_K_M.gguf qwen-tokenizer-12hz-Q4_K_M.gguf; do
  if [[ ! -s "$INSTALL_DIR/models/$file" ]]; then
    echo "Downloading $file..."
    curl -fL --progress-bar "$BASE_HF/$file" -o "$INSTALL_DIR/models/$file.part"
    mv "$INSTALL_DIR/models/$file.part" "$INSTALL_DIR/models/$file"
  fi
done

if systemctl --user show-environment >/dev/null 2>&1; then
  unit="$HOME/.config/systemd/user/ace-qwen-tts.service"
  mkdir -p "$(dirname "$unit")"
  cat > "$unit" <<EOF
[Unit]
Description=ACE Local Qwen3-TTS 0.6B CustomVoice Server
After=network-online.target

[Service]
Type=simple
WorkingDirectory=$INSTALL_DIR
ExecStart=$INSTALL_DIR/engine/build/tts-server --model $INSTALL_DIR/models/qwen-talker-0.6b-customvoice-Q4_K_M.gguf --codec $INSTALL_DIR/models/qwen-tokenizer-12hz-Q4_K_M.gguf --host 127.0.0.1 --port $TTS_PORT --lang english --threads 4 --chunk-sec 9 --left-context-sec 1
Restart=on-failure
RestartSec=4
NoNewPrivileges=yes
PrivateTmp=yes

[Install]
WantedBy=default.target
EOF
  systemctl --user daemon-reload
  systemctl --user enable --now ace-qwen-tts.service
  for _ in $(seq 1 30); do
    if curl -fsS --max-time 1 "http://127.0.0.1:$TTS_PORT/health" >/dev/null 2>&1; then
      break
    fi
    sleep 0.5
  done
fi

wire_ace_tts "http://127.0.0.1:$TTS_PORT" "${TTS_VOICE:-Serena}" "qwen-talker-0.6b-customvoice-Q4_K_M.gguf"
echo "Local Qwen3-TTS setup complete on http://127.0.0.1:$TTS_PORT."
