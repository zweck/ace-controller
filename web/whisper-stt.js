// Client-side bundled whisper.cpp (tiny.en-q5_1) STT engine over WASM SIMD in a
// dedicated Web Worker. Works offline across HTTP, private HTTPS, and WebRTC P2P.
import { request } from "./internet.js";
import { sharedWeb, storage } from "./web-link.js";

export const WHISPER_MODEL_NAME = "ggml-tiny.en-q5_1.bin";
const WHISPER_MODEL_URL = `/whisper/${WHISPER_MODEL_NAME}`;
const WHISPER_WASM_URL = "/vendor/whisper-wasm.wasm";
const WHISPER_CACHE_NAME = "ace-whisper-v1";
const WHISPER_CACHE_KEY = WHISPER_MODEL_URL;
const STT_PREF_KEY = "ace.sttEngine";
const HOST_STT_KEY = "ace.hostParakeet";
const IDLE_EVICT_MS = 5 * 60 * 1000;

const TARGET_SAMPLE_RATE = 16000;
const FRAME_SAMPLES = 640; // 40 ms @ 16 kHz
const FRAME_MS = 40;
const PRE_ROLL_FRAMES = 8; // 320 ms
const MAX_SEGMENT_SAMPLES = TARGET_SAMPLE_RATE * 22; // 22 s (< 30 s Whisper window)
const MIN_SPEECH_SAMPLES = TARGET_SAMPLE_RATE * 0.2; // 200 ms
const DRAFT_PAUSE_COMMIT_MS = 1400;
const TURN_ENDPOINT_MS = 1100;
const TURN_NO_SPEECH_MS = 12000;
const PARTIAL_INTERVAL_MS = 950;
const PARTIAL_MIN_NEW_SAMPLES = TARGET_SAMPLE_RATE * 0.48;

let worker = null;
let workerReady = false;
let initPromise = null;
let idleTimer = null;
let reqSeq = 0;
const pendingJobs = new Map();
const statusListeners = new Set();

const whisperStatus = {
  state: "idle", // "idle" | "loading" | "ready" | "error" | "unavailable"
  cached: false,
  progress: 0,
  version: "",
  error: "",
};

function emitStatus(patch = {}) {
  Object.assign(whisperStatus, patch);
  const snap = { ...whisperStatus };
  for (const cb of statusListeners) {
    try {
      cb(snap);
    } catch {}
  }
}

export function getWhisperStatus() {
  return { ...whisperStatus };
}

export function onWhisperStatusChange(cb) {
  statusListeners.add(cb);
  return () => statusListeners.delete(cb);
}

export function getSttEnginePreference() {
  try {
    // Preserve explicit choices from earlier versions, including a host
    // override scoped to this origin or ACE Web pairing.
    if (storage.getItem(HOST_STT_KEY) === "1") return "parakeet";
    const val = localStorage.getItem(STT_PREF_KEY);
    if (val === "system" || val === "whisper") return val;
    const native = window.AceNative;
    if (native?.hasSttEnginePreference?.()) return native.getSttEngine();
    if (native?.getSttEngine?.() === "system") return "system";
    // Direct authenticates the host over TLS. Never automatically send
    // microphone audio over an unencrypted remote HTTP connection.
    if (window.AceDirect || window.isSecureContext) return "parakeet";
  } catch {}
  return "whisper";
}

export function setSttEnginePreference(engine) {
  if (engine === "parakeet") {
    storage.setItem(HOST_STT_KEY, "1");
  } else {
    storage.removeItem(HOST_STT_KEY);
    localStorage.setItem(STT_PREF_KEY, engine === "system" ? "system" : "whisper");
  }
}

export function isWhisperWebSupported() {
  return Boolean(
    typeof WebAssembly !== "undefined" &&
      typeof Worker !== "undefined" &&
      navigator.mediaDevices?.getUserMedia &&
      (window.AudioContext || window.webkitAudioContext),
  );
}

export async function isWhisperModelCached() {
  try {
    if (!window.caches) return false;
    const cache = await caches.open(WHISPER_CACHE_NAME);
    const hit = await cache.match(WHISPER_CACHE_KEY);
    const cached = Boolean(hit);
    if (cached !== whisperStatus.cached) emitStatus({ cached });
    return cached;
  } catch {
    return false;
  }
}

