import { sharedWeb, forget, deviceLabel, checkPairing, watchPairing, enrolling, networkHelp } from "./web-link.js";
import { hostRefresh } from "./refresh.js";
import { secureWeb } from "./pwa.js";
import { internet, connectInternet, onReturn, request, hasPendingRequest, setDirectTransportControls } from "./internet.js";
import { direct, openPeer, closePeer, hasPendingPeerCall, setPeerTransportControls } from "./peer.js";
import {
  api,
  authorize,
  canSetLoopTimeout,
  canRefreshChat,
  connected,
  disconnected,
  chatEvent,
  notice,
  devices,
  setDictationStatus,
  finishDictation,
  setPrismController,
  setChatFocusListener,
  setVoiceBridge,
  setLoopBridge,
  setLoopTimeout,
  syncContextLoops,
  syncWorkloadMemory,
  handleThreadVoiceResult,
  handleVoicePrismTap,
  handleVoiceMicTap,
} from "./chat.js";
import { copyLoopRun, initLoopConfigs, loadLoopConfigs, setLoopProviders } from "./loops.js";
import { closeDrawer } from "./drawer.js";
import { initStats } from "./stats.js";
import { initHostResources } from "./hosts.js";
import { configurePanels, openPanel, isPanelOpen, isComposerSheetOpen } from "./panel.js";
import { display, onProviderReauth } from "./profiles.js";
import {
  initTerminalUI,
  refreshTerminals,
  startProviderReauth,
  terminalEvent,
  exitTerminalMode,
  isTerminalMode,
} from "./terminal.js";
import { PrismRenderer } from "./prism.js";
import {
  getSttEnginePreference,
  setSttEnginePreference,
  getWhisperStatus,
  onWhisperStatusChange,
  isWhisperWebSupported,
  isWhisperModelCached,
  preloadWhisper,
  startWhisperCapture,
  cleanWhisperTranscript,
  transcribeOnHost,
} from "./whisper-stt.js";

const IS_MOBILE_APP = /Android|iPhone|iPad/i.test(navigator.userAgent) || Boolean(window.AceNative);
const DEFAULT_UI_SCALE_PCT = IS_MOBILE_APP ? 106 : 100;

function readUiScalePct() {
  const saved = Number(localStorage.getItem("ace.uiScale"));
  if (Number.isFinite(saved) && saved >= 90 && saved <= 125) return Math.round(saved);
  return DEFAULT_UI_SCALE_PCT;
}

function applyUiScale(pct, persist = false) {
  const clamped = Math.max(90, Math.min(125, Math.round(Number(pct) || DEFAULT_UI_SCALE_PCT)));
  if (persist) localStorage.setItem("ace.uiScale", String(clamped));
  const root = document.documentElement;
  root.classList.toggle("is-mobile-app", IS_MOBILE_APP);
  root.style.setProperty("--ui-scale", (clamped / 100).toFixed(3));
  root.dataset.customScale = String(clamped !== 100);
  const slider = document.getElementById("uiScaleSlider");
  if (slider && document.activeElement !== slider) slider.value = String(clamped);
  const val = document.getElementById("uiScaleValue");
  if (val) val.textContent = clamped + "%";
  const meta = document.getElementById("uiScaleMeta");
  if (meta) meta.textContent = clamped + "%";
  document.querySelectorAll("#uiScalePresets .assumed-preset").forEach((btn) => {
    const active = Number(btn.dataset.scale) === clamped;
    btn.classList.toggle("is-selected", active);
    btn.setAttribute("aria-pressed", String(active));
  });
}

applyUiScale(readUiScalePct(), false);
initStats(api);

const state = {
  ws: null,
  hardware: null,
  voiceConfig: null,
  loops: [],
  memory: [],
  listening: null,
};

const prism = new PrismRenderer(document.getElementById("prismCanvas"));
setPrismController(prism);

// --- DOM Helpers ---
const $ = (id) => document.getElementById(id);

function setPrismUIState(next) {
  prism.setState(next === "transcribing" ? "thinking" : next);
  const badge = $("prismStatusBadge");
  badge.dataset.state = next;
  badge.textContent = next === "idle" ? "Tap for voice commands" : next.replace("_", " ");
}

function showTranscript(role, text) {
  const card = $("transcript");
  $("transcriptRole").textContent = role === "user" ? "YOU SPOKE" : "ACE CONDUCTOR";
  $("transcriptText").textContent = text;
  card.dataset.open = "true";
  card.inert = false;
}

function hideTranscript() {
  const card = $("transcript");
  card.dataset.open = "false";
  card.inert = true;
}

function updateLoopIndicators(count) {
  $("activeCountPill").textContent = count === 1 ? "1 loop" : `${count} loops`;
  const badge = $("activityBadge");
  badge.hidden = count === 0;
  badge.textContent = count > 9 ? "9+" : String(count);
  const tabCount = $("tabLoopsCount");
  tabCount.hidden = count === 0;
  tabCount.textContent = String(count);
}

// --- Right Slide-Out Control Panel & Workspace Terminal Hooks ---
const updateHostMemory = initHostResources(api);
configurePanels({
  loadHost: loadPairAndHardware,
  closeLeftDrawer: closeDrawer,
});
setChatFocusListener(() => exitTerminalMode());
onProviderReauth((provider, launcher, trigger) => startProviderReauth(provider, launcher, trigger));
initTerminalUI({ onEnter: stopBackgroundDictation });

const uiRefresh = sharedWeb || (IS_MOBILE_APP && !secureWeb) || internet ? null : hostRefresh(() =>
  !state.listening && !speakingSourceId && !activeQueue && !hasPendingRequest() && !hasPendingPeerCall() &&
  !isTerminalMode() && $("termActiveDot").hidden && !isPanelOpen() && !isComposerSheetOpen() &&
  $("loopForm").hidden && $("loopConfirm").hidden && ($("hostPage").hidden || $("hostEditor").hidden) &&
  !$("memTitle").value && !$("memLesson").value && $("permissionBanner").hidden && canRefreshChat()
);

// --- WebSocket Real-Time Bus ---
let wsRetry,
  lastFrame,
  retryDelay = 1500;
function connectWS() {
  clearTimeout(wsRetry);
  if ($("pairDialog").open || state.ws) return;
  $("connection").disabled = true;
  $("connection").removeAttribute("title");
  lastFrame = Date.now();
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  const ws = new WebSocket(`${proto}//${location.host}/ws${direct ? "?control=1" : ""}`);
  state.ws = ws;

  ws.onopen = async () => {
    if (state.ws !== ws) return;
    if (direct) {
      $("connLabel").textContent = "Linking";
      $("connection").dataset.state = "linking";
      try {
        await openPeer(handleServerEvent, () => dropWS(ws));
      } catch (e) {
        if (state.ws !== ws || ws.readyState !== WebSocket.OPEN) return;
        $("peerError").textContent = e.message + " Retrying automatically.";
        if (retryDelay > 1500 && !$("peerDialog").open) $("peerDialog").showModal();
        dropWS(ws);
        return;
      }
      if (state.ws !== ws || ws.readyState !== WebSocket.OPEN) return;
      $("peerDialog").close();
    }
    retryDelay = 1500;
    $("connDot").classList.remove("offline");
    $("connLabel").textContent = direct ? "P2P" : "Live";
    $("connection").dataset.state = "live";
    uiRefresh?.connected();
    await connected();
    if (state.ws !== ws) return;
    refreshAll();
    loadLoopConfigs();
    uiRefresh?.restored();
  };

  ws.onclose = () => dropWS(ws);
  ws.onmessage = (ev) => {
    if (state.ws !== ws) return;
    lastFrame = Date.now();
    try {
      const msg = JSON.parse(ev.data);
      handleServerEvent(msg);
    } catch (_) {}
  };
}

function dropWS(ws) {
  if (state.ws !== ws) return;
  state.ws = null;
  ws.close();
  closePeer();
  $("connDot").classList.add("offline");
  $("connLabel").textContent = "Reconnecting";
  $("connection").dataset.state = "offline";
  $("connection").disabled = false;
  $("connection").title = "Retry connection now";
  disconnected();
  if (!document.hidden) wsRetry = setTimeout(connectWS, retryDelay);
  retryDelay = Math.min(15000, retryDelay * 2);
}

function resumeWS() {
  // The daemon emits telemetry every two seconds, even with no active chat.
  // A silent socket can still claim to be open after a phone sleeps.
  if (state.ws && Date.now() - lastFrame > 6500) dropWS(state.ws);
  if (!state.ws) connectWS();
}

function handleServerEvent(evt) {
  if (evt.type?.startsWith("chat_") || evt.type === "handoff_state_changed") return chatEvent(evt);
  if (evt.type?.startsWith("terminal_")) return terminalEvent(evt);
  switch (evt.type) {
    case "hello": {
      const controls = Boolean(evt.transport_controls);
      setPeerTransportControls(controls);
      setDirectTransportControls(controls);
      state.hardware = evt.hardware;
      state.voiceConfig = evt.voice;
      $("backendPill").textContent = evt.hardware.selected_backend.toUpperCase();
      if ($("hardwareMeta")) $("hardwareMeta").textContent = evt.hardware.selected_backend.toUpperCase();
      syncVoiceForm();
      renderHardware();
      break;
    }
    case "telemetry":
      updateHostMemory(evt);
      $("rssPill").textContent = `${evt.rss_mb.toFixed(1)} MB`;
      updateLoopIndicators(evt.active_loops);
      syncWorkloadMemory(evt.workloads);
      uiRefresh?.telemetry(evt, state.ws);
      break;
    case "prism":
      if (!state.listening) {
        setPrismUIState(evt.state);
        prism.pushSpectrum(evt.spectrum, evt.rms);
      }
      break;
    case "loop_configs_changed":
      loadLoopConfigs();
      break;
    case "loop_updated":
      upsertById(state.loops, evt);
      renderLoops();
      syncContextLoops(state.loops);
      break;
    case "memory_added":
      state.memory.unshift(evt);
      renderMemory();
      break;
    case "voice_config_updated":
      state.voiceConfig = evt.voice;
      syncVoiceForm();
      break;
    case "voice_transcript":
      if (evt.finalized !== false) showTranscript(evt.role, evt.text);
      break;
    case "proactive_alert":
      setPrismUIState("needs_approval");
      showTranscript("ace", `${evt.title}: ${evt.spoken_message}`);
      speakReply(evt.spoken_message, null);
      if (window.AceNative) window.AceNative.haptic("alert");
      else if (navigator.vibrate) navigator.vibrate([120, 60, 120]);
      break;
  }
}

