#!/usr/bin/env bash
# Release bootstrap for Linux and macOS. The release workflow pins the tag.
set -euo pipefail

fail() {
  printf 'ACE installer: %s\n' "$*" >&2
  exit 1
}

download() {
  local repo=zweck/ace-controller tag=latest base file
  if [[ -n ${ACE_DIST_DIR:-} ]]; then
    cp "$ACE_DIST_DIR/$archive" "$ACE_DIST_DIR/$archive.sha256" "$tmp/"
  elif command -v gh >/dev/null && gh auth status --hostname github.com >/dev/null 2>&1; then
    local args=(-R "github.com/$repo" -D "$tmp" -p "$archive" -p "$archive.sha256")
    if [[ $tag != latest ]]; then args+=("$tag"); fi
    gh release download "${args[@]}"
  else
    base="https://github.com/$repo/releases"
    if [[ $tag == latest ]]; then base+=/latest/download; else base+="/download/$tag"; fi
    for file in "$archive" "$archive.sha256"; do
      curl --proto '=https' --proto-redir '=https' -fsSL "$base/$file" -o "$tmp/$file" ||
        fail "Download failed. Verify a release is published for your platform (or sign in with gh auth login for a private repository)."
    done
  fi
}

install_mac() {
  local apps="$HOME/Applications" dest="$HOME/Applications/ACE.app" id
  local app="$tmp/$name/ACE.app"
  [[ -x $app/Contents/MacOS/AceLauncher && -x $app/Contents/MacOS/ace ]] || fail "Incomplete Mac app"
  codesign --verify --deep --strict "$app"
  if [[ -e $dest || -L $dest ]]; then
    [[ -d $dest && ! -L $dest ]] || fail "Refusing to replace $dest"
    id=$(plutil -extract CFBundleIdentifier raw -o - "$dest/Contents/Info.plist")
    [[ $id == sh.ace.controller.macos ]] || fail "Another app already uses $dest"
    if pgrep -x AceLauncher >/dev/null; then fail "Quit ACE from the menu bar before updating"; fi
  fi

  mkdir -p "$apps"
  stage=$(mktemp -d "$apps/.ace-install.XXXXXXXX")
  # Stage on the destination volume. On a failed swap retain the old app.
  ditto "$app" "$stage/ACE.app"
  codesign --verify --deep --strict "$stage/ACE.app"
  if [[ -d $dest ]]; then mv "$dest" "$stage/previous.app"; fi
  if ! mv "$stage/ACE.app" "$dest"; then
    if [[ -d $stage/previous.app ]]; then
      mv "$stage/previous.app" "$dest" || fail "Restore ACE from $stage/previous.app"
    fi
    fail "Could not install $dest"
  fi
  installed=true
  echo "Installed $dest. Open it from Finder to start ACE."
}

main() {
  if [[ ${1:-} == --help || ${1:-} == -h ]]; then
    echo 'Usage: bash install.sh [Linux service options]'
    echo 'Linux: --workspace PATH, --port PORT, --address PRIVATE_IP or --local'
    echo 'macOS: installs ~/Applications/ACE.app. Quit ACE before updating.'
    return
  fi
  umask 077
  case "$(uname -s)-$(uname -m)" in
    Linux-x86_64) name=ace-controller-linux-x86_64 ;;
    Linux-aarch64) name=ace-controller-linux-aarch64 ;;
    Darwin-arm64) name=ace-controller-macos-arm64 ;;
    Darwin-x86_64) name=ace-controller-macos-x86_64 ;;
    *) fail "Supported hosts are Linux and macOS on x86-64 or ARM64" ;;
  esac
  if [[ $name == *-macos-* && $# != 0 ]]; then fail "Linux service options do not apply on macOS"; fi
  archive=$name.tar.gz
  stage=
  installed=false
  tmp=$(mktemp -d "${TMPDIR:-/tmp}/ace-install.XXXXXXXX")
  trap 'rm -rf -- "$tmp"; if [[ -n $stage && ( $installed == true || ! -d $stage/previous.app ) ]]; then rm -rf -- "$stage"; fi' EXIT
  download
  # Compare the exact expected filename too. Never let a checksum file name a different path.
  (
    cd "$tmp"
    if command -v sha256sum >/dev/null; then
      actual=$(sha256sum "$archive")
    else
      actual=$(shasum -a 256 "$archive")
    fi
    [[ $actual == "$(cat "$archive.sha256")" ]] || fail "SHA-256 mismatch for $archive"
    tar -xzf "$archive"
  )
  if [[ $name == *-linux-* ]]; then
    [[ -x $tmp/$name/ace && -x $tmp/$name/install.sh ]] || fail "Incomplete Linux bundle"
    "$tmp/$name/install.sh" --no-tts-prompt "$@"
  else
    install_mac
  fi
}

# Keep side effects inside main so a truncated pipe cannot start an installation.
main "$@"
