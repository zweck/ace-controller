#!/usr/bin/env bash
# Build a native archive using an explicit allowlist.
set -euo pipefail
cd "$(dirname "$0")/.."
case $(uname -s) in
  Linux) platform=linux ;;
  Darwin) platform=macos; export MACOSX_DEPLOYMENT_TARGET=13.0 ;;
  *) echo "Build the bundle on Linux or macOS." >&2; exit 1 ;;
esac
target=${CARGO_TARGET_DIR:-target}
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=/builder --remap-path-prefix=$PWD=/ace"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
if [[ $# = 1 && $1 = --practice && $platform = linux ]]; then
  cargo build --locked --profile release-min --features ace-daemon/practice --bin ace-practice
  name=ace-practice-$platform-$(uname -m)
  mkdir "$stage/$name"
  install -m755 "$target/release-min/ace-practice" "$stage/$name/ACE Practice"
  install -m644 docs/practice.md "$stage/$name/README.md"
  install -m644 LICENSE-MIT LICENSE-APACHE web/vendor/{markdown-it,whisper,xterm}.LICENSE "$stage/$name/"
elif [[ $# = 0 ]]; then
  cargo build --locked --profile release-min --bin ace
  name=ace-controller-$platform-$(uname -m)
  mkdir "$stage/$name"
  if [[ $platform = linux ]]; then
    install -m755 "$target/release-min/ace" "$stage/$name/"
    install -m755 deploy/install.sh deploy/setup-qwen-tts.sh "$stage/$name/"
    install -m644 deploy/ace-controller.service "$stage/$name/"
  else
    deploy/macos/build.sh "$target/release-min/ace" "$stage/$name"
    install -m755 deploy/Start-ACE.command "$stage/$name/"
  fi
  install -m644 deploy/START.md deploy/providers.example.json LICENSE-MIT LICENSE-APACHE web/vendor/{markdown-it,whisper,xterm}.LICENSE "$stage/$name/"
  if [[ -f android/ace-controller.apk ]]; then
    install -m644 android/ace-controller.apk "$stage/$name/"
  fi
else
  echo "Usage: $0 [--practice (Linux only)]" >&2
  exit 2
fi
# Let Cargo initialise the target directory and its cache marker first.
mkdir -p "$target/dist"
if [[ $platform = linux ]]; then
  tar --owner=0 --group=0 --numeric-owner -czf "$target/dist/$name.tar.gz" -C "$stage" "$name"
  (cd "$target/dist" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
else
  COPYFILE_DISABLE=1 tar --uid 0 --gid 0 --numeric-owner -czf "$target/dist/$name.tar.gz" -C "$stage" "$name"
  (cd "$target/dist" && shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256")
fi
echo "$target/dist/$name.tar.gz"