function touchIdleEviction() {
  clearTimeout(idleTimer);
  idleTimer = setTimeout(() => {
    if (pendingJobs.size > 0) {
      touchIdleEviction();
      return;
    }
    disposeWhisperWorker();
  }, IDLE_EVICT_MS);
}

export function disposeWhisperWorker() {
  clearTimeout(idleTimer);
  idleTimer = null;
  if (worker) {
    try {
      worker.postMessage({ type: "dispose" });
    } catch {}
    try {
      worker.terminate();
    } catch {}
    worker = null;
  }
  workerReady = false;
  initPromise = null;
  for (const job of pendingJobs.values()) {
    job.resolve({ text: "", error: "Whisper worker stopped" });
  }
  pendingJobs.clear();
  if (whisperStatus.state === "ready" || whisperStatus.state === "loading") {
    emitStatus({ state: "idle", progress: whisperStatus.cached ? 1 : 0 });
  }
}

function decodeBase64Bytes(b64) {
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

async function sha256Hex(buffer) {
  if (!crypto?.subtle?.digest) return "";
  const digest = await crypto.subtle.digest("SHA-256", buffer);
  return Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, "0")).join("");
}

async function loadModelBuffer(onProgress) {
  // 1. Reuse persistent browser cache first so UI reloads/upgrades stay instant and offline.
  if (window.caches) {
    try {
      const cache = await caches.open(WHISPER_CACHE_NAME);
      const hit = await cache.match(WHISPER_CACHE_KEY);
      if (hit) {
        const buf = await hit.arrayBuffer();
        if (buf.byteLength > 1024 * 1024) {
          emitStatus({ cached: true, progress: 1 });
          onProgress?.(1);
          return buf;
        }
      }
    } catch {}
  }

  let bytes;
  let expectedSha = "";

  if (sharedWeb) {
    // 2a. WebRTC P2P path: stream verified chunks over the encrypted host data channel.
    const metaRes = await request("/api/voice/whisper-model?meta=1", {}, 30000);
    if (!metaRes.ok) throw Object.assign(Error("Whisper model unavailable"), { code: "WHISPER_UNAVAILABLE" });
    const meta = await metaRes.json();
    if (!meta?.available || !meta.size) {
      throw Object.assign(Error("Bundled Whisper model is not available on this host"), {
        code: "WHISPER_UNAVAILABLE",
      });
    }
    const total = Number(meta.size);
    const chunkSize = Math.max(65536, Math.min(1024 * 1024, Number(meta.chunk_bytes) || 1024 * 1024));
    expectedSha = String(meta.sha256 || "");
    bytes = new Uint8Array(total);
    let offset = 0;
    while (offset < total) {
      const len = Math.min(chunkSize, total - offset);
      const partRes = await request(`/api/voice/whisper-model?offset=${offset}&length=${len}`, {}, 60000);
      if (!partRes.ok) throw Error(`Whisper model chunk failed (${partRes.status})`);
      const part = await partRes.json();
      const decoded = decodeBase64Bytes(part.data_base64 || "");
      if (!decoded.length) throw Error("Incomplete Whisper model chunk");
      bytes.set(decoded, offset);
      offset += decoded.length;
      const pct = Math.min(0.99, offset / total);
      emitStatus({ progress: pct });
      onProgress?.(pct);
    }
    if (expectedSha) {
      const actualSha = await sha256Hex(bytes.buffer);
      if (actualSha && actualSha !== expectedSha) {
        throw Error("Whisper model checksum verification failed");
      }
    }
  } else {
    // 2b. HTTP / private HTTPS path: fetch directly from the host's bundled /whisper/ asset.
    const res = await fetch(WHISPER_MODEL_URL, { credentials: "same-origin" });
    if (res.status === 404) {
      throw Object.assign(Error("Bundled Whisper model is not available on this host"), {
        code: "WHISPER_UNAVAILABLE",
      });
    }
    if (!res.ok) throw Error(`Failed to fetch Whisper model (${res.status})`);
    expectedSha = (res.headers.get("etag") || "").replace(/"/g, "");
    const total = Number(res.headers.get("content-length")) || 0;
    if (res.body?.getReader && total > 0) {
      const reader = res.body.getReader();
      bytes = new Uint8Array(total);
      let offset = 0;
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        if (!value?.byteLength) continue;
        if (offset + value.byteLength > bytes.byteLength) {
          const grown = new Uint8Array(offset + value.byteLength);
          grown.set(bytes.subarray(0, offset));
          bytes = grown;
        }
        bytes.set(value, offset);
        offset += value.byteLength;
        const pct = Math.min(0.99, offset / total);
        emitStatus({ progress: pct });
        onProgress?.(pct);
      }
      if (offset < bytes.byteLength) bytes = bytes.slice(0, offset);
    } else {
      bytes = new Uint8Array(await res.arrayBuffer());
      emitStatus({ progress: 0.99 });
      onProgress?.(0.99);
    }
  }

  // Persist into Cache Storage (best effort; incognito/quota limits fall through gracefully).
  if (window.caches && bytes.byteLength > 1024 * 1024) {
    try {
      const cache = await caches.open(WHISPER_CACHE_NAME);
      const headers = { "Content-Type": "application/octet-stream" };
      if (expectedSha) headers["X-Ace-Whisper-Sha256"] = expectedSha;
      await cache.put(WHISPER_CACHE_KEY, new Response(bytes.slice().buffer, { headers }));
      emitStatus({ cached: true });
    } catch {}
  }

  emitStatus({ progress: 1 });
  onProgress?.(1);
  return bytes.buffer;
}