function upsertById(arr, item) {
  const idx = arr.findIndex((x) => x.id === item.id);
  if (idx >= 0) arr[idx] = item;
  else arr.unshift(item);
}

// --- Voice-to-Voice Pipeline (Mic FFT + Speech Recognition + Daemon/Native/Web TTS) ---
let nextRecognitionId = 0;
let speechEpoch = 0;
let speakingSourceId = null;
let activeAudio = null;
let activeSpeechResolve = null;
let activeQueue = null;
let speechPaused = false;
let pauseResolvers = [];
let nativePausedPending = false;
const speechListeners = new Set();

// Unlock audio on the Voice Mode tap. Keep the cue out of the speech queue
// so it never interrupts a reply or triggers the next microphone turn.
function createThinkingTone() {
  const AudioCtx = window.AudioContext || window.webkitAudioContext;
  if (!AudioCtx) return null;
  let ctx;
  try {
    ctx = new AudioCtx();
    ctx.resume().catch(() => {});
  } catch {
    return null;
  }

  let timer = null, output = null;
  function playPair() {
    if (ctx.state === "running") {
      const now = ctx.currentTime;
      output = ctx.createGain();
      output.connect(ctx.destination);
      for (const [delay, hz] of [[0, 523.25], [0.16, 659.25]]) {
        const start = now + delay;
        const note = ctx.createOscillator();
        const envelope = ctx.createGain();
        note.frequency.value = hz;
        envelope.gain.setValueAtTime(0, start);
        envelope.gain.linearRampToValueAtTime(0.045, start + 0.012);
        envelope.gain.exponentialRampToValueAtTime(0.0001, start + 0.12);
        note.connect(envelope).connect(output);
        note.start(start);
        note.stop(start + 0.12);
      }
    }
    timer = setTimeout(playPair, 5000);
  }

  function setActive(active) {
    if (active === (timer !== null)) return;
    if (active) {
      if (ctx.state !== "running") ctx.resume().catch(() => {});
      timer = setTimeout(playPair, 900);
    } else {
      clearTimeout(timer);
      timer = null;
      // Fade a note in progress and silence the second even if already scheduled.
      output?.gain.setTargetAtTime(0, ctx.currentTime, 0.003);
      output = null;
    }
  }
  return {
    setActive,
    close() {
      setActive(false);
      ctx.close().catch(() => {});
    },
  };
}

function emitSpeechChange() {
  const payload = { sourceId: speakingSourceId, paused: speechPaused };
  for (const cb of speechListeners) {
    try {
      cb(payload);
    } catch {}
  }
}

function waitWhilePaused(token) {
  if (!speechPaused || token !== speechEpoch) return Promise.resolve();
  return new Promise((resolve) => {
    pauseResolvers.push(resolve);
  });
}

function releasePauseWaiters() {
  const waiters = pauseResolvers.splice(0);
  for (const w of waiters) w();
}

function pauseSpeaking() {
  if (!speakingSourceId || speechPaused) return false;
  speechPaused = true;
  if (activeAudio) {
    try {
      activeAudio.pause();
    } catch {}
  } else if (window.AceNative?.stopSpeaking) {
    // Android TextToSpeech lacks native pause(); mark the active chunk to replay cleanly on resume.
    nativePausedPending = true;
    try {
      window.AceNative.stopSpeaking();
    } catch {}
    if (activeSpeechResolve) {
      const done = activeSpeechResolve;
      activeSpeechResolve = null;
      done({ paused: true });
    }
  } else if ("speechSynthesis" in window) {
    try {
      window.speechSynthesis.pause();
    } catch {}
  }
  prism.triggerSpeakingBurst(false);
  if (!state.listening) setPrismUIState(idlePrismState());
  emitSpeechChange();
  return true;
}

function resumeSpeaking() {
  if (!speakingSourceId || !speechPaused) return false;
  speechPaused = false;
  if (activeAudio) {
    try {
      activeAudio.play().catch(() => {});
    } catch {}
  } else if (!window.AceNative?.speak && "speechSynthesis" in window) {
    try {
      window.speechSynthesis.resume();
    } catch {}
  }
  prism.triggerSpeakingBurst(true);
  setPrismUIState("speaking");
  emitSpeechChange();
  releasePauseWaiters();
  return true;
}

function togglePauseSpeaking() {
  return speechPaused ? resumeSpeaking() : pauseSpeaking();
}

function idlePrismState() {
  return state.loops.some((l) => l.status === "running") ? "looping" : "idle";
}

function stopSpeaking() {
  speechEpoch++;
  const wasSpeaking =
    speakingSourceId !== null || activeAudio !== null || activeSpeechResolve !== null || activeQueue !== null;
  speakingSourceId = null;
  speechPaused = false;
  nativePausedPending = false;
  releasePauseWaiters();
  if (activeQueue) {
    const q = activeQueue;
    activeQueue = null;
    q.interrupted = true;
    q.items.length = 0;
    const resolvers = q.finishResolvers.splice(0);
    for (const r of resolvers) r({ interrupted: true, spokenCount: q.spokenCount });
  }
  if (activeAudio) {
    try {
      activeAudio.onended = null;
      activeAudio.onerror = null;
      activeAudio.pause();
      activeAudio.src = "";
    } catch {}
    activeAudio = null;
  }
  if (window.AceNative?.stopSpeaking) {
    try {
      window.AceNative.stopSpeaking();
    } catch {}
  }
  if ("speechSynthesis" in window) {
    try {
      window.speechSynthesis.cancel();
    } catch {}
  }
  if (activeSpeechResolve) {
    const done = activeSpeechResolve;
    activeSpeechResolve = null;
    done({ interrupted: true });
  }
  if (wasSpeaking) {
    prism.triggerSpeakingBurst(false);
    if (!state.listening) setPrismUIState(idlePrismState());
  }
  emitSpeechChange();
}

function splitSpeechChunks(text, maxLen = 220) {
  const clean = String(text || "").replace(/\s+/g, " ").trim();
  if (!clean) return [];
  if (clean.length <= maxLen) return [clean];
  const sentences = clean.split(/(?<=[.!?…])\s+/);
  const chunks = [];
  let buf = "";
  for (const s of sentences) {
    if (!s) continue;
    if (s.length > maxLen) {
      if (buf) {
        chunks.push(buf);
        buf = "";
      }
      const words = s.split(" ");
      for (const w of words) {
        if (buf.length + w.length + 1 > maxLen && buf) {
          chunks.push(buf);
          buf = w;
        } else {
          buf = buf ? buf + " " + w : w;
        }
      }
    } else if (buf.length + s.length + 1 > maxLen && buf) {
      chunks.push(buf);
      buf = s;
    } else {
      buf = buf ? buf + " " + s : s;
    }
  }
  if (buf) chunks.push(buf);
  return chunks;
}

async function fetchDaemonTts(text, conversational = false) {
  if (!state.voiceConfig?.tts_endpoint) return null;
  try {
    // Give the selected engine the first chance. Bound a conversational
    // wait only when native or local browser speech can take over.
    const fallback = conversational &&
      (window.AceNative?.speak || englishVoice(window.speechSynthesis?.getVoices?.() || []));
    const res = await request("/api/voice/speak", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      signal: fallback ? AbortSignal.timeout(900) : undefined,
      body: JSON.stringify({ text }),
    });
    if (!res.ok) return null;
    const data = await res.json();
    return data?.audio_wav_base64 || null;
  } catch {
    return null;
  }
}

// Web Speech has no gender property. Prefer a known local English female voice
// without choosing a network synthesizer for private chat content.
function englishVoice(voices) {
  const local = voices.filter((v) => v.localService && /^en([-_]|$)/i.test(v.lang));
  const female = local.filter((v) => /\b(female|emma|samantha|karen|moira|victoria|zira|hazel|susan|ava|allison|kate|stephanie)\b/i.test(v.name));
  const british = (v) => /^en[-_]GB$/i.test(v.lang);
  return female.find(british) || female[0] || local.find(british) || local[0];
}

