#!/usr/bin/env bash
# Local Linux integration test. Reuse an existing trusted test identity in
# an isolated network. No host settings, DNS or user profiles are changed.
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
: "${ACE_TEST_HOST:?Provide the DNS name on your lab certificate}"
: "${ACE_TEST_CERT:?Provide an existing PEM chain}"
: "${ACE_TEST_KEY:?Provide its PEM key}"
[[ $ACE_TEST_HOST =~ ^[a-z0-9.-]+$ ]] || exit 2
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
printf '127.0.0.1 localhost\n10.21.53.1 %s\n' "$ACE_TEST_HOST" > "$scratch/hosts"
sed 's/^hosts:.*/hosts: files/' /etc/nsswitch.conf > "$scratch/nsswitch.conf"
env -i HOME="$scratch" PATH="$PATH" LANG=C.UTF-8 NODE_PATH="${NODE_PATH:-}" \
  ACE_TEST_BIN="${ACE_TEST_BIN:-./target/debug/ace}" \
  ACE_TEST_WEB="${ACE_TEST_WEB:-./target/debug/ace-web}" \
  ACE_TEST_HOST="$ACE_TEST_HOST" ACE_TEST_CERT="$ACE_TEST_CERT" ACE_TEST_KEY="$ACE_TEST_KEY" \
  CHROMIUM="${CHROMIUM:-/usr/bin/chromium}" \
  unshare --user --map-root-user --net --mount -- bash -ec '
    mount --bind "$HOME/hosts" /etc/hosts
    mount --bind "$HOME/nsswitch.conf" /etc/nsswitch.conf
    ip link set lo up
    ip link add ace-test type dummy
    ip addr add 10.21.53.1/24 dev ace-test
    ip link set ace-test up
    node tests/web-link.cjs
    node tests/web-link.cjs --offline
    node tests/web-link.cjs --security
    node tests/web-link.cjs --delivery
    bash tests/web-link-lan.sh
    exec bash tests/web-link-lan.sh --ports
  '