export async function ensureWhisperReady({ onProgress } = {}) {
  if (worker && workerReady) {
    touchIdleEviction();
    return worker;
  }
  if (initPromise) return initPromise;

  initPromise = (async () => {
    emitStatus({ state: "loading", progress: whisperStatus.cached ? 0.95 : 0, error: "" });
    const modelBuffer = await loadModelBuffer(onProgress);

    const w = new Worker("/whisper-worker.js");
    worker = w;

    await new Promise((resolve, reject) => {
      const onInitMsg = (ev) => {
        const data = ev.data || {};
        if (data.type === "ready") {
          w.removeEventListener("message", onInitMsg);
          w.removeEventListener("error", onInitErr);
          workerReady = true;
          emitStatus({ state: "ready", progress: 1, version: data.version || "", error: "" });
          resolve();
        } else if (data.type === "error") {
          w.removeEventListener("message", onInitMsg);
          w.removeEventListener("error", onInitErr);
          reject(Error(data.message || "Whisper worker failed to initialize"));
        }
      };
      const onInitErr = (ev) => {
        w.removeEventListener("message", onInitMsg);
        w.removeEventListener("error", onInitErr);
        reject(Error(ev?.message || "Whisper worker error"));
      };
      w.addEventListener("message", onInitMsg);
      w.addEventListener("error", onInitErr);
      w.postMessage({ type: "init", modelBuffer, wasmUrl: WHISPER_WASM_URL }, [modelBuffer]);
    });

    w.onmessage = (ev) => {
      const data = ev.data || {};
      if (data.type === "result" && pendingJobs.has(data.id)) {
        const job = pendingJobs.get(data.id);
        pendingJobs.delete(data.id);
        touchIdleEviction();
        job.resolve(data);
      }
    };
    w.onerror = () => {
      disposeWhisperWorker();
      emitStatus({ state: "error", error: "Whisper worker crashed" });
    };

    touchIdleEviction();
    return w;
  })().catch((err) => {
    const unavailable = err?.code === "WHISPER_UNAVAILABLE";
    disposeWhisperWorker();
    emitStatus({
      state: unavailable ? "unavailable" : "error",
      error: String(err?.message || err),
    });
    throw err;
  });

  return initPromise;
}

export async function preloadWhisper(onProgress) {
  await ensureWhisperReady({ onProgress });
  return getWhisperStatus();
}

export async function transcribePcm16k(samples, { singleSegment = false, prompt = "" } = {}) {
  const w = await ensureWhisperReady();
  const pcm = samples instanceof Float32Array ? samples : new Float32Array(samples || 0);
  if (!pcm.length) return { text: "", durationMs: 0, error: null };
  const id = ++reqSeq;
  touchIdleEviction();
  const copy = new Float32Array(pcm);
  return new Promise((resolve) => {
    pendingJobs.set(id, { resolve: (result) => {
      if (result.text) result.text = cleanWhisperTranscript(result.text, pcm.length / TARGET_SAMPLE_RATE);
      resolve(result);
    } });
    w.postMessage(
      { type: "transcribe", id, samples: copy, singleSegment, prompt },
      [copy.buffer],
    );
  });
}