async function playSingleChunk(spoken, wavBase64, token) {
  if (token !== speechEpoch) return { interrupted: true };
  if (speechPaused) {
    await waitWhilePaused(token);
    if (token !== speechEpoch) return { interrupted: true };
  }
  if (wavBase64) {
    try {
      const audio = new Audio(`data:audio/wav;base64,${wavBase64}`);
      activeAudio = audio;
      const result = await new Promise((resolve) => {
        activeSpeechResolve = resolve;
        audio.onended = () => resolve({ interrupted: false });
        audio.onerror = () => resolve({ interrupted: false, failed: true });
        if (!speechPaused) {
          audio.play().catch(() => resolve({ interrupted: false, failed: true }));
        }
      });
      if (activeAudio === audio) activeAudio = null;
      if (token !== speechEpoch || result.interrupted) return { interrupted: true };
      if (!result.failed) return { interrupted: false };
    } catch {}
  }

  // Native Android APK TextToSpeech bridge (supports pause/resume cleanly at chunk boundary)
  if (window.AceNative && window.AceNative.speak) {
    while (token === speechEpoch) {
      if (speechPaused) {
        await waitWhilePaused(token);
        if (token !== speechEpoch) return { interrupted: true };
      }
      nativePausedPending = false;
      const result = await new Promise((resolve) => {
        activeSpeechResolve = resolve;
        window.AceNative.speak(spoken);
      });
      if (token !== speechEpoch || result?.interrupted) return { interrupted: true };
      if (result?.paused || speechPaused) continue;
      return { interrupted: false };
    }
    return { interrupted: true };
  }

  // Browser speechSynthesis fallback (chunked so Chromium never silently drops long replies)
  if ("speechSynthesis" in window) {
    const chunks = splitSpeechChunks(spoken, 220);
    for (const chunk of chunks) {
      if (token !== speechEpoch) return { interrupted: true };
      if (speechPaused) {
        await waitWhilePaused(token);
        if (token !== speechEpoch) return { interrupted: true };
      }
      const result = await new Promise((resolve) => {
        let settled = false;
        let started = false;
        const done = (val) => {
          if (settled) return;
          settled = true;
          clearTimeout(guard);
          if (activeSpeechResolve === done) activeSpeechResolve = null;
          resolve(val);
        };
        activeSpeechResolve = done;
        const utter = new SpeechSynthesisUtterance(chunk);
        const voices = window.speechSynthesis.getVoices?.() || [];
        const voice = englishVoice(voices);
        if (voice) utter.voice = voice;
        utter.lang = voice?.lang || "en-GB";
        utter.rate = currentSpeechRate();
        utter.pitch = 0.98;
        utter.onstart = () => {
          started = true;
          clearTimeout(guard);
        };
        utter.onend = () => done({ interrupted: false });
        utter.onerror = () => done({ interrupted: false, failed: true });
        // Avoid hanging forever in headless/Linux Chromium when no speech engine is installed.
        const noVoices = voices.length === 0;
        const guard = setTimeout(
          () => {
            if (!started && !speechPaused) {
              try {
                window.speechSynthesis.cancel();
              } catch {}
              done({ interrupted: false, unavailable: noVoices });
            }
          },
          noVoices ? 900 : 4000,
        );
        try {
          window.speechSynthesis.speak(utter);
        } catch {
          done({ interrupted: false, failed: true });
        }
      });
      if (token !== speechEpoch || result?.interrupted) return { interrupted: true };
      if (result?.unavailable) {
        notice("No browser voice available. Set a local TTS server in Settings → Voice & Speech.");
        return { interrupted: false, unavailable: true };
      }
      if (result?.failed) return { interrupted: false };
    }
    return { interrupted: token !== speechEpoch };
  }

  await new Promise((r) => setTimeout(r, 450));
  return { interrupted: token !== speechEpoch };
}

/**
 * Pipelined streaming speech player: as sentences arrive from a live agent stream,
 * pre-synthesizes the next chunk via local TTS while the current chunk plays for zero-gap speech.
 */
function beginSpeechStream({ sourceId = "stream", allowDaemonTts = true, onChunkStart = null, conversational = false } = {}) {
  stopSpeaking();
  const token = ++speechEpoch;
  const q = {
    token,
    sourceId,
    allowDaemonTts,
    onChunkStart,
    items: [],
    prefetching: false,
    playing: false,
    ended: false,
    interrupted: false,
    spokenCount: 0,
    finishResolvers: [],
  };
  activeQueue = q;

  const maybeResolveDone = () => {
    if (q.playing || q.items.length > 0 || !q.ended) return;
    if (activeQueue === q) activeQueue = null;
    if (token === speechEpoch) {
      speakingSourceId = null;
      speechPaused = false;
      prism.triggerSpeakingBurst(false);
      if (!state.listening) setPrismUIState(idlePrismState());
      emitSpeechChange();
    }
    const resolvers = q.finishResolvers.splice(0);
    for (const r of resolvers) r({ interrupted: q.interrupted, spokenCount: q.spokenCount });
  };

  const kickPrefetch = () => {
    if (q.prefetching || q.interrupted || token !== speechEpoch) return;
    if (!q.allowDaemonTts || !state.voiceConfig?.tts_endpoint) return;
    const next = q.items.find((it) => !it.wavDone && !it.wavPromise);
    if (!next) return;
    q.prefetching = true;
    next.wavPromise = fetchDaemonTts(next.text, conversational).then((wav) => {
      next.wav = wav;
      next.wavDone = true;
      q.prefetching = false;
      kickPrefetch();
      return wav;
    });
  };

  const kickPlay = async () => {
    if (q.playing || q.interrupted || token !== speechEpoch) return;
    if (!q.items.length) {
      maybeResolveDone();
      return;
    }
    q.playing = true;
    if (speakingSourceId !== sourceId) {
      speakingSourceId = sourceId;
      emitSpeechChange();
      if (!speechPaused) {
        setPrismUIState("speaking");
        prism.triggerSpeakingBurst(true);
      }
    }
    while (q.items.length && !q.interrupted && token === speechEpoch) {
      if (speechPaused) {
        await waitWhilePaused(token);
        if (q.interrupted || token !== speechEpoch) break;
      }
      const item = q.items.shift();
      kickPrefetch();
      let wav = item.wav ?? null;
      if (!item.wavDone && item.wavPromise) {
        wav = await item.wavPromise;
      } else if (!item.wavDone && q.allowDaemonTts && state.voiceConfig?.tts_endpoint) {
        wav = await fetchDaemonTts(item.text, conversational);
        kickPrefetch();
      }
      if (q.interrupted || token !== speechEpoch) break;
      q.spokenCount++;
      try {
        q.onChunkStart?.(item.text);
      } catch {}
      const res = await playSingleChunk(item.text, wav, token);
      if (res?.interrupted || q.interrupted || token !== speechEpoch) {
        q.interrupted = true;
        break;
      }
      if (res?.unavailable) {
        q.items.length = 0;
        break;
      }
    }
    q.playing = false;
    maybeResolveDone();
  };

  return {
    push(text) {
      const clean = String(text || "").trim();
      if (!clean || q.interrupted || token !== speechEpoch) return false;
      const parts = clean.length > 360 ? splitSpeechChunks(clean, 300) : [clean];
      for (const part of parts) {
        q.items.push({ text: part, wav: null, wavDone: false, wavPromise: null });
      }
      kickPrefetch();
      kickPlay();
      return true;
    },
    end() {
      q.ended = true;
      if (!q.playing && q.items.length === 0) {
        maybeResolveDone();
        return Promise.resolve({ interrupted: q.interrupted, spokenCount: q.spokenCount });
      }
      return new Promise((resolve) => {
        q.finishResolvers.push(resolve);
        maybeResolveDone();
      });
    },
    isActive() {
      return !q.interrupted && token === speechEpoch;
    },
    spokenCount() {
      return q.spokenCount;
    },
    abort() {
      if (token === speechEpoch) stopSpeaking();
    },
  };
}

async function speakText(text, { sourceId = "tts", wavBase64 = null, allowDaemonTts = true, conversational = false } = {}) {
  const spoken = String(text || "").trim();
  stopSpeaking();
  if (!spoken) return { interrupted: false };

  // When a local TTS server is configured and text spans multiple sentences, pipeline sentence-by-sentence
  // so Read Aloud starts speaking the first sentence right away instead of waiting for full synthesis.
  if (!wavBase64 && allowDaemonTts && state.voiceConfig?.tts_endpoint && spoken.length > 260) {
    const stream = beginSpeechStream({ sourceId, allowDaemonTts: true, conversational });
    for (const chunk of splitSpeechChunks(spoken, 260)) stream.push(chunk);
    return stream.end();
  }

  const token = ++speechEpoch;
  speakingSourceId = sourceId;
  emitSpeechChange();
  setPrismUIState("speaking");
  prism.triggerSpeakingBurst(true);

  const finish = (interrupted) => {
    if (token === speechEpoch) {
      speakingSourceId = null;
      speechPaused = false;
      activeAudio = null;
      activeSpeechResolve = null;
      prism.triggerSpeakingBurst(false);
      if (!state.listening) setPrismUIState(idlePrismState());
      emitSpeechChange();
    }
    return { interrupted };
  };

  if (!wavBase64 && allowDaemonTts && state.voiceConfig?.tts_endpoint) {
    wavBase64 = await fetchDaemonTts(spoken, conversational);
    if (token !== speechEpoch) return { interrupted: true };
  }
  const res = await playSingleChunk(spoken, wavBase64, token);
  return finish(!!res?.interrupted || token !== speechEpoch);
}

function commitPhrase(session, text = session.partial) {
  // Silence can finish a phrase without ending dictation. Keep even those
  // phrases out of the composer and saved draft until the whole session ends.
  const phrase = text.trim();
  if (phrase) session.phrases.push(phrase);
  session.partial = "";
}

function voiceResult(session, transcript, final, errorCode = 0) {
  if (state.listening !== session) return;
  const { mode } = session;
  const text = transcript.trim();
  if (!final) {
    // Some recognizers end without a final callback. Keep a fallback only
    // until they return a result, including an explicit empty result.
    session.partial = text;
    return;
  }
  if (mode === "draft") {
    commitPhrase(session, text);
    // A recognizer may finish a phrase or time out on silence even in continuous mode.
    // Only renew dictation. Voice Mode and Prism need the first endpoint to act.
    const silence = errorCode === 6 || errorCode === 7; // SPEECH_TIMEOUT / NO_MATCH
    if (!session.stopping && !document.hidden && (!errorCode || silence)) {
      session.retry = setTimeout(() => startRecognition(session), text ? 100 : 250);
    } else {
      stopVoiceListening(!errorCode || silence);
      if (errorCode && !silence && session.stopping && session.hostStt) {
        notice("Could not transcribe the last phrase. Your draft has not been sent.");
      } else if (errorCode && !silence && !session.stopping) {
        notice(errorCode === 9 ? "Allow microphone access to dictate." : "Dictation stopped. Tap the mic to retry.");
      }
    }
    return;
  }
  stopVoiceListening();
  if (mode === "thread") {
    handleThreadVoiceResult(text, true, { errorCode });
    return;
  }
  if (text) sendVoiceCommand(text);
  else showTranscript("ace", "No speech detected. Tap the Prism to try again.");
}

