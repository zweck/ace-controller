# Bundled Whisper Model Assets

This directory holds the quantized `whisper.cpp` model bundled into ACE Controller's
host binary (`ace`) and Android APK (`ace-controller.apk`):

- `ggml-tiny.en-q5_1.bin` (SHA-256: `c77c5766f1cef09b6b7d47f21b546cbddd4157886b3b5d6d4f709e91e66c7c2b`)

Run `scripts/build-whisper.sh` to download/verify the model and rebuild the Web WASM and Android JNI binaries.