// Tiny sometimes loops on an entire sentence until it hits the token limit.
// Require an impossible speaking rate, at least four copies and no new words
// in the tail. Never deduplicate adjacent dictation segments or normal repeats.
export function cleanWhisperTranscript(text, seconds) {
  if (!seconds || text.length < 40) return text;
  const words = text.trim().split(/\s+/);
  if (words.length < Math.max(24, seconds * 7)) return text;
  const tokens = words.map((word) => word.toLowerCase().replace(/[.,!?]+$/, ""));
  for (let size = 4; size <= Math.min(64, words.length / 4); size++) {
    if (tokens[size] !== tokens[0]) continue;
    if (!tokens.slice(0, 4 * size).every((word, i) => word === tokens[i % size])) continue;
    // A loop can break off and resume partway through a copy. Only strip
    // complete copies and verbatim suffixes, never a new ordering of words.
    const variants = new Map();
    let at = 0;
    while (at < words.length) {
      const start = tokens.slice(0, size).indexOf(tokens[at]);
      if (start < 0 || !tokens.slice(start, size).every((word, i) => tokens[at + i] === word)) break;
      if (start === 0) {
        const copy = words.slice(at, at + size).join(" ");
        variants.set(copy, (variants.get(copy) || 0) + 1);
      }
      at += size - start;
    }
    if (at === words.length) return [...variants].sort((a, b) => b[1] - a[1])[0][0];
  }
  return text;
}

function encodePcm(bytes) {
  let binary = "";
  for (let i = 0; i < bytes.length; i += 8192) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 8192));
  }
  return btoa(binary);
}

// Both native AudioRecord and browser capture use 16 kHz mono. Keep each
// base64 call below Direct/WebRTC's 512 KiB limit, even on a full 22 s turn.
export async function transcribeOnHost(audio, send) {
  const limit = 12 * TARGET_SAMPLE_RATE;
  if (typeof audio === "string" && audio.length <= limit * 2 / 3 * 4) return send(audio);
  let bytes;
  if (typeof audio === "string") {
    bytes = decodeBase64Bytes(audio);
  } else {
    bytes = new Uint8Array(audio.length * 2);
    const view = new DataView(bytes.buffer);
    for (let i = 0; i < audio.length; i++) {
      view.setInt16(2 * i, Math.max(-32768, Math.min(32767, Math.round(audio[i] * 32768))), true);
    }
  }
  if (bytes.length <= 2 * limit) return send(encodePcm(bytes));
  // Split once at the quietest 40 ms near the middle, between words if possible.
  const view = new DataView(bytes.buffer);
  const middle = Math.floor(bytes.length / 4);
  let lowest = Infinity, cut = middle;
  for (let i = middle - TARGET_SAMPLE_RATE; i + FRAME_SAMPLES <= middle + TARGET_SAMPLE_RATE; i += FRAME_SAMPLES) {
    let energy = 0;
    for (let j = i; j < i + FRAME_SAMPLES; j++) energy += view.getInt16(2 * j, true) ** 2;
    if (energy < lowest) {
      lowest = energy;
      cut = i + FRAME_SAMPLES / 2;
    }
  }
  const first = await send(encodePcm(bytes.subarray(0, 2 * cut)));
  const last = await send(encodePcm(bytes.subarray(2 * cut)));
  return [first, last].filter(Boolean).join(" ");
}

function concatFrames(frames) {
  let total = 0;
  for (const f of frames) total += f.length;
  const out = new Float32Array(total);
  let off = 0;
  for (const f of frames) {
    out.set(f, off);
    off += f.length;
  }
  return out;
}

function frameStats(frame) {
  let sum = 0;
  let peak = 0;
  for (let i = 0; i < frame.length; i++) {
    const v = frame[i];
    const av = v < 0 ? -v : v;
    if (av > peak) peak = av;
    sum += v * v;
  }
  return { rms: Math.sqrt(sum / Math.max(1, frame.length)), peak };
}