function toggleVoiceListening(mode) {
  const session = state.listening;
  if (!session) return startVoiceListening(mode);
  if (session.mode === "draft") {
    // Stop capture now, but allow the recognizer to finalize the last segment.
    if (session.stopping) return;
    session.stopping = true;
    if (!session.recognition && !session.nativeId && !session.whisper) return stopVoiceListening(true);
    stopMicMeter(session);
    const mic = $("voiceToggleBtn");
    mic.classList.remove("active");
    mic.disabled = true;
    mic.setAttribute("aria-label", "Transcribing");
    setPrismUIState("transcribing");
    setDictationStatus("Transcribing…");
    const nativeWhisper = Boolean(
      session.nativeId && window.AceNative?.isWhisperAvailable?.() && currentSttMode() === "whisper",
    );
    // Leave time for local Whisper if the host times out loading the model.
    const hostWaitMs = session.hostCold === false ? 20000 : 30000;
    const waitMs = session.hostStt ? hostWaitMs : session.whisper || nativeWhisper ? 10000 : 1500;
    session.finishTimer = setTimeout(() => stopVoiceListening(true), waitMs);
    try {
      if (session.whisper) session.whisper.stop();
      else if (session.recognition) session.recognition.stop();
      else window.AceNative.stopListening();
      return;
    } catch {}
  }
  stopVoiceListening();
  if (session.mode === "thread") handleThreadVoiceResult("", true, { cancelled: true });
}

function shouldUseWebWhisper() {
  return !window.AceNative?.startListening && getSttEnginePreference() !== "system" && isWhisperWebSupported();
}

// A null response asks the caller to decode the same recording with Whisper.
// An explicit empty transcript means silence and must not trigger another engine.
async function decodeHostSpeech(session, audio) {
  if (session.hostFailed || state.listening !== session) return null;
  if (!(await session.hostReady) || session.background || state.listening !== session) return null;
  const controller = new AbortController();
  session.hostRequest = controller;
  // Allow 1.5 s beyond the host's cold (15 s) or warm (6 s) deadline.
  const timer = setTimeout(() => controller.abort(), session.hostCold ? 16500 : 7500);
  try {
    return await transcribeOnHost(audio, async (pcm16) => {
      if (state.listening !== session || currentSttMode() !== "parakeet") throw Error("Stopped");
      const result = await api("voice/transcribe", { pcm16 }, "POST", { signal: controller.signal });
      if (typeof result?.text !== "string") throw Error("Invalid transcript");
      if (result.text) session.hostCold = false;
      return result.text.trim();
    });
  } catch {
    session.hostFailed = true;
    if (state.listening === session) notice("Host recognition unavailable. Using Whisper on this device.");
    return null;
  } finally {
    clearTimeout(timer);
    session.hostRequest = null;
  }
}

async function startVoiceListening(mode) {
  if (state.listening) stopVoiceListening();

  // Barge-in: cancel any ongoing TTS speech immediately
  stopSpeaking();
  if (window.AceNative?.haptic) window.AceNative.haptic("tap");
  if (state.ws && state.ws.readyState === WebSocket.OPEN) {
    state.ws.send(JSON.stringify({ type: "voice_barge_in" }));
  }

  const session = {
    mode,
    hostStt: currentSttMode() === "parakeet",
    phrases: [],
    partial: "",
    micIndicators: [$("voiceToggleBtn")],
  };
  if (mode === "thread") session.micIndicators.push(document.querySelector("#voiceModeBar .voice-mode-dot"));
  state.listening = session;
  // Probe during capture so a missing model or an older host gets no audio.
  // Retry on each new recording, including after a reconnect or host update.
  if (session.hostStt) session.hostReady = checkHostStt(session);
  $("voiceToggleBtn").classList.add("active");
  if (mode !== "thread") $("voiceToggleBtn").setAttribute("aria-label", mode === "draft" ? "Finish dictation" : "Stop listening");
  setPrismUIState("listening");
  if (mode === "draft") setDictationStatus("Listening…");
  else if (mode === "conductor") showTranscript("ace", "Listening for an ACE command…");

  if (window.AceNative?.startListening) return startRecognition(session);

  const useWhisper = shouldUseWebWhisper();
  // Hands-free turns on Browser Web Speech should not wait for the optional meter.
  if (!useWhisper && mode === "thread" && !startRecognition(session)) return false;

  // Reuse one microphone stream for both the Prism spectrum and local Whisper STT.
  try {
    const audioConstraint = useWhisper
      ? { echoCancellation: true, noiseSuppression: true, autoGainControl: true }
      : true;
    const stream = await navigator.mediaDevices.getUserMedia({ audio: audioConstraint });
    if (state.listening !== session) {
      stream.getTracks().forEach((t) => t.stop());
      return false;
    }
    session.micStream = stream;
    const AudioCtx = window.AudioContext || window.webkitAudioContext;
    const ctx = new AudioCtx({ sampleRate: 16000 });
    session.audioCtx = ctx;
    const src = ctx.createMediaStreamSource(stream);
    const analyser = ctx.createAnalyser();
    analyser.fftSize = 256;
    src.connect(analyser);

    const freqData = new Uint8Array(analyser.frequencyBinCount);
    const pump = () => {
      if (state.listening !== session || session.stopping) return;
      analyser.getByteFrequencyData(freqData);
      const bands = new Array(16).fill(0);
      let rmsSum = 0;
      for (let i = 0; i < 16; i++) {
        const start = i * 4;
        let acc = 0;
        for (let j = 0; j < 4; j++) acc += freqData[start + j] || 0;
        const val = (acc / (4 * 255)) ** 0.78;
        bands[i] = val;
        rmsSum += val * val;
      }
      const rms = Math.sqrt(rmsSum / 16);
      prism.pushSpectrum(bands, rms);
      setMicLevel(session, rms);
      session.micRaf = requestAnimationFrame(pump);
    };
    pump();
  } catch (err) {
    if (useWhisper) {
      const denied = err?.name === "NotAllowedError" || err?.name === "PermissionDeniedError";
      if (denied || session.hostStt) {
        voiceResult(session, "", true, denied ? 9 : 5);
        return false;
      }
      session.whisperFallback = true;
    }
  }
  return (!useWhisper && mode === "thread") || startRecognition(session);
}

function startBrowserSpeechRecognition(session) {
  const draft = session.mode === "draft";
  const SpeechRec = window.SpeechRecognition || window.webkitSpeechRecognition;
  if (!SpeechRec) {
    voiceResult(session, "", true, 5);
    notice("Speech recognition is unavailable here. Use the ACE app or type a message.");
    return false;
  }
  const rec = new SpeechRec();
  session.recognition = rec;
  rec.lang = "en-US";
  rec.interimResults = true;
  rec.continuous = draft;
  let committed = 0;
  rec.onresult = (event) => {
    if (state.listening !== session || session.recognition !== rec) return;
    // Web Speech repeats earlier final results and revises interim ones in place.
    const parts = [];
    for (let i = committed; i < event.results.length; i++) {
      const result = event.results[i];
      const text = result[0].transcript.trim();
      if (draft && result.isFinal) {
        commitPhrase(session, text);
        committed = i + 1;
      } else if (text) parts.push(text);
    }
    const final = !draft && event.results[event.results.length - 1]?.isFinal;
    voiceResult(session, parts.join(" "), final);
  };
  rec.onerror = (ev) => {
    if (session.recognition !== rec) return;
    if (draft && ev.error === "no-speech") return; // onend renews the recognizer
    const denied = ev.error === "not-allowed" || ev.error === "service-not-allowed";
    voiceResult(session, "", true, denied ? 9 : 5);
  };
  rec.onend = () => {
    if (session.recognition !== rec) return;
    session.recognition = null;
    voiceResult(session, session.partial, true);
  };
  rec.start();
  return true;
}

function startRecognition(session) {
  if (state.listening !== session || session.stopping) return false;
  const draft = session.mode === "draft";
  if (draft && document.hidden) {
    stopVoiceListening();
    return false;
  }
  try {
    if (window.AceNative?.startListening) {
      session.nativeId = ++nextRecognitionId;
      session.nativeError = 0;
      if (session.hostStt) window.AceNative.startHostListeningSession(session.nativeId, draft);
      else if (window.AceNative.startListeningSession) window.AceNative.startListeningSession(session.nativeId, draft);
      else window.AceNative.startListening(); // Older companion apps
      return true;
    }
    if (shouldUseWebWhisper() && !session.whisperFallback && session.micStream && session.audioCtx) {
      session.whisper = startWhisperCapture({
        mode: session.mode,
        stream: session.micStream,
        audioCtx: session.audioCtx,
        hostDecode: session.hostStt ? (audio) => decodeHostSpeech(session, audio) : null,
        onStatus: (label) => {
          if (state.listening !== session || session.stopping) return;
          if (session.mode === "thread") handleThreadVoiceResult(label, false);
          else if (session.mode === "conductor") showTranscript("ace", label || "Listening for an ACE command…");
        },
        onSegment: (text) => {
          if (state.listening !== session || !text) return;
          if (session.mode === "draft") commitPhrase(session, text);
        },
        onResult: (text, errorCode) => {
          if (state.listening !== session) return;
          session.whisper = null;
          voiceResult(session, text || "", true, errorCode || 0);
        },
        onFallback: () => {
          if (state.listening !== session) return;
          session.whisper = null;
          session.whisperFallback = true;
          if (!startBrowserSpeechRecognition(session)) {
            notice("Bundled Whisper STT is unavailable here.");
          }
        },
      });
      return true;
    }
    return startBrowserSpeechRecognition(session);
  } catch {
    voiceResult(session, "", true, 5);
    return false;
  }
}

function setMicLevel(session, rms) {
  // Leave a quiet floor for room noise and use the full halo for loud speech.
  const level = Math.round(Math.max(0, Math.min(1, (rms - 0.15) / 0.75)) * 100) / 100;
  // Some native recognizers stop reporting levels without sending a final zero.
  clearTimeout(session.micIdleTimer);
  if (session.nativeId && level) {
    session.micIdleTimer = setTimeout(() => setMicLevel(session, 0), 250);
  }
  if (level === session.micLevel) return;
  session.micLevel = level;
  for (const indicator of session.micIndicators) {
    if (level) indicator.style.setProperty("--mic-level", level);
    else indicator.style.removeProperty("--mic-level");
  }
}

