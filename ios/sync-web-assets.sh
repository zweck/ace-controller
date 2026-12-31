#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WEB_DIR="${ROOT_DIR}/../web"
UI_DIR="${ROOT_DIR}/Resources/ui"
ICON_DIR="${ROOT_DIR}/Resources/Assets.xcassets/AppIcon.appiconset"

rm -rf "${UI_DIR}"
mkdir -p "${UI_DIR}" "${ICON_DIR}"

cp "${WEB_DIR}/"{*.js,*.css,*.html,*.svg,icon.png,prism.jpg,manifest.json} "${UI_DIR}/"
cp -r "${WEB_DIR}/vendor" "${UI_DIR}/"
cp "${ROOT_DIR}/../LICENSE" "${UI_DIR}/"
cp "${WEB_DIR}/icon.png" "${ICON_DIR}/icon.png"

echo "Synced $(find "${UI_DIR}" -type f | wc -l) web assets into ${UI_DIR}"