export function normalizeAudioForWhisper(audio) {
  if (!audio || !audio.length) return audio;
  const { rms, peak } = frameStats(audio);
  if (peak < 0.0015 || rms < 0.0004) return audio;
  if (peak >= 0.25 && rms >= 0.04) return audio;
  const gain = Math.min(16, Math.min(0.55 / peak, 0.08 / rms));
  if (gain <= 1.15) return audio;
  const out = new Float32Array(audio.length);
  for (let i = 0; i < audio.length; i++) {
    const scaled = audio[i] * gain;
    out[i] = scaled > 0.98 ? 0.98 : scaled < -0.98 ? -0.98 : scaled;
  }
  return out;
}

function downsampleTo16k(input, sourceRate, state) {
  if (Math.abs(sourceRate - TARGET_SAMPLE_RATE) < 2) {
    return new Float32Array(input);
  }
  const ratio = sourceRate / TARGET_SAMPLE_RATE;
  let pos = state.phase || 0;
  const out = [];
  while (pos < input.length) {
    const idx = Math.floor(pos);
    const next = Math.min(idx + 1, input.length - 1);
    const frac = pos - idx;
    out.push(input[idx] * (1 - frac) + input[next] * frac);
    pos += ratio;
  }
  state.phase = pos - input.length;
  return Float32Array.from(out);
}

/**
 * Starts a local Whisper STT capture session using an existing MediaStream + AudioContext.
 * Supports:
 * - mode="draft": continuous dictation with optional partials & automatic phrase commit on pause
 * - mode="thread"|"conductor": single-utterance capture with automatic silence endpointing
 */