function stopMicMeter(session) {
  setMicLevel(session, 0);
  cancelAnimationFrame(session.micRaf);
  session.micStream?.getTracks().forEach((track) => track.stop());
  session.micStream = null;
  session.audioCtx?.close().catch(() => {});
  session.audioCtx = null;
}

function stopVoiceListening(finalized = false) {
  const session = state.listening;
  if (!session) return;
  state.listening = null;
  session.hostRequest?.abort();
  clearTimeout(session.retry);
  clearTimeout(session.finishTimer);
  stopMicMeter(session);
  try {
    if (session.whisper) {
      session.whisper.cancel();
      session.whisper = null;
    }
    if (session.nativeId) {
      if (window.AceNative.cancelListening) window.AceNative.cancelListening();
      else window.AceNative.stopListening();
    }
    session.recognition?.abort();
  } catch {}
  $("voiceToggleBtn").classList.remove("active");
  if (session.mode !== "thread") $("voiceToggleBtn").setAttribute("aria-label", "Dictate message");
  if (session.mode === "draft") {
    $("voiceToggleBtn").disabled = false;
    commitPhrase(session);
    finishDictation(session.phrases.join(" "), { focus: session.stopping && !session.sendReady && !session.background });
    session.sendReady?.(finalized && !document.hidden);
  } else if (session.mode === "conductor") hideTranscript();
  if (!speakingSourceId) setPrismUIState(idlePrismState());
}

function stopBackgroundDictation() {
  const session = state.listening;
  if (session?.mode !== "draft") return;
  // These engines have no running preview. Stop the mic now, then save
  // the last phrase without refocusing the draft or sending it.
  if ((session.whisper || (session.hostStt && session.nativeId)) && !session.sendReady) {
    session.background = true;
    toggleVoiceListening("draft");
  } else stopVoiceListening();
}
$("draft").addEventListener("input", () => {
  // A manual edit takes precedence over any outstanding speech correction.
  // Updating the textarea through setRangeText does not fire an input event.
  const session = state.listening;
  if (session?.mode !== "draft" || (!session.partial && !session.phrases.length)) return;
  session.partial = "";
  stopVoiceListening();
});
document.addEventListener("visibilitychange", () => {
  if (document.hidden) stopBackgroundDictation();
});
window.addEventListener("pagehide", stopBackgroundDictation);

async function sendVoiceCommand(transcript) {
  if (!transcript) return;
  showTranscript("user", transcript);
  setPrismUIState("thinking");

  try {
    const res = await request("/api/voice/command", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ transcript }),
    });
    const data = await res.json();
    showTranscript("ace", data.spoken_reply);
    await speakText(data.spoken_reply, {
      sourceId: "conductor",
      wavBase64: data.audio_wav_base64 || null,
      allowDaemonTts: false,
    });
    refreshAll();
  } catch (err) {
    setPrismUIState("error");
    showTranscript("ace", `Daemon error: ${err.message}`);
  }
}

setVoiceBridge({
  createThinkingTone,
  speakText,
  beginSpeechStream,
  stopSpeaking,
  pauseSpeaking,
  resumeSpeaking,
  togglePauseSpeaking,
  getSpeakingId: () => speakingSourceId,
  isSpeechPaused: () => speechPaused,
  onSpeechChange: (cb) => {
    speechListeners.add(cb);
    return () => speechListeners.delete(cb);
  },
  startThreadListen: () => startVoiceListening("thread"),
  finishDraft: () => new Promise((resolve) => {
    const session = state.listening;
    if (session?.mode !== "draft" || session.sendReady) return resolve(false);
    session.sendReady = resolve;
    toggleVoiceListening("draft");
  }),
  stopListening: stopVoiceListening,
  isListening: () => Boolean(state.listening),
  canListen: () =>
    Boolean(
      window.AceNative?.startListening ||
        shouldUseWebWhisper() ||
        window.SpeechRecognition ||
        window.webkitSpeechRecognition,
    ),
});

initLoopConfigs(refreshAll);
async function controlLoop(id, action) {
  try {
    await api(`loops/${id}/${action}`, undefined, "POST");
    await refreshAll();
  } catch (e) {
    notice(e.message);
  }
}
setLoopBridge({
  setLoopProviders,
  getLoop: (id) => state.loops.find((l) => l.id === id) || null,
  upsertLoop: (lp) => {
    if (!lp?.id) return;
    upsertById(state.loops, lp);
    renderLoops();
    syncContextLoops(state.loops);
  },
  controlLoop,
  openLoopsPanel: () => openPanel("loops"),
});

$("prismStage").addEventListener("pointerdown", (e) => {
  const rect = e.currentTarget.getBoundingClientRect();
  const normX = rect.width ? (e.clientX - rect.left) / rect.width : 0.5;
  prism.triggerTap?.(normX);
});
$("prismStage").onclick = () => {
  if (handleVoicePrismTap()) return;
  toggleVoiceListening("conductor");
};
$("voiceToggleBtn").onclick = () => {
  if (handleVoiceMicTap()) return;
  toggleVoiceListening("draft");
};
$("closeTranscript").onclick = hideTranscript;

document.querySelectorAll(".chip[data-say]").forEach((chip) => {
  chip.addEventListener("click", () => {
    prism.triggerTap?.(0.5);
    sendVoiceCommand(chip.dataset.say);
  });
});

// --- Data Fetching & Rendering ---
async function refreshAll() {
  const [loops, memory, voiceCfg, uploadStats] = await Promise.all([
    request("/api/loops")
      .then((r) => r.json())
      .catch(() => []),
    request("/api/memory")
      .then((r) => r.json())
      .catch(() => []),
    request("/api/voice/config")
      .then((r) => r.json())
      .catch(() => null),
    request("/api/uploads/stats")
      .then((r) => r.json())
      .catch(() => null),
  ]);
  state.loops = loops;
  state.memory = memory;
  if (voiceCfg) {
    state.voiceConfig = voiceCfg;
    syncVoiceForm();
  }
  if (uploadStats) renderUploadStats(uploadStats);
  renderLoops();
  syncContextLoops(state.loops);
  renderMemory();
  refreshTerminals();
  updateLoopIndicators(loops.filter((l) => l.status === "running").length);
}

const STAGES = ["plan", "execute", "verify", "adversarial_review", "context_handoff", "distill_memory"];
let memoryInitialized = false;

function renderLoops() {
  const live = (lp) => ["running", "paused", "waiting_approval"].includes(lp.status);
  const active = state.loops.filter(live);
  const past = state.loops.filter((lp) => !live(lp));
  $("loopActive").hidden = !active.length;
  $("loopHistory").hidden = !past.length;
  $("loopHistoryCount").textContent = String(past.length);
  $("loopsList").innerHTML = active.map(runCard).join("");
  $("loopPast").innerHTML = past.map(runCard).join("");
  for (const select of $("view-loops").querySelectorAll("[data-loop-timeout]")) {
    const run = state.loops.find((lp) => lp.id === select.dataset.loopTimeout);
    setLoopTimeout(select, run.config.iteration_timeout_minutes);
    select.onchange = async () => {
      const minutes = Number(select.value) || null;
      const card = select.closest(".glass-card");
      card.inert = true;
      try {
        if (!canSetLoopTimeout(minutes)) throw Error("Update the ACE host to change this time limit.");
        const saved = await api(`loops/${run.id}/iteration-timeout`, { iteration_timeout_minutes: minutes }, "PUT");
        if (saved?.id !== run.id || (saved.config.iteration_timeout_minutes ?? null) !== minutes) {
          throw Error("The host did not confirm this time limit.");
        }
        // A newer loop event may already have arrived from another device.
        if (state.loops.includes(run)) {
          upsertById(state.loops, saved);
          syncContextLoops(state.loops);
        }
        notice("Time limit saved.");
      } catch (e) {
        notice(e.message);
      } finally {
        renderLoops();
      }
    };
  }
}

function runCard(lp) {
  const idx = Math.max(0, STAGES.indexOf(lp.stage));
  const canEditLimit = ["paused", "tripped_breaker"].includes(lp.status) && lp.config.provider !== "conductor";
  const bars = STAGES.map(
    (s, i) =>
      `<div class="stage-seg ${i < idx ? "done" : i === idx ? "active" : ""}" title="${s}"></div>`,
  ).join("");
  return `
  <div class="glass-card">
    <div class="card-head">
      <div>
        <h3 class="card-title">${escapeHtml(lp.config.name)} ${lp.config.infinite ? "∞" : ""}</h3>
        <div class="card-sub line-clamp-2">${escapeHtml(lp.config.goal)}</div>
      </div>
      <span class="badge ${lp.status}">${lp.status.replace("_", " ")}</span>
    </div>
    <div class="stage-bar">${bars}</div>
    <div class="card-sub">
      Iter <strong>#${lp.iteration}</strong> · Stage <strong>${lp.stage.replace("_", " ")}</strong> ·
      Method <strong>${lp.config.methodology.replace(/_/g, " ")}</strong> ·
      Provider <strong>${escapeHtml(display(lp.config))}</strong>
      ${!canEditLimit && lp.config.provider !== "conductor" && lp.config.iteration_timeout_minutes
        ? `· Agent limit <strong>${Number(lp.config.iteration_timeout_minutes)} min</strong>` : ""}
    </div>
    ${lp.status === "running" ? `<div class="card-sub" data-loop-memory="${lp.id}" hidden></div>` : ""}
    ${lp.last_summary ? `<div class="card-sub" style="margin-top:6px;color:var(--ink-primary)">${escapeHtml(lp.last_summary)}</div>` : ""}
    ${canEditLimit ? `<div class="field">
      <label for="runTimeout-${lp.id}">Agent time per iteration</label>
      <select id="runTimeout-${lp.id}" data-loop-timeout="${lp.id}"></select>
    </div>` : ""}
    <div class="btn-row" data-run="${lp.id}">
      ${lp.status === "running" ? '<button type="button" class="btn" data-action="pause">Pause</button>' : ""}
      ${["paused", "waiting_approval", "tripped_breaker"].includes(lp.status)
        ? '<button type="button" class="btn primary" data-action="resume">Resume</button>' : ""}
      ${["running", "paused", "waiting_approval"].includes(lp.status)
        ? '<button type="button" class="btn danger" data-action="stop">Stop</button>' : ""}
      <button type="button" class="btn" data-action="copy">Save as configuration</button>
    </div>
  </div>`;
}

