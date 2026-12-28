// Dedicated Web Worker running single-threaded WASM SIMD whisper.cpp.
/* global importScripts, createAceWhisperModule */

let wasmModule = null;
let ready = false;

async function ensureModule(wasmUrl, wasmBinary) {
  if (wasmModule) return wasmModule;
  importScripts("/vendor/whisper-wasm.js");
  if (typeof createAceWhisperModule !== "function") {
    throw new Error("Whisper WASM glue did not initialize");
  }
  const opts = {};
  if (wasmBinary instanceof ArrayBuffer && wasmBinary.byteLength > 0) {
    const bytes = new Uint8Array(wasmBinary);
    opts.instantiateWasm = (imports, cb) => {
      WebAssembly.instantiate(bytes, imports)
        .then((res) => cb(res.instance, res.module))
        .catch((err) => self.postMessage({ type: "error", message: String(err?.message || err) }));
      return {};
    };
  } else {
    const targetUrl = wasmUrl || "/vendor/whisper-wasm.wasm";
    opts.locateFile = (path) => (path.endsWith(".wasm") ? targetUrl : path);
  }
  wasmModule = await createAceWhisperModule(opts);
  return wasmModule;
}

self.onmessage = async (event) => {
  const msg = event.data || {};
  try {
    if (msg.type === "init") {
      const mod = await ensureModule(msg.wasmUrl, msg.wasmBinary);
      const bytes = new Uint8Array(msg.modelBuffer);
      if (!bytes.byteLength) throw new Error("Empty Whisper model buffer");
      const ptr = mod._malloc(bytes.byteLength);
      if (!ptr) throw new Error("Out of WASM memory allocating Whisper model");
      // Always read HEAPU8 after _malloc because WASM memory may have grown.
      mod.HEAPU8.set(bytes, ptr);
      const ok = mod._ace_whisper_init(ptr, bytes.byteLength);
      mod._free(ptr);
      if (!ok) throw new Error("Failed to initialize Whisper model");
      ready = true;
      const version = mod.UTF8ToString(mod._ace_whisper_version());
      self.postMessage({ type: "ready", version });
      return;
    }

    if (msg.type === "transcribe") {
      if (!wasmModule || !ready) {
        self.postMessage({ type: "result", id: msg.id, text: "", error: "Whisper is not initialized" });
        return;
      }
      const samples = msg.samples instanceof Float32Array ? msg.samples : new Float32Array(msg.samples || 0);
      if (!samples.length) {
        self.postMessage({ type: "result", id: msg.id, text: "", durationMs: 0 });
        return;
      }
      const t0 = performance.now();
      const pcmPtr = wasmModule._malloc(samples.byteLength);
      if (!pcmPtr) throw new Error("Out of WASM memory for audio buffer");
      wasmModule.HEAPF32.set(samples, pcmPtr >> 2);

      let promptPtr = 0;
      if (typeof msg.prompt === "string" && msg.prompt.length > 0) {
        const promptLen = wasmModule.lengthBytesUTF8(msg.prompt) + 1;
        promptPtr = wasmModule._malloc(promptLen);
        if (promptPtr) wasmModule.stringToUTF8(msg.prompt, promptPtr, promptLen);
      }

      const rc = wasmModule._ace_whisper_transcribe(
        pcmPtr,
        samples.length,
        promptPtr,
        msg.singleSegment ? 1 : 0,
      );
      if (promptPtr) wasmModule._free(promptPtr);
      wasmModule._free(pcmPtr);

      const text = rc === 0 ? wasmModule.UTF8ToString(wasmModule._ace_whisper_last_text()) : "";
      const durationMs = Math.round(performance.now() - t0);
      self.postMessage({
        type: "result",
        id: msg.id,
        text,
        durationMs,
        error: rc === 0 ? null : `Whisper failed (${rc})`,
      });
      return;
    }

    if (msg.type === "dispose") {
      if (wasmModule && ready) {
        wasmModule._ace_whisper_free();
      }
      ready = false;
      self.postMessage({ type: "disposed" });
    }
  } catch (err) {
    self.postMessage({
      type: msg.type === "transcribe" ? "result" : "error",
      id: msg.id,
      text: "",
      error: String(err?.message || err),
      message: String(err?.message || err),
    });
  }
};
