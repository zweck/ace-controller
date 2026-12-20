#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SDK="${ANDROID_SDK_ROOT:-${ANDROID_HOME:-$HOME/Android/Sdk}}"
BUILD_TOOLS="${SDK}/build-tools/35.0.0"
PLATFORM_JAR="${SDK}/platforms/android-35/android.jar"

OUT_DIR="${ROOT_DIR}/build"
GEN_DIR="${OUT_DIR}/gen"
OBJ_DIR="${OUT_DIR}/obj"
DEX_DIR="${OUT_DIR}/dex"
RES_DIR="${OUT_DIR}/res_compiled"
KEYSTORE="${ACE_KEYSTORE:-${XDG_DATA_HOME:-$HOME/.local/share}/ace-controller/ace-debug.keystore}"
umask 077
mkdir -p "$(dirname "$KEYSTORE")"
# Preserve the signing identity of builds made before the key moved out of build/.
if [[ ! -f "$KEYSTORE" && -f "${OUT_DIR}/ace-debug.keystore" ]]; then
  install -m 600 "${OUT_DIR}/ace-debug.keystore" "$KEYSTORE"
fi
DIST_APK="${ROOT_DIR}/ace-controller.apk"

rm -rf "${OUT_DIR}"
mkdir -p "${GEN_DIR}" "${OBJ_DIR}" "${DEX_DIR}" "${RES_DIR}"

cp -r "${ROOT_DIR}/assets" "${OUT_DIR}/assets"
# A direct phone starts offline, without fetching code from an HTTP host.
mkdir -p "${OUT_DIR}/assets/ui"
cp "${ROOT_DIR}/../web/"{*.js,*.css,*.html,*.svg,icon.png,manifest.json} "${OUT_DIR}/assets/ui/"
cp -r "${ROOT_DIR}/../web/vendor" "${OUT_DIR}/assets/ui/"

echo "[1/6] Compiling Android resources with aapt2..."
cp -r "${ROOT_DIR}/res" "${OUT_DIR}/res"
mkdir -p "${OUT_DIR}/res/drawable-nodpi"
cp "${ROOT_DIR}/../web/prism.jpg" "${OUT_DIR}/res/drawable-nodpi/"
"${BUILD_TOOLS}/aapt2" compile --dir "${OUT_DIR}/res" -o "${RES_DIR}/resources.zip"

echo "[2/6] Linking resources & generating R.java..."
"${BUILD_TOOLS}/aapt2" link \
  -I "${PLATFORM_JAR}" \
  --manifest "${ROOT_DIR}/AndroidManifest.xml" \
  -A "${OUT_DIR}/assets" \
  -o "${OUT_DIR}/unsigned.apk" \
  --java "${GEN_DIR}" \
  --min-sdk-version 26 \
  --target-sdk-version 35 \
  "${RES_DIR}/resources.zip"

echo "[3/6] Compiling Java sources with OpenJDK 17..."
javac \
  --release 11 \
  -classpath "${PLATFORM_JAR}" \
  -d "${OBJ_DIR}" \
  "${GEN_DIR}/sh/ace/controller/R.java" \
  "${ROOT_DIR}/src/sh/ace/controller/"*.java

echo "[4/6] Converting bytecode to Dalvik DEX with d8..."
CLASS_FILES=()
while IFS= read -r -d '' f; do
  CLASS_FILES+=("$f")
done < <(find "${OBJ_DIR}" -name '*.class' -print0)

"${BUILD_TOOLS}/d8" \
  --min-api 26 \
  --lib "${PLATFORM_JAR}" \
  --output "${DEX_DIR}" \
  "${CLASS_FILES[@]}"

echo "[5/6] Packaging classes.dex & aligning APK..."
(cd "${DEX_DIR}" && zip -q -u "${OUT_DIR}/unsigned.apk" classes.dex)
"${BUILD_TOOLS}/zipalign" -f -p 4 "${OUT_DIR}/unsigned.apk" "${OUT_DIR}/aligned.apk"

echo "[6/6] Signing APK with V1+V2+V3 signature scheme..."
if [[ ! -f "$KEYSTORE" ]]; then
  keytool -genkeypair \
  -v \
  -keystore "${KEYSTORE}" \
  -storepass android \
  -alias ace-dev \
  -keypass android \
  -keyalg RSA \
  -keysize 2048 \
  -validity 10000 \
  -dname "CN=ACE Controller,O=ACE,C=US" >/dev/null 2>&1
fi

"${BUILD_TOOLS}/apksigner" sign \
  --ks "${KEYSTORE}" \
  --ks-pass pass:android \
  --key-pass pass:android \
  --ks-key-alias ace-dev \
  --out "${DIST_APK}" \
  "${OUT_DIR}/aligned.apk"

"${BUILD_TOOLS}/apksigner" verify --verbose "${DIST_APK}"
ls -lh "${DIST_APK}"