$("view-loops").addEventListener("click", (event) => {
  const btn = event.target.closest("[data-action]");
  if (!btn) return;
  const lp = state.loops.find((l) => l.id === btn.closest("[data-run]")?.dataset.run);
  if (!lp) return;
  if (btn.dataset.action === "copy") copyLoopRun(lp.config);
  else controlLoop(lp.id, btn.dataset.action);
});

function renderMemory() {
  const host = $("memoryList");
  if (!memoryInitialized) {
    memoryInitialized = true;
    $("memoryDisclosure").open = state.memory.length === 0;
  }
  if (!state.memory.length) {
    host.innerHTML = `<div class="glass-card empty-card"><p class="card-sub">Compounding repo memory is empty. Loops automatically distill verified patterns and pitfalls here, or say <strong>"Remember that ..."</strong>.</p></div>`;
    return;
  }
  host.innerHTML = state.memory
    .map(
      (m) => `
    <div class="glass-card mem-card" data-cat="${escapeHtml(m.category)}">
      <div class="mem-kicker">${escapeHtml(m.category.replace(/_/g, " "))}</div>
      <h3 class="card-title">${escapeHtml(m.title)}</h3>
      <div class="card-sub" style="color:var(--ink-secondary);margin-top:6px">${escapeHtml(m.lesson)}</div>
    </div>
  `,
    )
    .join("");
}

$("memoryForm").addEventListener("submit", async (e) => {
  e.preventDefault();
  const title = $("memTitle").value.trim();
  const lesson = $("memLesson").value.trim();
  if (!title || !lesson) return;
  await request("/api/memory", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      workspace_path: null,
      category: $("memCategory").value,
      title,
      lesson,
    }),
  });
  $("memTitle").value = "";
  $("memLesson").value = "";
  $("memoryDisclosure").open = false;
  refreshAll();
});

function renderHardware() {
  const hw = state.hardware;
  if (!hw) return;
  if ($("hardwareMeta")) $("hardwareMeta").textContent = hw.selected_backend.toUpperCase();
  const gpus = hw.gpus.length
    ? hw.gpus
        .map(
          (g) =>
            `${escapeHtml(g.name)} [${g.backend.toUpperCase()}${g.vram_mb ? ` · ${g.vram_mb} MB` : ""}]`,
        )
        .join("<br>")
    : "CPU SIMD only";
  $("hardwareDetails").innerHTML = `
    <dl class="kv-list">
      <dt>Platform</dt><dd>${escapeHtml(hw.os)} / ${escapeHtml(hw.arch)} (${hw.cpu_cores} cores)</dd>
      <dt>Backends</dt><dd>${hw.available_backends.map((b) => `<span class="badge ${b === hw.selected_backend ? "ok" : ""}" style="margin-right:4px">${b.toUpperCase()}</span>`).join("")}</dd>
      <dt>Memory Tier</dt><dd><strong>${hw.memory_tier.toUpperCase()}</strong> (${hw.available_ram_mb} / ${hw.total_ram_mb} MB RAM)</dd>
      <dt>GPUs</dt><dd>${gpus}</dd>
      <dt>TTS Stack</dt><dd>${escapeHtml(hw.recommended_tts)}</dd>
      <dt>STT Stack</dt><dd id="sttStack">${escapeHtml(activeSttDescription(hw))}</dd>
      <dt>Idle Evict</dt><dd>${hw.idle_evict_secs}s automatic RAM/VRAM release</dd>
    </dl>
  `;
  syncVoiceForm();
}

function fmtBytes(n) {
  const v = Number(n) || 0;
  if (v < 1024) return `${v} B`;
  if (v < 1024 * 1024) return `${(v / 1024).toFixed(1)} KB`;
  return `${(v / (1024 * 1024)).toFixed(1)} MB`;
}

function renderUploadStats(stats, statusLine = "") {
  if (!stats) return;
  const count = Number(stats.remaining_files) || 0;
  const parts = Number(stats.remaining_parts) || 0;
  const bytes = Number(stats.remaining_bytes) || 0;
  if ($("uploadsMeta")) {
    $("uploadsMeta").textContent = `${count} file${count === 1 ? "" : "s"} · ${fmtBytes(bytes)}`;
  }
  if ($("uploadsSummary")) {
    const days = Number(stats.max_age_days) || 7;
    const cap = Number(stats.max_total_mb) || 500;
    const base = `Stored in ACE_HOME/uploads (${count} file${count === 1 ? "" : "s"}${parts ? `, ${parts} in-progress` : ""}, ${fmtBytes(bytes)}). Auto-prunes partials after 1h, files older than ${days}d, and caps storage at ${cap} MB.`;
    $("uploadsSummary").textContent = statusLine ? `${statusLine} ${base}` : base;
  }
}

async function runUploadCleanup(all) {
  const btn = $(all ? "clearAllUploadsBtn" : "cleanExpiredUploadsBtn");
  if (btn) btn.disabled = true;
  try {
    const res = await request("/api/uploads/cleanup", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ all }),
    });
    const stats = await res.json();
    const removed = (stats.removed_files || 0) + (stats.removed_parts || 0);
    const msg = removed
      ? `Removed ${removed} item${removed === 1 ? "" : "s"} (${fmtBytes(stats.freed_bytes)} freed).`
      : "No expired uploads found.";
    renderUploadStats(stats, msg);
    notice(msg);
  } catch (e) {
    notice(e.message || "Upload cleanup failed");
  } finally {
    if (btn) btn.disabled = false;
  }
}

$("cleanExpiredUploadsBtn")?.addEventListener("click", () => runUploadCleanup(false));
$("clearAllUploadsBtn")?.addEventListener("click", () => runUploadCleanup(true));
$("uiScaleSlider")?.addEventListener("input", (e) => {
  applyUiScale(e.target.value, true);
});
document.querySelectorAll("#uiScalePresets .assumed-preset").forEach((btn) => {
  btn.addEventListener("click", () => applyUiScale(btn.dataset.scale, true));
});
$("uiScaleResetBtn")?.addEventListener("click", () => {
  localStorage.removeItem("ace.uiScale");
  applyUiScale(DEFAULT_UI_SCALE_PCT, false);
  notice(`Interface scale reset to ${DEFAULT_UI_SCALE_PCT}%.`);
});
applyUiScale(readUiScalePct(), false);
$("uploadsDisclosure")?.addEventListener("toggle", () => {
  if ($("uploadsDisclosure").open) {
    request("/api/uploads/stats")
      .then((r) => r.json())
      .then((stats) => renderUploadStats(stats))
      .catch(() => {});
  }
});

function currentSpeechRate() {
  const raw = Number(state.voiceConfig?.tts_speed);
  return Number.isFinite(raw) && raw >= 0.5 && raw <= 2.0 ? raw : 1.04;
}

function formatSpeed(rate) {
  const r = Math.round(rate * 100) / 100;
  return (Math.abs(r - 1.04) < 0.02 ? "1.0" : r.toFixed(r % 1 === 0 ? 1 : 2).replace(/0$/, "")) + "×";
}

const defaultSpeaker = "bf_emma";
const speakerName = (id) => id === defaultSpeaker ? "Emma" : id;

function supportsHostStt() {
  const native = window.AceNative;
  if (!native?.startListening) return isWhisperWebSupported();
  return Boolean(native.startHostListeningSession && native.completeHostTranscription && native.isWhisperAvailable?.());
}

function currentSttMode() {
  const pref = getSttEnginePreference();
  if (pref === "parakeet" && supportsHostStt()) return pref;
  if (window.AceNative?.getSttEngine) {
    try {
      return window.AceNative.getSttEngine() === "system" ? "system" : "whisper";
    } catch {}
  }
  return pref === "parakeet" ? "whisper" : pref;
}

function activeSttDescription(hw) {
  const mode = currentSttMode();
  if (mode === "parakeet" && hostSttAvailable !== false) return "Parakeet TDT 0.6B v2 (ACE host, English)";
  if (window.AceNative?.startListening) {
    const hasNativeWhisper = Boolean(window.AceNative.isWhisperAvailable?.());
    if (mode !== "system" && hasNativeWhisper) {
      return "whisper.cpp tiny.en-q5_1 (on-device Android JNI)";
    }
    return "Android system SpeechRecognizer";
  }
  if (mode !== "system" && isWhisperWebSupported()) {
    return "whisper.cpp tiny.en-q5_1 (on-device Web WASM)";
  }
  if (window.SpeechRecognition || window.webkitSpeechRecognition) {
    return "Browser Web Speech API";
  }
  return hw?.recommended_stt || "Unavailable";
}

let hostSttAvailable = null;
async function checkHostStt(session) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 3000);
  try {
    const info = await api("voice/transcribe", undefined, "GET", { signal: controller.signal });
    if (session) session.hostCold = info?.cold_start === true;
    hostSttAvailable = info?.available === true;
  } catch {
    hostSttAvailable = false;
  } finally {
    clearTimeout(timer);
  }
  syncSttUi();
  return hostSttAvailable;
}
$("voiceDisclosure")?.addEventListener("toggle", (event) => {
  if (event.target.open && supportsHostStt()) checkHostStt();
});

