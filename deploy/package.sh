#!/usr/bin/env bash
# Build a native archive using an explicit allowlist.
set -euo pipefail
cd "$(dirname "$0")/.."
case $(uname -s) in
  Linux) platform=linux ;;
  Darwin) platform=macos ;;
  *) echo "Build the bundle on Linux or macOS." >&2; exit 1 ;;
esac
target=${CARGO_TARGET_DIR:-target}
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=/builder --remap-path-prefix=$PWD=/ace"
cargo build --locked --profile release-min --bin ace
name=ace-controller-$platform-$(uname -m)
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/$name" "$target/dist"
install -m755 "$target/release-min/ace" "$stage/$name/"
if [[ $platform = linux ]]; then
  install -m755 deploy/install.sh deploy/setup-qwen-tts.sh "$stage/$name/"
  install -m644 deploy/ace-controller.service "$stage/$name/"
else
  install -m755 deploy/Start-ACE.command "$stage/$name/"
fi
install -m644 deploy/START.md deploy/providers.example.json web/vendor/markdown-it.LICENSE "$stage/$name/"
if [[ -f android/ace-controller.apk ]]; then
  install -m644 android/ace-controller.apk "$stage/$name/"
fi
if [[ $platform = linux ]]; then
  tar --owner=0 --group=0 --numeric-owner -czf "$target/dist/$name.tar.gz" -C "$stage" "$name"
  (cd "$target/dist" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
else
  COPYFILE_DISABLE=1 tar --uid 0 --gid 0 --numeric-owner -czf "$target/dist/$name.tar.gz" -C "$stage" "$name"
  (cd "$target/dist" && shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256")
fi
echo "$target/dist/$name.tar.gz"
