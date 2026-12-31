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
mkdir -p "${config%/*}"
exec 9<"${config%/*}"
flock -n 9 || { echo "Another ACE installer is running" >&2; exit 1; }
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
saved_port=7070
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
command -v ss >/dev/null || { echo 'Install iproute2 (ss) to verify the ACE service.' >&2; exit 1; }
systemctl --user show-environment >/dev/null || { echo 'A systemd user session is required. Alternatively run ace daemon.' >&2; exit 1; }
if [[ -x "$here/ace" ]]; then
  binary="$here/ace"
else
  command -v cargo >/dev/null || { echo 'Install the stable Rust toolchain or use the Linux binary bundle.' >&2; exit 1; }
  (cd "$here/.." && cargo build --locked --profile release-min --bin ace)
  binary="${CARGO_TARGET_DIR:-$here/../target}/release-min/ace"
fi
"$binary" --version
# Stage each replacement beside its destination, including when ~/.config and
# ~/.local live on different filesystems. Keep the originals until health passes.
service=ace-controller.service
app="$HOME/.local/bin/ace"
speech="$HOME/.local/lib/ace-controller/ace-speech"
unit="$HOME/.config/systemd/user/$service"
mkdir -p "${app%/*}" "${unit%/*}" "${speech%/*}"
if [[ -L $speech || ( -e $speech && ! -f $speech/sherpa-onnx-node/package.json ) ]]; then
  echo "Refusing to replace $speech" >&2
  exit 1
fi
for dest in "$app" "$unit"; do
  if [[ -L $dest || ( -e $dest && ! -f $dest ) ]]; then
    echo "Refusing to replace $dest" >&2
    exit 1
  fi
done

# Capture the rollback state in one query. A failed query and an inactive
# service can both give is-active a nonzero exit code.
snapshot_service() {
  local info key value load=unknown active=unknown file=unknown
  service_pid=0
  info=$(systemctl --user show --all --property=LoadState,ActiveState,UnitFileState,MainPID "$service") || return 1
  while IFS='=' read -r key value; do
    case "$key" in
      LoadState) load=$value ;;
      ActiveState) active=$value ;;
      UnitFileState) file=$value ;;
      MainPID) service_pid=$value ;;
    esac
  done <<<"$info"
  if [[ $load == not-found && $active == inactive && -z $file && $service_pid == 0 && ! -e $unit ]]; then
    was_active=false
    enabled=false
    return 0
  fi
  [[ $load == loaded ]] || return 1
  case "$active" in
    active) [[ $service_pid =~ ^[1-9][0-9]*$ ]] || return 1; was_active=true ;;
    inactive|failed) [[ $service_pid == 0 ]] || return 1; was_active=false ;;
    *) return 1 ;;
  esac
  case "$file" in
    enabled) enabled=true ;;
    disabled) enabled=false ;;
    *) return 1 ;;
  esac
}

# Type=simple can be active before bind(). Check the actual loopback
# listener, including when rolling back to an older ACE without this check.
listener_pid() {
  local pid sockets
  systemctl --user is-active --quiet "$service" || return 1
  pid=$(systemctl --user show --property=MainPID --value "$service") || return 1
  [[ $pid =~ ^[1-9][0-9]*$ ]] || return 1
  sockets=$(ss -H -4 -ltnp "src 127.0.0.1:$1") || return 1
  [[ $sockets != *$'\n'* && $sockets == *",pid=$pid,"* ]] || return 1
  printf '%s\n' "$pid"
}

wait_healthy() {
  local url="http://127.0.0.1:$1" pid after
  for _ in {1..40}; do
    if pid=$(listener_pid "$1") &&
       NO_PROXY=127.0.0.1 no_proxy=127.0.0.1 timeout 2 "$app" --url "$url" status >/dev/null 2>&1 &&
       after=$(listener_pid "$1") && [[ $after == "$pid" ]]; then
      return 0
    fi
    sleep 0.25
  done
  return 1
}

restore() {
  local folder=$1 dest=$2
  # A remaining staged file means the atomic rename never happened.
  if [[ -e $folder/next ]]; then return 0; fi
  if [[ -e $folder/old ]]; then
    mv -fT "$folder/old" "$dest"
  else
    rm -f -- "$dest"
  fi
}

