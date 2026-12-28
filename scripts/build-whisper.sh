#!/usr/bin/env bash
# Build bundled whisper.cpp artifacts for Web (WASM SIMD) and Android (NDK JNI)
# and fetch/verify ggml-tiny.en-q5_1.bin.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WHISPER_CPP_DIR="${WHISPER_CPP_DIR:-$HOME/Development/personal/whisper.cpp}"
EMSDK_DIR="${EMSDK_DIR:-$HOME/Development/personal/emsdk}"
SDK="${ANDROID_SDK_ROOT:-${ANDROID_HOME:-$HOME/Android/Sdk}}"
NDK="${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-}}"

MODEL_NAME="ggml-tiny.en-q5_1.bin"
MODEL_URL="https://huggingface.co/ggerganov/whisper.cpp/resolve/main/${MODEL_NAME}"
MODEL_SHA256="c77c5766f1cef09b6b7d47f21b546cbddd4157886b3b5d6d4f709e91e66c7c2b"
MODEL_PATH="${ROOT_DIR}/assets/whisper/${MODEL_NAME}"

BUILD_MODEL=true
BUILD_WASM=true
BUILD_ANDROID=true
JOBS="$(nproc 2>/dev/null || echo 4)"

for arg in "$@"; do
  case "$arg" in
    --model-only) BUILD_WASM=false; BUILD_ANDROID=false ;;
    --wasm-only) BUILD_MODEL=false; BUILD_ANDROID=false ;;
    --android-only) BUILD_MODEL=false; BUILD_WASM=false ;;
    -h|--help)
      echo "Usage: $0 [--model-only | --wasm-only | --android-only]"
      exit 0
      ;;
    *)
      echo "Unknown argument: $arg" >&2
      exit 2
      ;;
  esac
done

if $BUILD_MODEL; then
  mkdir -p "${ROOT_DIR}/assets/whisper"
  if [[ -f "$MODEL_PATH" ]] && echo "${MODEL_SHA256}  ${MODEL_PATH}" | sha256sum -c - >/dev/null 2>&1; then
    echo "[model] Verified existing ${MODEL_PATH}"
  else
    echo "[model] Downloading ${MODEL_NAME}..."
    curl -fL --retry 3 -o "${MODEL_PATH}.tmp" "${MODEL_URL}"
    echo "${MODEL_SHA256}  ${MODEL_PATH}.tmp" | sha256sum -c -
    mv "${MODEL_PATH}.tmp" "${MODEL_PATH}"
    chmod 644 "${MODEL_PATH}"
  fi
fi

if $BUILD_WASM || $BUILD_ANDROID; then
  if [[ ! -f "${WHISPER_CPP_DIR}/src/whisper.cpp" ]]; then
    echo "Missing whisper.cpp source at ${WHISPER_CPP_DIR} (set WHISPER_CPP_DIR)" >&2
    exit 1
  fi
  cp "${WHISPER_CPP_DIR}/LICENSE" "${ROOT_DIR}/web/vendor/whisper.LICENSE"
fi

if $BUILD_WASM; then
  echo "[wasm] Building single-threaded WASM SIMD whisper.cpp..."
  if ! command -v emcmake >/dev/null 2>&1; then
    if [[ -f "${EMSDK_DIR}/emsdk_env.sh" ]]; then
      # shellcheck disable=SC1091
      source "${EMSDK_DIR}/emsdk_env.sh" >/dev/null
    else
      echo "Missing Emscripten (install emsdk or set EMSDK_DIR)" >&2
      exit 1
    fi
  fi
  WASM_BUILD="${ROOT_DIR}/whisper/wasm/build"
  rm -rf "${WASM_BUILD}"
  emcmake cmake -S "${ROOT_DIR}/whisper/wasm" -B "${WASM_BUILD}" \
    -DCMAKE_BUILD_TYPE=Release \
    -DWHISPER_CPP_DIR="${WHISPER_CPP_DIR}"
  cmake --build "${WASM_BUILD}" -j "${JOBS}"
  install -m 644 "${WASM_BUILD}/whisper-wasm.js" "${ROOT_DIR}/web/vendor/whisper-wasm.js"
  install -m 644 "${WASM_BUILD}/whisper-wasm.wasm" "${ROOT_DIR}/web/vendor/whisper-wasm.wasm"
  ls -lh "${ROOT_DIR}/web/vendor/whisper-wasm.js" "${ROOT_DIR}/web/vendor/whisper-wasm.wasm"
fi

if $BUILD_ANDROID; then
  if [[ -z "$NDK" ]]; then
    for candidate in "${SDK}/ndk/27.2.12479018" "${SDK}/ndk/29.0.14206865" "${SDK}/ndk/"*; do
      if [[ -f "${candidate}/build/cmake/android.toolchain.cmake" ]]; then
        NDK="${candidate}"
        break
      fi
    done
  fi
  if [[ -z "$NDK" || ! -f "${NDK}/build/cmake/android.toolchain.cmake" ]]; then
    echo "Missing Android NDK toolchain (set ANDROID_NDK_HOME)" >&2
    exit 1
  fi
  echo "[android] Using NDK: ${NDK}"
  ABIS="${ACE_ANDROID_ABIS:-arm64-v8a}"
  for ABI in ${ABIS}; do
    echo "[android] Building libace_whisper.so for ${ABI}..."
    ABI_BUILD="${ROOT_DIR}/android/jni/build-${ABI}"
    rm -rf "${ABI_BUILD}"
    cmake -S "${ROOT_DIR}/android/jni" -B "${ABI_BUILD}" \
      -DCMAKE_TOOLCHAIN_FILE="${NDK}/build/cmake/android.toolchain.cmake" \
      -DANDROID_ABI="${ABI}" \
      -DANDROID_PLATFORM=android-26 \
      -DANDROID_STL=c++_static \
      -DCMAKE_BUILD_TYPE=Release \
      -DWHISPER_CPP_DIR="${WHISPER_CPP_DIR}"
    cmake --build "${ABI_BUILD}" -j "${JOBS}"
    STRIP_BIN="$(find "${NDK}/toolchains/llvm/prebuilt" -name llvm-strip | head -n 1)"
    mkdir -p "${ROOT_DIR}/android/libs/${ABI}"
    install -m 755 "${ABI_BUILD}/libace_whisper.so" "${ROOT_DIR}/android/libs/${ABI}/libace_whisper.so"
    if [[ -n "$STRIP_BIN" && -x "$STRIP_BIN" ]]; then
      "${STRIP_BIN}" --strip-unneeded "${ROOT_DIR}/android/libs/${ABI}/libace_whisper.so"
    fi
    ls -lh "${ROOT_DIR}/android/libs/${ABI}/libace_whisper.so"
  done
fi
