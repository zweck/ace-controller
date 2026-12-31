// End-to-end test of bundled whisper.cpp (tiny.en-q5_1) in Web WASM:
// verifies host static + chunked API serving, browser Cache Storage persistence,
// real Web Worker WASM SIMD transcription, silence gating, and live microphone
// dictation through AudioWorklet into the chat composer.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { createHash } = require("node:crypto");
const { once } = require("node:events");
const { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } = require("node:fs");
const { homedir, tmpdir } = require("node:os");
const { join } = require("node:path");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const dir = mkdtempSync(join(tmpdir(), "ace-whisper-"));
const port = process.env.ACE_TEST_PORT || "17899";
const origin = "http://127.0.0.1:" + port;
const peer = Boolean(process.env.ACE_TEST_PEER);
const bundledHost = Boolean(process.env.ACE_TEST_BUNDLED_STT);
const realHost = bundledHost || Boolean(process.env.ACE_PARAKEET_MODEL_DIR);
const wavPath =
  process.env.ACE_WHISPER_TEST_WAV ||
  join(process.env.WHISPER_CPP_DIR || join(homedir(), "Development/personal/whisper.cpp"), "samples/jfk.wav");
let daemon, browser;
const errors = [];

async function api(path, init) {
  const res = await fetch(origin + "/api/" + path, init);
  if (!res.ok) throw Error(path + " HTTP " + res.status + ": " + (await res.text()));
  return res.json();
}

