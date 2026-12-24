#!/usr/bin/env bash
# Install from the repository or the standalone Linux bundle. No sudo needed.
set -euo pipefail
umask 077
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
config="$HOME/.config/ace-controller/config.env"
workspace=''
port=''
address=''
set_address=false
with_qwen_tts=false
tts_prompt=true
while (($#)); do
  case $1 in
    --workspace) workspace=${2:?Expected a folder}; shift 2 ;;
    --address) address=${2:?Expected a private IP address}; set_address=true; shift 2 ;;
    --port) port=${2:?Expected a port}; shift 2 ;;
    --local) address=''; set_address=true; shift ;;
    --with-qwen-tts) with_qwen_tts=true; shift ;;
    --no-tts-prompt) tts_prompt=false; shift ;;
    -h|--help) echo "Usage: $0 [--workspace PATH] [--port PORT] [--address PRIVATE_IP | --local] [--with-qwen-tts] [--no-tts-prompt]"; exit 0 ;;
    *) echo "Unknown argument $1. Use --help." >&2; exit 2 ;;
  esac
done
if [[ -L $config || ( -e $config && ! -f $config ) ]]; then
  echo "Expected a regular config file at $config" >&2
  exit 1
fi
# Only a first install takes defaults from this shell. On upgrade an empty
# option means leave every corresponding assignment in EnvironmentFile alone.
if [[ ! -f $config ]]; then
  workspace=${workspace:-$PWD}
  port=${port:-7070}
fi
if [[ -n $workspace ]]; then
  [[ -d $workspace ]] || { echo "Workspace not found" >&2; exit 1; }
  workspace=$(cd -- "$workspace" && pwd -P)
fi
# Read the effective port for the health check without sourcing config.env.
# Only edit one-line assignments. A continuation could contain a line that
# looks like an ACE setting but is actually part of another value.
configure=false
if [[ -n $workspace || -n $port || $set_address == true ]]; then configure=true; fi
health_port=$port
if [[ -f $config ]]; then
  saved_port=$(awk -v edit="$configure" '
    BEGIN {port = 7070}
    /^[[:space:]]*[A-Za-z_][A-Za-z_0-9]*[[:space:]]*=/ {
      value = $0
      sub(/^[^=]*=[[:space:]]*/, "", value)
      sub(/[[:space:]]+$/, "", value)
      if (edit == "true" && (value ~ /^"([^"\\]|\\.)*$/ ||
          value ~ /^\047[^\047]*$/ || value ~ /(^|[^\\])(\\\\)*\\$/)) {
        print "Cannot safely edit multiline config.env settings" > "/dev/stderr"
        exit 1
      }
      if ($0 ~ /^[[:space:]]*ACE_PORT[[:space:]]*=/) {
        if (value ~ /^"[0-9]+"$/ || value ~ /^\047[0-9]+\047$/)
          value = substr(value, 2, length(value)-2)
        port = value
      }
    }
    END {print port}
  ' "$config")
  health_port=${port:-$saved_port}
fi
if [[ ! $health_port =~ ^[1-9][0-9]{0,4}$ ]] || ((health_port>65535)); then echo "Invalid port" >&2; exit 1; fi
if [[ -n $address ]]; then
  command -v ip >/dev/null && ip -o addr show | awk '{split($4,a,"/");print a[1]}' | grep -Fx -- "$address" >/dev/null && [[ $address != 127.* && $address != ::1 ]] || {
    echo "Use an assigned LAN or VPN address. Check ip -br addr." >&2; exit 1;
  }
fi
systemctl --user show-environment >/dev/null || { echo 'A systemd user session is required. Alternatively run ace daemon.' >&2; exit 1; }
if [[ -x "$here/ace" ]]; then
  binary="$here/ace"
