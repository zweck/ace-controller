// AudioWorkletProcessor that captures mono microphone audio and downsamples to
// 16 kHz mono Float32 frames (640 samples = 40 ms) for bundled Whisper STT.
const TARGET_RATE = 16000;
const FRAME_SAMPLES = 640;

class AceWhisperCaptureProcessor extends AudioWorkletProcessor {
  constructor() {
    super();
    this._out = new Float32Array(FRAME_SAMPLES);
    this._outLen = 0;
    this._ratio = sampleRate / TARGET_RATE;
    this._phase = 0;
    this._active = true;
    this.port.onmessage = (ev) => {
      if (ev.data?.type === "stop") this._active = false;
    };
  }

  _emit(sample) {
    this._out[this._outLen++] = sample;
    if (this._outLen >= FRAME_SAMPLES) {
      const frame = this._out;
      this.port.postMessage(frame, [frame.buffer]);
      this._out = new Float32Array(FRAME_SAMPLES);
      this._outLen = 0;
    }
  }

  process(inputs) {
    if (!this._active) return false;
    const input = inputs[0]?.[0];
    if (!input || !input.length) return true;

    if (Math.abs(this._ratio - 1) < 0.001) {
      for (let i = 0; i < input.length; i++) this._emit(input[i]);
      return true;
    }

    const ratio = this._ratio;
    let pos = this._phase;
    while (pos < input.length) {
      const idx = Math.floor(pos);
      const next = Math.min(idx + 1, input.length - 1);
      const frac = pos - idx;
      this._emit(input[idx] * (1 - frac) + input[next] * frac);
      pos += ratio;
    }
    this._phase = pos - input.length;
    return true;
  }
}

registerProcessor("ace-whisper-capture", AceWhisperCaptureProcessor);
