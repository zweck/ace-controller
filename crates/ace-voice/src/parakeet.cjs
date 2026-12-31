// One offline recognizer per host. The daemon serializes requests and owns
// the worker lifetime. Only length-prefixed PCM and JSON strings cross stdio.
const { join } = require("node:path");
const [runtime, model] = process.argv.slice(1);
const { OfflineRecognizer } = require(runtime);
const recognizer = new OfflineRecognizer({
  featConfig: { sampleRate: 16000, featureDim: 80 },
  modelConfig: {
    modelType: "nemo_transducer",
    transducer: {
      encoder: join(model, "encoder.int8.onnx"),
      decoder: join(model, "decoder.int8.onnx"),
      joiner: join(model, "joiner.int8.onnx"),
    },
    tokens: join(model, "tokens.txt"),
    provider: "cpu",
    numThreads: 2,
  },
  decodingMethod: "greedy_search",
});

function decode(pcm) {
  // Manual stop can end on a consonant. Give the encoder 320 ms of trailing
  // silence without holding the microphone open or delaying the request.
  const count = pcm.length / 2;
  const samples = new Float32Array(count + 5120);
  let peak = 0;
  for (let i = 0; i < count; i++) {
    samples[i] = pcm.readInt16LE(2 * i) / 32768;
    peak = Math.max(peak, Math.abs(samples[i]));
  }
  const gain = Math.min(50, 0.6 / peak);
  if (gain > 1) {
    for (let i = 0; i < count; i++) samples[i] *= gain;
  }
  const stream = recognizer.createStream();
  try {
    stream.acceptWaveform({ samples, sampleRate: 16000 });
    recognizer.decode(stream);
    return recognizer.getResult(stream).text.trim();
  } finally {
    stream.free?.();
  }
}

const packet = Buffer.alloc(4 + 12 * 16000 * 2);
let offset = 0;
process.stdin.on("data", (chunk) => {
  if (offset + chunk.length > packet.length) process.exit(1);
  offset += chunk.copy(packet, offset);
  if (offset < 4 || offset < 4 + packet.readUInt32LE(0)) return;
  const text = decode(packet.subarray(4, offset));
  packet.fill(0, 0, offset);
  offset = 0;
  process.stdout.write(JSON.stringify(text) + "\n");
});