else
  command -v cargo >/dev/null || { echo 'Install the stable Rust toolchain or use the Linux binary bundle.' >&2; exit 1; }
  (cd "$here/.." && cargo build --locked --profile release-min --bin ace)
  binary="${CARGO_TARGET_DIR:-$here/../target}/release-min/ace"
fi
"$binary" --version
if [[ $configure == true ]]; then
  mkdir -p "$(dirname "$config")"
  # systemd EnvironmentFile uses double-quoted values. Never evaluate them as shell code.
  setting() {
    local value=$2
    [[ $value != *$'\n'* && $value != *$'\r'* ]] || exit 2
    value=${value//\\/\\\\}
    value=${value//\"/\\\"}
    printf '%s="%s"\n' "$1" "$value"
  }
  stage=$(mktemp -d "$config.XXXXXXXX")
  trap 'rm -rf -- "$stage"' EXIT
  {
    if [[ -f $config ]]; then
      # Retain comments, PATH, voice options and any user-added settings.
      # Remove all old copies of an overridden key, including for --local.
      awk -v workspace="${workspace:+1}" -v port="${port:+1}" -v address="$set_address" '
        workspace && /^[[:space:]]*ACE_WORKSPACE[[:space:]]*=/ {next}
        port && /^[[:space:]]*ACE_PORT[[:space:]]*=/ {next}
        address == "true" && /^[[:space:]]*ACE_MESH_IP[[:space:]]*=/ {next}
        {print}
      ' "$config"
    fi
    if [[ -n $workspace ]]; then setting ACE_WORKSPACE "$workspace"; fi
    if [[ -n $port ]]; then setting ACE_PORT "$port"; fi
    if [[ -n $address ]]; then setting ACE_MESH_IP "$address"; fi
    if [[ ! -f $config ]]; then setting PATH "$PATH"; fi
  } >"$stage/next"
  if [[ -f $config ]]; then
    cat "$config" >"$stage/previous"
    mv -fT "$stage/previous" "$config.previous"
  fi
  mv -fT "$stage/next" "$config"
else
  echo "Keeping $config"
fi
install -Dm755 "$binary" "$HOME/.local/bin/ace.next"
mv -f "$HOME/.local/bin/ace.next" "$HOME/.local/bin/ace"
install -Dm644 "$here/ace-controller.service" "$HOME/.config/systemd/user/ace-controller.service"
systemctl --user daemon-reload
systemctl --user enable ace-controller.service
systemctl --user restart ace-controller.service
ace_url="http://127.0.0.1:$health_port"
for _ in {1..40}; do
  if systemctl --user is-active --quiet ace-controller.service && "$HOME/.local/bin/ace" --url "$ace_url" status >/dev/null 2>&1; then
    voice_json=$(curl -fsS --max-time 2 "$ace_url/api/voice/config" 2>/dev/null || true)
    detected_ep=$(sed -n 's/.*"tts_endpoint":"\([^"]*\)".*/\1/p' <<<"$voice_json")
    if [[ -n "$detected_ep" ]]; then
      echo "Local TTS ready: $detected_ep"
    elif [[ "$with_qwen_tts" == "true" && -x "$here/setup-qwen-tts.sh" ]]; then
      "$here/setup-qwen-tts.sh" --ace-url "$ace_url"
    elif [[ "$tts_prompt" == "true" && -t 0 && -x "$here/setup-qwen-tts.sh" ]]; then
      read -r -p "ACE prefers English device speech without Kokoro. Switch to optional Qwen3-TTS (Serena, ~860 MB)? [y/N] " reply || reply=""
      if [[ "$reply" =~ ^[Yy]$ ]]; then
        "$here/setup-qwen-tts.sh" --ace-url "$ace_url"
      fi
    fi
    echo "Open $ace_url/ in your browser."
    echo "For Android, open $ace_url/?setup=phone for router, firewall and pairing guidance."
    exit 0
  fi
  sleep 0.25
done
echo "Could not start ACE. Run journalctl --user -u ace-controller.service -n 30" >&2
exit 1