export function startWhisperCapture({
  mode = "draft",
  stream,
  audioCtx,
  onPartial,
  onSegment,
  onResult,
  onStatus,
  onFallback,
  hostDecode,
}) {
  const draft = mode === "draft";
  let closed = false;
  let stopping = false;
  let captureNode = null;
  let muteGain = null;
  let sourceNode = null;

  // Audio segment & VAD state (low-floor adaptive VAD + rolling manual-stop fallback)
  const preRoll = [];
  let fallbackFrames = [];
  let fallbackSamples = 0;
  let committedAnySegment = false;
  let segmentFrames = [];
  let segmentSamples = 0;
  let speechStarted = false;
  let voicedStreak = 0;
  let silenceMs = 0;
  let idleMs = 0;
  let noiseFloor = 0.0015;
  let floorSeeded = false;
  let lastPartialSamples = 0;
  let lastPartialAt = 0;
  let lastPartialText = "";
  let inFlightDecode = null;
  let readyError = null;
  let modelReady = workerReady;

  const readyPromise = hostDecode ? Promise.resolve() : ensureWhisperReady({
    onProgress: (pct) => {
      if (closed || modelReady) return;
      const label = pct >= 0.99 ? "Starting Whisper…" : `Loading Whisper (${Math.round(pct * 100)}%)…`;
      onStatus?.(label);
    },
  })
    .then(() => {
      modelReady = true;
      if (!closed) onStatus?.("");
    })
    .catch((err) => {
      readyError = err;
      if (!closed && !stopping) {
        cleanupAudio();
        closed = true;
        if (onFallback) {
          onFallback(err);
        } else {
          onResult?.("", 5);
        }
      }
    });

  if (!hostDecode && !modelReady) {
    onStatus?.(whisperStatus.cached ? "Starting Whisper…" : "Loading Whisper…");
  }

  function cleanupAudio() {
    if (captureNode) {
      try {
        captureNode.port?.postMessage({ type: "stop" });
      } catch {}
      try {
        captureNode.disconnect();
      } catch {}
      captureNode = null;
    }
    if (muteGain) {
      try {
        muteGain.disconnect();
      } catch {}
      muteGain = null;
    }
    if (sourceNode) {
      try {
        sourceNode.disconnect();
      } catch {}
      sourceNode = null;
    }
  }

  function resetSegment() {
    segmentFrames = [];
    segmentSamples = 0;
    speechStarted = false;
    voicedStreak = 0;
    silenceMs = 0;
    lastPartialSamples = 0;
    lastPartialAt = 0;
    lastPartialText = "";
  }

  // Reserve each phrase's place before waiting for the worker. A stop during
  // a pause must wait for the entire phrase (including onSegment), even when
  // that phrase is itself waiting on a partial decode or model startup.
  function queueDecode(decode) {
    const job = Promise.resolve(inFlightDecode).then(decode).finally(() => {
      if (inFlightDecode === job) inFlightDecode = null;
    });
    inFlightDecode = job;
  }

  function schedulePartialDecode() {
    if (hostDecode || !onPartial || closed || stopping || !modelReady || inFlightDecode) return;
    if (!speechStarted || segmentSamples < MIN_SPEECH_SAMPLES) return;
    const now = performance.now();
    if (now - lastPartialAt < PARTIAL_INTERVAL_MS) return;
    if (segmentSamples - lastPartialSamples < PARTIAL_MIN_NEW_SAMPLES) return;

    const frames = segmentFrames;
    const snapshot = normalizeAudioForWhisper(concatFrames(frames));
    lastPartialSamples = segmentSamples;
    lastPartialAt = now;
    queueDecode(async () => {
      if (closed || stopping || frames !== segmentFrames) return;
      try {
        const res = await transcribePcm16k(snapshot, { singleSegment: true });
        if (closed || stopping || frames !== segmentFrames) return;
        const text = String(res?.text || "").trim();
        if (text && text !== lastPartialText) {
          lastPartialText = text;
          onPartial?.(text);
        }
      } catch {}
    });
  }

  function flushSegment({ finalStop = false, errorCode = 0 } = {}) {
    if (closed) return;
    let frames = segmentFrames;
    const fallbackText = lastPartialText;
    let hadSpeech = speechStarted && segmentSamples >= MIN_SPEECH_SAMPLES;
    if (!hadSpeech && finalStop && !errorCode && !committedAnySegment && fallbackSamples >= MIN_SPEECH_SAMPLES) {
      let fbPeak = 0;
      let fbMaxFrameRms = 0;
      for (const f of fallbackFrames) {
        const st = frameStats(f);
        if (st.peak > fbPeak) fbPeak = st.peak;
        if (st.rms > fbMaxFrameRms) fbMaxFrameRms = st.rms;
      }
      if (fbPeak >= 0.002 && fbMaxFrameRms >= 0.0008) {
        frames = fallbackFrames;
        hadSpeech = true;
      }
    }
    if (finalStop) {
      stopping = true;
      cleanupAudio();
    } else {
      committedAnySegment = true;
      fallbackFrames = [];
      fallbackSamples = 0;
      resetSegment();
    }

    queueDecode(() => decodeSegment({ frames, fallbackText, hadSpeech, finalStop, errorCode }));
  }

  async function decodeSegment({ frames, fallbackText, hadSpeech, finalStop, errorCode }) {
    if (closed) return;

    if (!hadSpeech) {
      if (finalStop) {
        closed = true;
        onResult?.("", errorCode);
      }
      return;
    }

    await readyPromise;
    if (closed) return;
    if (readyError) {
      if (finalStop) {
        closed = true;
        onResult?.("", 5);
      }
      return;
    }

    const audio = normalizeAudioForWhisper(concatFrames(frames));
    let text = "";
    try {
      const hosted = hostDecode ? await hostDecode(audio) : null;
      if (closed) return;
      if (hosted !== null) {
        text = hosted;
      } else {
        const res = await transcribePcm16k(audio, { singleSegment: false });
        if (res.error) throw Error(res.error);
        text = res.text.trim();
      }
    } catch {
      if (closed) return;
      if (hostDecode) {
        cleanupAudio();
        closed = true;
        onResult?.("", 5);
        return;
      }
      text = fallbackText;
    }

    if (closed) return;
    if (finalStop) {
      closed = true;
      onResult?.(text, 0);
    } else if (text) {
      onSegment?.(text);
    }
  }

  function handleFrame16k(frame) {
    if (closed || stopping || !frame.length) return;
    const { rms, peak } = frameStats(frame);
    const threshold = speechStarted
      ? Math.max(0.0022, noiseFloor * 1.5)
      : Math.max(0.0035, noiseFloor * 2.2);
    const voiced = rms >= threshold || (peak >= threshold * 2.8 && rms >= threshold * 0.65);

    if (voiced) {
      idleMs = 0;
      silenceMs = 0;
      voicedStreak++;
      if (!speechStarted && voicedStreak >= 2) {
        speechStarted = true;
        for (const pre of preRoll) {
          segmentFrames.push(pre);
          segmentSamples += pre.length;
        }
        preRoll.length = 0;
        fallbackFrames = [];
        fallbackSamples = 0;
      } else if (!speechStarted) {
        preRoll.push(frame);
        if (preRoll.length > PRE_ROLL_FRAMES) preRoll.shift();
      }
    } else {
      voicedStreak = 0;
      if (speechStarted) {
        silenceMs += FRAME_MS;
      } else {
        if (rms > 1e-5) {
          if (!floorSeeded) {
            noiseFloor = Math.max(0.0003, Math.min(0.008, rms));
            floorSeeded = true;
          } else if (rms < noiseFloor) {
            noiseFloor = Math.max(0.0003, noiseFloor * 0.8 + rms * 0.2);
          } else {
            noiseFloor = Math.min(0.035, noiseFloor * 0.96 + rms * 0.04);
          }
        }
        idleMs += FRAME_MS;
        preRoll.push(frame);
        if (preRoll.length > PRE_ROLL_FRAMES) preRoll.shift();
      }
    }

    if (!speechStarted && !committedAnySegment) {
      fallbackFrames.push(frame);
      fallbackSamples += frame.length;
      while (fallbackSamples > MAX_SEGMENT_SAMPLES && fallbackFrames.length) {
        fallbackSamples -= fallbackFrames.shift().length;
      }
    }

    if (speechStarted) {
      segmentFrames.push(frame);
      segmentSamples += frame.length;

      if (draft) {
        if (silenceMs >= DRAFT_PAUSE_COMMIT_MS || segmentSamples >= MAX_SEGMENT_SAMPLES) {
          flushSegment({ finalStop: false });
        } else {
          schedulePartialDecode();
        }
      } else {
        if (silenceMs >= TURN_ENDPOINT_MS || segmentSamples >= MAX_SEGMENT_SAMPLES) {
          flushSegment({ finalStop: true, errorCode: 0 });
        } else {
          schedulePartialDecode();
        }
      }
    } else if (!draft && idleMs >= TURN_NO_SPEECH_MS) {
      flushSegment({ finalStop: true, errorCode: 6 });
    }
  }

  // Attach AudioWorklet (preferred) with automatic ScriptProcessorNode fallback.
  (async () => {
    try {
      if (closed || stopping) return;
      if (audioCtx.state === "suspended") {
        await audioCtx.resume().catch(() => {});
      }
      sourceNode = audioCtx.createMediaStreamSource(stream);
      muteGain = audioCtx.createGain();
      muteGain.gain.value = 0;

      if (audioCtx.audioWorklet?.addModule) {
        try {
          await audioCtx.audioWorklet.addModule("/whisper-capture-worklet.js");
          if (closed || stopping) return;
          const worklet = new AudioWorkletNode(audioCtx, "ace-whisper-capture");
          worklet.port.onmessage = (ev) => {
            if (ev.data instanceof Float32Array) handleFrame16k(ev.data);
          };
          captureNode = worklet;
          sourceNode.connect(worklet);
          worklet.connect(muteGain);
          muteGain.connect(audioCtx.destination);
          return;
        } catch {}
      }

      if (closed || stopping) return;
      // Fallback for environments where AudioWorklet is unavailable.
      const proc = audioCtx.createScriptProcessor(2048, 1, 1);
      const resampleState = { phase: 0 };
      let accum = new Float32Array(FRAME_SAMPLES);
      let accumLen = 0;
      proc.onaudioprocess = (ev) => {
        if (closed || stopping) return;
        const raw = ev.inputBuffer.getChannelData(0);
        const down = downsampleTo16k(raw, audioCtx.sampleRate, resampleState);
        let offset = 0;
        while (offset < down.length) {
          const take = Math.min(FRAME_SAMPLES - accumLen, down.length - offset);
          accum.set(down.subarray(offset, offset + take), accumLen);
          accumLen += take;
          offset += take;
          if (accumLen >= FRAME_SAMPLES) {
            handleFrame16k(accum);
            accum = new Float32Array(FRAME_SAMPLES);
            accumLen = 0;
          }
        }
      };
      captureNode = proc;
      sourceNode.connect(proc);
      proc.connect(muteGain);
      muteGain.connect(audioCtx.destination);
    } catch {
      if (!closed) {
        cleanupAudio();
        closed = true;
        onResult?.("", 5);
      }
    }
  })();

  return {
    stop() {
      if (closed || stopping) return;
      flushSegment({ finalStop: true, errorCode: 0 });
    },
    cancel() {
      if (closed) return;
      closed = true;
      stopping = true;
      cleanupAudio();
    },
  };
}