rollback=false
restarting=false
enabling=false
was_active=false
stage=''
bin_stage=''
unit_stage=''
speech_stage=''
cleanup() {
  local status=$1 failed=false
  trap - EXIT
  trap '' HUP INT TERM
  if [[ $rollback == true ]]; then
    echo "ACE installation failed. Restoring the previous installation." >&2
    if [[ $restarting == true ]]; then systemctl --user stop "$service" || failed=true; fi
    if [[ $enabling == true ]]; then systemctl --user disable "$service" || failed=true; fi
    restore "$bin_stage" "$app" || failed=true
    restore "$unit_stage" "$unit" || failed=true
    if [[ ! -e $speech_stage/next ]]; then mv -T "$speech" "$speech_stage/next" || failed=true; fi
    if [[ -d $speech_stage/old ]]; then mv -T "$speech_stage/old" "$speech" || failed=true; fi
    if [[ $configure == true ]]; then restore "$stage" "$config" || failed=true; fi
    systemctl --user daemon-reload || failed=true
    if [[ $restarting == true && $was_active == true && $failed == false ]]; then
      systemctl --user restart "$service" && wait_healthy "$saved_port" || failed=true
    fi
    if [[ $failed == true ]]; then
      echo "Recovery incomplete. Check systemctl --user status $service and retain $bin_stage, $unit_stage, $speech_stage and $stage." >&2
      exit 1
    fi
    echo "Previous installation restored." >&2
  fi
  for folder in "$bin_stage" "$unit_stage" "$speech_stage" "$stage"; do
    if [[ -n $folder ]]; then rm -rf -- "$folder"; fi
  done
  exit "$status"
}
trap 'cleanup "$?"' EXIT
trap 'exit 1' HUP INT TERM
stage=$(mktemp -d "$config.XXXXXXXX")
bin_stage=$(mktemp -d "${app%/*}/.ace-install.XXXXXXXX")
unit_stage=$(mktemp -d "${unit%/*}/.ace-install.XXXXXXXX")
speech_stage=$(mktemp -d "${speech%/*}/.ace-install.XXXXXXXX")
if [[ -x $here/ace ]]; then
  cp -a "$here/ace-speech" "$speech_stage/next"
else
  "$here/bundle-speech.sh" "$speech_stage/next"
fi
[[ -x $speech_stage/next/node && -s $speech_stage/next/sherpa-onnx-node/package.json ]]
for file in encoder.int8.onnx encoder.int8.weights decoder.int8.onnx joiner.int8.onnx tokens.txt; do
  [[ -s $speech_stage/next/model/$file ]] || { echo "Missing speech model file $file" >&2; exit 1; }
done
install -m755 "$binary" "$bin_stage/next"
install -m644 "$here/$service" "$unit_stage/next"
candidate=$config
if [[ $configure == true ]]; then
  # systemd EnvironmentFile uses double-quoted values. Never evaluate them as shell code.
  setting() {
    local value=$2
    [[ $value != *$'\n'* && $value != *$'\r'* ]] || exit 2
    value=${value//\\/\\\\}
    value=${value//\"/\\\"}
    printf '%s="%s"\n' "$1" "$value"
  }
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
  candidate="$stage/next"
else
  echo "Keeping $config"
fi

if [[ -f $app ]]; then cp -p "$app" "$bin_stage/old"; fi
if [[ -f $unit ]]; then cp -p "$unit" "$unit_stage/old"; fi
if [[ $configure == true && -f $config ]]; then
  cp -p "$config" "$stage/old"
  cat "$config" >"$stage/previous"
fi
if ! snapshot_service; then
  echo "Cannot determine a stable rollback state. Check systemctl --user status $service before retrying." >&2
  exit 1
fi

# Let systemd resolve ACE_HOME just as it will for the service, including
# quoted values in EnvironmentFile. Never source user settings as shell code.
check_storage() {
  systemd-run --user --wait --pipe --quiet --collect --working-directory="$HOME" \
    --property="EnvironmentFile=$1" "$2" check-storage --service-pid "$service_pid"
}
check_storage "$candidate" "$bin_stage/next"

rollback=true
if [[ -d $speech ]]; then mv -T "$speech" "$speech_stage/old"; fi
mv -T "$speech_stage/next" "$speech"
mv -fT "$bin_stage/next" "$app"
mv -fT "$unit_stage/next" "$unit"
if [[ $configure == true ]]; then mv -fT "$stage/next" "$config"; fi
systemctl --user daemon-reload
if [[ $enabled == false ]]; then
  enabling=true
  systemctl --user enable "$service"
fi
# A viewer might have connected during the swap or daemon-reload. We can
# still roll back without stopping the original process at this point.
if [[ $was_active == true ]]; then check_storage "$config" "$app"; fi
restarting=true
systemctl --user restart "$service"
if ! wait_healthy "$health_port"; then
  echo "Could not start ACE. Run journalctl --user -u $service -n 30" >&2
  exit 1
fi
if [[ -f $stage/previous ]]; then mv -fT "$stage/previous" "$config.previous"; fi
rollback=false

ace_url="http://127.0.0.1:$health_port"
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
