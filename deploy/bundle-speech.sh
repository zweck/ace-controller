#!/usr/bin/env bash
# Assemble an offline Parakeet worker. Only the build machine needs the network.
set -euo pipefail
dest=$1
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$dest/model"
dest=$(cd "$dest" && pwd -P)

fetch() {
  local url=$1 file=$2 expected=$3 actual
  curl --proto '=https' --proto-redir '=https' -fsSL --retry 3 "$url" -o "$file"
  if command -v sha256sum >/dev/null; then
    actual=$(sha256sum <"$file")
  else
    actual=$(shasum -a 256 <"$file")
  fi
  [[ ${actual%% *} == "$expected" ]] || { echo "SHA-256 mismatch for $url" >&2; exit 1; }
}

# Node.js 22.24.0 and sherpa-onnx 1.12.28. Extract the archives directly,
# without npm install scripts, global modules or a dependency on the user's PATH.
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64)
    platform=linux-x64
    node_sha=041b90ba23e6cdf953295aa9eb437e4eba1e161eb492d52b63c1860ae428a463
    addon_sha=2c538aab789842e436d9f88e08f8e8cefd7036771ab446d48b750f743bf376e2 ;;
  Linux-aarch64)
    platform=linux-arm64
    node_sha=c43161714546e5d65752727747aa2cec49248b03429bc26d406a8c1b097cee85
    addon_sha=98c099bed5a1440a8a156fdb0eb5e2b1cbd877618f7bdf515eb4fbc6e61ae44b ;;
  Darwin-arm64)
    platform=darwin-arm64
    node_sha=3c50870c74752340f1413be9b5005f1b1d71dbbe8e1a890a9425568614a75b5b
    addon_sha=c350cecc463da21f579ec59394f458aa324da439e36960ce3ba0e61590111d22 ;;
  Darwin-x86_64)
    platform=darwin-x64
    node_sha=c31d8e8e0312aa534472f9bbc08745cc00df11ec32038a29a52c34a486478741
    addon_sha=2fb1295f5cd200bdd6fa9f6a73a3bf22219626ac6f15e088d2d2e7c0c83e774f ;;
  *) echo "Unsupported speech worker platform" >&2; exit 1 ;;
esac
node=node-v22.24.0-$platform
fetch "https://nodejs.org/dist/v22.24.0/$node.tar.gz" "$tmp/node.tar.gz" "$node_sha"
tar -xzf "$tmp/node.tar.gz" -C "$tmp" "$node/bin/node" "$node/LICENSE"
install -m755 "$tmp/$node/bin/node" "$dest/node"
install -m644 "$tmp/$node/LICENSE" "$dest/node.LICENSE"

npm_package() {
  fetch "https://registry.npmjs.org/$1/-/$1-1.12.28.tgz" "$tmp/$1.tgz" "$2"
  mkdir "$dest/$1"
  tar -xzf "$tmp/$1.tgz" -C "$dest/$1" --strip-components=1
}
npm_package sherpa-onnx-node 60dd744c1f2447cbb57a415fbba6594c5a374694fa8fb7e8bbf98b82f7959471
npm_package "sherpa-onnx-$platform" "$addon_sha"
if [[ $platform == darwin-* ]]; then
  for binary in "$dest/node" "$dest/sherpa-onnx-$platform/"{*.node,*.dylib}; do
    codesign --force --sign - "$binary"
  done
fi
fetch https://raw.githubusercontent.com/k2-fsa/sherpa-onnx/v1.12.28/LICENSE "$dest/sherpa-onnx.LICENSE" \
  cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30
ort=https://raw.githubusercontent.com/microsoft/onnxruntime/v1.23.2
fetch "$ort/LICENSE" "$dest/onnxruntime.LICENSE" 2f07c72751aed99790b8a4869cf2311df85a860b22ded05fa22803587a48922c
fetch "$ort/ThirdPartyNotices.txt" "$dest/onnxruntime.ThirdPartyNotices.txt" \
  e9e90971a8e75a9a8ac0c6412e29c1202d079998389915aa485f46c816c3b4cc

model=sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8
fetch "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/$model.tar.bz2" "$tmp/model.tar.bz2" \
  32138e576b4f074155bb3c51f3a7c242c741948b5fce2c6e670cfbf43ccd4775
tar -xjf "$tmp/model.tar.bz2" -C "$dest/model" --strip-components=1 \
  "$model/"{encoder.int8.onnx,encoder.int8.weights,decoder.int8.onnx,joiner.int8.onnx,tokens.txt,README.md,test_wavs/0.wav}
# Keep the model card and attribution. Use the included sample only for the build test.
if [[ -n ${2:-} ]]; then mv "$dest/model/test_wavs/0.wav" "$2"; else rm "$dest/model/test_wavs/0.wav"; fi
rmdir "$dest/model/test_wavs"