function syncSttUi() {
  const sel = $("sttEngineInput");
  const statusEl = $("sttStatusText");
  const preloadBtn = $("preloadWhisperBtn");
  const mode = currentSttMode();
  if ($("sttStack")) $("sttStack").textContent = activeSttDescription(state.hardware);
  const hostOption = sel?.querySelector('[value="parakeet"]');
  if (hostOption) {
    hostOption.hidden = !supportsHostStt();
    hostOption.disabled = hostOption.hidden;
  }
  if (sel && sel.value !== mode) {
    sel.value = mode;
  }
  const isNative = Boolean(window.AceNative?.startListening);
  if (preloadBtn) {
    preloadBtn.hidden = isNative || mode === "system" || !isWhisperWebSupported();
    if (mode === "parakeet") {
      const { state, cached } = getWhisperStatus();
      preloadBtn.hidden ||= cached;
      preloadBtn.disabled = state === "loading";
      preloadBtn.textContent = preloadBtn.disabled ? "Loading Whisper…" : "Save Whisper for offline use";
    }
  }
  if (!statusEl) return;
  if (mode === "parakeet") {
    statusEl.textContent = hostSttAvailable === false
      ? "Using Whisper on this device. ACE will try Parakeet again on your next recording."
      : "English dictation and Voice Mode send audio to this ACE host. Audio is processed in memory. Whisper runs on this device if the host is unavailable.";
    return;
  }
  if (isNative) {
    const avail = Boolean(window.AceNative.isWhisperAvailable?.());
    if (mode === "whisper" && avail) {
      statusEl.textContent = "Using bundled native whisper.cpp (tiny.en-q5_1) on Android — works offline with no Google Speech dependency.";
    } else if (mode === "whisper") {
      statusEl.textContent = "Bundled Whisper JNI is unavailable on this APK; using Android system speech.";
    } else {
      statusEl.textContent = "Using Android system SpeechRecognizer.";
    }
    return;
  }
  if (mode === "system") {
    statusEl.textContent =
      window.SpeechRecognition || window.webkitSpeechRecognition
        ? "Using browser Web Speech API."
        : "Browser Web Speech API is unavailable in this browser. Switch to Whisper Tiny for offline STT.";
    return;
  }
  if (!isWhisperWebSupported()) {
    statusEl.textContent = "WebAssembly microphone capture is unavailable in this context.";
    return;
  }
  const st = getWhisperStatus();
  if (st.state === "loading") {
    const pct = Math.round((st.progress || 0) * 100);
    statusEl.textContent = pct > 0 && pct < 100
      ? `Loading bundled whisper.cpp tiny.en-q5_1 (${pct}%)…`
      : "Initializing bundled whisper.cpp tiny.en-q5_1…";
    if (preloadBtn) {
      preloadBtn.disabled = true;
      preloadBtn.textContent = pct > 0 && pct < 100 ? `Loading ${pct}%…` : "Loading…";
    }
  } else if (st.state === "ready") {
    statusEl.textContent = `Bundled whisper.cpp${st.version ? ` v${st.version}` : ""} (tiny.en-q5_1) ready in Web Worker${st.cached ? " · cached offline" : ""}.`;
    if (preloadBtn) {
      preloadBtn.disabled = false;
      preloadBtn.textContent = "Whisper ready";
    }
  } else if (st.state === "unavailable") {
    statusEl.textContent = "Bundled Whisper model was not included on this host; falling back to browser speech.";
    if (preloadBtn) {
      preloadBtn.disabled = false;
      preloadBtn.textContent = "Preload Whisper";
    }
  } else if (st.state === "error") {
    statusEl.textContent = `Whisper error: ${st.error || "failed to load"}.`;
    if (preloadBtn) {
      preloadBtn.disabled = false;
      preloadBtn.textContent = "Retry Whisper";
    }
  } else {
    statusEl.textContent = st.cached
      ? "Bundled whisper.cpp (tiny.en-q5_1, 31 MB) is cached locally for offline WASM transcription."
      : "Bundled whisper.cpp (tiny.en-q5_1, 31 MB) loads on first mic tap and caches locally.";
    if (preloadBtn) {
      preloadBtn.disabled = false;
      preloadBtn.textContent = st.cached ? "Warm up Whisper" : "Preload Whisper";
    }
  }
}

onWhisperStatusChange(syncSttUi);
isWhisperModelCached().then(syncSttUi).catch(() => {});

$("sttEngineInput")?.addEventListener("change", (e) => {
  const next = e.target.value;
  try {
    setSttEnginePreference(next);
    if (next !== "parakeet") window.AceNative?.setSttEngine?.(next);
  } catch {
    syncSttUi();
    notice("Could not save the speech recognition setting.");
    return;
  }
  if (state.listening) stopVoiceListening();
  syncSttUi();
  notice(next === "parakeet" ? "Parakeet will transcribe audio on this ACE host."
    : next === "whisper" ? "Speech-to-text switched to bundled Whisper Tiny." : "Speech-to-text switched to device/browser speech.");
});

$("preloadWhisperBtn")?.addEventListener("click", async () => {
  try {
    await preloadWhisper();
    notice("Whisper Tiny is loaded and cached for offline use.");
  } catch (err) {
    notice(err?.message || "Failed to load Whisper model.");
  } finally {
    syncSttUi();
  }
});

function syncVoiceForm() {
  syncSttUi();
  if (!state.voiceConfig) return;
  const endpointEl = $("ttsEndpointInput");
  const voiceEl = $("ttsVoiceInput");
  const speedEl = $("ttsSpeedInput");
  const rate = currentSpeechRate();
  const voice = state.voiceConfig.tts_voice || defaultSpeaker;
  const name = state.voiceConfig.tts_endpoint ? speakerName(voice) : "On-device";
  if (endpointEl && document.activeElement !== endpointEl) {
    endpointEl.value = state.voiceConfig.tts_endpoint || "";
  }
  if (voiceEl && document.activeElement !== voiceEl) {
    voiceEl.value = voice;
  }
  if (speedEl && document.activeElement !== speedEl) {
    const opts = Array.from(speedEl.options).map((o) => Number(o.value));
    const nearest = opts.reduce((a, b) => (Math.abs(b - rate) < Math.abs(a - rate) ? b : a), 1.04);
    speedEl.value = String(nearest);
  }
  if ($("voiceMeta")) {
    $("voiceMeta").textContent = `${name} · ${formatSpeed(rate)}`;
  }
  if ($("voiceModeTuneLabel")) {
    const shortVoice = name.length > 10 ? name.slice(0, 9) + "…" : name;
    $("voiceModeTuneLabel").textContent = `${shortVoice} · ${formatSpeed(rate)}`;
  }
  if ($("voiceQuickSpeaker")) {
    const sel = $("voiceQuickSpeaker");
    sel.disabled = !state.voiceConfig.tts_endpoint;
    if (sel.disabled) {
      sel.replaceChildren(new Option("On-device", ""));
    } else if (!Array.from(sel.options).some((o) => o.value === voice)) {
      sel.add(new Option(speakerName(voice), voice));
    }
    sel.value = sel.disabled ? "" : voice;
  }
  document.querySelectorAll("#voiceQuickSpeeds .vq-speed").forEach((b) => {
    const v = Number(b.dataset.speed);
    const active = Math.abs(v - rate) < 0.05 || (v === 1 && Math.abs(rate - 1.04) < 0.05);
    b.classList.toggle("is-selected", active);
    b.setAttribute("aria-pressed", String(active));
  });
  if (window.AceNative?.setSpeechRate) {
    try {
      window.AceNative.setSpeechRate(rate);
    } catch {}
  }
}

async function loadQuickVoices() {
  const sel = $("voiceQuickSpeaker");
  if (!sel || sel.disabled) return;
  try {
    const data = await request("/api/voice/voices").then((r) => r.json());
    const voices = Array.isArray(data.voices) ? data.voices : [];
    const active = data.active || state.voiceConfig?.tts_voice || defaultSpeaker;
    const list = voices.length ? voices : [active];
    if (!list.includes(active)) list.unshift(active);
    sel.replaceChildren(...list.map((v) => new Option(speakerName(v), v)));
    sel.value = active;
  } catch {}
}

function closeVoiceQuickPopover() {
  const pop = $("voiceQuickPopover");
  const btn = $("voiceModeTune");
  if (!pop || !btn) return;
  pop.hidden = true;
  btn.setAttribute("aria-expanded", "false");
}

async function saveVoiceConfig(patch) {
  const base = state.voiceConfig || {
    stt_engine: "",
    tts_engine: "kokoro",
    tts_voice: defaultSpeaker,
    tts_endpoint: null,
    tts_speed: 1.04,
    backend: "cpu",
    vad_sensitivity: 0.72,
    barge_in_enabled: true,
    idle_evict_secs: 180,
    hands_free_mode: true,
  };
  const next = { ...base, ...patch };
  const updated = await request("/api/voice/config", {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(next),
  }).then((r) => r.json());
  state.voiceConfig = updated;
  if ($("ttsEndpointInput")) $("ttsEndpointInput").value = updated.tts_endpoint || "";
  if ($("ttsVoiceInput")) $("ttsVoiceInput").value = updated.tts_voice || defaultSpeaker;
  syncVoiceForm();
  return updated;
}

$("voiceModeTune")?.addEventListener("click", async (e) => {
  e.stopPropagation();
  const pop = $("voiceQuickPopover");
  const btn = $("voiceModeTune");
  if (!pop || !btn) return;
  const openNext = pop.hidden;
  pop.hidden = !openNext;
  btn.setAttribute("aria-expanded", String(openNext));
  if (openNext) await loadQuickVoices();
});

document.addEventListener("click", (e) => {
  const pop = $("voiceQuickPopover");
  if (pop && !pop.hidden && !e.target.closest(".voice-tune-wrap")) closeVoiceQuickPopover();
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") closeVoiceQuickPopover();
});

$("voiceQuickSpeaker")?.addEventListener("change", async (e) => {
  const voice = e.target.value;
  if (!voice) return;
  await saveVoiceConfig({ tts_voice: voice });
});

document.querySelectorAll("#voiceQuickSpeeds .vq-speed").forEach((btn) => {
  btn.addEventListener("click", async () => {
    const speed = Number(btn.dataset.speed);
    if (!Number.isFinite(speed)) return;
    await saveVoiceConfig({ tts_speed: speed });
  });
});

async function loadPairAndHardware() {
  devices();
  const [hw] = await Promise.all([
    request("/api/hardware")
      .then((r) => r.json())
      .catch(() => null),
  ]);
  if (hw) {
    state.hardware = hw;
    renderHardware();
  }
}

