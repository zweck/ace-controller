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
umask 077
if [[ $# == 1 && $1 == --release ]]; then
  KEYSTORE=${ACE_KEYSTORE:?Set ACE_KEYSTORE to the release keystore}
  alias_name=${ACE_KEY_ALIAS:?Set ACE_KEY_ALIAS}
  : "${ACE_STORE_PASSWORD:?Set ACE_STORE_PASSWORD}" "${ACE_KEY_PASSWORD:?Set ACE_KEY_PASSWORD}"
  [[ -f $KEYSTORE ]] || { echo "Missing release keystore" >&2; exit 1; }
  store_pass=env:ACE_STORE_PASSWORD
  key_pass=env:ACE_KEY_PASSWORD
elif [[ $# == 0 ]]; then
  KEYSTORE="${ACE_KEYSTORE:-${XDG_DATA_HOME:-$HOME/.local/share}/ace-controller/ace-debug.keystore}"
  alias_name=ace-dev
  store_pass=pass:android
  key_pass=pass:android
  mkdir -p "$(dirname "$KEYSTORE")"
  # Preserve the signing identity of builds made before the key moved out of build/.
  if [[ ! -f "$KEYSTORE" && -f "${OUT_DIR}/ace-debug.keystore" ]]; then
    install -m 600 "${OUT_DIR}/ace-debug.keystore" "$KEYSTORE"
  fi
else
  echo "Usage: $0 [--release]" >&2
  exit 2
fi
DIST_APK="${ROOT_DIR}/ace-controller.apk"

# Only replace compiler outputs. A locally supplied keystore may live in build/.
rm -rf "${GEN_DIR}" "${OBJ_DIR}" "${DEX_DIR}" "${RES_DIR}" "${OUT_DIR}/assets" "${OUT_DIR}/res" "${OUT_DIR}/native"
rm -f "${OUT_DIR}/unsigned.apk" "${OUT_DIR}/aligned.apk"
mkdir -p "${GEN_DIR}" "${OBJ_DIR}" "${DEX_DIR}" "${RES_DIR}"

cp -R "${ROOT_DIR}/assets" "${OUT_DIR}/assets"
cp "${ROOT_DIR}/../LICENSE" "${OUT_DIR}/assets/"
# A direct phone starts offline, without fetching code from an HTTP host.
mkdir -p "${OUT_DIR}/assets/ui"
cp "${ROOT_DIR}/../web/"{*.js,*.css,*.html,*.svg,icon.png,manifest.json} "${OUT_DIR}/assets/ui/"
cp -R "${ROOT_DIR}/../web/vendor" "${OUT_DIR}/assets/ui/"
# Android uses native JNI whisper.cpp + assets/whisper/ggml-tiny.en-q5_1.bin; omit unused WASM copies.
rm -f "${OUT_DIR}/assets/ui/whisper-worker.js" \
      "${OUT_DIR}/assets/ui/whisper-capture-worklet.js" \
      "${OUT_DIR}/assets/ui/vendor/whisper-wasm.js" \
      "${OUT_DIR}/assets/ui/vendor/whisper-wasm.wasm"

WHISPER_MODEL="${ROOT_DIR}/../assets/whisper/ggml-tiny.en-q5_1.bin"
if [[ -f "${WHISPER_MODEL}" ]]; then
  mkdir -p "${OUT_DIR}/assets/whisper"
  cp "${WHISPER_MODEL}" "${OUT_DIR}/assets/whisper/"
fi

echo "[1/6] Compiling Android resources with aapt2..."
cp -R "${ROOT_DIR}/res" "${OUT_DIR}/res"
mkdir -p "${OUT_DIR}/res/drawable-nodpi"
cp "${ROOT_DIR}/../web/prism.jpg" "${OUT_DIR}/res/drawable-nodpi/"
"${BUILD_TOOLS}/aapt2" compile --dir "${OUT_DIR}/res" -o "${RES_DIR}/resources.zip"

echo "[2/6] Linking resources & generating R.java..."
"${BUILD_TOOLS}/aapt2" link \
  -I "${PLATFORM_JAR}" \
  --manifest "${ROOT_DIR}/AndroidManifest.xml" \
  -A "${OUT_DIR}/assets" \
  -0 .bin \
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

echo "[5/6] Packaging classes.dex, native libraries & aligning APK..."
(cd "${DEX_DIR}" && zip -q -u "${OUT_DIR}/unsigned.apk" classes.dex)
if [[ -d "${ROOT_DIR}/libs" ]]; then
  mkdir -p "${OUT_DIR}/native/lib"
  cp -R "${ROOT_DIR}/libs/"* "${OUT_DIR}/native/lib/" 2>/dev/null || true
  if find "${OUT_DIR}/native/lib" -name '*.so' | grep -q .; then
    (cd "${OUT_DIR}/native" && zip -0 -q -r -u "${OUT_DIR}/unsigned.apk" lib)
  fi
fi
"${BUILD_TOOLS}/zipalign" -P 16 -f 4 "${OUT_DIR}/unsigned.apk" "${OUT_DIR}/aligned.apk"

echo "[6/6] Signing APK and verifying its signature..."
if [[ $# == 0 && ! -f "$KEYSTORE" ]]; then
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
  --ks-pass "$store_pass" \
  --key-pass "$key_pass" \
  --ks-key-alias "$alias_name" \
  --out "${DIST_APK}" \
  "${OUT_DIR}/aligned.apk"

"${BUILD_TOOLS}/apksigner" verify --verbose "${DIST_APK}"
ls -lh "${DIST_APK}"