async function run() {
  assert.ok(existsSync(wavPath), "Missing sample WAV at " + wavPath);
  mkdirSync(join(dir, "home"), { mode: 0o700 });
  // No model downloads in tests. Exercise the actual worker protocol even
  // when a local Parakeet installation isn't available.
  const stub = join(dir, "stub");
  mkdirSync(stub);
  for (const name of ["encoder.int8.onnx", "decoder.int8.onnx", "joiner.int8.onnx", "tokens.txt"]) {
    writeFileSync(join(stub, name), "");
  }
  writeFileSync(join(stub, "package.json"), "{}");
  writeFileSync(join(stub, "index.js"), `
    exports.OfflineRecognizer = class {
      // Simulate the Intel Mac's first load, beyond both old deadlines.
      constructor() { Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 9000); }
      createStream() {
        return { acceptWaveform({ samples, sampleRate }) {
          if (sampleRate !== 16000 || samples.length > 192000 + 5120 || !(samples instanceof Float32Array)) throw Error();
          if (!samples.slice(-5120).every(n => n === 0)) throw Error("No end padding");
          this.count = samples.length - 5120;
        }};
      }
      decode() {}
      getResult(stream) { return { text: "Heard " + stream.count + " samples." }; }
    };
  `);
  writeFileSync(join(dir, "fixture"), "#!/bin/sh\necho ok\n", { mode: 0o700 });
  writeFileSync(
    join(dir, "home/providers.json"),
    JSON.stringify({ fixture: { provider: "custom", label: "Test", command: ["fixture"] } }),
  );

  daemon = spawn(
    process.env.ACE_TEST_BIN || "./target/debug/ace",
    ["daemon", "--host", "127.0.0.1", "--port", port, "--workspace", dir, "--no-qr"],
    {
      env: {
        // Keep the fixture on loopback, even when launched by a paired host.
        ...(!bundledHost && {
          ACE_PARAKEET_MODEL_DIR: process.env.ACE_PARAKEET_MODEL_DIR,
          ACE_SHERPA_ONNX_DIR: process.env.ACE_SHERPA_ONNX_DIR,
          ACE_NO_VOICE_DISCOVERY: "1",
        }),
        HOME: dir,
        ACE_HOME: join(dir, "home"),
        PATH: dir + ":" + process.env.PATH,
        ACE_NO_DESKTOP_NOTIFY: "1",
        ...(!realHost && { ACE_PARAKEET_MODEL_DIR: stub, ACE_SHERPA_ONNX_DIR: stub }),
      },
      stdio: ["ignore", "ignore", "inherit"],
    },
  );
  for (let i = 0; i < 120; i++) {
    assert.equal(daemon.exitCode, null, "Daemon exited early");
    if (await api("health").catch(() => false)) break;
    await pause(50);
  }

  // 1. Verify daemon static & chunked WebRTC-compatible Whisper endpoints.
  const metaRes = await fetch(origin + "/whisper/meta.json");
  assert.equal(metaRes.status, 200);
  const meta = await metaRes.json();
  assert.equal(meta.available, true);
  assert.equal(meta.name, "ggml-tiny.en-q5_1.bin");
  assert.ok(meta.size > 30 * 1024 * 1024);
  assert.match(meta.sha256, /^[0-9a-f]{64}$/);

  const wasmRes = await fetch(origin + "/vendor/whisper-wasm.wasm");
  assert.equal(wasmRes.status, 200);
  assert.equal(wasmRes.headers.get("content-type"), "application/wasm");

  const apiMeta = await api("voice/whisper-model?meta=1");
  assert.equal(apiMeta.available, true);
  assert.equal(apiMeta.sha256, meta.sha256);
  assert.equal(apiMeta.size, meta.size);

  // Verify chunked endpoint slice matches direct static bytes.
  const headChunk = await api("voice/whisper-model?offset=0&length=4096");
  assert.equal(headChunk.offset, 0);
  assert.equal(headChunk.length, 4096);
  assert.equal(headChunk.total, meta.size);
  const chunkBytes = Buffer.from(headChunk.data_base64, "base64");
  const fullStatic = Buffer.from(await (await fetch(origin + "/whisper/" + meta.name)).arrayBuffer());
  assert.equal(fullStatic.length, meta.size);
  assert.equal(createHash("sha256").update(fullStatic).digest("hex"), meta.sha256);
  assert.deepEqual(chunkBytes, fullStatic.subarray(0, 4096));
  console.log("PASS host static + chunked Whisper model and WASM MIME checks");

  // 2. Launch real Chromium with jfk.wav fed as the microphone audio device.
  browser = await chromium.launch({
    executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
    args: [
      "--no-sandbox",
      "--use-fake-ui-for-media-stream",
      "--use-fake-device-for-media-stream",
      "--use-file-for-fake-audio-capture=" + wavPath,
    ],
  });
  const context = await browser.newContext({
    viewport: { width: 1200, height: 860 },
    permissions: ["microphone"],
    serviceWorkers: "block",
  });
  const page = await context.newPage();
  page.setDefaultTimeout(20000);
  page.on("pageerror", (e) => {
    errors.push(e.message);
    console.error("PAGEERROR:", e.message);
  });

  let hostPosts = 0;
  page.on("request", (req) => {
    if (req.url().endsWith("/api/voice/transcribe") && req.method() === "POST") hostPosts++;
  });
  if (peer) await page.addInitScript(() => localStorage.setItem("ace.transport", "peer"));
  await page.goto(origin);
  await page.waitForSelector("#connection[data-state='live']");

  const openHostSettings = async () => {
    if (!(await page.evaluate(() => document.querySelector("#panelRoot").classList.contains("open")))) {
      if (await page.locator("#history").evaluate((el) => el.inert)) await page.click("#historyButton");
      await page.click("#panelButton");
      await page.waitForFunction(() => document.querySelector("#panelRoot").classList.contains("open"));
    }
    await page.click('#panelTabs [data-view="host"]');
    await page.waitForFunction(() => document.querySelector("#view-host").classList.contains("active"));
    await page.click("#hostList [aria-current]");
  };

  const post = (pcm16) => fetch(origin + "/api/voice/transcribe", {
    method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ pcm16 }),
  });
  for (const data of ["", "not-base64", "AA==", Buffer.alloc(384002).toString("base64")]) {
    assert.equal((await post(data)).status, 400);
  }
  assert.equal((await post(Buffer.alloc(400000).toString("base64"))).status, 413);
  assert.deepEqual(await (await post(Buffer.alloc(64000).toString("base64"))).json(), { text: "" });
  assert.equal((await api("metrics")).voice_models_loaded, false);

  // The very first mic tap must reach Parakeet without ever opening Settings.
  assert.equal(await page.evaluate(() => localStorage.getItem("ace.hostParakeet")), null);
  await page.fill("#draft", "");
  await page.click("#voiceToggleBtn");
  await pause(4300);
  assert.equal(await page.inputValue("#draft"), "");
  await page.click("#voiceToggleBtn");
  await page.waitForSelector("#dictationStatus", { state: "hidden" });
  const hosted = await page.inputValue("#draft");
  assert.match(hosted, realHost ? /fellow|american|ask|country/i : /Heard \d+ samples\./);
  assert.equal(hostPosts, peer ? 0 : 1);
  assert.equal((await api("metrics")).voice_models_loaded, true);
  assert.equal(await page.evaluate(async () => (await import("/whisper-stt.js")).getWhisperStatus().state), "idle");
  console.log("PASS fresh install defaults to host dictation", peer ? "WebRTC" : "HTTP", hosted);
  await page.fill("#draft", "");
  hostPosts = 0;

  // Open Settings -> Host -> Voice & Speech and verify defaults + preload + cache.
  await openHostSettings();
  await page.click("#voiceDisclosure summary");
  assert.equal(await page.inputValue("#sttEngineInput"), "parakeet");
  assert.match(await page.innerText("#sttStatusText"), /send audio to this ACE host/);
  await page.selectOption("#sttEngineInput", "whisper");
  await page.click("#preloadWhisperBtn");
  await page.waitForFunction(
    () => (document.getElementById("sttStatusText")?.textContent || "").includes("ready"),
    null,
    { timeout: 30000 },
  );
  const cached = await page.evaluate(async () => {
    const cache = await caches.open("ace-whisper-v1");
    return Boolean(await cache.match("/whisper/ggml-tiny.en-q5_1.bin"));
  });
  assert.equal(cached, true, "Model should be persisted in ace-whisper-v1 Cache Storage");

  await page.click("#hardwareDisclosure summary");
  const hwText = await page.innerText("#hardwareDetails");
  assert.match(hwText, /whisper\.cpp tiny\.en-q5_1 \(on-device Web WASM\)/);
  await page.click("#closePanel");
  console.log("PASS Settings UI, Web Worker WASM load, and persistent Cache Storage");

  // 3. Direct browser Web Worker transcription on real JFK audio, quiet (-42 dBFS) speech, and silence.
  const wavBuf = readFileSync(wavPath);
  const pcm = wavBuf.subarray(wavBuf.indexOf("data") + 8);
  const pcm16 = [];
  for (let i = 0; i + 1 < pcm.length; i += 2) {
    pcm16.push(pcm.readInt16LE(i) / 32768);
  }
  const directRes = await page.evaluate(async (samples) => {
    const mod = await import("/whisper-stt.js");
    const full = new Float32Array(samples);
    const quiet = new Float32Array(samples.length);
    for (let i = 0; i < samples.length; i++) quiet[i] = samples[i] * 0.08;
    const roomHiss = new Float32Array(32000);
    for (let i = 0; i < roomHiss.length; i++) roomHiss[i] = ((i % 7) - 3) * 0.0001;
    const speech = await mod.transcribePcm16k(full);
    const quietBoosted = mod.normalizeAudioForWhisper(quiet);
    const quietSpeech = await mod.transcribePcm16k(quietBoosted);
    const silence = await mod.transcribePcm16k(mod.normalizeAudioForWhisper(roomHiss));
    return { speech, quietSpeech, silence };
  }, pcm16);
  console.log("Browser WASM transcription:", directRes);
  assert.match(directRes.speech.text.toLowerCase(), /fellow americans/);
  assert.match(directRes.speech.text.toLowerCase(), /country/);
  assert.match(directRes.quietSpeech.text.toLowerCase(), /fellow americans/);
  assert.match(directRes.quietSpeech.text.toLowerCase(), /country/);
  assert.equal(directRes.silence.text, "");
  console.log("PASS browser Web Worker WASM transcription (normal + quiet -42 dBFS) + silence rejection");

  // 3b. Quiet speech through startWhisperCapture VAD + normalization (verifies low-gain mics aren't dropped).
  const quietCaptureText = await page.evaluate(async (samples) => {
    const mod = await import("/whisper-stt.js");
    const ctx = new AudioContext({ sampleRate: 16000 });
    await ctx.resume();
    const dest = ctx.createMediaStreamDestination();
    // 250 ms quiet floor + first 4.2 s of JFK scaled to 0.08x (~-42 dBFS).
    const lead = 4000;
    const body = Math.min(samples.length, 16000 * 4.2);
    const buf = ctx.createBuffer(1, lead + body + 4000, 16000);
    const ch = buf.getChannelData(0);
    for (let i = 0; i < ch.length; i++) ch[i] = ((i % 5) - 2) * 0.0002;
    for (let i = 0; i < body; i++) ch[lead + i] = samples[i] * 0.08;
    const src = ctx.createBufferSource();
    src.buffer = buf;
    src.connect(dest);
    const resultPromise = new Promise((resolve) => {
      const cap = mod.startWhisperCapture({
        mode: "draft",
        stream: dest.stream,
        audioCtx: ctx,
        onResult: (text) => resolve(text),
      });
      src.onended = () => cap.stop();
    });
    src.start();
    const text = await resultPromise;
    await ctx.close();
    return text;
  }, pcm16);
  console.log("Quiet (-42 dBFS) startWhisperCapture transcript:", JSON.stringify(quietCaptureText));
  assert.match(quietCaptureText.toLowerCase(), /fellow|american|ask|country/);
  console.log("PASS quiet (-42 dBFS) startWhisperCapture low-floor VAD + normalization");

  // Stop just as a pause closes the phrase. Feed one batch through the
  // ScriptProcessor fallback so the worker cannot finish between frames.
  const paused = await page.evaluate(async (samples) => {
    const { startWhisperCapture } = await import("/whisper-stt.js");
    const node = { connect() {}, disconnect() {}, gain: {} };
    const ctx = {
      sampleRate: 16000,
      createMediaStreamSource: () => node,
      createGain: () => node,
      createScriptProcessor: () => node,
    };
    const audio = new Float32Array(16000 * 6);
    audio.set(samples.slice(0, 16000 * 4.2));
    const phrases = [];
    return new Promise((resolve) => {
      const capture = startWhisperCapture({
        audioCtx: ctx,
        onSegment: (text) => phrases.push(text),
        onResult: (text) => resolve({ phrases, text }),
      });
      node.onaudioprocess({ inputBuffer: { getChannelData: () => audio } });
      capture.stop();
    });
  }, pcm16);
  assert.equal(paused.phrases.length, 1, JSON.stringify(paused));
  assert.match(paused.phrases[0], /fellow|american|ask|country/i);
  assert.equal(paused.text, "");
  console.log("PASS stop during pause waits for the decoded phrase");

  // 3c. Verify dB-normalized native RMS levels animate #voiceToggleBtn's --mic-level cleanly.
  const nativePulse = await page.evaluate(() => {
    const orig = window.AceNative;
    let reqId = 0;
    window.AceNative = {
      startListening() {},
      startListeningSession(id) {
        reqId = id;
      },
      stopListening() {},
      cancelListening() {},
      getSttEngine() {
        return "whisper";
      },
      isWhisperAvailable() {
        return true;
      },
    };
    const btn = document.getElementById("voiceToggleBtn");
    btn.click();
    const readLevel = () => Number(btn.style.getPropertyValue("--mic-level") || 0);
    window.__aceNativeRms(0, reqId, true);
    const idle = readLevel();
    window.__aceNativeRms(0.38, reqId, true); // soft speech (~-46 dBFS)
    const soft = readLevel();
    window.__aceNativeRms(0.62, reqId, true); // moderate speech (~-36 dBFS)
    const moderate = readLevel();
    window.__aceNativeRms(0.95, reqId, true); // loud speech (~-20 dBFS)
    const loud = readLevel();
    btn.click(); // finish dictation cleanly before restoring AceNative
    window.__aceNativeResult("", reqId, 0);
    window.AceNative = orig;
    return { idle, soft, moderate, loud };
  });
  assert.equal(nativePulse.idle, 0);
  assert.ok(nativePulse.soft >= 0.25 && nativePulse.soft < nativePulse.moderate, JSON.stringify(nativePulse));
  assert.ok(nativePulse.moderate < nativePulse.loud && nativePulse.loud === 1, JSON.stringify(nativePulse));
  console.log("PASS native dB-normalized RMS mic halo pulsing checks:", nativePulse);

  // 4. Live microphone dictation via #voiceToggleBtn -> AudioWorklet -> Whisper -> #draft.
  await page.fill("#draft", "");
  await page.click("#voiceToggleBtn");
  await page.waitForSelector("#voiceToggleBtn.active");
  // Let fake audio capture feed ~4.5 seconds of jfk.wav through AudioWorklet.
  await pause(4500);
  assert.equal(await page.innerText("#dictationStatus"), "Listening…");
  assert.equal(await page.inputValue("#draft"), "");
  await page.click("#voiceToggleBtn");
  await page.waitForSelector("#dictationStatus", { state: "hidden", timeout: 15000 });
  const dictated = (await page.inputValue("#draft")).trim();
  assert.ok(await page.isEnabled("#voiceToggleBtn"));
  console.log("Live mic dictated draft:", JSON.stringify(dictated));
  assert.ok(dictated.length >= 10, "Expected non-empty dictated transcript in #draft, got: " + dictated);
  assert.match(dictated.toLowerCase(), /fellow|american|ask|country/);
  console.log("PASS live microphone -> AudioWorklet -> Whisper WASM -> #draft dictation");

  // 5. Verify STT engine preference toggle persists cleanly.
  await openHostSettings();
  await page.selectOption("#sttEngineInput", "system");
  assert.equal(await page.evaluate(() => localStorage.getItem("ace.sttEngine")), "system");
  await page.selectOption("#sttEngineInput", "whisper");
  assert.equal(await page.evaluate(() => localStorage.getItem("ace.sttEngine")), "whisper");
  assert.equal(hostPosts, 0, "Bundled dictation must never upload audio");

  await page.selectOption("#sttEngineInput", "parakeet");
  assert.match(await page.innerText("#sttStatusText"), /send audio to this ACE host/);
  await page.click("#closePanel");
  await page.reload();
  await page.waitForSelector("#connection[data-state='live']");
  assert.equal(await page.inputValue("#sttEngineInput"), "parakeet");
  const cut = pcm.subarray(0, 4320 * 32);
  const stopped = await (await post(cut.toString("base64"))).json();
  if (realHost) assert.match(stopped.text, /ask not[.!?]?$/i);
  else assert.equal(stopped.text, "Heard " + cut.length / 2 + " samples.");

  const split = await page.evaluate(async () => {
    const { transcribeOnHost } = await import("/whisper-stt.js");
    const { api } = await import("/chat.js");
    const audio = new Float32Array(22 * 16000);
    for (let i = 0; i < audio.length; i++) audio[i] = ((i % 511) - 255) / 32768;
    const packets = [];
    const result = await transcribeOnHost(audio, async (pcm16) => {
      const packet = atob(pcm16);
      // Submit the maximum sized frames over the selected transport, without
      // waking the recognizer for this artificial sub-threshold signal.
      if ((await api("voice/transcribe", { pcm16 })).text !== "") throw Error("Unexpected speech");
      packets.push(packet);
      return "Part " + packets.length + ".";
    });
    const view = new DataView(Uint8Array.from(packets.join(""), (c) => c.charCodeAt(0)).buffer);
    const exact = view.byteLength === audio.length * 2 &&
      audio.every((sample, i) => sample * 32768 === view.getInt16(2 * i, true));
    return { result, exact, sizes: packets.map((p) => p.length) };
  });
  assert.equal(split.result, "Part 1. Part 2.");
  assert.ok(split.exact && split.sizes.every((n) => n <= 384000));
  assert.equal(hostPosts, peer ? 0 : 2);
  console.log("PASS complete 22 s turn within transport limits", split.sizes);

  // Android's legacy getter returns "whisper" even on a fresh device.
  // Only a saved preference should override automatic host recognition.
  const nativePreferences = await page.evaluate(async () => {
    const { getSttEnginePreference } = await import("/whisper-stt.js");
    localStorage.removeItem("ace.hostParakeet");
    localStorage.removeItem("ace.sttEngine");
    let saved;
    window.AceNative = {
      getSttEngine: () => saved || "whisper",
      hasSttEnginePreference: () => Boolean(saved),
    };
    const choices = [undefined, "whisper", "system"].map((preference) => {
      saved = preference;
      return getSttEnginePreference();
    });
    delete window.AceNative;
    return choices;
  });
  assert.deepEqual(nativePreferences, ["parakeet", "whisper", "system"]);

  // Exercise the APK's interface through the same transport, with no saved
  // engine. Stale request IDs are discarded before any upload or callback.
  await page.fill("#draft", "");
  const bridge = await page.evaluate(async (pcm16) => {
    let id, replies = [];
    window.AceNative = {
      startListening() {}, startListeningSession() {}, stopListening() {}, cancelListening() {},
      getSttEngine: () => "whisper", hasSttEnginePreference: () => false,
      isWhisperAvailable: () => true,
      startHostListeningSession(sessionId) { id = sessionId; },
      completeHostTranscription(sessionId, job, text, success) { replies.push({ sessionId, job, text, success }); },
    };
    const btn = document.getElementById("voiceToggleBtn");
    btn.click();
    await window.__aceNativeHostAudio(pcm16, id - 1, 1);
    btn.click();
    await window.__aceNativeHostAudio(pcm16, id, 2);
    window.__aceNativeResult(replies[0]?.text || "", id, 0, 11);
    await window.__aceNativeHostAudio(pcm16, id, 3);
    btn.click();
    window.dispatchEvent(new Event("pagehide"));
    await window.__aceNativeHostAudio(pcm16, id, 4);
    window.__aceNativeResult("Saved locally.", id, 0, 1);
    delete window.AceNative;
    return replies;
  }, pcm.toString("base64"));
  assert.deepEqual(bridge.map(({ job, success }) => [job, success]), [[2, true], [4, false]]);
  assert.match(bridge[0].text, realHost ? /fellow americans.*country/i : /Heard \d+ samples\./);
  assert.equal(await page.inputValue("#draft"), bridge[0].text + " Saved locally.");
  assert.equal(hostPosts, peer ? 0 : 3);
  console.log("PASS native bridge, background draft and stale callbacks", bridge[0].text);

  if (!peer) {
    // No recording goes to an old host. On the next tap, let the probe
    // succeed but fail the decode and verify the same audio still reaches Whisper.
    let oldHost = true;
    await page.route("**/api/voice/transcribe", (route) => {
      if (oldHost) return route.fulfill({ status: 404 });
      if (route.request().method() === "GET") return route.continue();
      return route.fulfill({ status: 503 });
    });
    await page.fill("#draft", "");
    await page.click("#voiceToggleBtn");
    await pause(4300);
    await page.click("#voiceToggleBtn");
    await page.waitForSelector("#dictationStatus", { state: "hidden" });
    assert.match(await page.inputValue("#draft"), /fellow|american|ask|country/i);
    assert.equal(hostPosts, 3);
    oldHost = false;
    await page.fill("#draft", "");
    await page.click("#voiceToggleBtn");
    await pause(4300);
    await page.click("#voiceToggleBtn");
    await page.waitForSelector("#dictationStatus", { state: "hidden" });
    assert.match(await page.inputValue("#draft"), /fellow|american|ask|country/i);
    assert.equal(hostPosts, 4);
    await page.unroute("**/api/voice/transcribe");
    console.log("PASS failed host decode falls back to Whisper on the original recording");
  }
  const repeats = await page.evaluate(async () => {
    const { cleanWhisperTranscript } = await import("/whisper-stt.js");
    const phrase = "What happened to the last message I sent from my phone?";
    const loop = Array(7).fill(phrase).join(" ");
    return [
      cleanWhisperTranscript(loop, 3) === phrase,
      cleanWhisperTranscript(loop.replace("?", "."), 3) === phrase,
      cleanWhisperTranscript(loop + " I sent from my phone? " + phrase, 3) === phrase,
      cleanWhisperTranscript(loop, 22) === loop,
      cleanWhisperTranscript(loop + " Keep the draft.", 3) === loop + " Keep the draft.",
      cleanWhisperTranscript(loop + " I sent the message.", 3) === loop + " I sent the message.",
      cleanWhisperTranscript("No, no, no.", 1) === "No, no, no.",
    ];
  });
  assert.ok(repeats.every(Boolean));

  assert.deepEqual(errors, []);
  console.log("PASS all bundled Web Whisper STT E2E checks");
}

run()
  .catch((err) => {
    console.error(err);
    process.exitCode = 1;
  })
  .finally(async () => {
    await browser?.close();
    if (daemon?.exitCode === null) {
      daemon.kill();
      await once(daemon, "exit");
    }
    rmSync(dir, { recursive: true, force: true });
  });