$("voiceConfigForm").addEventListener("submit", async (e) => {
  e.preventDefault();
  await saveVoiceConfig({
    tts_endpoint: $("ttsEndpointInput").value.trim() || null,
    tts_voice: $("ttsVoiceInput").value.trim(),
    tts_speed: Number($("ttsSpeedInput")?.value) || 1.04,
  });
  showTranscript("ace", "Saved voice synthesis endpoint, speaker, and speed.");
});

$("detectTtsBtn")?.addEventListener("click", async () => {
  const btn = $("detectTtsBtn");
  const list = $("detectedTtsList");
  btn.disabled = true;
  btn.textContent = "Scanning…";
  try {
    const data = await request("/api/voice/discover", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ apply: false }),
    }).then((r) => r.json());
    if (data.config) {
      state.voiceConfig = data.config;
      syncVoiceForm();
    }
    const items = Array.isArray(data.detected) ? data.detected : [];
    list.hidden = false;
    list.replaceChildren();
    if (!items.length) {
      const empty = document.createElement("p");
      empty.className = "card-sub";
      empty.textContent =
        "No local speech server detected. ACE can use device speech or a local Kokoro server on port 8880 for Emma.";
      list.append(empty);
      return;
    }
    for (const item of items) {
      const chip = document.createElement("button");
      chip.type = "button";
      chip.className = "detected-tts-chip";
      const active = state.voiceConfig?.tts_endpoint === item.endpoint;
      if (active) chip.classList.add("is-active");
      const title = document.createElement("strong");
      title.textContent = item.label;
      const meta = document.createElement("small");
      meta.textContent = `${item.endpoint} · ${speakerName(item.default_voice)}`;
      chip.append(title, meta);
      chip.onclick = async () => {
        await saveVoiceConfig({
          tts_endpoint: item.endpoint,
          tts_engine: item.model,
          tts_voice: item.default_voice,
        });
        list.querySelectorAll(".detected-tts-chip").forEach((c) => c.classList.toggle("is-active", c === chip));
        showTranscript("ace", `Connected ${item.label} (${speakerName(item.default_voice)}).`);
      };
      list.append(chip);
    }
  } catch (err) {
    notice(`TTS discovery failed: ${err.message}`);
  } finally {
    btn.disabled = false;
    btn.textContent = "Auto-detect local TTS";
  }
});

function escapeHtml(str) {
  return String(str ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

if (!sharedWeb && !internet && "serviceWorker" in navigator) {
  navigator.serviceWorker.register("/sw.js", {
    updateViaCache: "none",
  }).catch(() => {});
}

// Ignore results from a prior request, particularly when switching into auto-send.
function nativeSession(id) {
  const session = state.listening;
  if (!session?.nativeId) return null;
  return id === session.nativeId || (id == null && !window.AceNative.startListeningSession) ? session : null;
}

window.__aceNativePartial = (text, id) => {
  const session = nativeSession(id);
  if (session && text) voiceResult(session, text, false);
};

window.__aceNativeHostAudio = async (pcm16, id, job) => {
  const session = nativeSession(id);
  if (!session?.hostStt) return;
  const text = session.background ? null : await decodeHostSpeech(session, pcm16);
  if (nativeSession(id) === session) window.AceNative.completeHostTranscription(id, job, text ?? "", text !== null);
};

window.__aceNativeSegment = (text, id, seconds) => {
  const session = nativeSession(id);
  if (session?.mode === "draft") commitPhrase(session, cleanWhisperTranscript(text, seconds));
};

window.__aceNativeError = (code) => {
  const session = nativeSession();
  if (session) session.nativeError = Number(code) || 0;
};

window.__aceNativeResult = (text, id, errorCode, seconds) => {
  const session = nativeSession(id);
  if (!session) return;
  session.nativeId = null;
  setMicLevel(session, 0);
  // Older apps also return a bare empty result when permission is denied.
  const error = errorCode ?? (session.nativeError || (text ? 0 : 5));
  voiceResult(session, cleanWhisperTranscript(text || "", seconds), true, error);
};

window.__aceNativeRms = (value, id, normalized = false) => {
  const session = state.listening;
  // Older companion apps send untagged levels. Ignore late samples after Stop
  // and tagged samples from a previous phrase or listening mode.
  if (!session?.nativeId || session.stopping || (id != null && id !== session.nativeId) || !Number.isFinite(value)) return;
  const norm = Math.max(0, Math.min(1, normalized ? value : (value + 2) / 12));
  setMicLevel(session, norm);
  const bands = Array.from({ length: 16 }, (_, i) => {
    const center = 1 - Math.abs(i - 7.5) / 8.5;
    return Math.min(1, norm * (0.55 + center * 0.65));
  });
  prism.pushSpectrum(bands, norm);
};

window.__aceNativeSpeechDone = () => {
  if (activeSpeechResolve) {
    const done = activeSpeechResolve;
    activeSpeechResolve = null;
    done({ interrupted: false });
    return;
  }
  prism.triggerSpeakingBurst(false);
  if (!state.listening) setPrismUIState(idlePrismState());
};

if (sharedWeb) connectWeb();
else if (internet)
  connectInternet(
    handleServerEvent,
    async () => {
      await connected();
      refreshAll();
      loadLoopConfigs();
    },
    disconnected,
  );
else if (await authorize()) {
  onReturn(resumeWS);
  $("connection").onclick = connectWS;
  $("retryPeer").onclick = resumeWS;
  connectWS();
}

// No control socket in the standalone app. Host telemetry on the encrypted
// channel doubles as a liveness check when a phone sleeps or changes networks.
function connectWeb() {
  const dialog = $("peerDialog");
  const offline = $("webOffline");
  let retry, active, heartbeat, blocked = false, delay = 1000;
  function showOffline(visible) {
    offline.hidden = !visible;
    $("closePeerDetails").hidden = !visible;
    $("prismStage").disabled = visible && !state.listening;
    if (visible) $("draft").setAttribute("aria-describedby", "webOfflineStatus");
    else $("draft").removeAttribute("aria-describedby");
  }
  const removePairing = () => {
    if (enrolling() || confirm("Forget this pairing in all tabs and clear drafts and pending sends? Revoke the device on the computer too.")) {
      forget();
    }
  };
  watchPairing(() => {
    blocked = true;
    active = null;
    clearTimeout(retry);
    clearInterval(heartbeat);
    closePeer();
    disconnected();
  });
  const retryNow = async () => {
    if (blocked || document.hidden || !await checkPairing()) return;
    if (active?.live && Date.now() - active.last > 8500) drop(active);
    if (!active) dial();
  };
  function drop(attempt, issue) {
    if (attempt !== active) return;
    active = null;
    clearInterval(heartbeat);
    closePeer();
    disconnected();
    $("connection").disabled = false;
    $("connDot").classList.add("offline");
    $("connection").dataset.state = "offline";
    blocked = Boolean(issue?.denied);
    if (issue?.revoked) {
      forget(true);
      return;
    }
    // A cached, paired UI can keep working locally through a transport
    // outage. Never hide a pairing or verification failure behind a retry.
    const drafting = !blocked && !enrolling() && (!issue || issue.offline === true);
    showOffline(drafting);
    $("peerTitle").textContent = drafting ? "Connection details" : "P2P unavailable";
    const label = blocked ? "Unpaired" : drafting ? "Offline" : "Reconnecting";
    if ($("connLabel").textContent !== label) $("connLabel").textContent = label;
    $("connection").title = blocked ? "View pairing details" : "Retry connection now";
    $("retryPeer").disabled = false;
    $("retryPeer").hidden = blocked;
    $("useStandard").textContent = blocked ? "Pair again" : "Change pairing";
    $("useStandard").onclick = removePairing;
    $("peerError").textContent = [issue?.message || "The connection to your computer was lost.",
      issue && networkHelp(issue)].filter(Boolean).join(" ");
    dialog.querySelector(".card-sub").textContent = blocked ? "" : drafting
      ? "ACE retries automatically. Your draft stays on this device until you send it."
      : "Retrying automatically.";
    if (!drafting && !dialog.open) dialog.showModal();
    if (!blocked && !document.hidden) {
      retry = setTimeout(dial, delay);
      delay = Math.min(delay * 2, 15000);
    }
  }
  async function dial() {
    clearTimeout(retry);
    if (active || blocked || document.hidden) return;
    const attempt = active = { live: false, last: Date.now() };
    if (!await checkPairing() || active !== attempt) return;
    $("connection").disabled = $("retryPeer").disabled = true;
    // Keep the indicator stable during background retries, including for
    // screen readers. Only the authenticated greeting ends the outage.
    if (offline.hidden) {
      $("connection").dataset.state = "linking";
      $("connLabel").textContent = "Linking";
    }
    try {
      await openPeer((event) => {
        if (active !== attempt) return;
        attempt.last = Date.now();
        handleServerEvent(event);
      }, () => drop(attempt));
    } catch (error) {
      drop(attempt, error);
      return;
    }
    if (active !== attempt) return;
    dialog.close();
    showOffline(false);
    $("peerError").textContent = "";
    $("connection").removeAttribute("title");
    delay = 1000;
    attempt.live = true;
    attempt.last = Date.now();
    $("connDot").classList.remove("offline");
    $("connLabel").textContent = "P2P";
    $("connection").dataset.state = "live";
    $("directEndpoint").textContent = deviceLabel();
    $("forgetWeb").hidden = false;
    heartbeat = setInterval(retryNow, 3000);
    await connected();
    if (active !== attempt) return;
    refreshAll();
    loadLoopConfigs();
  }
  $("transportCard").hidden = $("addHost").hidden = $("hostRename").hidden = true;
  $("directCard").hidden = false;
  $("directCard").querySelector("h3").textContent = "Encrypted WebRTC";
  $("forgetWeb").onclick = removePairing;
  $("forgetWeb").hidden = enrolling();
  $("directInfo").textContent = "Chats travel directly to your computer. To remove access, revoke this device in the desktop dashboard.";
  $("offlineDetails").onclick = () => dialog.showModal();
  $("retryPeer").onclick = () => {
    if (!offline.hidden) dialog.close();
    retryNow();
  };
  $("connection").onclick = () => blocked ? dialog.showModal() : retryNow();
  onReturn(retryNow);
  dial();
}
