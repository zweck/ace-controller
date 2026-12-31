import { sharedWeb, deviceLabel, storage as localStorage } from "./web-link.js";
import { permissionQueue } from "./permissions.js";
import { openBrowserHandoff } from "./browser-handoff.js";
import { openScreenHandoff, handoffSettings, syncHostHandoffBanner } from "./screen-handoff.js";
import { localDashboard, pairedSession, pwaSettings, secureWeb, webDeviceLabel } from "./pwa.js";
import { closeDrawer } from "./drawer.js";
import { openComposerSheet, closeComposerSheet, isComposerSheetOpen, closePanel } from "./panel.js";
import { internet, internetSettings, request, setDirectFocus } from "./internet.js";
import {
  initialTarget,
  remember,
  available,
  agentName,
  modelName,
  display,
  targetOf,
  same,
  showTarget,
  showSubagentTarget,
  setProviders,
  initProfiles,
  syncComposerSummary,
  onTargetVisualChange,
} from "./profiles.js";
import {
  activeSpace,
  activateSpace,
  spaceFor,
  isScratchChat,
  chatPath,
  inView,
  chatsQuery,
  archivedChatsQuery,
  totalArchivedChats,
  setSpaces,
  setWorkspaceUnread,
  initSpaces,
  onSpaceChange,
  workspaceGroups,
  sidebarRow,
} from "./workspaces.js";
import { direct, peerCall, setPeerFocus } from "./peer.js";
import { cacheGet, cacheSet } from "./cache.js";
import { editor as manageSchedule, initSchedules, loadSchedules, pendingSchedules, scheduleButton, showContextSchedules, updateScheduledChat } from "./schedules.js";
import { runWorkspaceScript } from "./terminal.js";
import markdownIt from "./vendor/markdown-it.min.js";
import { icon } from "./icons.js";
import { checkFile, chunkSize, decodeBase64Bytes, downloadFile, fileChunks, fileSize } from "./downloads.js";
import {
  htmlFrame,
  inlineHtmlImages,
  resolveHtmlImages,
  scriptMode,
  scriptedFrame,
  unwrapApiMediaPath,
} from "./html-preview.js";
import {
  buildArchiveTailPreview,
  buildPdfViewer,
  buildRichPreview,
  describePreview,
  fileExtension,
  inspectZipTail,
  parseLineFragment,
} from "./file-preview.js";

const $ = (id) => document.getElementById(id);
const md = markdownIt({ html: false, breaks: true });
md.validateLink = (url) => !/^(?:javascript|vbscript|data):/i.test(String(url || "").trim());
// A live <img src> can start a remote request before the sanitizer runs.
const renderImage = md.renderer.rules.image;
md.renderer.rules.image = (tokens, index, ...args) => {
  const token = tokens[index];
  token.attrs[token.attrIndex("src")][0] = "data-src";
  return renderImage(tokens, index, ...args);
};
const input = $("draft"),
  list = $("messages"),
  scroll = $("scrollback");

const IMG_EXT = /\.(?:png|jpe?g|webp|gif|avif|bmp|ico|svg)$/i;
const HTML_EXT = /\.x?html?$/i;
// Generated media also uses the message-scoped file viewer. Never preload
// sandbox destinations via /api/media or pass them to the system browser.
const SANDBOX_FILE = /^sandbox:\/mnt\/data\/[^/?#]/i;
const VID_EXT = /\.(?:mp4|m4v|webm|mov|ogv)$/i;
const AUD_EXT = /\.(?:mp3|wav|ogg|opus|m4a|m4b|flac|aac|weba)$/i;
const MAX_MEDIA_CACHE_ITEMS = 32;
const MAX_MEDIA_CACHE_BYTES = 24 * 1024 * 1024;
const MAX_CONCURRENT_MEDIA = 2;
const MEDIA_MARGIN = 350;
const mediaCache = new Map(); // cacheKey -> { url, bytes, isBlob } (LRU)
const mediaInflight = new Map(); // cacheKey -> AbortController
const pendingMediaCards = new WeakMap(); // card -> request until loaded
const nearbyMedia = new Map(); // card -> request inside the preload margin
let mediaCacheBytes = 0;
let mediaScrollTimer;

const mediaObserver =
  typeof IntersectionObserver !== "undefined"
    ? new IntersectionObserver(
        (entries) => {
          // Observe through completion. A skipped card can come back into view.
          for (const { target, isIntersecting } of entries) {
            const job = pendingMediaCards.get(target);
            if (job && isIntersecting) nearbyMedia.set(target, job);
            else nearbyMedia.delete(target);
          }
          pumpMediaQueue();
        },
        { root: scroll, rootMargin: MEDIA_MARGIN + "px 0px" },
      )
    : null;

function isAbortError(err) {
  return err?.name === "AbortError";
}

function setChatFocus(chatId) {
  if (direct) setPeerFocus({ chatId: chatId || null });
  if (internet) setDirectFocus({ chatId: chatId || null });
}

function evictMediaLru() {
  while (mediaCache.size > MAX_MEDIA_CACHE_ITEMS || mediaCacheBytes > MAX_MEDIA_CACHE_BYTES) {
    const oldestKey = mediaCache.keys().next().value;
    if (oldestKey === undefined) break;
    const entry = mediaCache.get(oldestKey);
    mediaCache.delete(oldestKey);
    if (entry) {
      mediaCacheBytes = Math.max(0, mediaCacheBytes - (entry.bytes || 0));
      if (entry.isBlob) URL.revokeObjectURL(entry.url);
    }
  }
}

function abortMediaRequests() {
  for (const controller of mediaInflight.values()) controller.abort();
  mediaInflight.clear();
}

function cancelPendingMedia() {
  mediaObserver?.disconnect();
  nearbyMedia.clear();
  abortMediaRequests();
}

function revokeMediaBlobs() {
  cancelPendingMedia();
  for (const entry of mediaCache.values()) {
    if (entry.isBlob) URL.revokeObjectURL(entry.url);
  }
  mediaCache.clear();
  mediaCacheBytes = 0;
}

function stripFragmentQuery(raw) {
  return String(raw || "")
    .trim()
    .split("#")[0]
    .split("?")[0];
}

function isLocalHref(raw) {
  const s = String(raw || "").trim();
  if (!s || s.startsWith("#") || s.startsWith("//") || s.includes("\\")) return false;
  if (/^file:\/\//i.test(s)) return /^file:\/\/(?:localhost)?\/[^/]/i.test(s);
  if (/^[a-z][a-z0-9+.-]*:/i.test(s)) return false;
  return true;
}

function localMediaKind(raw) {
  if (!isLocalHref(raw)) return null;
  const clean = stripFragmentQuery(raw);
  if (IMG_EXT.test(clean)) return "image";
  if (VID_EXT.test(clean)) return "video";
  if (AUD_EXT.test(clean)) return "audio";
  return null;
}

function prettyMediaPath(raw) {
  let s = String(raw || "").trim();
  if (SANDBOX_FILE.test(s)) s = s.slice("sandbox:".length);
  s = s.replace(/^file:\/\/localhost/i, "").replace(/^file:\/\//i, "");
  try {
    s = decodeURIComponent(s);
  } catch {}
  return s.replace(/^\/(?:home|Users)\/[^/]+/, "~");
}

function mediaFileName(raw) {
  const clean = stripFragmentQuery(prettyMediaPath(raw));
  const parts = clean.split("/").filter(Boolean);
  return parts.pop() || clean || "media";
}

function webLink(anchor, href) {
  if (!/^https?:\/\/[^/\\\s]/i.test(href)) return false;
  let url;
  try {
    url = new URL(href);
  } catch {
    return false;
  }
  if (!url.hostname || url.username || url.password) return false;
  anchor.rel = "noopener noreferrer";
  // Embedded browsers intercept a main-frame tap. Android Direct cannot
  // navigate at all, so hand the tap to the offline app's browser launcher.
  anchor.target = window.AceNative ? "_self" : "_blank";
  anchor.onclick = (event) => {
    if (!window.AceDirect?.openWebLink) return;
    event.preventDefault();
    if (event.isTrusted) window.AceDirect.openWebLink(url.href);
  };
  return true;
}

function openMediaLightbox(src, title, pathText) {
  const dlg = $("mediaLightbox");
  const img = $("lightboxImg");
  if (!dlg || !img || !src) return;
  img.src = src;
  img.alt = title || "";
  $("lightboxTitle").textContent = title || "Preview";
  $("lightboxPath").textContent = pathText || "";
  if (!dlg.open) dlg.showModal();
}

$("mediaLightbox")?.addEventListener("click", (e) => {
  if (e.target === $("mediaLightbox")) $("mediaLightbox").close();
});

function mediaQueryFor(rawPath, workspaceId) {
  return (
    "media?path=" +
    encodeURIComponent(rawPath) +
    (workspaceId ? "&workspace_id=" + encodeURIComponent(workspaceId) : "")
  );
}

function getCachedMediaUrl(key) {
  const hit = mediaCache.get(key);
  if (!hit) return null;
  mediaCache.delete(key);
  mediaCache.set(key, hit);
  return hit.url;
}

function finishMedia(key, url, error) {
  // Different cards can share one request, even if the first card scrolled away.
  for (const [card, job] of nearbyMedia) {
    if (job.key !== key) continue;
    nearbyMedia.delete(card);
    mediaObserver?.unobserve(card);
    pendingMediaCards.delete(card);
    if (!card.isConnected) continue;
    if (error) job.onError(error);
    else job.onUrl(url);
  }
}

async function fetchMediaOverTransport({ key, query }) {
  const controller = new AbortController();
  mediaInflight.set(key, controller);
  try {
    const payload = await api(query + "&encoding=base64", undefined, "GET", { signal: controller.signal });
    if (controller.signal.aborted) return;
    if (!payload?.data || !payload?.mime) throw Error("Invalid media payload");
    const bytes = decodeBase64Bytes(payload.data);
    const url = URL.createObjectURL(new Blob([bytes], { type: payload.mime }));
    mediaCache.set(key, { url, bytes: bytes.byteLength, isBlob: true });
    mediaCacheBytes += bytes.byteLength;
    evictMediaLru();
    finishMedia(key, url);
  } catch (err) {
    if (!controller.signal.aborted && !isAbortError(err)) finishMedia(key, null, err);
  } finally {
    if (mediaInflight.get(key) === controller) {
      mediaInflight.delete(key);
      pumpMediaQueue();
    }
  }
}

// Sample movement instead of waiting for scrolling to stop completely.
// A slow drag should still load previews, a fast fling should skip them.
function scheduleMediaAfterScroll() {
  if (mediaScrollTimer) return;
  const start = scroll.scrollTop;
  mediaScrollTimer = setTimeout(() => {
    mediaScrollTimer = null;
    if (Math.abs(scroll.scrollTop - start) > MEDIA_MARGIN / 2) scheduleMediaAfterScroll();
    else pumpMediaQueue();
  }, 80);
}

function pumpMediaQueue() {
  if (!live || mediaScrollTimer || (!nearbyMedia.size && !mediaInflight.size)) return;
  const view = scroll.getBoundingClientRect();
  const top = Math.max(view.top, topBar.getBoundingClientRect().bottom);
  const bottom = Math.min(view.bottom, composeArea.getBoundingClientRect().top);
  const jobs = [];
  for (const [card, job] of nearbyMedia) {
    if (!card.isConnected) {
      nearbyMedia.delete(card);
      continue;
    }
    const rect = card.getBoundingClientRect();
    if (!rect.height || rect.bottom < view.top - MEDIA_MARGIN || rect.top > view.bottom + MEDIA_MARGIN) continue;
    // Visible first, then the closest previews above and below the chat.
    jobs.push({ ...job, distance: Math.max(top - rect.bottom, rect.top - bottom) });
  }
  for (const [key, controller] of mediaInflight) {
    if (jobs.some(job => job.key === key)) continue;
    mediaInflight.delete(key);
    controller.abort();
  }
  for (const job of jobs.sort((a, b) => a.distance - b.distance)) {
    if (mediaInflight.has(job.key)) continue;
    const cached = getCachedMediaUrl(job.key);
    if (cached) finishMedia(job.key, cached);
    else if (mediaInflight.size < MAX_CONCURRENT_MEDIA) fetchMediaOverTransport(job);
  }
}

function attachMediaLoader(card, rawPath, workspaceId, onUrl, onError) {
  const key = (workspaceId || "") + "|" + rawPath;
  const query = mediaQueryFor(rawPath, workspaceId);
  if (!internet && !direct) {
    onUrl("/api/" + query);
    return;
  }
  const cached = getCachedMediaUrl(key);
  if (cached) {
    onUrl(cached);
    return;
  }
  const job = { key, query, onUrl, onError };
  if (mediaObserver) {
    pendingMediaCards.set(card, job);
    mediaObserver.observe(card);
  } else {
    nearbyMedia.set(card, job);
    // The message row is still being built when the loader is attached.
    requestAnimationFrame(pumpMediaQueue);
  }
}

function createMediaCard(kind, rawPath, altText, wsId, message) {
  const label = (altText || "").trim() || mediaFileName(rawPath);
  const displayPath = prettyMediaPath(rawPath);
  const save = fileButton(message, rawPath, "");
  save.className = "icon-button";
  save.setAttribute("aria-label", "Save " + label);
  save.title = "Save file";
  save.innerHTML = icon("download");

  const showFailure = (card, msg) => {
    card.classList.remove("is-loading");
    card.classList.add("is-error");
    card.replaceChildren();
    const box = text("div", "", "md-media-error");
    const ico = document.createElement("span");
    ico.innerHTML = icon("file");
    const copy = text("div", "", "md-media-err-copy");
    copy.append(text("strong", label), text("small", msg || "Unable to load desktop media"));
    box.append(ico, copy);
    // A file too large to play inline can still be saved through the
    // message-scoped link API. Do not raise the media preview limits.
    box.append(save);
    card.append(box);
  };

  if (kind === "audio") {
    const card = text("figure", "", "md-media-card md-media-audio is-loading");
    const head = text("div", "", "md-audio-head");
    const ico = document.createElement("span");
    ico.innerHTML = icon("volume");
    const copy = text("div", "", "md-audio-meta");
    copy.append(text("strong", label), text("small", displayPath));
    head.append(ico, copy, save);
    const audio = document.createElement("audio");
    audio.controls = true;
    audio.preload = "metadata";
    card.append(head, audio);

    attachMediaLoader(
      card,
      rawPath,
      wsId,
      (url) => {
        audio.onloadedmetadata = () => card.classList.remove("is-loading");
        audio.onerror = () => showFailure(card, "Audio file could not be played (" + displayPath + ")");
        audio.src = url;
      },
      (e) => showFailure(card, e.message),
    );
    return { card, openZoom: null };
  }

  const card = text(
    "figure",
    "",
    "md-media-card " + (kind === "video" ? "md-media-video" : "md-media-image") + " is-loading",
  );
  let resolvedUrl = null;
  let openZoom = null;

  if (kind === "video") {
    const video = document.createElement("video");
    video.controls = true;
    video.playsInline = true;
    video.preload = "metadata";
    card.append(video);

    attachMediaLoader(
      card,
      rawPath,
      wsId,
      (url) => {
        resolvedUrl = url;
        video.onloadedmetadata = () => card.classList.remove("is-loading");
        video.onerror = () => showFailure(card, "Video file could not be played (" + displayPath + ")");
        video.src = url;
      },
      (e) => showFailure(card, e.message),
    );
  } else {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "md-img-btn";
    btn.setAttribute("aria-label", "Inspect " + label);
    const img = document.createElement("img");
    img.alt = label;
    img.loading = "lazy";
    btn.append(img);
    openZoom = () => {
      if (resolvedUrl) openMediaLightbox(resolvedUrl, label, displayPath);
    };
    btn.onclick = openZoom;
    card.append(btn);

    attachMediaLoader(
      card,
      rawPath,
      wsId,
      (url) => {
        resolvedUrl = url;
        img.onload = () => card.classList.remove("is-loading");
        img.onerror = () => showFailure(card, "Image not found or unsupported (" + displayPath + ")");
        img.src = url;
      },
      (e) => showFailure(card, e.message),
    );
  }

  const cap = text("figcaption", "", "md-media-cap");
  cap.append(text("span", label), text("small", displayPath), save);
  card.append(cap);
  return { card, openZoom };
}

let prismController = null;
let onChatFocus = null;
let voiceBridge = null;
let loopBridge = null;
let newLoopConfig = null;
let loopCache = [];
let loopSaveTimer = null;
let supportsLoopTimeout = false;
let newAssumedIntent = { enabled: false, timeout_minutes: 30 };
let defaultAssumedIntent = { enabled: false, timeout_minutes: 30 };
let newAssumedTouched = false;
let assumedCountdownTimer = null;
let voiceMode = false;
let voiceMuted = false;
let voiceRequestId = null;
let voicePlanMessage = null;
let voicePhase = "off"; // "off" | "listening" | "sending" | "thinking" | "speaking" | "standby"
let thinkingTone = null;
let voiceAutoTimer = null;
let lastSpokenTurnKey = "";
let voiceSpeakingManual = false;
let streamVoice = null; // { chatId, messageId, cursor, inCodeFence, stream, pushedCount }
let lastVoiceBarDetail = "";

export function setPrismController(ctrl) {
  prismController = ctrl;
  onTargetVisualChange((t) => prismController?.setSwarm?.(!!t?.swarm));
}
export function setChatFocusListener(cb) {
  onChatFocus = cb;
}
export function setVoiceBridge(bridge) {
  voiceBridge = bridge;
  voiceBridge?.onSpeechChange?.(syncSpeakButtons);
}
export function setLoopBridge(bridge) {
  loopBridge = bridge;
}
export function syncContextLoops(loops) {
  loopCache = Array.isArray(loops) ? loops : [];
  renderContextLoopBanner();
  syncInlineLoopCards();
}

let hasOlder = false;
let current = null,
  messages = [],
  restoring = true,
  target,
  subagentTarget = null,
  newSubagentTarget = null,
  live = false,
  busy = false,
  dictating = false,
  finishingSend = false,
  newCheck = true;
let epoch = 0,
  historyLoad,
  timer,
  pendingRefresh,
  hydratingThread = true,
  morphTimer;

// Keyed DOM reconciliation caches (prevents flickering / re-animating during deltas & refreshes)
const rowById = new Map();
const seenIds = new Set();
const chatsBySpace = new Map(); // workspaceId -> { items, hasMore, loading?, error?, stale?, dirty? }
let archivedChatsState = { items: [], hasMore: false, loading: false, loaded: false, error: false };
const messagesByChat = new Map(); // chatId -> { items, hasOlder, meta } (LRU, max 24)
const mdHtmlCache = new Map(); // raw markdown -> HTML (LRU, max 240)
const historySignatures = new WeakMap();
// Message IDs are unique on this host. A pending choice belongs to its card,
// even across history refreshes and switches to another chat.
const pendingDecisions = new Map();
// Keep local bubbles out of paginated history, task routing and read receipts.
// A POST may finish before the matching history row arrives, or vice versa.
const outgoing = new Map(); // request_id -> { chatId, row, draft, check? }
const hasReceipt = (rows, chatId, requestId) =>
  rows.some((m) => m.chat_id === chatId && m.role === "user" && m.request_id === requestId);

function renderMarkdownCached(reply) {
  if (!reply) return "";
  if (reply.length > 131072) return md.render(reply);
  const hit = mdHtmlCache.get(reply);
  if (hit !== undefined) {
    mdHtmlCache.delete(reply);
    mdHtmlCache.set(reply, hit);
    return hit;
  }
  const html = md.render(reply);
  mdHtmlCache.set(reply, html);
  if (mdHtmlCache.size > 240) mdHtmlCache.delete(mdHtmlCache.keys().next().value);
  return html;
}

function pendingInputsSig(chat) {
  return (chat?.pending_inputs || [])
    .map((p) => `${p.message_id}:${p.superseded ? 1 : 0}`)
    .join(",");
}

function clarificationSig(chat) {
  const c = chat?.pending_clarification;
  return c ? `${c.message_id}:${c.approved ? 1 : 0}` : "";
}

function chatSyncMeta(chat, items) {
  if (!chat) return null;
  const hasRunning = items.some((m) => m.status === "running");
  const hasOpenTimedApproval = items.some(
    (m) => m.needs_input && !m.timed_approval && m.text?.includes("requires_approval"),
  );
  return {
    updatedAt: chat.updated_at || "",
    lastMessageId: Object.prototype.hasOwnProperty.call(chat, "last_message_id")
      ? (chat.last_message_id ?? null)
      : undefined,
    activeKey: (chat.active_messages || []).join(","),
    unread: Boolean(chat.unread),
    attention: chat.attention || "",
    pendingInputsSig: pendingInputsSig(chat),
    clarificationSig: clarificationSig(chat),
    hasRunning,
    hasOpenTimedApproval,
    synced: true,
  };
}

function isCacheFreshForChat(cached, chat) {
  if (!cached?.meta?.synced || !chat) return false;
  if (cached.meta.lastMessageId === undefined || !Object.prototype.hasOwnProperty.call(chat, "last_message_id")) {
    return false;
  }
  if (chat.active_message || (chat.active_messages && chat.active_messages.length > 0)) return false;
  if (cached.meta.hasRunning || cached.meta.activeKey) return false;
  if (cached.meta.hasOpenTimedApproval) return false;
  if ((chat.last_message_id ?? null) !== cached.meta.lastMessageId) return false;
  if ((chat.updated_at || "") !== cached.meta.updatedAt) return false;
  if (Boolean(chat.unread) && !cached.meta.unread) return false;
  if (Boolean(chat.unread) !== cached.meta.unread && Boolean(chat.unread)) return false;
  if ((chat.attention || "") !== cached.meta.attention && !(chat.attention == null && cached.meta.attention === "unread" && !chat.unread)) {
    return false;
  }
  if (pendingInputsSig(chat) !== cached.meta.pendingInputsSig) return false;
  if (clarificationSig(chat) !== cached.meta.clarificationSig) return false;
  if (chat.last_message_id != null && !cached.items.length) return false;
  return true;
}

function cacheChatMessages(chatId, items, older, meta = null, { persist = true } = {}) {
  if (!chatId) return;
  const existing = messagesByChat.get(chatId);
  const resolvedMeta = meta !== undefined ? meta : existing?.meta || null;
  const copy = items.slice();
  const entry = { items: copy, hasOlder: Boolean(older), meta: resolvedMeta };
  messagesByChat.delete(chatId);
  messagesByChat.set(chatId, entry);
  if (messagesByChat.size > 24) {
    const oldest = messagesByChat.keys().next().value;
    messagesByChat.delete(oldest);
  }
  if (persist) {
    const persistedItems = copy.length > 60 ? copy.slice(-60) : copy;
    cacheSet(
      "chat:" + chatId,
      { items: persistedItems, hasOlder: Boolean(older) || copy.length > 60, meta: resolvedMeta },
      { group: "chat", maxGroupItems: 60 },
    );
  }
}

let threadLoadTimer = null;
function setThreadState(mode, message = "", onRetry = null) {
  clearTimeout(threadLoadTimer);
  threadLoadTimer = null;
  const el = $("threadState");
  if (!el) return;
  if (!mode) {
    el.hidden = true;
    el.className = "thread-state";
    el.replaceChildren();
    return;
  }
  el.className = "thread-state is-" + mode;
  el.replaceChildren(text("span", message));
  if (onRetry) {
    const retry = text("button", "Retry", "copy");
    retry.type = "button";
    retry.onclick = onRetry;
    el.append(retry);
  }
  el.hidden = false;
}

function scheduleThreadLoadingState(expectedEpoch, chatId) {
  clearTimeout(threadLoadTimer);
  threadLoadTimer = setTimeout(() => {
    if (epoch === expectedEpoch && current?.id === chatId && !messages.length) {
      setThreadState("loading", "Loading conversation…");
    }
  }, 90);
}

// Android may have reclaimed the WebView while ACE was in the background.
// Keep the draft tied to its original context until the host restores it.
const savedSpace = Number(localStorage.getItem("ace.workspace")) || localStorage.getItem("ace.draftSpace");
const savedDraft = localStorage.getItem("ace.active") || (savedSpace ? "new." + savedSpace : "new");
const draftRoot = () =>
  "ace.draft." + (restoring ? savedDraft : current?.id || "new." + (activeSpace()?.id || 0));
const draftKey = () => draftRoot() + (separateDraft ? ".to." + taskRecipient : "");
const text = (tag, str, cls = "") => {
  const el = document.createElement(tag);
  el.textContent = str;
  el.className = cls;
  return el;
};
const uuid = () =>
  "10000000-1000-4000-8000-100000000000".replace(/[018]/g, (c) =>
    (c ^ (crypto.getRandomValues(new Uint8Array(1))[0] & (15 >> (c / 4)))).toString(16),
  );

export function notice(value, sticky = false) {
  clearTimeout(timer);
  const el = $("notice");
  if (value) {
    el.textContent = value;
    el.dataset.open = "true";
    el.inert = false;
    if (!sticky) {
      timer = setTimeout(() => {
        el.dataset.open = "false";
        el.inert = true;
      }, 5500);
    }
  } else {
    el.dataset.open = "false";
    el.inert = true;
  }
}

let pendingAttachments = [];
const parkedAttachments = new Map();
let attachmentDraft;
const UPLOAD_CHUNK_BYTES = 192 * 1024;
const MAX_UPLOAD_BYTES = 25 * 1024 * 1024;

function formatBytes(n) {
  if (n < 1024) return n + " B";
  if (n < 1024 * 1024) return (n / 1024).toFixed(n < 10240 ? 1 : 0) + " KB";
  return (n / (1024 * 1024)).toFixed(1) + " MB";
}

function bytesToBase64(bytes) {
  let binary = "";
  const step = 0x8000;
  for (let i = 0; i < bytes.length; i += step) {
    binary += String.fromCharCode(...bytes.subarray(i, Math.min(i + step, bytes.length)));
  }
  return btoa(binary);
}

function clearPendingAttachments(sent) {
  for (const att of sent) {
    if (att.previewUrl) URL.revokeObjectURL(att.previewUrl);
  }
  pendingAttachments = pendingAttachments.filter((att) => !sent.includes(att));
  renderAttachmentBar();
}

function renderAttachmentBar() {
  const bar = $("attachmentBar");
  if (!bar) return;
  bar.hidden = pendingAttachments.length === 0;
  if (!pendingAttachments.length) {
    bar.replaceChildren();
    return;
  }
  bar.replaceChildren(
    ...pendingAttachments.map((att) => {
      const chip = text("div", "", "att-chip is-" + att.status);
      if (att.previewUrl) {
        const img = document.createElement("img");
        img.className = "att-thumb";
        img.src = att.previewUrl;
        img.alt = att.name;
        chip.append(img);
      } else {
        const ic = document.createElement("span");
        ic.className = "att-icon";
        ic.innerHTML = icon("file");
        chip.append(ic);
      }
      const meta = text("div", "", "att-meta");
      meta.append(
        text("strong", att.name),
        text(
          "small",
          att.status === "uploading"
            ? `${att.progress}% · ${formatBytes(att.size)}`
            : att.status === "error"
              ? att.error || "Upload failed"
              : formatBytes(att.size),
        ),
      );
      chip.append(meta);
      const rm = document.createElement("button");
      rm.type = "button";
      rm.className = "att-remove";
      rm.setAttribute("aria-label", "Remove " + att.name);
      rm.innerHTML = icon("close");
      rm.onclick = () => {
        att.cancelled = true;
        if (att.previewUrl) URL.revokeObjectURL(att.previewUrl);
        pendingAttachments = pendingAttachments.filter((x) => x.id !== att.id);
        renderAttachmentBar();
        updateTools();
      };
      chip.append(rm);
      if (att.status === "uploading") {
        const prog = text("i", "", "att-progress");
        prog.style.width = att.progress + "%";
        chip.append(prog);
      }
      return chip;
    }),
  );
}

async function uploadSelectedFiles(fileList) {
  const files = Array.from(fileList || []);
  if (!files.length) return;
  if (!live) {
    notice("Wait for ACE to connect before uploading files.");
    return;
  }
  const owner = draftKey();
  for (const file of files) {
    if (owner !== draftKey()) break;
    if (file.size > MAX_UPLOAD_BYTES) {
      notice(`"${file.name}" exceeds the 25 MB upload limit.`);
      continue;
    }
    const id = uuid();
    const isImage = file.type?.startsWith("image/") || IMG_EXT.test(file.name);
    const att = {
      id,
      name: file.name || "attachment",
      size: file.size,
      kind: isImage ? "image" : "file",
      path: null,
      previewUrl: isImage ? URL.createObjectURL(file) : null,
      status: "uploading",
      progress: 0,
      error: null,
    };
    pendingAttachments.push(att);
    renderAttachmentBar();
    updateTools();
    try {
      const buf = new Uint8Array(await file.arrayBuffer());
      const total = buf.length;
      if (total === 0) {
        const res = await api(
          "uploads",
          { upload_id: id, name: att.name, offset: 0, total: 0, data_base64: "", final: true },
          "POST",
        );
        att.path = res.path;
        att.name = res.name || att.name;
        att.kind = res.kind || att.kind;
        att.status = "ready";
        att.progress = 100;
      } else {
        for (let offset = 0; offset < total; offset += UPLOAD_CHUNK_BYTES) {
          if (att.cancelled) break;
          const end = Math.min(offset + UPLOAD_CHUNK_BYTES, total);
          const isFinal = end >= total;
          const chunk = buf.subarray(offset, end);
          const res = await api(
            "uploads",
            {
              upload_id: id,
              name: att.name,
              offset,
              total,
              data_base64: bytesToBase64(chunk),
              final: isFinal,
            },
            "POST",
          );
          att.progress = Math.round((end / total) * 100);
          if (isFinal) {
            att.path = res.path;
            att.name = res.name || att.name;
            att.kind = res.kind || att.kind;
            att.status = "ready";
          }
          renderAttachmentBar();
        }
      }
    } catch (e) {
      att.status = "error";
      att.error = e.message || "Upload failed";
      notice(att.error);
    }
    renderAttachmentBar();
    updateTools();
  }
}

export async function api(path, body, method = body ? "POST" : "GET", opts = {}) {
  if (direct && /^(chats|handoff|host\/resources$|voice\/transcribe$|schedules|stats\b|loop-configs|workspaces|profiles|folders|catalog|uploads|providers\/|media\?)/.test(path)) {
    const result = await peerCall(path, body, method, opts);
    if (result.status >= 400) throw Object.assign(Error(result.body?.error || "Chat request failed"), { detail: result.body });
    return result.body;
  }
  const res = await request(
    "/api/" + path,
    {
      method,
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
      cache: "no-store",
      // Direct and WebRTC already bound the wait for a send receipt.
      signal:
        opts?.signal ||
        (!internet && body?.request_id && /\/(messages|voice)$/.test(path) ? AbortSignal.timeout(30000) : undefined),
    },
    opts?.timeoutMs || 30000,
  );
  if (res.status === 204) return;
  const raw = await res.text();
  let data;
  try {
    data = JSON.parse(raw);
  } catch {}
  if (!res.ok) {
    if (res.status === 401 && path !== "pair/redeem") requirePair();
    throw Object.assign(Error(data?.error || raw.slice(0, 180) || "Host unavailable"), { detail: data });
  }
  return data;
}

function requirePair() {
  $("installDialog").close();
  if (!$("pairDialog").open) $("pairDialog").showModal();
}
async function redeem(token) {
  try {
    await api("pair/redeem", {
      token,
      label: window.AceNative ? "Android · ACE" : secureWeb ? webDeviceLabel : navigator.platform + " · Browser",
    });
    window.AceNative?.savePairing?.();
    $("pairDialog").close();
    location.reload();
  } catch (e) {
    requirePair();
    $("pairIssue").textContent = e.message;
  }
}
export async function authorize() {
  const token = new URLSearchParams(location.hash.slice(1)).get("pair");
  if (token) {
    history.replaceState(null, "", "/");
    await redeem(token);
    return false;
  }
  try {
    const res = await fetch("/api/session", { cache: "no-store" });
    if (res.status === 401) {
      requirePair();
      return false;
    }
    if (res.ok) {
      window.AceNative?.savePairing?.();
      pairedSession();
    }
    return true;
  } catch {
    return true;
  }
}
$("pairDialog").oncancel = (e) => e.preventDefault();
$("pasteInvite").onsubmit = (e) => {
  e.preventDefault();
  const raw = $("pairInput").value.trim();
  const token = raw.includes("#") ? new URLSearchParams(raw.split("#")[1]).get("pair") : raw;
  $("pairInput").value = "";
  if (secureWeb || /^https:/i.test(raw)) {
    try {
      const url = new URL(raw);
      if (url.origin !== location.origin || !/^[a-f0-9]{48}$/.test(token)) throw Error();
    } catch {
      $("pairIssue").textContent = "Paste a fresh pairing link for " + location.host + ".";
      return;
    }
  }
  redeem(token);
};
if (window.AceNative?.switchHost) {
  for (const id of ["switchHost", "anotherHost"]) {
    $(id).hidden = false;
    $(id).onclick = () => window.AceNative.switchHost();
  }
}
document
  .querySelectorAll("[data-close]")
  .forEach((el) => (el.onclick = () => el.closest("dialog").close()));

export async function devices() {
  const box = $("deviceList");
  if (!localDashboard) {
    box.textContent =
      "Paired with " + (sharedWeb ? deviceLabel() : internet?.host() || location.host) + ". Manage devices from ACE on your computer.";
    return;
  }
  pwaSettings(api, copyButton);
  handoffSettings(api);
  $("invite").hidden = false;
  $("deviceIssue").textContent = "";
  const invite = async (path) => {
    if (path === "pair") $("deviceIssue").textContent = "";
    try {
      const pair = await api(path);
      const online = path === "internet/pair";
      (online ? $("internetQr") : $("deviceList").parentElement).append($("qrPanel"));
      $("qrPanel").hidden = false;
      $("qrMount").innerHTML = pair.qr_svg;
      $("pairUrlText").replaceChildren(text("p", pair.pair_url), copyButton(pair.pair_url, "Copy link"));
      return pair.expires_at;
    } catch (e) {
      if (path === "internet/pair") throw e;
      $("deviceIssue").textContent = e.message;
    }
  };
  $("invite").onclick = () => invite("pair");
  await internetSettings(api, invite, copyButton, (rows, error) => {
    box.replaceChildren();
    for (const row of rows) {
      const el = text("div", row.label, "toggle-line");
      const revoke = text("button", "Revoke", "btn danger");
      revoke.type = "button";
      revoke.onclick = async () => {
        if (!confirm("Disconnect " + row.label + "?")) return;
        try {
          await api("devices/" + row.id, undefined, "DELETE");
          devices();
        } catch (e) {
          $("deviceIssue").textContent = e.message;
        }
      };
      el.append(revoke);
      box.append(el);
    }
    if (!rows.length) box.textContent = error || "No devices paired yet.";
  });
}

export const LOOP_PRESETS = {
  ralph_perpetual: { label: "Ralph Perpetual", short: "Ralph" },
  plan_execute_review: { label: "Plan → Execute → Review", short: "Plan·Rev" },
  council_swarm: { label: "Council Swarm", short: "Council" },
  overnight_caretaker: { label: "Overnight Caretaker", short: "Caretaker" },
};

function validLoopTimeout(minutes) {
  return Number.isInteger(minutes) && minutes >= 1 && minutes <= 120;
}

export function canSetLoopTimeout(minutes) {
  return minutes == null || supportsLoopTimeout;
}

export function setLoopTimeout(select, minutes) {
  const value = validLoopTimeout(minutes) ? String(minutes) : "";
  if (select.options.length && select.value === value) return;
  const choices = [1, 5, 10, 15, 30, 45, 60, 90, 120];
  // Preserve any custom limit supplied through the API or a launch card.
  if (value && !choices.includes(minutes)) choices.push(minutes);
  select.replaceChildren(
    new Option("Default · 5 min (30 for Antigravity)", ""),
    ...choices.sort((a, b) => a - b).map((m) => new Option(formatTimeoutLabel(m), String(m))),
  );
  select.value = value;
}

function defaultLoopConfig(methodology = "ralph_perpetual") {
  return {
    methodology,
    verify_command: null,
    infinite: false,
    max_iterations: 8,
    iteration_timeout_minutes: null,
    breaker_threshold: 3,
    cooldown_secs: 3,
    adversarial_review: true,
    isolate_worktree: false,
    clarify_before_run: true,
    active_loop_id: null,
  };
}

function activeLoopConfig() {
  return current ? current.loop_config || null : newLoopConfig;
}

export function syncSavedLoopMenu(saved) {
  const group = $("loopQuickSaved");
  group.hidden = !saved.length;
  group.replaceChildren(text("small", "Saved · use this chat’s goal and provider"));
  for (const { config } of saved) {
    const button = text("button", "", "loop-quick-item");
    button.type = "button";
    button.setAttribute("role", "menuitem");
    const limit = config.infinite ? "Infinite" : `Up to ${config.max_iterations}`;
    const timeout = config.iteration_timeout_minutes
      ? ` · ${formatTimeoutLabel(config.iteration_timeout_minutes)} per iteration`
      : "";
    button.append(
      text("strong", config.name),
      text("small", LOOP_PRESETS[config.methodology].label + " · " + limit + timeout),
    );
    button.onclick = async () => {
      closeLoopQuickMenu();
      clearTimeout(loopSaveTimer);
      // Copy the policy only. Leave the draft, workspace and provider alone.
      const applied = await persistLoopConfig({
        methodology: config.methodology,
        verify_command: config.verify_command,
        infinite: config.infinite,
        max_iterations: config.max_iterations,
        iteration_timeout_minutes: config.iteration_timeout_minutes ?? null,
        breaker_threshold: config.breaker_threshold,
        cooldown_secs: config.cooldown_secs,
        adversarial_review: config.adversarial_review,
        isolate_worktree: activeLoopConfig()?.isolate_worktree ?? false,
        clarify_before_run: true,
      });
      if (applied) notice(`Copied “${config.name}” settings. Send your goal to review the loop.`);
    };
    group.append(button);
  }
}

function lookupLoop(loopId) {
  if (!loopId) return null;
  return loopCache.find((l) => l.id === loopId) || loopBridge?.getLoop?.(loopId) || null;
}

function closeLoopQuickMenu() {
  const menu = $("loopQuickMenu");
  const btn = $("composerLoopBtn");
  if (!menu || !btn) return;
  menu.hidden = true;
  btn.setAttribute("aria-expanded", "false");
}

function toggleLoopQuickMenu() {
  const menu = $("loopQuickMenu");
  const btn = $("composerLoopBtn");
  if (!menu || !btn || btn.disabled) return;
  const openNext = menu.hidden;
  if (openNext) closeComposerSheet({ restoreFocus: false });
  menu.hidden = !openNext;
  btn.setAttribute("aria-expanded", String(openNext));
}

async function persistLoopConfig(nextCfg) {
  if (!canSetLoopTimeout(nextCfg?.iteration_timeout_minutes)) {
    syncLoopControls();
    notice("Update the ACE host to set a time limit per iteration.");
    return null;
  }
  const normalized = nextCfg
    ? {
        ...defaultLoopConfig(nextCfg.methodology || "ralph_perpetual"),
        ...nextCfg,
        verify_command: String(nextCfg.verify_command || "").trim() || null,
        max_iterations: nextCfg.infinite
          ? null
          : Math.max(1, Math.min(200, Number(nextCfg.max_iterations) || 8)),
      }
    : null;
  if (!current) {
    newLoopConfig = normalized;
    syncLoopControls();
    return normalized;
  }
  const chatId = current.id;
  const prev = current.loop_config || null;
  current.loop_config = normalized;
  syncLoopControls();
  renderContextLoopBanner();
  try {
    const saved = await api("chats/" + chatId + "/loop", { config: normalized }, "PATCH");
    if (current?.id !== chatId) return null;
    current = saved;
    syncLoopControls();
    renderContextLoopBanner();
    return current.loop_config || null;
  } catch (e) {
    if (current?.id !== chatId) return null;
    current.loop_config = prev;
    syncLoopControls();
    renderContextLoopBanner();
    notice(e.message);
    return null;
  }
}

function activeAssumedIntent() {
  if (current) {
    const ai = current.assumed_intent;
    return {
      enabled: Boolean(ai?.enabled),
      timeout_minutes: Math.max(1, Math.min(120, Number(ai?.timeout_minutes) || 30)),
    };
  }
  return {
    enabled: Boolean(newAssumedIntent?.enabled),
    timeout_minutes: Math.max(1, Math.min(120, Number(newAssumedIntent?.timeout_minutes) || 30)),
  };
}

function formatTimeoutLabel(mins) {
  const m = Math.max(1, Math.min(120, Math.round(Number(mins) || 30)));
  if (m < 60) return m + " min";
  const h = Math.floor(m / 60);
  const rem = m % 60;
  return rem ? `${h} hr ${rem}m` : h === 1 ? "1 hr" : `${h} hrs`;
}

function formatCountdown(ms) {
  const secs = Math.max(0, Math.ceil(ms / 1000));
  if (secs <= 0) return "proceeding…";
  const hrs = Math.floor(secs / 3600);
  const mins = Math.floor((secs % 3600) / 60);
  const rem = secs % 60;
  const pad = (n) => String(n).padStart(2, "0");
  if (hrs > 0) return `${hrs}h ${pad(mins)}m ${pad(rem)}s`;
  if (mins > 0) return `${mins}m ${pad(rem)}s`;
  return `${rem}s`;
}

function renderIntentTimeout(prefix, minutes) {
  const slider = $(prefix + "AssumedSlider");
  const label = minutes ? formatTimeoutLabel(minutes) : "Off";
  slider.value = String(minutes);
  slider.setAttribute("aria-valuetext", label);
  $(prefix + "AssumedValue").textContent = label;
  $(prefix + "AssumedPresets").querySelectorAll("button").forEach((btn) => {
    const active = Number(btn.dataset.mins) === minutes;
    btn.classList.toggle("is-selected", active);
    btn.setAttribute("aria-pressed", String(active));
  });
}

function syncDefaultAssumedControls() {
  const cfg = defaultAssumedIntent;
  renderIntentTimeout("default", cfg.enabled ? cfg.timeout_minutes : 0);
  const meta = $("defaultAssumedMeta");
  if (meta) {
    meta.textContent = cfg.enabled
      ? `On · ${cfg.timeout_minutes >= 60 && cfg.timeout_minutes % 60 === 0 ? cfg.timeout_minutes / 60 + "h" : cfg.timeout_minutes + "m"}`
      : "Off";
  }
}

async function persistDefaultAssumedIntent(next) {
  const normalized = {
    enabled: Boolean(next?.enabled),
    timeout_minutes: Math.max(1, Math.min(120, Math.round(Number(next?.timeout_minutes) || 30))),
  };
  const prev = { ...defaultAssumedIntent };
  defaultAssumedIntent = normalized;
  if (!current && !newAssumedTouched) {
    newAssumedIntent = { ...normalized };
    syncAssumedControls();
    syncComposerSummary(target, newCheck, newAssumedIntent);
  }
  syncDefaultAssumedControls();
  try {
    const saved = await api("chats/assumed-intent-default", normalized, "PUT");
    defaultAssumedIntent = {
      enabled: Boolean(saved?.enabled),
      timeout_minutes: Math.max(1, Math.min(120, Number(saved?.timeout_minutes) || 30)),
    };
    if (!current && !newAssumedTouched) {
      newAssumedIntent = { ...defaultAssumedIntent };
      syncAssumedControls();
      syncComposerSummary(target, newCheck, newAssumedIntent);
    }
    syncDefaultAssumedControls();
  } catch (e) {
    defaultAssumedIntent = prev;
    syncDefaultAssumedControls();
    notice(e.message);
  }
}

async function persistAssumedIntent(next) {
  const normalized = {
    enabled: Boolean(next?.enabled),
    timeout_minutes: Math.max(1, Math.min(120, Math.round(Number(next?.timeout_minutes) || 30))),
  };
  if (!current) {
    newAssumedTouched = true;
    newAssumedIntent = normalized;
    syncAssumedControls();
    syncComposerSummary(target, newCheck, normalized);
    return normalized;
  }
  const id = current.id;
  const prev = current.assumed_intent || null;
  const prevPending = current.pending_clarification || null;
  current.assumed_intent = normalized;
  if (!normalized.enabled) current.pending_clarification = null;
  syncAssumedControls();
  renderAssumedIntentBanner();
  syncComposerSummary(target, current.completion_check !== false, normalized);
  try {
    const saved = await api("chats/" + id + "/assumed-intent", normalized, "PATCH");
    if (current?.id !== id) return null;
    current = saved;
    syncLoadedNeedsInput(saved);
    syncAssumedControls();
    renderAssumedIntentBanner();
    syncComposerSummary(target, current.completion_check !== false, current.assumed_intent);
    return current.assumed_intent;
  } catch (e) {
    if (current?.id !== id) return null;
    current.assumed_intent = prev;
    current.pending_clarification = prevPending;
    syncAssumedControls();
    renderAssumedIntentBanner();
    notice(e.message);
    return prev;
  }
}

function syncAssumedControls() {
  const cfg = activeAssumedIntent();
  renderIntentTimeout("chat", cfg.enabled ? cfg.timeout_minutes : 0);
}

let needsInputIndex = 0;
let inputFocusTimer = null;
let jumpingUntil = 0;
let jumpSeq = 0;
let jumpFetch = Promise.resolve();
const pendingSubagentApprovals = new Map();
const approvalNotes = new Map();

function liveSubagentApprovals(chat = current) {
  if (!chat || chat.archived) return [];
  return Array.isArray(chat.subagent_approvals) ? chat.subagent_approvals : [];
}

function liveApprovalForTask(taskId, chat = current) {
  if (!taskId) return null;
  return liveSubagentApprovals(chat).find((a) => a.task_id === taskId) || null;
}

function extractDecisionSpecs(raw) {
  const specs = [];
  const textVal = String(raw || "");
  const rx = /```(?:ace-ui|ace-loop)\s*\n([\s\S]*?)```/g;
  let match;
  while ((match = rx.exec(textVal))) {
    try {
      const spec = JSON.parse(match[1].trim());
      if (spec?.kind === "decision" && Array.isArray(spec.options) && spec.options.length) {
        specs.push(spec);
      }
    } catch {}
  }
  return specs;
}

async function decideSubagentApproval(approval, decision) {
  if (!live || !approval || pendingSubagentApprovals.has(approval.id)) return false;
  const note = (approvalNotes.get(approval.id) || "").trim();
  pendingSubagentApprovals.set(approval.id, decision);
  renderSubagentApprovals();
  renderTaskApproval();
  try {
    const payload = { decision };
    if (note) payload.note = note;
    const saved = await api(
      "chats/" + approval.chat_id + "/subagent-approvals/" + approval.id,
      payload,
      "POST",
    );
    approvalNotes.delete(approval.id);
    if (saved?.id === approval.chat_id) {
      if (current?.id === approval.chat_id) current = saved;
      const ws = spaceFor(saved);
      const cached = ws && chatsBySpace.get(ws.id);
      if (cached) cached.items = cached.items.map((c) => (c.id === saved.id ? saved : c));
      syncLoadedNeedsInput(saved);
      renderHistory();
      updateTools();
    }
    return true;
  } catch (e) {
    notice(e.message);
    return false;
  } finally {
    pendingSubagentApprovals.delete(approval.id);
    renderSubagentApprovals();
    renderTaskApproval();
  }
}

function renderLiveApprovalCard(approval, { inTaskPanel = false } = {}) {
  const busyDecision = pendingSubagentApprovals.get(approval.id) || "";
  const card = text("div", "", "subagent-approval-card");
  card.dataset.approvalId = approval.id;
  card.dataset.taskId = approval.task_id;
  card.dataset.sig = `${approval.id}|${busyDecision}|${inTaskPanel ? 1 : 0}|${live ? 1 : 0}`;

  const isScreenHandoff = approval.handoff_kind === "screen";
  const hasRealTask = approval.task_id && approval.task_id !== "00000000-0000-0000-0000-000000000000";
  const head = text("div", "", "subagent-approval-head");
  const tag = text("span", "", "subagent-approval-tag");
  tag.append(
    text("span", "", "needs-input-dot"),
    text("span", isScreenHandoff ? "Screen handoff" : approval.browser_handoff ? "Task paused" : "Subagent approval"),
  );
  head.append(tag);
  if (!inTaskPanel && hasRealTask) {
    const openBtn = text("button", "Open task", "subagent-approval-open");
    openBtn.type = "button";
    openBtn.onclick = () => openTask({ chat_id: approval.chat_id, task_id: approval.task_id });
    head.append(openBtn);
  }
  card.append(head);

  const titleEl = text("strong", approval.title || "Subagent approval needed", "subagent-approval-title");
  card.append(titleEl);
  if (approval.question && approval.question.trim() !== (approval.title || "").trim()) {
    card.append(text("p", approval.question, "subagent-approval-question"));
  }
  if (approval.detail) {
    const detail = text("pre", approval.detail, "subagent-approval-detail");
    detail.dir = "ltr";
    card.append(detail);
  }
  if (approval.orchestrator_note) {
    card.append(text("p", "Main agent: " + approval.orchestrator_note, "subagent-approval-orch"));
  }

  if (isScreenHandoff) {
    const actions = text("div", "", "subagent-approval-actions");
    const take = text("button", "Take control", "genui-btn genui-primary");
    const cancel = text("button", "Cancel handoff", "genui-btn");
    take.type = cancel.type = "button";
    take.disabled = cancel.disabled = !live || !!busyDecision;
    take.onclick = (event) => {
      if (event.isTrusted) openScreenHandoff(approval, api, notice);
    };
    cancel.onclick = (event) => {
      if (event.isTrusted) decideSubagentApproval(approval, "deny");
    };
    actions.append(take, cancel);
    card.append(actions);
    return card;
  }

  if (approval.browser_handoff) {
    const actions = text("div", "", "subagent-approval-actions");
    const take = text("button", "Take control", "genui-btn genui-primary");
    const cancel = text("button", "Cancel handoff", "genui-btn");
    take.type = cancel.type = "button";
    take.disabled = cancel.disabled = !live || !!busyDecision;
    take.onclick = (event) => {
      if (event.isTrusted) openBrowserHandoff(approval, notice);
    };
    cancel.onclick = (event) => {
      if (event.isTrusted) decideSubagentApproval(approval, "deny");
    };
    if (secureWeb && !sharedWeb) actions.append(take);
    else card.append(text("p", "Use the paired local HTTPS app to take control.", "subagent-approval-question"));
    actions.append(cancel);
    card.append(actions);
    return card;
  }

  const noteInput = document.createElement("input");
  noteInput.type = "text";
  noteInput.className = "subagent-approval-note";
  noteInput.placeholder = "Optional guidance or reason…";
  noteInput.setAttribute("aria-label", "Optional approval guidance");
  noteInput.maxLength = 500;
  noteInput.value = approvalNotes.get(approval.id) || "";
  noteInput.disabled = !live || !!busyDecision;
  noteInput.oninput = () => {
    approvalNotes.set(approval.id, noteInput.value);
    for (const other of document.querySelectorAll(`.subagent-approval-card[data-approval-id="${CSS.escape(approval.id)}"] .subagent-approval-note`)) {
      if (other !== noteInput && other.value !== noteInput.value) other.value = noteInput.value;
    }
  };
  card.append(noteInput);

  const actions = text("div", "", "subagent-approval-actions");
  const approveBtn = text(
    "button",
    busyDecision === "approve" ? "Approving…" : "Approve",
    "genui-btn genui-primary",
  );
  approveBtn.type = "button";
  approveBtn.disabled = !live || !!busyDecision;
  approveBtn.setAttribute("aria-label", "Approve " + (approval.title || "subagent action"));
  approveBtn.onclick = (event) => {
    if (!event.isTrusted) return;
    decideSubagentApproval(approval, "approve");
  };

  const denyBtn = text(
    "button",
    busyDecision === "deny" ? "Denying…" : "Deny",
    "genui-btn",
  );
  denyBtn.type = "button";
  denyBtn.disabled = !live || !!busyDecision;
  denyBtn.setAttribute("aria-label", "Deny " + (approval.title || "subagent action"));
  denyBtn.onclick = (event) => {
    if (!event.isTrusted) return;
    decideSubagentApproval(approval, "deny");
  };

  actions.append(approveBtn, denyBtn);
  card.append(actions);
  return card;
}

function renderSubagentApprovals() {
  const stack = $("subagentApprovalStack");
  if (!stack) return;
  const approvals = liveSubagentApprovals(current);
  if (!approvals.length) {
    stack.hidden = true;
    if (stack.childElementCount) stack.replaceChildren();
    return;
  }
  stack.hidden = false;
  const existing = new Map(Array.from(stack.children, (el) => [el.dataset.approvalId, el]));
  const nextNodes = approvals.map((a) => {
    const busyDecision = pendingSubagentApprovals.get(a.id) || "";
    const sig = `${a.id}|${busyDecision}|0|${live ? 1 : 0}`;
    const prev = existing.get(a.id);
    if (prev && prev.dataset.sig === sig) return prev;
    return renderLiveApprovalCard(a, { inTaskPanel: false });
  });
  let same = nextNodes.length === stack.children.length;
  for (let i = 0; same && i < nextNodes.length; i++) {
    if (stack.children[i] !== nextNodes[i]) same = false;
  }
  if (!same) stack.replaceChildren(...nextNodes);
}

function renderTaskApproval() {
  const host = $("taskApproval");
  if (!host) return;
  if (!taskPanel.open || !taskView || !current || current.archived || taskView.chat !== current.id) {
    host.hidden = true;
    if (host.childElementCount) host.replaceChildren();
    return;
  }
  const liveApproval = liveApprovalForTask(taskView.id, current);
  if (liveApproval) {
    const busyDecision = pendingSubagentApprovals.get(liveApproval.id) || "";
    const sig = `${liveApproval.id}|${busyDecision}|1|${live ? 1 : 0}`;
    host.hidden = false;
    if (host.firstElementChild?.dataset.sig !== sig) {
      host.replaceChildren(renderLiveApprovalCard(liveApproval, { inTaskPanel: true }));
    }
    return;
  }
  const latest = taskView.latest;
  const pendingMeta = latest ? pendingInputFor(latest.id) : null;
  const counting = Boolean(latest && current?.pending_clarification?.message_id === latest.id);
  const open = Boolean(latest && (pendingMeta || counting));
  if (!open) {
    host.hidden = true;
    if (host.childElementCount) host.replaceChildren();
    return;
  }
  const specs = extractDecisionSpecs(latest.text);
  const spec = specs.at(-1);
  if (spec) {
    const sending = pendingDecisions.get(latest.id);
    const sig = `dec|${latest.id}|${sending?.name || ""}|${pendingMeta ? 1 : 0}|${counting ? 1 : 0}|${live ? 1 : 0}`;
    host.hidden = false;
    if (host.firstElementChild?.dataset.sig === sig) return;
    const approval = spec.requires_approval || spec.options.some((o) => o?.requires_approval);
    const card = text("div", "", "subagent-approval-card");
    card.dataset.sig = sig;
    card.dataset.msgId = String(latest.id);
    const head = text("div", "", "subagent-approval-head");
    const tag = text("span", "", "subagent-approval-tag");
    tag.append(text("span", "", "needs-input-dot"), text("span", approval ? "Approval required" : "Decision"));
    head.append(tag);
    if (sending) head.append(text("span", "Sending " + sending.name + "…", "genui-status-badge"));
    card.append(head, text("strong", spec.title || "Choose an approach", "subagent-approval-title"));
    if (spec.summary) card.append(text("p", spec.summary, "subagent-approval-question"));
    const actions = text("div", "", "subagent-approval-actions");
    const pickKey = "ace.genui.pick." + latest.id;
    for (const opt of spec.options) {
      const name = decisionOptionName(opt);
      const recommended = Boolean(opt && typeof opt === "object" && opt.recommended);
      const btn = text("button", name, "genui-btn" + (recommended ? " genui-primary" : ""));
      btn.type = "button";
      btn.disabled = !live || !!sending;
      btn.setAttribute("aria-label", "Choose " + name);
      btn.onclick = async (event) => {
        if (!event.isTrusted || pendingDecisions.has(latest.id) || current?.id !== latest.chat_id) return;
        await submitMessage(opt?.prompt || `Go with ${name}.`, {
          taskId: latest.task_id,
          answerTo: latest.id,
          decision: { chatId: latest.chat_id, name },
          onAccepted: () => {
            localStorage.setItem(pickKey, name);
            latest.needs_input = false;
          },
        });
        renderTaskApproval();
      };
      actions.append(btn);
    }
    if (pendingMeta) {
      const dismissBtn = text("button", "Dismiss", "genui-btn genui-dismiss");
      dismissBtn.type = "button";
      dismissBtn.disabled = !live || !!sending;
      dismissBtn.onclick = async () => {
        dismissBtn.disabled = true;
        await dismissNeedsInput(latest.id, latest.chat_id);
        renderTaskApproval();
      };
      actions.append(dismissBtn);
    }
    card.append(actions);
    host.replaceChildren(card);
    return;
  }
  if (pendingMeta?.requires_approval) {
    const sending = pendingDecisions.get(latest.id);
    const sig = `plain|${latest.id}|${sending?.name || ""}|${live ? 1 : 0}`;
    host.hidden = false;
    if (host.firstElementChild?.dataset.sig === sig) return;
    const card = text("div", "", "subagent-approval-card");
    card.dataset.sig = sig;
    card.dataset.msgId = String(latest.id);
    const head = text("div", "", "subagent-approval-head");
    const tag = text("span", "", "subagent-approval-tag");
    tag.append(text("span", "", "needs-input-dot"), text("span", "Approval required"));
    head.append(tag);
    if (sending) head.append(text("span", "Sending " + sending.name + "…", "genui-status-badge"));
    card.append(head, text("strong", pendingMeta.title || "Subagent needs approval", "subagent-approval-title"));
    const actions = text("div", "", "subagent-approval-actions");
    for (const [label, promptText, primary] of [
      ["Approve", "Approved. Proceed with the requested action.", true],
      ["Deny", "Denied. Do not perform that action.", false],
    ]) {
      const btn = text("button", label, "genui-btn" + (primary ? " genui-primary" : ""));
      btn.type = "button";
      btn.disabled = !live || !!sending;
      btn.onclick = async (event) => {
        if (!event.isTrusted || pendingDecisions.has(latest.id) || current?.id !== latest.chat_id) return;
        await submitMessage(promptText, {
          taskId: latest.task_id,
          answerTo: latest.id,
          decision: { chatId: latest.chat_id, name: label },
          onAccepted: () => {
            latest.needs_input = false;
          },
        });
        renderTaskApproval();
      };
      actions.append(btn);
    }
    const dismissBtn = text("button", "Dismiss", "genui-btn genui-dismiss");
    dismissBtn.type = "button";
    dismissBtn.disabled = !live || !!sending;
    dismissBtn.onclick = async () => {
      dismissBtn.disabled = true;
      await dismissNeedsInput(latest.id, latest.chat_id);
      renderTaskApproval();
    };
    actions.append(dismissBtn);
    card.append(actions);
    host.replaceChildren(card);
    return;
  }
  host.hidden = true;
  if (host.childElementCount) host.replaceChildren();
}

function openPendingInputs(chat = current) {
  const list = Array.isArray(chat?.pending_inputs) ? chat.pending_inputs : [];
  const timedId = chat?.pending_clarification?.message_id ?? null;
  return timedId == null ? list : list.filter((p) => p.message_id !== timedId);
}

function pendingInputFor(msgId) {
  if (!Array.isArray(current?.pending_inputs)) return null;
  return current.pending_inputs.find((p) => p.message_id === msgId) || null;
}

function focusMessageHighlight(target) {
  if (!target) return;
  clearTimeout(inputFocusTimer);
  document.querySelectorAll(".is-input-focus").forEach((el) => el.classList.remove("is-input-focus"));
  void target.offsetWidth;
  target.classList.add("is-input-focus");
  const clear = () => {
    target.classList.remove("is-input-focus");
    clearTimeout(inputFocusTimer);
    inputFocusTimer = null;
  };
  target.addEventListener("animationend", clear, { once: true });
  inputFocusTimer = setTimeout(clear, 2400);
}

async function jumpToMessage(messageId) {
  if (!current || !messageId) return false;
  const chatId = current.id;
  const seq = ++jumpSeq;
  pinned = false;
  jumpingUntil = Date.now() + 2000;
  await jumpFetch.catch(() => {});
  if (seq !== jumpSeq || current?.id !== chatId) return false;
  if (!rowById.has(messageId) && hasOlder && messages.length && messageId < messages[0].id) {
    const fetchTask = (async () => {
      let loaded = 0;
      const fetched = [];
      let before = messages[0].id;
      let more = hasOlder;
      while (more && loaded < 15 && before > messageId) {
        if (seq !== jumpSeq || current?.id !== chatId) return false;
        jumpingUntil = Date.now() + 2000;
        const prev = await api("chats/" + chatId + "/messages?before=" + before);
        if (current?.id !== chatId) return false;
        loaded++;
        if (!prev.length) {
          more = false;
          break;
        }
        fetched.unshift(...prev);
        before = prev[0].id;
        more = prev.length === 30;
        if (prev.some((m) => m.id === messageId)) break;
        if (seq !== jumpSeq) break;
      }
      if (fetched.length || more !== hasOlder) {
        const existing = new Set(messages.map((m) => m.id));
        const unique = fetched.filter((m) => !existing.has(m.id));
        hasOlder = more;
        if (unique.length) {
          const height = scroll.scrollHeight;
          messages.unshift(...unique);
          applyAuthoritativeNeedsInput(current, unique);
          cacheChatMessages(chatId, messages, hasOlder);
          renderMessages(false, { prepending: true });
          scroll.scrollTop += scroll.scrollHeight - height;
        } else {
          cacheChatMessages(chatId, messages, hasOlder);
          $("older").hidden = !hasOlder;
        }
      }
      return true;
    })();
    jumpFetch = fetchTask.catch(() => {});
    try {
      const ok = await fetchTask;
      if (!ok || seq !== jumpSeq || current?.id !== chatId) return false;
    } catch (e) {
      if (current?.id === chatId && seq === jumpSeq) notice(e.message);
      return false;
    }
  }
  if (seq !== jumpSeq || current?.id !== chatId) return false;
  const row = rowById.get(messageId);
  if (!row) {
    notice("Load earlier messages to view this older prompt, or dismiss it.");
    return false;
  }
  if (row.classList.contains("check") && row.classList.contains("is-green") && !row.classList.contains("is-expanded")) {
    row.querySelector(":scope > .check-bar")?.click();
  }
  const targetEl = row.querySelector(".genui-decision, .genui-clarify, .genui-plan, .msg-input-strip") || row;
  pinned = false;
  jumpingUntil = Date.now() + 900;
  const scRect = scroll.getBoundingClientRect();
  const topPad = Math.max(0, (topBar?.getBoundingClientRect().bottom || scRect.top) - scRect.top);
  const botPad = Math.max(0, scRect.bottom - (composeArea?.getBoundingClientRect().top || scRect.bottom));
  const visHeight = Math.max(80, scRect.height - topPad - botPad);
  const elRect = targetEl.getBoundingClientRect();
  const desiredTop = scroll.scrollTop + (elRect.top - scRect.top) - topPad - Math.max(12, (visHeight - elRect.height) / 2);
  const reduced = matchMedia("(prefers-reduced-motion: reduce)").matches;
  scroll.scrollTo({ top: Math.max(0, desiredTop), behavior: reduced ? "auto" : "smooth" });
  focusMessageHighlight(targetEl);
  return true;
}

function applyAuthoritativeNeedsInput(chat, list) {
  if (!chat || !Array.isArray(list)) return;
  const hasAuthoritative =
    chat.attention !== "needs_input" || (Array.isArray(chat.pending_inputs) && chat.pending_inputs.length > 0);
  if (!hasAuthoritative) return;
  const openIds = new Set((chat.pending_inputs || []).map((p) => p.message_id));
  for (const m of list) {
    if (m.chat_id === chat.id) m.needs_input = openIds.has(m.id);
  }
}

function syncLoadedNeedsInput(chat) {
  if (!chat) return;
  const cached = messagesByChat.get(chat.id);
  if (cached) applyAuthoritativeNeedsInput(chat, cached.items);
  if (current?.id !== chat.id) return;
  applyAuthoritativeNeedsInput(chat, messages);
  syncAllMessageInputRows();
  renderTasks();
}

function syncMessageInputRow(row, m) {
  if (!row || !m) return;
  const counting = Boolean(current?.pending_clarification?.message_id === m.id);
  const open = Boolean(m.needs_input);
  row.classList.toggle("is-needs-input", open || counting);
  row.dataset.needsInput = open ? "true" : "";
  const cards = row.querySelectorAll(".genui-card[data-input-card]");
  if (cards.length) {
    for (const card of cards) card._syncInput?.(m);
    row.querySelector(":scope > .msg-input-strip, :scope > .check-details > .msg-input-strip")?.remove();
    return;
  }
  const hostBox = m.role === "check" ? row.querySelector(":scope > .check-details") || row : row;
  let strip = hostBox.querySelector(":scope > .msg-input-strip");
  if (!open) {
    strip?.remove();
    return;
  }
  const meta = pendingInputFor(m.id);
  if (!strip) {
    strip = text("div", "", "msg-input-strip");
    const copy = text("div", "", "msg-input-copy");
    copy.append(
      text("span", "", "needs-input-dot"),
      text("strong", meta?.requires_approval ? "Approval needed" : "Needs input"),
    );
    const stale = text("span", "May be superseded", "genui-stale-pill");
    stale.hidden = !meta?.superseded;
    copy.append(stale);
    const acts = text("div", "", "msg-input-actions");
    if (meta?.requires_approval) {
      for (const [label, promptText, primary] of [
        ["Approve", "Approved. Proceed with the requested action.", true],
        ["Deny", "Denied. Do not perform that action.", false],
      ]) {
        const btn = text("button", label, "genui-btn genui-btn-sm" + (primary ? " genui-primary" : ""));
        btn.type = "button";
        btn.onclick = async (event) => {
          if (!event.isTrusted || pendingDecisions.has(m.id) || current?.id !== m.chat_id) return;
          await submitMessage(promptText, {
            taskId: m.task_id,
            answerTo: m.id,
            decision: { chatId: m.chat_id, name: label },
            onAccepted: () => {
              m.needs_input = false;
            },
          });
        };
        acts.append(btn);
      }
    }
    const replyBtn = text("button", "Reply", "genui-btn genui-btn-sm");
    replyBtn.type = "button";
    replyBtn.onclick = () => {
      if (current?.id !== m.chat_id) return;
      if (m.task_id) addressTask(m.task_id, taskTitle(taskRequest(m) || m));
      else addressTask(null);
      input.focus();
    };
    const dismissBtn = text("button", "Dismiss", "genui-btn genui-btn-sm genui-dismiss");
    dismissBtn.type = "button";
    dismissBtn.title = "Clear this needs-input flag without replying";
    dismissBtn.onclick = async () => {
      dismissBtn.disabled = true;
      await dismissNeedsInput(m.id, m.chat_id);
      dismissBtn.disabled = false;
    };
    acts.append(replyBtn, dismissBtn);
    strip.append(copy, acts);
    const bodyEl = hostBox.querySelector(":scope > .message-body");
    if (bodyEl) bodyEl.after(strip);
    else hostBox.append(strip);
  } else {
    const stale = strip.querySelector(".genui-stale-pill");
    if (stale) stale.hidden = !meta?.superseded;
  }
}

function syncAllMessageInputRows() {
  for (const m of messages) {
    if (m.chat_id !== current?.id) continue;
    const row = rowById.get(m.id);
    if (row) syncMessageInputRow(row, m);
    if (m.task_id && m.status === "running") {
      const request = taskRequest(m);
      const link = rowById.get(request?.id)?.querySelector(`.delegation[data-task="${CSS.escape(m.task_id)}"] > summary`);
      if (link) updateDelegationLabel(link, m);
    }
  }
}

async function dismissNeedsInput(targetIds = null, chatId = current?.id, { rethrow = false } = {}) {
  if (!chatId || !live) {
    if (rethrow) throw Error("Reconnect to ACE to dismiss input prompts.");
    return false;
  }
  const payload =
    typeof targetIds === "number"
      ? { message_id: targetIds }
      : Array.isArray(targetIds) && targetIds.length
        ? { message_ids: targetIds }
        : {};
  try {
    for (const [id, pending] of pendingDecisions) {
      if (pending.chatId === chatId && (targetIds == null || id === targetIds || payload.message_ids?.includes(id))) {
        throw Error("Wait for your choice to be confirmed before dismissing this decision.");
      }
    }
    const saved = await api("chats/" + chatId + "/needs-input/dismiss", payload, "POST");
    if (saved?.id !== chatId) throw Error("Update the ACE host to dismiss input prompts.");
    if (current?.id === chatId) current = saved;
    syncLoadedNeedsInput(saved);
    const ws = spaceFor(saved);
    const cached = ws && chatsBySpace.get(ws.id);
    if (cached) cached.items = cached.items.map((c) => (c.id === saved.id ? saved : c));
    renderHistory();
    updateTools();
    return true;
  } catch (e) {
    if (rethrow) throw e;
    notice(e.message);
    return false;
  }
}

function renderNeedsInputBanner() {
  renderSubagentApprovals();
  renderTaskApproval();
  const banner = $("needsInputBanner");
  if (!banner) return;
  if (current?.archived) {
    banner.hidden = true;
    return;
  }
  const items = openPendingInputs(current);
  if (items.length) {
    needsInputIndex = ((needsInputIndex % items.length) + items.length) % items.length;
    const item = items[needsInputIndex];
    banner.hidden = false;
    banner.dataset.mode = item.superseded ? "superseded" : "active";
    const baseLabel = item.requires_approval ? "Approval needed" : "Needs input";
    $("needsInputHeading").textContent =
      items.length > 1 ? `${baseLabel} · ${needsInputIndex + 1} of ${items.length}` : baseLabel;
    $("needsInputMeta").hidden = !item.superseded;
    $("needsInputSummary").textContent =
      item.title || (item.superseded ? "Earlier message · may be superseded" : "Waiting for your reply");
    $("needsInputJumpBtn").disabled = false;
    $("needsInputActions").hidden = false;
    $("needsInputNextBtn").hidden = items.length <= 1;
    $("needsInputDismissAllBtn").hidden = items.length <= 1;
    $("needsInputDismissBtn").disabled = pendingDecisions.has(item.message_id);
    $("needsInputDismissAllBtn").disabled = items.some((p) => pendingDecisions.has(p.message_id));
    return;
  }
  if (current && !current.pending_clarification && reviews.pending(current.id) && $("permissionBanner")?.hidden) {
    banner.hidden = false;
    banner.dataset.mode = "permission";
    $("needsInputHeading").textContent = "Permission needed";
    $("needsInputMeta").hidden = true;
    $("needsInputSummary").textContent = "Approve or deny the pending Antigravity request on your paired device.";
    $("needsInputJumpBtn").disabled = true;
    $("needsInputActions").hidden = true;
    return;
  }
  banner.hidden = true;
}

function renderAssumedIntentBanner() {
  const banner = $("assumedIntentBanner");
  if (!banner) return;
  clearInterval(assumedCountdownTimer);
  assumedCountdownTimer = null;
  const pending = current?.archived ? null : current?.pending_clarification || null;
  // Cards can stay mounted across setting changes, reconnects and decisions
  // made on another device. Keep their status tied to the server state.
  syncAllMessageInputRows();
  renderNeedsInputBanner();
  if (!pending) {
    banner.hidden = true;
    return;
  }
  banner.hidden = false;
  const summaryEl = $("assumedSummary");
  if (summaryEl) summaryEl.textContent = (pending.approved ? "Auto-approving · " : "Recommended · ") +
    (pending.summary || "Agent's best option");
  banner.classList.toggle("is-approved", !!pending.approved);
  const deadline = new Date(pending.proceed_at).getTime();
  const tick = () => {
    const el = $("assumedCountdown");
    if (!el) return;
    const rem = deadline - Date.now();
    el.textContent = formatCountdown(rem);
    if (rem <= 0 && assumedCountdownTimer) {
      clearInterval(assumedCountdownTimer);
      assumedCountdownTimer = null;
    }
  };
  tick();
  assumedCountdownTimer = setInterval(tick, 1000);
}

function syncLoopControls() {
  const cfg = activeLoopConfig();
  const preset = cfg?.methodology || "";
  const info = preset ? LOOP_PRESETS[preset] : null;
  const pill = $("composerLoopBtn");
  const label = $("composerLoopLabel");
  if (pill && label) {
    pill.classList.toggle("has-loop", !!info);
    label.textContent = info ? info.short : "Loop";
    pill.title = info
      ? `Context loop: ${info.label}${cfg.verify_command ? " · " + cfg.verify_command : ""}`
      : "Select a loop for this context";
  }
  document.querySelectorAll("#loopQuickMenu [data-loop-preset]").forEach((btn) => {
    const selected = btn.dataset.loopPreset === preset;
    btn.classList.toggle("is-selected", selected);
    btn.setAttribute("aria-checked", String(selected));
  });
  const sel = $("chatLoopPreset");
  if (sel) sel.value = preset;
  const opts = $("chatLoopOptions");
  if (opts) opts.hidden = !cfg;
  if (cfg) {
    const verifyEl = $("chatLoopVerify");
    if (verifyEl && document.activeElement !== verifyEl) verifyEl.value = cfg.verify_command || "";
    const iterEl = $("chatLoopMaxIter");
    if (iterEl) {
      iterEl.disabled = !!cfg.infinite;
      if (document.activeElement !== iterEl) iterEl.value = String(cfg.max_iterations || 8);
    }
    setLoopTimeout($("chatLoopTimeout"), cfg.iteration_timeout_minutes);
    $("chatLoopInfinite")?.setAttribute("aria-checked", String(!!cfg.infinite));
    $("chatLoopClarify")?.setAttribute("aria-checked", String(cfg.clarify_before_run !== false));
    $("chatLoopReview")?.setAttribute("aria-checked", String(cfg.adversarial_review !== false));
    $("chatLoopWorktree")?.setAttribute("aria-checked", String(!!cfg.isolate_worktree));
  }
}

function renderContextLoopBanner() {
  const banner = $("contextLoopBanner");
  if (!banner) return;
  const loopId = current?.loop_config?.active_loop_id || null;
  const lp = lookupLoop(loopId);
  if (!lp) {
    banner.hidden = true;
    return;
  }
  banner.hidden = false;
  banner.dataset.status = lp.status;
  const presetInfo = LOOP_PRESETS[lp.config?.methodology] || { label: "Loop" };
  $("contextLoopTitle").textContent = lp.config?.name || presetInfo.label;
  const stage = String(lp.stage || "plan").replace(/_/g, " ");
  const iterCap = lp.config?.infinite ? "∞" : String(lp.config?.max_iterations || 8);
  $("contextLoopMeta").textContent =
    `${lp.status.replace(/_/g, " ")} · Iter ${lp.iteration}/${iterCap} · ${stage}` +
    (lp.last_summary ? " · " + lp.last_summary : "");
  const pauseBtn = $("contextLoopPause");
  const stopBtn = $("contextLoopStop");
  const isRunning = lp.status === "running";
  const isPaused = lp.status === "paused";
  pauseBtn.hidden = !(isRunning || isPaused);
  pauseBtn.textContent = isPaused ? "Resume" : "Pause";
  pauseBtn.onclick = () => loopBridge?.controlLoop?.(lp.id, isPaused ? "resume" : "pause");
  stopBtn.hidden = !(isRunning || isPaused);
  stopBtn.onclick = () => loopBridge?.controlLoop?.(lp.id, "stop");
  $("contextLoopOpen").onclick = () => loopBridge?.openLoopsPanel?.();
}

function loopMonitorMeta(lp, fallbackCfg) {
  const cfg = lp?.config || fallbackCfg;
  const cap = cfg?.infinite ? "∞" : String(cfg?.max_iterations || 8);
  const stage = String(lp?.stage || "plan").replace(/_/g, " ");
  const limit = cfg?.iteration_timeout_minutes;
  return `Iteration ${lp?.iteration ?? 0}/${cap} · ${stage}` +
    (limit ? ` · Agent limit ${formatTimeoutLabel(limit)}` : "");
}

function syncInlineLoopCards() {
  document.querySelectorAll(".genui-loop-live[data-loop-id]").forEach((card) => {
    const lp = lookupLoop(card.dataset.loopId);
    if (!lp) return;
    card.dataset.status = lp.status;
    const badge = card.querySelector(".genui-status-badge");
    if (badge) badge.textContent = lp.status.replace(/_/g, " ");
    const meta = card.querySelector(".genui-live-meta");
    if (meta) meta.textContent = loopMonitorMeta(lp);
    const sum = card.querySelector(".genui-live-summary");
    if (sum && lp.last_summary) sum.textContent = lp.last_summary;
    const pauseBtn = card.querySelector(".genui-live-pause");
    const stopBtn = card.querySelector(".genui-live-stop");
    const isRunning = lp.status === "running";
    const isPaused = lp.status === "paused";
    if (pauseBtn) {
      pauseBtn.hidden = !(isRunning || isPaused);
      pauseBtn.textContent = isPaused ? "Resume" : "Pause";
    }
    if (stopBtn) stopBtn.hidden = !(isRunning || isPaused);
  });
}

function renderLiveLoopMonitor(loopId, title, fallbackCfg) {
  const card = text("div", "", "genui-card genui-loop-live");
  card.dataset.loopId = loopId;
  const lp = lookupLoop(loopId);
  card.dataset.status = lp?.status || "running";
  const head = text("div", "", "genui-head");
  const badge = text("span", (lp?.status || "running").replace(/_/g, " "), "genui-status-badge");
  const method = LOOP_PRESETS[lp?.config?.methodology || fallbackCfg?.methodology]?.label || "Loop";
  head.append(text("span", method, "genui-tag"), badge);
  card.append(head, text("strong", title || lp?.config?.name || method, "genui-title"));
  const meta = text("div", loopMonitorMeta(lp, fallbackCfg), "genui-live-meta");
  const sum = text(
    "p",
    lp?.last_summary || "Loop launched and running in this context.",
    "genui-summary genui-live-summary",
  );
  const actions = text("div", "", "genui-actions");
  const pauseBtn = text("button", lp?.status === "paused" ? "Resume" : "Pause", "genui-btn");
  pauseBtn.type = "button";
  pauseBtn.classList.add("genui-live-pause");
  pauseBtn.onclick = () => {
    const cur = lookupLoop(loopId);
    loopBridge?.controlLoop?.(loopId, cur?.status === "paused" ? "resume" : "pause");
  };
  const stopBtn = text("button", "Stop loop", "genui-btn genui-danger");
  stopBtn.type = "button";
  stopBtn.classList.add("genui-live-stop");
  stopBtn.onclick = () => loopBridge?.controlLoop?.(loopId, "stop");
  const openBtn = text("button", "Open Loops", "genui-btn");
  openBtn.type = "button";
  openBtn.onclick = () => loopBridge?.openLoopsPanel?.();
  actions.append(pauseBtn, stopBtn, openBtn);
  card.append(meta, sum, actions);
  return card;
}

function renderClarifyCard(spec, msg) {
  const answeredKey = "ace.genui.answered." + msg.id;
  const savedAnswers = localStorage.getItem(answeredKey);
  const counting = Boolean(current?.pending_clarification?.message_id === msg.id);
  const active = Boolean(msg.needs_input || counting);
  const closed = Boolean(savedAnswers || (!active && !msg._reopened));
  const form = document.createElement("form");
  form.dataset.msgId = String(msg.id);
  form.dataset.inputCard = "clarify";
  form.className = "genui-card genui-clarify" + (closed ? " is-done" : "") + (!closed && active ? " is-needs-input" : "");
  const head = text("div", "", "genui-head");
  const tagText = spec.badge || (/loop/i.test(spec.title || "") ? "Loop setup" : "Question");
  const badgeText = savedAnswers
    ? "Answered ✓"
    : closed
      ? "Closed"
      : counting
        ? "Auto-proceeding"
        : "Needs input";
  const badge = text("span", badgeText, "genui-status-badge");
  const headRight = text("div", "", "genui-head-badges");
  const stale = text("span", "May be superseded", "genui-stale-pill");
  stale.hidden = closed || !pendingInputFor(msg.id)?.superseded;
  headRight.append(stale, badge);
  head.append(text("span", tagText, "genui-tag"), headRight);
  form.append(head, text("strong", spec.title || "Clarify details", "genui-title"));
  if (spec.subtitle) form.append(text("p", spec.subtitle, "genui-summary"));

  form._syncInput = (latest) => {
    const nextCounting = Boolean(current?.pending_clarification?.message_id === latest.id);
    const nextActive = Boolean(latest.needs_input || nextCounting);
    const nextSaved = localStorage.getItem(answeredKey);
    const nextClosed = Boolean(nextSaved || (!nextActive && !latest._reopened));
    if (nextClosed !== closed || nextSaved !== savedAnswers || Boolean(latest.needs_input) !== Boolean(msg.needs_input)) {
      if (!nextClosed || form.dataset.edited !== "true" || !nextActive) {
        form.replaceWith(renderClarifyCard(spec, latest));
      }
      return;
    }
    badge.textContent = nextSaved ? "Answered ✓" : nextClosed ? "Closed" : nextCounting ? "Auto-proceeding" : "Needs input";
    stale.hidden = nextClosed || !pendingInputFor(latest.id)?.superseded;
    form.classList.toggle("is-needs-input", !nextClosed && nextActive);
  };

  if (savedAnswers) {
    const pre = text("div", savedAnswers, "genui-answered-summary");
    form.append(pre);
    return form;
  }

  if (closed) {
    const foot = text("div", "", "genui-closed-row");
    foot.append(text("span", "Resolved or superseded.", "genui-closed-note"));
    const reopen = text("button", "Show questions", "genui-reopen");
    reopen.type = "button";
    reopen.onclick = () => {
      msg._reopened = true;
      form.replaceWith(renderClarifyCard(spec, msg));
    };
    foot.append(reopen);
    form.append(foot);
    return form;
  }

  const questions = Array.isArray(spec.questions) ? spec.questions : [];
  const readers = [];
  for (let qi = 0; qi < questions.length; qi++) {
    const q = questions[qi] || {};
    const qId = String(q.id || "q" + qi);
    const qLabel = String(q.label || q.question || "Question " + (qi + 1));
    const qType = String(q.type || (Array.isArray(q.options) && q.options.length ? "choice" : "text"));
    const block = text("div", "", "genui-q");
    block.append(text("label", qLabel, "genui-q-label"));

    if (qType === "toggle") {
      let val = !!q.default;
      const sw = document.createElement("button");
      sw.type = "button";
      sw.className = "turn-switch genui-switch";
      sw.role = "switch";
      sw.setAttribute("aria-checked", String(val));
      const swCopy = text("span", "", "switch-copy");
      swCopy.append(text("strong", String(q.detail || "Enable")));
      sw.append(swCopy, document.createElement("i"));
      sw.onclick = () => {
        val = !val;
        sw.setAttribute("aria-checked", String(val));
      };
      block.append(sw);
      readers.push(() => ({ id: qId, label: qLabel, value: val ? "Yes" : "No", raw: val }));
    } else if (qType === "choice" || qType === "multi") {
      const isMulti = qType === "multi";
      const opts = Array.isArray(q.options) ? q.options : [];
      const selected = new Set(
        Array.isArray(q.default) ? q.default.map(String) : q.default ? [String(q.default)] : [],
      );
      if (!selected.size) {
        const rec = opts.find((o) => {
          if (typeof o === "object" && o?.recommended) return true;
          const lbl = typeof o === "string" ? o : String(o?.label ?? o?.value ?? "");
          return /\(recommended\)/i.test(lbl);
        });
        if (rec) {
          selected.add(typeof rec === "string" ? rec : String(rec.value ?? rec.label ?? ""));
        }
      }
      const optGrid = text("div", "", "genui-opt-grid");
      const buttons = [];
      for (const rawOpt of opts) {
        const val = typeof rawOpt === "string" ? rawOpt : String(rawOpt.value ?? rawOpt.label ?? "");
        const lbl = typeof rawOpt === "string" ? rawOpt : String(rawOpt.label ?? rawOpt.value ?? "");
        const det = typeof rawOpt === "object" && rawOpt?.detail ? String(rawOpt.detail) : "";
        const isRec =
          (typeof rawOpt === "object" && Boolean(rawOpt?.recommended)) || /\(recommended\)/i.test(lbl);
        const b = document.createElement("button");
        b.type = "button";
        b.className = "genui-opt" + (selected.has(val) ? " is-selected" : "") + (isRec ? " is-recommended" : "");
        b.dataset.value = val;
        b.setAttribute("aria-pressed", String(selected.has(val)));
        const headLine = text("span", "", "genui-opt-head");
        headLine.append(text("strong", lbl.replace(/\s*\(recommended\)\s*/i, " ").trim() || lbl));
        if (isRec) headLine.append(text("span", "Recommended", "genui-rec-badge"));
        b.append(headLine);
        if (det) b.append(text("small", det));
        b.onclick = () => {
          if (isMulti) {
            if (selected.has(val)) selected.delete(val);
            else selected.add(val);
          } else {
            selected.clear();
            selected.add(val);
          }
          for (const other of buttons) {
            const on = selected.has(other.dataset.value);
            other.classList.toggle("is-selected", on);
            other.setAttribute("aria-pressed", String(on));
          }
        };
        buttons.push(b);
        optGrid.append(b);
      }
      block.append(optGrid);
      let customInput = null;
      if (q.allow_custom !== false) {
        customInput = document.createElement("input");
        customInput.type = "text";
        customInput.className = "genui-input";
        customInput.placeholder = q.placeholder || "Or type a custom answer…";
        block.append(customInput);
      }
      readers.push(() => {
        const custom = customInput?.value.trim() || "";
        if (isMulti) {
          const vals = [...selected, ...(custom ? [custom] : [])];
          return { id: qId, label: qLabel, value: vals.join(", "), raw: vals };
        }
        const chosen = custom || [...selected][0] || "";
        return { id: qId, label: qLabel, value: chosen, raw: chosen };
      });
    } else {
      const inp = document.createElement("input");
      inp.type = "text";
      inp.className = "genui-input";
      inp.placeholder = q.placeholder || "Type your answer…";
      if (q.default) inp.value = String(q.default);
      block.append(inp);
      readers.push(() => {
        const v = inp.value.trim();
        return { id: qId, label: qLabel, value: v, raw: v };
      });
    }
    form.append(block);
  }

  const actions = text("div", "", "genui-actions");
  const isLoopClarify = Boolean(activeLoopConfig());
  const submit = text(
    "button",
    spec.submit_label || (isLoopClarify ? "Answer & Prepare Loop" : "Submit answers"),
    "genui-btn genui-primary",
  );
  submit.type = "submit";
  actions.append(submit);
  if (msg.needs_input) {
    const dismissBtn = text("button", "Dismiss", "genui-btn genui-dismiss");
    dismissBtn.type = "button";
    dismissBtn.title = "Mark this question as superseded without answering";
    dismissBtn.onclick = async () => {
      dismissBtn.disabled = true;
      await dismissNeedsInput(msg.id, msg.chat_id);
      dismissBtn.disabled = false;
    };
    actions.append(dismissBtn);
  }
  form.append(actions);

  form.onsubmit = async (e) => {
    e.preventDefault();
    if (busy) return;
    const answers = readers.map((fn) => fn()).filter((a) => a.value !== "");
    if (!answers.length) {
      notice("Choose or enter at least one answer.");
      return;
    }
    // Sync matching loop config answers onto the context automatically
    const curCfg = activeLoopConfig();
    if (curCfg) {
      const patch = { ...curCfg };
      let changed = false;
      for (const a of answers) {
        if (a.id === "verify_command" && typeof a.raw === "string" && a.raw) {
          patch.verify_command = a.raw;
          changed = true;
        } else if (a.id === "max_iterations" && Number(a.raw) > 0) {
          patch.max_iterations = Number(a.raw);
          patch.infinite = false;
          changed = true;
        } else if (a.id === "iteration_timeout_minutes" && typeof a.raw === "string" && validLoopTimeout(Number(a.raw))) {
          patch.iteration_timeout_minutes = Number(a.raw);
          changed = true;
        } else if (a.id === "infinite" && typeof a.raw === "boolean") {
          patch.infinite = a.raw;
          changed = true;
        } else if (a.id === "adversarial_review" && typeof a.raw === "boolean") {
          patch.adversarial_review = a.raw;
          changed = true;
        } else if (a.id === "isolate_worktree" && typeof a.raw === "boolean") {
          patch.isolate_worktree = a.raw;
          changed = true;
        }
      }
      if (changed) await persistLoopConfig(patch);
    }
    const summaryText = answers.map((a) => `- ${a.label}: ${a.value}`).join("\n");
    const reply = (curCfg ? "Loop setup answers:\n" : "Clarification answers:\n") + summaryText;
    submit.disabled = true;
    const ok = await submitMessage(reply, {
      taskId: msg.task_id,
      answerTo: msg.id,
      onAccepted: () => {
        localStorage.setItem(answeredKey, sharedWeb ? "Answer submitted." : summaryText);
        msg.needs_input = false;
      },
    });
    if (ok) {
      if (form.isConnected) form.replaceWith(renderClarifyCard(spec, msg));
    } else {
      submit.disabled = false;
    }
  };
  return form;
}

function renderLoopLaunchCard(spec, msg) {
  const savedLoopId = spec.loop_id || localStorage.getItem("ace.genui.loop." + msg.id) || null;
  const rawCfg = spec.config || {};
  if (savedLoopId) {
    return renderLiveLoopMonitor(savedLoopId, spec.title || rawCfg.name, rawCfg);
  }
  const baseCfg = {
    ...defaultLoopConfig(rawCfg.methodology || activeLoopConfig()?.methodology || "ralph_perpetual"),
    ...(activeLoopConfig() || {}),
    ...rawCfg,
  };
  const card = text("div", "", "genui-card genui-loop-launch");
  const head = text("div", "", "genui-head");
  const methodInfo = LOOP_PRESETS[baseCfg.methodology] || LOOP_PRESETS.ralph_perpetual;
  head.append(text("span", methodInfo.label, "genui-tag"), text("span", "Ready to launch", "genui-status-badge"));
  card.append(head, text("strong", spec.title || "Launch " + methodInfo.label, "genui-title"));
  if (spec.summary) card.append(text("p", spec.summary, "genui-summary"));

  const goalWrap = text("div", "", "genui-q");
  goalWrap.append(text("label", "Loop goal", "genui-q-label"));
  const goalInput = document.createElement("textarea");
  goalInput.className = "genui-textarea";
  goalInput.rows = 2;
  goalInput.value = String(rawCfg.goal || current?.title || "");
  goalWrap.append(goalInput);

  const verifyWrap = text("div", "", "genui-q");
  verifyWrap.append(text("label", "Verify command", "genui-q-label"));
  const verifyInput = document.createElement("input");
  verifyInput.type = "text";
  verifyInput.className = "genui-input";
  verifyInput.placeholder = "Optional shell verify gate (e.g. cargo test)";
  verifyInput.value = String(baseCfg.verify_command || "");
  verifyWrap.append(verifyInput);

  const row = text("div", "", "genui-row");
  const methodSel = document.createElement("select");
  methodSel.className = "genui-select";
  for (const [k, v] of Object.entries(LOOP_PRESETS)) {
    methodSel.append(new Option(v.label, k));
  }
  methodSel.value = LOOP_PRESETS[baseCfg.methodology] ? baseCfg.methodology : "ralph_perpetual";
  const iterInput = document.createElement("input");
  iterInput.type = "number";
  iterInput.min = "1";
  iterInput.max = "200";
  iterInput.className = "genui-input genui-iter";
  iterInput.value = String(baseCfg.max_iterations || 8);
  iterInput.disabled = !!baseCfg.infinite;
  row.append(methodSel, iterInput);

  const timeoutWrap = text("label", "", "genui-q");
  const timeoutSelect = document.createElement("select");
  timeoutSelect.className = "genui-select genui-loop-timeout";
  // An omitted setting inherits the chat choice. An explicit null restores the provider default.
  const proposedTimeout = baseCfg.iteration_timeout_minutes;
  setLoopTimeout(
    timeoutSelect,
    proposedTimeout === null || validLoopTimeout(proposedTimeout)
      ? proposedTimeout
      : activeLoopConfig()?.iteration_timeout_minutes,
  );
  timeoutWrap.append(text("span", "Agent time per iteration", "genui-q-label"), timeoutSelect);

  let inf = !!baseCfg.infinite;
  let rev = baseCfg.adversarial_review !== false;
  let iso = !!baseCfg.isolate_worktree;
  const chips = text("div", "", "genui-chip-row");
  const makeChip = (label, on, toggle) => {
    const b = text("button", label, "genui-chip" + (on ? " is-selected" : ""));
    b.type = "button";
    b.setAttribute("aria-pressed", String(on));
    b.onclick = () => {
      const next = toggle();
      b.classList.toggle("is-selected", next);
      b.setAttribute("aria-pressed", String(next));
    };
    return b;
  };
  chips.append(
    makeChip("Infinite", inf, () => {
      inf = !inf;
      iterInput.disabled = inf;
      return inf;
    }),
    makeChip("Adversarial review", rev, () => {
      rev = !rev;
      return rev;
    }),
    makeChip("Isolate worktree", iso, () => {
      iso = !iso;
      return iso;
    }),
  );

  const actions = text("div", "", "genui-actions");
  const startBtn = text("button", "Start Loop", "genui-btn genui-primary");
  startBtn.type = "button";
  const adjustBtn = text("button", "Adjust in chat", "genui-btn");
  adjustBtn.type = "button";
  adjustBtn.onclick = () => {
    input.focus();
  };
  startBtn.onclick = async () => {
    if (!current) return;
    const goal = goalInput.value.trim();
    if (!goal) {
      notice("Enter a loop goal before starting.");
      return;
    }
    const timeout = Number(timeoutSelect.value) || null;
    if (!canSetLoopTimeout(timeout)) {
      notice("Update the ACE host to set a time limit per iteration.");
      return;
    }
    startBtn.disabled = true;
    startBtn.textContent = "Starting…";
    try {
      const payload = {
        workspace_id: spaceFor(current)?.id,
        target: targetOf(target),
        name: rawCfg.name || undefined,
        goal,
        config: {
          methodology: methodSel.value,
          verify_command: verifyInput.value.trim() || null,
          infinite: inf,
          max_iterations: inf ? null : Math.max(1, Math.min(200, Number(iterInput.value) || 8)),
          iteration_timeout_minutes: timeout,
          breaker_threshold: baseCfg.breaker_threshold || 3,
          cooldown_secs: baseCfg.cooldown_secs || 3,
          adversarial_review: rev,
          isolate_worktree: iso,
          clarify_before_run: baseCfg.clarify_before_run !== false,
          active_loop_id: null,
        },
      };
      const res = await api("chats/" + current.id + "/loop/start", payload, "POST");
      if (res.chat) current = res.chat;
      if (res.loop) {
        localStorage.setItem("ace.genui.loop." + msg.id, res.loop.id);
        loopBridge?.upsertLoop?.(res.loop);
        syncLoopControls();
        renderContextLoopBanner();
        card.replaceWith(renderLiveLoopMonitor(res.loop.id, res.loop.config?.name, res.loop.config));
        notice("Started " + (LOOP_PRESETS[methodSel.value]?.label || "context") + " loop.");
      }
    } catch (e) {
      notice(e.message, true);
      startBtn.disabled = false;
      startBtn.textContent = "Start Loop";
    }
  };
  actions.append(startBtn, adjustBtn);
  card.append(goalWrap, verifyWrap, row, timeoutWrap, chips, actions);
  return card;
}

function renderPlanCard(spec, msg) {
  const doneKey = "ace.genui.plan." + msg.id;
  const approved = localStorage.getItem(doneKey);
  const active = Boolean(msg.needs_input);
  const closed = Boolean(approved || (!active && !msg._reopened));
  const card = text("div", "", "genui-card genui-plan" + (closed ? " is-done" : "") + (!closed && active ? " is-needs-input" : ""));
  card.dataset.msgId = String(msg.id);
  card.dataset.inputCard = "plan";
  const head = text("div", "", "genui-head");
  const headRight = text("div", "", "genui-head-badges");
  const stale = text("span", "May be superseded", "genui-stale-pill");
  stale.hidden = closed || !pendingInputFor(msg.id)?.superseded;
  const badge = text("span", approved ? "Approved ✓" : closed ? "Closed" : "Review plan", "genui-status-badge");
  headRight.append(stale, badge);
  head.append(text("span", spec.badge || "Plan", "genui-tag"), headRight);
  card.append(head, text("strong", spec.title || "Proposed plan", "genui-title"));
  if (spec.summary) card.append(text("p", spec.summary, "genui-summary"));

  card._syncInput = (latest) => {
    const nextApproved = localStorage.getItem(doneKey);
    const nextActive = Boolean(latest.needs_input);
    const nextClosed = Boolean(nextApproved || (!nextActive && !latest._reopened));
    if (nextClosed !== closed || nextApproved !== approved || Boolean(latest.needs_input) !== Boolean(msg.needs_input)) {
      card.replaceWith(renderPlanCard(spec, latest));
      return;
    }
    stale.hidden = nextClosed || !pendingInputFor(latest.id)?.superseded;
    card.classList.toggle("is-needs-input", !nextClosed && nextActive);
  };

  const steps = Array.isArray(spec.steps) ? spec.steps : [];
  if (steps.length) {
    const listEl = text("ol", "", "genui-steps");
    steps.forEach((st, idx) => {
      const li = document.createElement("li");
      li.className = "genui-step";
      const row = text("div", "", "genui-step-head");
      row.append(text("span", String(idx + 1), "genui-step-num"), text("strong", String(st.title || "Step " + (idx + 1))));
      if (st.risk) {
        row.append(text("span", String(st.risk), "genui-sev genui-sev-" + String(st.risk).toLowerCase()));
      }
      if (st.estimate) row.append(text("small", String(st.estimate), "genui-est"));
      li.append(row);
      if (st.detail) li.append(text("p", String(st.detail), "genui-step-detail"));
      if (Array.isArray(st.files) && st.files.length) {
        const files = text("div", "", "genui-file-row");
        for (const f of st.files.slice(0, 6)) files.append(text("span", String(f), "md-file-chip"));
        li.append(files);
      }
      listEl.append(li);
    });
    card.append(listEl);
  }

  if (!closed) {
    const actions = text("div", "", "genui-actions");
    const approveBtn = text("button", spec.approve_label || "Approve plan", "genui-btn genui-primary");
    approveBtn.type = "button";
    approveBtn.onclick = async () => {
      if (busy) return;
      approveBtn.disabled = true;
      const ok = await submitMessage(spec.approve_prompt || "Approved plan — go ahead and execute it.", {
        taskId: msg.task_id,
        answerTo: msg.id,
        onAccepted: () => {
          localStorage.setItem(doneKey, "1");
          msg.needs_input = false;
        },
      });
      if (ok) {
        if (card.isConnected) card.replaceWith(renderPlanCard(spec, msg));
      } else approveBtn.disabled = false;
    };
    const editBtn = text("button", "Request changes", "genui-btn");
    editBtn.type = "button";
    editBtn.onclick = () => input.focus();
    actions.append(approveBtn, editBtn);
    if (msg.needs_input) {
      const dismissBtn = text("button", "Dismiss", "genui-btn genui-dismiss");
      dismissBtn.type = "button";
      dismissBtn.title = "Dismiss this plan prompt without replying";
      dismissBtn.onclick = async () => {
        dismissBtn.disabled = true;
        await dismissNeedsInput(msg.id, msg.chat_id);
        dismissBtn.disabled = false;
      };
      actions.append(dismissBtn);
    }
    card.append(actions);
  } else if (!approved) {
    const foot = text("div", "", "genui-closed-row");
    const reopen = text("button", "Show actions", "genui-reopen");
    reopen.type = "button";
    reopen.onclick = () => {
      msg._reopened = true;
      card.replaceWith(renderPlanCard(spec, msg));
    };
    foot.append(reopen);
    card.append(foot);
  }
  return card;
}

function decisionOptionName(opt) {
  if (typeof opt === "string") {
    const s = opt.trim();
    return s || "Option";
  }
  for (const key of ["name", "title", "label"]) {
    const val = opt?.[key];
    if (typeof val === "string" && val.trim()) return val.trim();
  }
  return "Option";
}

function decisionOptionSummary(opt, spec) {
  if (!opt || typeof opt !== "object") return "";
  const candidates = opt.recommended
    ? [opt.recommended_summary, spec?.recommended_summary, opt.summary, opt.description]
    : [opt.summary, opt.description];
  for (const val of candidates) {
    if (typeof val === "string" && val.trim()) return val.trim();
  }
  return "";
}

function renderDecisionCard(spec, msg) {
  const pickKey = "ace.genui.pick." + msg.id;
  const opts = Array.isArray(spec.options) ? spec.options : [];
  const approval = spec.requires_approval || opts.some((o) => o?.requires_approval);
  const counting = Boolean(current?.pending_clarification?.message_id === msg.id);
  const active = Boolean(msg.needs_input || counting);
  const picked = approval && msg.needs_input ? null : localStorage.getItem(pickKey);
  const closed = Boolean(
    picked ||
      (approval ? !msg.needs_input || msg.timed_approval : !active && !msg._reopened),
  );
  const card = text(
    "div",
    "",
    "genui-card genui-decision" + (closed ? " is-done" : "") + (!closed && active ? " is-needs-input" : ""),
  );
  card.dataset.msgId = String(msg.id);
  card.dataset.inputCard = "decision";
  if (approval) card.dataset.approval = msg.id;
  const head = text("div", "", "genui-head");
  const headRight = text("div", "", "genui-head-badges");
  const stale = text("span", "May be superseded", "genui-stale-pill");
  stale.hidden = closed || !pendingInputFor(msg.id)?.superseded;
  const statusText = picked
    ? "Selected: " + picked
    : closed
      ? approval
        ? msg.timed_approval
          ? "Closed"
          : "Answered"
        : "Closed"
      : counting && current?.pending_clarification?.approved
        ? "Auto-approving"
        : counting
          ? "Auto-proceeding"
          : "Pick an option";
  const badge = text("span", statusText, "genui-status-badge");
  badge.setAttribute("role", "status");
  headRight.append(stale, badge);
  head.append(text("span", approval ? "Approval required" : spec.badge || "Decision", "genui-tag"), headRight);
  card.append(head, text("strong", spec.title || "Choose an approach", "genui-title"));
  if (spec.summary) card.append(text("p", spec.summary, "genui-summary"));

  function syncSending() {
    const pending = pendingDecisions.get(msg.id);
    if (pending) {
      if (!card.hasAttribute("aria-busy")) {
        card.setAttribute("aria-busy", "true");
        badge.textContent = "Sending " + pending.name + "…";
        for (const button of card.querySelectorAll("button")) button.disabled = true;
      }
      return true;
    }
    if (card.hasAttribute("aria-busy")) {
      card.removeAttribute("aria-busy");
      for (const button of card.querySelectorAll("button")) button.disabled = false;
    }
    return false;
  }

  card._syncInput = (latest) => {
    if (syncSending()) return;
    const nextCounting = Boolean(current?.pending_clarification?.message_id === latest.id);
    const nextActive = Boolean(latest.needs_input || nextCounting);
    const nextPicked = approval && latest.needs_input ? null : localStorage.getItem(pickKey);
    const nextClosed = Boolean(
      nextPicked ||
        (approval ? !latest.needs_input || latest.timed_approval : !nextActive && !latest._reopened),
    );
    if (nextClosed !== closed || nextPicked !== picked || Boolean(latest.needs_input) !== Boolean(msg.needs_input)) {
      card.replaceWith(renderDecisionCard(spec, latest));
      return;
    }
    badge.textContent = nextPicked
      ? "Selected: " + nextPicked
      : nextClosed
        ? approval
          ? latest.timed_approval
            ? "Closed"
            : "Answered"
          : "Closed"
        : nextCounting && current?.pending_clarification?.approved
          ? "Auto-approving"
          : nextCounting
            ? "Auto-proceeding"
            : "Pick an option";
    stale.hidden = nextClosed || !pendingInputFor(latest.id)?.superseded;
    card.classList.toggle("is-needs-input", !nextClosed && nextActive);
  };

  const compact =
    opts.length <= 3 &&
    opts.every((o) => !(Array.isArray(o?.pros) && o.pros.length) && !(Array.isArray(o?.cons) && o.cons.length));
  if (compact) card.classList.add("genui-decision-compact");
  const grid = text("div", "", "genui-dec-grid");
  const sharedActions = compact && !closed ? text("div", "", "genui-actions genui-dec-actions") : null;
  for (const opt of opts) {
    const name = decisionOptionName(opt);
    const summary = decisionOptionSummary(opt, spec);
    const recommended = Boolean(opt && typeof opt === "object" && opt.recommended);
    const isSimpleAction = compact && !closed && !summary && !recommended;
    const box = text(
      "div",
      "",
      "genui-dec-opt" + (picked === name ? " is-selected" : "") + (isSimpleAction ? " is-simple-action" : ""),
    );
    const top = text("div", "", "genui-dec-top");
    top.append(text("strong", name));
    if (recommended) top.append(text("span", "Recommended", "genui-rec"));
    box.append(top);
    if (summary && (!spec.summary || String(summary).trim() !== String(spec.summary).trim())) {
      box.append(text("p", String(summary), "genui-step-detail"));
    }
    if (Array.isArray(opt?.pros) && opt.pros.length) {
      for (const p of opt.pros.slice(0, 4)) box.append(text("div", "+ " + String(p), "genui-pro"));
    }
    if (Array.isArray(opt?.cons) && opt.cons.length) {
      for (const c of opt.cons.slice(0, 4)) box.append(text("div", "− " + String(c), "genui-con"));
    }
    if (!closed) {
      const btn = text("button", name, "genui-btn" + (recommended ? " genui-primary" : ""));
      btn.type = "button";
      btn.setAttribute("aria-label", "Choose " + name);
      btn.onclick = async () => {
        if (pendingDecisions.has(msg.id) || current?.id !== msg.chat_id) return;
        await submitMessage(opt?.prompt || `Go with ${name}.`, {
          taskId: msg.task_id,
          answerTo: msg.id,
          decision: { chatId: msg.chat_id, name },
          onAccepted: () => {
            localStorage.setItem(pickKey, name);
            msg.needs_input = false;
          },
        });
      };
      const targetActions = sharedActions || text("div", "", "genui-opt-actions");
      targetActions.append(btn);
      if (!sharedActions) box.append(targetActions);
    }
    if (!isSimpleAction) grid.append(box);
  }
  if (grid.childElementCount) card.append(grid);
  if (sharedActions && sharedActions.childElementCount) {
    if (msg.needs_input) {
      const dismissBtn = text("button", "Dismiss", "genui-btn genui-dismiss");
      dismissBtn.type = "button";
      dismissBtn.title = "Dismiss this decision prompt as superseded or no longer needed";
      dismissBtn.onclick = async () => {
        dismissBtn.disabled = true;
        await dismissNeedsInput(msg.id, msg.chat_id);
        dismissBtn.disabled = false;
      };
      sharedActions.append(dismissBtn);
    }
    card.append(sharedActions);
  } else if (!closed && msg.needs_input) {
    const foot = text("div", "", "genui-actions genui-dec-footer");
    const dismissBtn = text("button", "Dismiss", "genui-btn genui-dismiss");
    dismissBtn.type = "button";
    dismissBtn.title = "Dismiss this decision prompt as superseded or no longer needed";
    dismissBtn.onclick = async () => {
      dismissBtn.disabled = true;
      await dismissNeedsInput(msg.id, msg.chat_id);
      dismissBtn.disabled = false;
    };
    foot.append(dismissBtn);
    card.append(foot);
  } else if (closed && !approval && !picked && !msg.timed_approval) {
    const foot = text("div", "", "genui-closed-row");
    const reopen = text("button", "Show options", "genui-reopen");
    reopen.type = "button";
    reopen.onclick = () => {
      msg._reopened = true;
      card.replaceWith(renderDecisionCard(spec, msg));
    };
    foot.append(reopen);
    card.append(foot);
  }
  syncSending();
  return card;
}

function renderFindingsCard(spec, msg) {
  const card = text("div", "", "genui-card genui-findings");
  const items = Array.isArray(spec.items) ? spec.items : [];
  const head = text("div", "", "genui-head");
  head.append(
    text("span", spec.badge || "Findings", "genui-tag"),
    text("span", items.length + (items.length === 1 ? " item" : " items"), "genui-status-badge"),
  );
  card.append(head, text("strong", spec.title || "Review findings", "genui-title"));
  if (spec.summary) card.append(text("p", spec.summary, "genui-summary"));

  const listEl = text("div", "", "genui-finding-list");
  for (const item of items) {
    const sev = String(item?.severity || "info").toLowerCase();
    const row = text("div", "", "genui-finding");
    const top = text("div", "", "genui-finding-head");
    top.append(text("span", sev, "genui-sev genui-sev-" + sev), text("strong", String(item?.title || "Issue")));
    if (item?.file) {
      const loc = item.line ? `${item.file}:${item.line}` : String(item.file);
      top.append(text("span", loc, "md-file-chip"));
    }
    row.append(top);
    if (item?.detail) row.append(text("p", String(item.detail), "genui-step-detail"));
    if (item?.fix) row.append(text("p", "Fix: " + String(item.fix), "genui-finding-fix"));
    const fixBtn = text("button", "Fix this", "genui-btn genui-btn-sm");
    fixBtn.type = "button";
    fixBtn.onclick = () => {
      if (busy) return;
      const loc = item?.file ? ` (${item.file}${item.line ? ":" + item.line : ""})` : "";
      submitMessage(`Fix this finding: ${item?.title || "issue"}${loc}${item?.fix ? ". " + item.fix : ""}`, {
        taskId: msg.task_id,
      });
    };
    row.append(fixBtn);
    listEl.append(row);
  }
  card.append(listEl);
  if (items.length > 1) {
    const actions = text("div", "", "genui-actions");
    const fixAll = text("button", "Fix all findings", "genui-btn genui-primary");
    fixAll.type = "button";
    fixAll.onclick = () => {
      if (busy) return;
      submitMessage("Fix all findings listed above and verify the changes.", { taskId: msg.task_id });
    };
    actions.append(fixAll);
    card.append(actions);
  }
  return card;
}

function renderGeneralCard(spec, msg) {
  const card = text("div", "", "genui-card genui-general");
  const head = text("div", "", "genui-head");
  head.append(text("span", spec.badge || "Summary", "genui-tag"));
  if (spec.status) head.append(text("span", String(spec.status), "genui-status-badge"));
  card.append(head);
  if (spec.title) card.append(text("strong", String(spec.title), "genui-title"));
  if (spec.summary) card.append(text("p", String(spec.summary), "genui-summary"));

  if (Array.isArray(spec.metrics) && spec.metrics.length) {
    const grid = text("div", "", "genui-metrics");
    for (const m of spec.metrics.slice(0, 6)) {
      const tile = text("div", "", "genui-metric" + (m.tone ? " tone-" + String(m.tone) : ""));
      tile.append(text("small", String(m.label || "")), text("strong", String(m.value ?? "")));
      if (m.note) tile.append(text("span", String(m.note)));
      grid.append(tile);
    }
    card.append(grid);
  }
  if (spec.facts && typeof spec.facts === "object" && !Array.isArray(spec.facts)) {
    const dl = text("dl", "", "genui-kv");
    for (const [k, v] of Object.entries(spec.facts)) {
      dl.append(text("dt", String(k)), text("dd", String(v ?? "")));
    }
    card.append(dl);
  }
  if (Array.isArray(spec.steps) && spec.steps.length) {
    const listEl = text("div", "", "genui-checklist");
    for (const st of spec.steps) {
      const row = text("div", "", "genui-check-row status-" + String(st.status || "pending"));
      const dot = text("span", st.status === "done" ? "✓" : st.status === "blocked" ? "!" : "•", "genui-check-dot");
      const copy = text("div", "", "genui-check-copy");
      copy.append(text("strong", String(st.title || "")));
      if (st.detail) copy.append(text("small", String(st.detail)));
      row.append(dot, copy);
      listEl.append(row);
    }
    card.append(listEl);
  }
  if (spec.callout?.text) {
    card.append(
      text(
        "div",
        String(spec.callout.text),
        "genui-callout tone-" + String(spec.callout.tone || "info"),
      ),
    );
  }
  if (Array.isArray(spec.actions) && spec.actions.length) {
    const actions = text("div", "", "genui-actions");
    for (const act of spec.actions.slice(0, 5)) {
      const btn = text("button", String(act.label || "Run"), "genui-btn" + (act.primary ? " genui-primary" : ""));
      btn.type = "button";
      btn.onclick = async () => {
        if (act.copy) {
          try {
            await navigator.clipboard?.writeText(String(act.copy));
            notice("Copied to clipboard.");
          } catch {}
        } else if (act.prompt && !busy) {
          submitMessage(String(act.prompt), { taskId: msg.task_id });
        }
      };
      actions.append(btn);
    }
    card.append(actions);
  }
  return card;
}

function renderAceUiBlock(codeText, msg) {
  let spec;
  try {
    spec = JSON.parse(codeText);
  } catch {
    return null;
  }
  if (!spec || typeof spec !== "object") return null;
  if (spec.kind === "clarify") return renderClarifyCard(spec, msg);
  if (spec.kind === "loop_launch") return renderLoopLaunchCard(spec, msg);
  if (spec.kind === "plan") return renderPlanCard(spec, msg);
  if (spec.kind === "decision") return renderDecisionCard(spec, msg);
  if (spec.kind === "findings") return renderFindingsCard(spec, msg);
  if (spec.kind === "card" || spec.kind === "actions") return renderGeneralCard(spec, msg);
  return null;
}

// Keep the original provider text for history, the task timeline and delta offsets.
// Only shorten the stock introduction at the very start of an agent reply.
function replyText(raw, streaming = false) {
  const text = raw || "";
  const intro = /^(I['’]ll|I will) use (?:the )?(`?)ace[- ]controller\2 skill(?=\s|\.|$)/i.exec(text);
  if (!intro) return text;
  const rest = text.slice(intro[0].length);
  if (/^ to \S/.test(rest)) return intro[1] + rest.slice(3);
  if (/^\.\s+\S/.test(rest)) return rest.slice(1).trimStart();
  // Wait for the action before sending a standalone announcement to speech.
  if (streaming && /^(?:\.?\s*| t| to ?)$/.test(rest)) return "";
  return text;
}

function prepareSpeechText(raw, { maxChars = 1400 } = {}) {
  let s = String(raw || "");
  if (!s.trim()) return "";
  // Extract readable summary from ace-ui cards if present so Voice Mode reads prompts naturally
  const uiSummaries = [];
  const withoutUi = s.replace(/```(?:ace-ui|ace-loop)\s*([\s\S]*?)```/g, (_, body) => {
    try {
      const spec = JSON.parse(body);
      const parts = [spec.title, spec.subtitle || spec.summary].filter(Boolean);
      if (parts.length) uiSummaries.push(parts.join(". "));
    } catch {}
    return " ";
  });
  const withoutCode = withoutUi.replace(/```[\s\S]*?```/g, "\nCode block omitted.\n");
  s = withoutCode
    .replace(/!\[([^\]]*)\]\([^)]*\)/g, (_, alt) => (alt ? alt.trim() : ""))
    .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
    .replace(/https?:\/\/\S+/gi, "a link")
    .replace(/^\|?[\s:-]+(?:\|[\s:-]+)+\|?$/gm, " ")
    .replace(/\|/g, ", ")
    .replace(/^[ \t]*#{1,6}[ \t]*/gm, "")
    .replace(/^[ \t]*>[ \t]?/gm, "")
    .replace(/^[ \t]*[-*+][ \t]+/gm, "")
    .replace(/[*_`~]/g, "")
    .replace(/\r?\n+/g, " ")
    .replace(/\s+/g, " ")
    .trim();
  if (!s && uiSummaries.length) s = uiSummaries.join(" ");
  if (!s) return "";
  if (s.length <= maxChars) return s;
  const slice = s.slice(0, maxChars);
  const boundary = Math.max(slice.lastIndexOf(". "), slice.lastIndexOf("! "), slice.lastIndexOf("? "));
  if (boundary > maxChars * 0.55) return slice.slice(0, boundary + 1).trim();
  const space = slice.lastIndexOf(" ");
  return (space > maxChars * 0.6 ? slice.slice(0, space) : slice).trim() + "…";
}

function syncSpeakButtons(info) {
  syncThinkingTone();
  const activeId = typeof info === "string" || info === null ? info : info?.sourceId || null;
  const paused = typeof info === "object" && info !== null ? !!info.paused : false;
  document.querySelectorAll("button.speak-msg").forEach((btn) => {
    const active = !!activeId && btn.dataset.speakId === activeId;
    btn.classList.toggle("is-speaking", active && !paused);
    btn.setAttribute("aria-pressed", String(active));
    btn.setAttribute("aria-label", active ? "Stop reading" : "Read aloud");
    btn.title = active ? "Stop reading" : "Read aloud";
    btn.innerHTML = icon(active ? "stop" : "volume") + "<span>" + (active ? "Stop" : "Listen") + "</span>";
  });
  document.querySelectorAll("button.pause-msg").forEach((btn) => {
    const active = !!activeId && btn.dataset.speakId === activeId;
    btn.hidden = !active;
    btn.classList.toggle("is-paused", active && paused);
    btn.setAttribute("aria-pressed", String(active && paused));
    btn.setAttribute("aria-label", paused ? "Resume reading" : "Pause reading");
    btn.title = paused ? "Resume reading" : "Pause reading";
    btn.innerHTML = icon(paused ? "play" : "pause") + "<span>" + (paused ? "Resume" : "Pause") + "</span>";
  });
  if (voiceMode && (voicePhase === "speaking" || voicePhase === "paused")) {
    const nextPhase = activeId ? (paused ? "paused" : "speaking") : voicePhase;
    if (nextPhase !== voicePhase) {
      voicePhase = nextPhase;
      renderVoiceBar(paused ? "Speech paused · tap Resume" : lastVoiceBarDetail);
    }
  }
}

function speakButton(m) {
  const btn = document.createElement("button");
  const sourceId = "msg-" + m.id;
  btn.type = "button";
  btn.className = "speak-msg";
  btn.dataset.speakId = sourceId;
  const isActive = voiceBridge?.getSpeakingId?.() === sourceId;
  const isPaused = isActive && !!voiceBridge?.isSpeechPaused?.();
  btn.classList.toggle("is-speaking", isActive && !isPaused);
  btn.setAttribute("aria-pressed", String(isActive));
  btn.setAttribute("aria-label", isActive ? "Stop reading" : "Read aloud");
  btn.title = isActive ? "Stop reading" : "Read aloud";
  btn.innerHTML = icon(isActive ? "stop" : "volume") + "<span>" + (isActive ? "Stop" : "Listen") + "</span>";
  btn.onclick = async () => {
    if (!voiceBridge) return;
    if (voiceBridge.getSpeakingId?.() === sourceId) {
      resetStreamVoice({ abort: false });
      voiceBridge.stopSpeaking();
      if (voiceMode && (voicePhase === "speaking" || voicePhase === "paused")) {
        voicePhase = "standby";
        renderVoiceBar("Stopped · tap Speak");
      }
      return;
    }
    clearTimeout(voiceAutoTimer);
    resetStreamVoice({ abort: false });
    if (voiceBridge.isListening?.()) voiceBridge.stopListening();
    const spoken = prepareSpeechText(replyText(m.text) || m.error || "", { maxChars: 2800 });
    if (!spoken) {
      notice("Nothing readable in this message.");
      return;
    }
    voiceSpeakingManual = true;
    if (voiceMode) {
      voicePhase = "speaking";
      renderVoiceBar("Reading message aloud…");
    }
    try {
      await voiceBridge.speakText(spoken, { sourceId });
    } finally {
      voiceSpeakingManual = false;
      if (voiceMode && (voicePhase === "speaking" || voicePhase === "paused")) {
        voicePhase = "standby";
        renderVoiceBar();
      }
    }
  };
  return btn;
}

function pauseButton(m) {
  const btn = document.createElement("button");
  const sourceId = "msg-" + m.id;
  btn.type = "button";
  btn.className = "pause-msg";
  btn.dataset.speakId = sourceId;
  const isActive = voiceBridge?.getSpeakingId?.() === sourceId;
  const isPaused = isActive && !!voiceBridge?.isSpeechPaused?.();
  btn.hidden = !isActive;
  btn.classList.toggle("is-paused", isPaused);
  btn.setAttribute("aria-pressed", String(isPaused));
  btn.setAttribute("aria-label", isPaused ? "Resume reading" : "Pause reading");
  btn.title = isPaused ? "Resume reading" : "Pause reading";
  btn.innerHTML = icon(isPaused ? "play" : "pause") + "<span>" + (isPaused ? "Resume" : "Pause") + "</span>";
  btn.onclick = () => {
    if (voiceBridge?.getSpeakingId?.() === sourceId) {
      voiceBridge.togglePauseSpeaking?.();
    }
  };
  return btn;
}

function resetStreamVoice({ abort = false } = {}) {
  clearTimeout(streamVoice?.boundaryTimer);
  if (abort && streamVoice?.stream) {
    streamVoice.stream.abort();
  }
  streamVoice = null;
}

function hasBalancedDelimiters(text) {
  let brackets = 0;
  let parens = 0;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (ch === "[") brackets++;
    else if (ch === "]" && brackets > 0) brackets--;
    else if (ch === "(") parens++;
    else if (ch === ")" && parens > 0) parens--;
  }
  return brackets === 0 && parens === 0;
}

function extractStreamingSegments(fullText, feeder, flush = false, settled = false) {
  const segments = [];
  const src = String(fullText || "");
  while (feeder.cursor < src.length) {
    if (feeder.inCodeFence) {
      const closeIdx = src.indexOf("```", feeder.cursor);
      if (closeIdx === -1) break;
      feeder.cursor = closeIdx + 3;
      if (src[feeder.cursor] === "\r") feeder.cursor++;
      if (src[feeder.cursor] === "\n") feeder.cursor++;
      feeder.inCodeFence = false;
      continue;
    }

    const tail = src.slice(feeder.cursor);
    const fenceIdx = tail.indexOf("```");
    if (fenceIdx !== -1) {
      const before = tail.slice(0, fenceIdx).trim();
      if (before) segments.push(before);
      const afterOpen = tail.indexOf("\n", fenceIdx + 3);
      if (afterOpen === -1) {
        feeder.cursor += fenceIdx;
        if (!flush) break;
        feeder.cursor = src.length;
        feeder.inCodeFence = true;
        break;
      }
      feeder.cursor += afterOpen + 1;
      feeder.inCodeFence = true;
      continue;
    }

    if (flush) {
      const rest = tail.trim();
      if (rest) segments.push(rest);
      feeder.cursor = src.length;
      break;
    }

    let cut = -1;
    const paraIdx = tail.indexOf("\n\n");
    if (paraIdx !== -1) {
      const candidate = tail.slice(0, paraIdx);
      if (hasBalancedDelimiters(candidate)) cut = paraIdx + 2;
    }
    if (cut === -1) {
      const re = /[.!?…]["'”’)\]]*(?=\s|$)/g;
      let match;
      while ((match = re.exec(tail))) {
        const end = match.index + match[0].length;
        if (end === tail.length && !settled) break;
        const candidate = tail.slice(0, end);
        // Short conversational answers are useful immediately. Avoid
        // breaking a list number, initial, title or unfinished link.
        if (/(?:^|\s)(?:\d+|[A-Z]|Mr|Mrs|Ms|Dr|Prof|e\.g|i\.e)\.$/u.test(candidate)) continue;
        if (hasBalancedDelimiters(candidate)) {
          cut = end;
          break;
        }
      }
    }
    if (cut === -1 && tail.length >= 220) {
      const windowSlice = tail.slice(0, 210);
      const soft = Math.max(
        windowSlice.lastIndexOf("\n"),
        windowSlice.lastIndexOf("; "),
        windowSlice.lastIndexOf(": "),
        windowSlice.lastIndexOf(", "),
        windowSlice.lastIndexOf(" "),
      );
      if (soft >= 110 && hasBalancedDelimiters(tail.slice(0, soft + 1))) {
        cut = soft + 1;
      }
    }
    if (cut === -1) break;
    const piece = tail.slice(0, cut).trim();
    if (piece) segments.push(piece);
    feeder.cursor += cut;
    while (feeder.cursor < src.length && /\s/.test(src[feeder.cursor])) feeder.cursor++;
  }
  return segments;
}

function feedStreamingVoice(msg, flush = false, settled = false) {
  if (!voiceMode || voiceSpeakingManual || !msg || msg.task_id || msg.id === voicePlanMessage ||
      msg.role !== "assistant" || !current || !voiceBridge?.beginSpeechStream) {
    return;
  }
  if (streamVoice && (streamVoice.chatId !== current.id || streamVoice.messageId !== msg.id)) {
    resetStreamVoice({ abort: false });
  }
  if (!streamVoice) {
    streamVoice = {
      chatId: current.id,
      messageId: msg.id,
      cursor: 0,
      inCodeFence: false,
      stream: null,
      pushedCount: 0,
    };
  }
  // If the user already barged in / stopped this stream, don't restart speaking for the same message.
  if (streamVoice.stream && !streamVoice.stream.isActive()) return;

  const feeder = streamVoice;
  clearTimeout(feeder.boundaryTimer);
  const text = replyText(msg.text, !flush);
  const segments = extractStreamingSegments(text, feeder, flush, settled);
  // Providers often end a delta on punctuation without the following
  // space. Give split tokens a moment to arrive before speaking the lead.
  if (!flush && !settled && !feeder.pushedCount && !segments.length &&
      !feeder.inCodeFence && /[.!?…]["'”’)\]]*$/.test(text)) {
    feeder.boundaryTimer = setTimeout(() => {
      if (streamVoice === feeder && current?.id === feeder.chatId) feedStreamingVoice(msg, false, true);
    }, 90);
  }
  for (const seg of segments) {
    const clean = prepareSpeechText(seg, { maxChars: 600 });
    if (!clean) continue;
    if (!streamVoice.stream) {
      if (voiceBridge.isListening()) voiceBridge.stopListening();
      streamVoice.stream = voiceBridge.beginSpeechStream({
        sourceId: "msg-" + msg.id,
        conversational: true,
        onChunkStart: (chunk) => {
          if (!voiceMode || voiceSpeakingManual) return;
          const preview = chunk.length > 96 ? chunk.slice(0, 95) + "…" : chunk;
          lastVoiceBarDetail = preview;
          voicePhase = voiceBridge.isSpeechPaused?.() ? "paused" : "speaking";
          renderVoiceBar(voicePhase === "paused" ? "Speech paused · tap Resume" : preview);
        },
      });
    }
    if (!streamVoice.stream.isActive()) break;
    streamVoice.pushedCount++;
    streamVoice.stream.push(clean);
    if (voicePhase !== "paused") {
      voicePhase = "speaking";
      const preview = clean.length > 96 ? clean.slice(0, 95) + "…" : clean;
      if (!lastVoiceBarDetail) lastVoiceBarDetail = preview;
      renderVoiceBar(lastVoiceBarDetail);
    }
  }
}

// The oldest active pass can be a worker. It should never hold the mic
// closed or take over speech from a newer main-chat question.
function voiceReplyId(chat = current) {
  if (!chat?.active_message) return null;
  const ids = chat.active_messages?.length ? chat.active_messages : [chat.active_message];
  if (chat.active_subagents >= ids.length) return null;
  return ids.find(id => id !== voicePlanMessage && !messages.find(m => m.id === id)?.task_id) ?? null;
}

function syncThinkingTone() {
  thinkingTone?.setActive(
    live && !document.hidden && voicePhase === "thinking" && !!voiceReplyId() &&
    !voiceBridge.isListening() && !voiceBridge.getSpeakingId(),
  );
}
document.addEventListener("visibilitychange", syncThinkingTone);
window.addEventListener("pagehide", () => thinkingTone?.setActive(false));
window.addEventListener("pageshow", syncThinkingTone);

function renderVoiceBar(detail = "") {
  syncThinkingTone();
  const btn = $("voiceModeBtn");
  const bar = $("voiceModeBar");
  if (btn) {
    btn.setAttribute("aria-pressed", String(voiceMode));
    btn.classList.toggle("active", voiceMode);
    btn.title = voiceMode
      ? "Exit hands-free voice mode"
      : "Hands-free voice mode: auto-send, stream-speak replies, and keep listening";
  }
  if (!bar) return;
  bar.hidden = !voiceMode;
  bar.dataset.phase = voiceMode ? voicePhase : "off";
  const mute = $("voiceModeMute");
  const mic = $("voiceToggleBtn");
  const micLabel = voiceMuted ? "Unmute microphone" : "Mute microphone";
  mute.setAttribute("aria-pressed", String(voiceMuted));
  mute.setAttribute("aria-label", micLabel);
  $("voiceMuteLabel").textContent = voiceMuted ? "Unmute" : "Mute";
  mic.setAttribute("aria-label", voiceMode ? micLabel : "Dictate message");
  const micIcon = voiceMuted ? "micOff" : "mic";
  if (mic.dataset.icon !== micIcon) {
    mic.dataset.icon = micIcon;
    mic.innerHTML = icon(micIcon);
  }
  if (!voiceMode) return;
  const labels = {
    listening: "Listening",
    sending: "Sending",
    thinking: "Thinking",
    speaking: "Speaking",
    paused: "Paused",
    standby: voiceMuted ? "Mic muted" : "Voice ready",
  };
  const defaults = {
    listening: "Speak now — sends automatically",
    sending: "Sending to agent…",
    thinking: "Speaking live as reply streams…",
    speaking: "Tap Pause or Interrupt",
    paused: "Speech paused · tap Resume",
    standby: "Tap Speak to talk",
  };
  $("voiceModeLabel").textContent = labels[voicePhase] || "Voice mode";
  $("voiceModeTranscript").textContent = voiceMuted && voicePhase === "standby"
    ? "Unmute to talk" : detail || defaults[voicePhase] || "";
  const pauseBtn = $("voiceModePause");
  const act = $("voiceModeAction");
  if (pauseBtn) {
    const showPause = voicePhase === "speaking" || voicePhase === "paused";
    pauseBtn.hidden = !showPause;
    pauseBtn.textContent = voicePhase === "paused" ? "Resume" : "Pause";
    pauseBtn.setAttribute("aria-pressed", String(voicePhase === "paused"));
  }
  if (voicePhase === "speaking" || voicePhase === "paused") {
    act.hidden = false;
    act.textContent = voiceMuted ? "Stop" : "Interrupt";
  } else if (voicePhase === "standby" && !voiceMuted) {
    act.hidden = false;
    act.textContent = "Speak";
  } else {
    act.hidden = true;
  }
}

function beginVoiceModeListen() {
  if (!voiceMode || voiceMuted || busy || voiceReplyId() || !live || document.hidden) return;
  const space = current ? spaceFor(current) : activeSpace();
  if (!space || space.archived || current?.archived || !available(target)) {
    voicePhase = "standby";
    renderVoiceBar("Choose an active agent & workspace");
    return;
  }
  if (!voiceBridge?.canListen?.()) {
    voicePhase = "standby";
    renderVoiceBar("Auto-speak on · type a message");
    return;
  }
  clearTimeout(voiceAutoTimer);
  resetStreamVoice({ abort: false });
  lastVoiceBarDetail = "";
  voicePhase = "listening";
  renderVoiceBar("Speak now — sends automatically");
  voiceBridge.startThreadListen();
}

function setVoiceMode(enabled) {
  clearTimeout(voiceAutoTimer);
  voiceRequestId = voicePlanMessage = null;
  resetStreamVoice({ abort: true });
  lastVoiceBarDetail = "";
  if (!enabled) {
    voiceMode = false;
    voiceMuted = false;
    voicePhase = "off";
    thinkingTone?.close();
    thinkingTone = null;
    voiceBridge?.stopListening?.();
    voiceBridge?.stopSpeaking?.();
    renderVoiceBar();
    updateTools();
    return;
  }
  if (!live) {
    notice("Wait for ACE to connect before starting Voice Mode.");
    return;
  }
  closeComposerSheet({ restoreFocus: false });
  if (dictating) voiceBridge?.stopListening?.();
  voiceMode = true;
  thinkingTone = voiceBridge?.createThinkingTone?.();
  voiceBridge?.stopSpeaking?.();
  if (voiceReplyId()) {
    voicePhase = "thinking";
    renderVoiceBar("Speaking live as reply streams…");
  } else if (voiceBridge?.canListen?.()) {
    beginVoiceModeListen();
  } else {
    voicePhase = "standby";
    renderVoiceBar("Auto-speak on · type a message");
  }
  updateTools();
}

function isVoiceModeExit(spoken) {
  // Match the whole turn so questions like "How do I say goodbye?" still send.
  const phrase = spoken.toLowerCase().replace(/[\s\p{P}]+/gu, " ").trim()
    .replace(/^(?:(?:ok|okay|all right|alright|thanks|thank you|please|ace) )+/, "")
    .replace(/(?: (?:ace|please|thanks|thank you))+$/, "");
  return /^(?:good ?bye|bye ?bye|bye)(?: now| for now)?$/.test(phrase) ||
    /^(?:farewell|good ?night|see (?:you|ya)(?: later)?|talk to you later|catch you later)$/.test(phrase) ||
    /^(?:end|exit|stop|close|leave|turn off) (?:voice mode|voice chat|voice to voice(?: mode)?)$/.test(phrase);
}

export function handleThreadVoiceResult(transcript, final, opts = {}) {
  if (!voiceMode || voiceMuted || voicePhase !== "listening") return;
  if (!final) {
    renderVoiceBar(transcript);
    return;
  }
  if (opts.cancelled) {
    voicePhase = "standby";
    renderVoiceBar("Paused · tap Speak to resume");
    return;
  }
  if (opts.errorCode === 9) {
    voicePhase = "standby";
    renderVoiceBar("Microphone permission needed");
    notice("Allow microphone access to use hands-free Voice Mode.");
    return;
  }
  const spoken = String(transcript || "").trim();
  if (!spoken) {
    voicePhase = "standby";
    renderVoiceBar();
    return;
  }
  if (isVoiceModeExit(spoken)) {
    setVoiceMode(false);
    return;
  }
  voicePhase = "sending";
  renderVoiceBar(spoken);
  submitMessage(spoken, { fromVoice: true });
}

export function handleVoicePrismTap() {
  if (!voiceMode) return false;
  clearTimeout(voiceAutoTimer);
  if (voicePhase === "speaking" || voicePhase === "paused") {
    resetStreamVoice({ abort: true });
    voiceBridge?.stopSpeaking?.();
    if (voiceReplyId()) {
      voicePhase = "thinking";
      renderVoiceBar("Speech stopped · agent still working");
    } else if (voiceMuted) {
      voicePhase = "standby";
      renderVoiceBar();
    } else {
      beginVoiceModeListen();
    }
    return true;
  }
  if (voicePhase === "listening") {
    voiceBridge?.stopListening?.();
    voicePhase = "standby";
    renderVoiceBar("Paused · tap Speak to resume");
    return true;
  }
  if (voicePhase === "standby") {
    beginVoiceModeListen();
    return true;
  }
  return true;
}

export function handleVoiceMicTap() {
  if (!voiceMode) return false;
  clearTimeout(voiceAutoTimer);
  voiceMuted = !voiceMuted;
  // Invalidate the recognizer before it can deliver a late final result.
  // Keep playback and any accepted turn independent of microphone state.
  if (voiceMuted) {
    voiceBridge?.stopListening?.();
    if (voicePhase === "listening") voicePhase = "standby";
  }
  renderVoiceBar(voicePhase === "standby" ? "" : $("voiceModeTranscript").textContent);
  if (!voiceMuted && voicePhase === "standby") beginVoiceModeListen();
  return true;
}

function scheduleVoiceRelisten(chatId) {
  if (
    voiceMode &&
    !voiceMuted &&
    !voiceSpeakingManual &&
    current?.id === chatId &&
    !voiceReplyId() &&
    !document.hidden &&
    voiceBridge?.canListen?.()
  ) {
    voicePhase = "standby";
    renderVoiceBar("Listening next…");
    clearTimeout(voiceAutoTimer);
    voiceAutoTimer = setTimeout(() => {
      if (current?.id === chatId) beginVoiceModeListen();
    }, 120);
  } else if (voiceMode) {
    voicePhase = "standby";
    renderVoiceBar();
  }
}

async function speakVoicePlan(evt) {
  // A paired peer, duplicate or earlier voice session must not start
  // playback or reopen capture. No history round trip is needed here.
  if (!voiceMode || !voiceRequestId || voiceRequestId !== evt.request_id ||
      current?.id !== evt.chat_id || voiceSpeakingManual) return;
  voiceRequestId = null;
  voicePlanMessage = evt.message_id;
  resetStreamVoice({ abort: true });
  voicePhase = "speaking";
  lastVoiceBarDetail = prepareSpeechText(evt.text, { maxChars: 200 }) || "I’ll work on that in the background.";
  renderVoiceBar(lastVoiceBarDetail);
  const result = await voiceBridge.speakText(lastVoiceBarDetail, {
    sourceId: "plan-" + evt.message_id, conversational: true,
  });
  if (!result?.interrupted && voicePlanMessage === evt.message_id && voicePhase === "speaking") {
    scheduleVoiceRelisten(evt.chat_id);
  }
}

async function handleVoiceFinishedPass(evt) {
  if (!voiceMode || !current || evt.chat_id !== current.id) return;
  if (evt.task_id || evt.message_id === voicePlanMessage) return;
  const foreground = voiceReplyId();
  if (foreground && foreground !== evt.message_id && streamVoice?.messageId !== evt.message_id) {
    // Never interleave speech from concurrent agents.
    return;
  }
  const chatId = current.id;
  const finishedMsg = messages.find((m) => m.id === evt.message_id);

  // Mid-turn pass finished (e.g. assistant finished, completion check starting next):
  // flush any tail sentence of the assistant reply right away so speech stays live.
  if (!evt.turn_done) {
    if (finishedMsg && finishedMsg.role === "assistant" && evt.status !== "stopped") {
      feedStreamingVoice(finishedMsg, true);
    }
    return;
  }

  const turnKey = evt.chat_id + ":" + evt.message_id;
  if (turnKey === lastSpokenTurnKey) return;
  lastSpokenTurnKey = turnKey;

  if (evt.status === "stopped") {
    resetStreamVoice({ abort: true });
    voicePhase = "standby";
    renderVoiceBar("Stopped · tap Speak to resume");
    return;
  }
  if (!voiceBridge) return;

  // Flush remaining tail of the assistant message if it was streaming
  if (!evt.is_check && finishedMsg && finishedMsg.role === "assistant" && evt.status === "completed") {
    feedStreamingVoice(finishedMsg, true);
  }

  const activeFeeder = streamVoice && streamVoice.chatId === chatId ? streamVoice : null;

  // If completion check finished:
  // - If assistant reply was already streamed & check is green, just let the assistant stream finish naturally.
  // - If check failed, warned, or assistant had no spoken text, speak the check message too!
  if (evt.is_check) {
    const checkGreen =
      evt.status === "completed" &&
      evt.failure_verdict !== "confirmed_failure" &&
      finishedMsg &&
      isGreenCheck(finishedMsg);
    const alreadySpokeAssistant = !!activeFeeder && activeFeeder.pushedCount > 0;
    if (!alreadySpokeAssistant || !checkGreen) {
      const checkText =
        evt.status === "failed"
          ? prepareSpeechText(
              finishedMsg?.error || evt.summary || "The agent hit an error. Open the thread for details.",
              { maxChars: 600 },
            )
          : prepareSpeechText(replyText(finishedMsg?.text || evt.summary), { maxChars: 900 });
      if (checkText) {
        if (activeFeeder?.stream?.isActive()) {
          activeFeeder.pushedCount++;
          activeFeeder.stream.push(checkText);
        } else {
          const stream = voiceBridge.beginSpeechStream({
            sourceId: "msg-" + evt.message_id,
            onChunkStart: (chunk) => {
              if (!voiceMode || voiceSpeakingManual) return;
              const preview = chunk.length > 96 ? chunk.slice(0, 95) + "…" : chunk;
              lastVoiceBarDetail = preview;
              voicePhase = voiceBridge.isSpeechPaused?.() ? "paused" : "speaking";
              renderVoiceBar(voicePhase === "paused" ? "Speech paused · tap Resume" : preview);
            },
          });
          stream.push(checkText);
          streamVoice = {
            chatId,
            messageId: evt.message_id,
            cursor: 0,
            inCodeFence: false,
            stream,
            pushedCount: 1,
          };
        }
      }
    }
  } else if (evt.status === "failed") {
    const errText = prepareSpeechText(
      finishedMsg?.error || evt.summary || "The agent hit an error. Open the thread for details.",
      { maxChars: 600 },
    );
    if (errText) {
      const stream = voiceBridge.beginSpeechStream({
        sourceId: "msg-" + evt.message_id,
        onChunkStart: (chunk) => {
          if (!voiceMode || voiceSpeakingManual) return;
          const preview = chunk.length > 96 ? chunk.slice(0, 95) + "…" : chunk;
          lastVoiceBarDetail = preview;
          voicePhase = voiceBridge.isSpeechPaused?.() ? "paused" : "speaking";
          renderVoiceBar(voicePhase === "paused" ? "Speech paused · tap Resume" : preview);
        },
      });
      stream.push(errText);
      streamVoice = {
        chatId,
        messageId: evt.message_id,
        cursor: 0,
        inCodeFence: false,
        stream,
        pushedCount: 1,
      };
    }
  }

  const finalFeeder = streamVoice && streamVoice.chatId === chatId ? streamVoice : null;
  if (finalFeeder?.stream) {
    const res = await finalFeeder.stream.end();
    if (streamVoice === finalFeeder) streamVoice = null;
    if (!voiceMode || voiceSpeakingManual) return;
    if (res?.interrupted) {
      if (voicePhase === "speaking" || voicePhase === "paused") {
        voicePhase = "standby";
        renderVoiceBar("Interrupted · tap Speak");
      }
      return;
    }
    scheduleVoiceRelisten(chatId);
    return;
  }

  // Fallback if nothing streamed (e.g. non-streaming provider or empty delta)
  const fallback = prepareSpeechText(replyText(finishedMsg?.text || evt.summary), { maxChars: 1200 });
  if (!fallback) {
    voicePhase = "standby";
    renderVoiceBar("Reply ready · tap Speak");
    return;
  }
  voicePhase = "speaking";
  lastVoiceBarDetail = fallback.length > 96 ? fallback.slice(0, 95) + "…" : fallback;
  renderVoiceBar(lastVoiceBarDetail);
  const res = await voiceBridge.speakText(fallback, { sourceId: "msg-" + evt.message_id, conversational: true });
  if (!voiceMode || voiceSpeakingManual) return;
  if (res?.interrupted) {
    if (voicePhase === "speaking" || voicePhase === "paused") {
      voicePhase = "standby";
      renderVoiceBar("Interrupted · tap Speak");
    }
    return;
  }
  scheduleVoiceRelisten(chatId);
}

function copyButton(value, label = "Copy", selectable = null) {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "copy";
  const renderLabel = (copied, textLabel) => {
    btn.classList.toggle("copied", copied);
    btn.innerHTML = icon(copied ? "check" : "copy") + "<span>" + textLabel + "</span>";
  };
  renderLabel(false, label);
  let resetTimer;
  btn.onclick = async () => {
    clearTimeout(resetTimer);
    try {
      if (navigator.clipboard?.writeText) await navigator.clipboard.writeText(value);
      else {
        const field = document.createElement("textarea");
        field.value = value;
        field.style = "position:fixed;top:0;opacity:0";
        (btn.closest("dialog") || document.body).append(field);
        try {
          field.select();
          if (!document.execCommand("copy")) throw Error();
        } finally {
          field.remove();
        }
      }
      renderLabel(true, "Copied");
      window.AceNative?.haptic?.("tap");
    } catch {
      if (selectable) window.getSelection()?.selectAllChildren(selectable);
      renderLabel(false, selectable ? "Copy selected ID manually" : "Select to copy");
    }
    resetTimer = setTimeout(() => renderLabel(false, label), 1600);
  };
  return btn;
}

function fileButton(msg, href, label) {
  const button = text("button", label, "md-file-chip md-media-chip");
  button.style.maxWidth = "100%";
  button.style.overflowWrap = "anywhere";
  button.type = "button";
  button.title = prettyMediaPath(href);
  button.setAttribute("aria-haspopup", "dialog");
  button.onclick = () => openLinkedFile(msg, href);
  return button;
}

function fileDialog(name, filePath = "") {
  const dialog = document.createElement("dialog");
  dialog.id = "linkedFile";
  dialog.setAttribute("aria-labelledby", "linkedFileTitle");
  const head = text("div", "", "card-head");
  const title = text("h2", name);
  title.id = "linkedFileTitle";
  title.style.overflowWrap = "anywhere";
  const close = text("button", "", "icon-button");
  close.setAttribute("aria-label", filePath ? "Close file" : "Close preview");
  close.innerHTML = icon("close");
  const controller = new AbortController();
  close.onclick = () => {
    controller.abort();
    dialog.close();
  };
  head.append(title, close);
  const path = text("p", filePath, "card-sub");
  path.hidden = !filePath;
  path.style.userSelect = "text";
  const preview = text("pre", "");
  preview.hidden = true;
  const status = text("p", filePath ? "Opening file…" : "");
  status.setAttribute("role", "status");
  const actions = text("div", "", "btn-row");
  if (filePath) actions.append(copyButton(filePath, "Copy path", path));
  dialog.append(head, path, preview, status, actions);
  dialog.onclose = () => {
    controller.abort();
    dialog.remove();
  };
  document.body.append(dialog);
  dialog.showModal();

  function showHtml(source, resolveImage = null) {
    preview.textContent = source;
    preview.hidden = false;
    let frame, hasScripts, localImages = [], externalImages = 0;
    try {
      ({ frame, hasScripts, localImages, externalImages } = htmlFrame(source));
    } catch {
      status.textContent = "Preview unavailable. Showing source.";
      return;
    }
    dialog.classList.add("html-viewer");
    const modes = text("div", "", "html-modes");
    modes.setAttribute("role", "group");
    modes.setAttribute("aria-label", "HTML view");
    const render = text("button", "Preview");
    const code = text("button", "Source");
    let resolvedSource = source;
    let nativeFallbackSource = source;
    let imagesLoading = false;
    let imagesPromise = null;
    const idleCaption = () => imagesLoading
      ? "Offline · Loading images…"
      : externalImages
        ? "Offline · Scripts off · External images blocked"
        : "Offline · Scripts off";
    const caption = text("small", idleCaption());
    const controls = text("div", "", "html-scripts");
    const hint = text("span", "Only run scripts you trust.");
    const run = text("button", "", "btn");
    run.type = "button";
    let session;
    let starting = false;
    const stop = () => {
      session?.abort();
      session = null;
      frame.hidden = false;
      run.innerHTML = icon("play") + "<span>Run scripts</span>";
      caption.textContent = idleCaption();
      hint.textContent = "Only run scripts you trust.";
    };
    const showSource = active => {
      if (active && session) stop();
      frame.hidden = active || !!session;
      preview.hidden = !active;
      render.setAttribute("aria-pressed", String(!active));
      code.setAttribute("aria-pressed", String(active));
    };
    if (resolveImage && localImages.length) {
      imagesLoading = true;
      caption.textContent = idleCaption();
      imagesPromise = resolveHtmlImages(localImages, resolveImage, controller.signal)
        .then(({ replacements, entries }) => {
          if (controller.signal.aborted || !dialog.open) return;
          if (replacements.size) {
            const next = htmlFrame(source, replacements).frame;
            next.hidden = frame.hidden;
            frame.replaceWith(next);
            frame = next;
            resolvedSource = inlineHtmlImages(source, replacements);
            nativeFallbackSource = resolvedSource;
            if (resolvedSource.length > 4 * 1024 * 1024) {
              const small = new Map();
              let budget = Math.max(0, 3_800_000 - source.length);
              for (const entry of entries) {
                if (entry.dataUrl.length > budget) continue;
                small.set(entry.ref, entry.dataUrl);
                budget -= entry.dataUrl.length;
              }
              nativeFallbackSource = small.size ? inlineHtmlImages(source, small) : source;
            }
          }
        })
        .catch(() => {})
        .finally(() => {
          imagesLoading = false;
          imagesPromise = null;
          if (!controller.signal.aborted && dialog.open && !session) {
            caption.textContent = idleCaption();
          }
        });
    }
    if (hasScripts) {
      stop();
      const failed = () => {
        stop();
        hint.textContent = "Couldn’t start scripts.";
      };
      const launchScripts = () => {
        try {
          showSource(false);
          if (scriptMode() === "native") {
            const ok = window.AceNative.showHtmlPreview(resolvedSource) ||
              (nativeFallbackSource !== resolvedSource && window.AceNative.showHtmlPreview(nativeFallbackSource)) ||
              (resolvedSource !== source && window.AceNative.showHtmlPreview(source));
            if (!ok) failed();
            return;
          }
          session = new AbortController();
          const live = scriptedFrame(resolvedSource, session.signal, failed);
          session.signal.onabort = () => live.remove();
          frame.hidden = true;
          frame.after(live);
          caption.textContent = "Scripts on";
          hint.textContent = "Inline scripts only";
          run.innerHTML = icon("stop") + "<span>Stop scripts</span>";
        } catch {
          failed();
        }
      };
      run.onclick = () => {
        if (session) return stop();
        if (starting) return;
        if (!imagesPromise) return launchScripts();
        starting = true;
        run.disabled = true;
        imagesPromise.finally(() => {
          starting = false;
          run.disabled = false;
          if (!controller.signal.aborted && dialog.open && !session) launchScripts();
        });
      };
      controller.signal.addEventListener("abort", () => session?.abort(), { once: true });
      controls.append(hint);
      if (scriptMode()) controls.append(run);
      else hint.textContent = "Update the ACE app to run scripts.";
      head.after(controls);
    }
    render.onclick = () => showSource(false);
    code.onclick = () => showSource(true);
    modes.append(render, code);
    const meta = text("div", "", "html-meta");
    meta.append(title, caption);
    head.prepend(meta, modes);
    showSource(false);
    preview.before(frame);
    actions.append(copyButton(source, "Copy HTML", preview));
    const footer = text("div", "", "html-footer");
    const details = text("div", "", "html-meta");
    path.title = filePath;
    details.append(path, status);
    footer.append(details, actions);
    dialog.append(footer);
  }
  function showRich({ views, caption: captionText = "", sourceText, copyLabel = "Copy", copyText } = {}) {
    if (!views?.length) return;
    dialog.classList.add("file-viewer");
    const hasSource = typeof sourceText === "string";
    if (hasSource) {
      preview.textContent = sourceText;
    }
    const stage = text("div", "", "fp-stage");
    const items = views.slice();
    if (hasSource) items.push({ id: "source", label: "Source", node: null });

    const caption = text("small", captionText);
    const meta = text("div", "", "html-meta");
    meta.append(title, caption);

    const modeButtons = [];
    const selectMode = (idx) => {
      const chosen = items[idx] || items[0];
      const isSource = chosen.id === "source";
      stage.hidden = isSource;
      preview.hidden = !isSource;
      if (!isSource && chosen.node) {
        if (stage.firstChild !== chosen.node) stage.replaceChildren(chosen.node);
      }
      modeButtons.forEach((b, i) => b.setAttribute("aria-pressed", String(i === idx)));
    };

    if (items.length > 1) {
      const modes = text("div", "", "html-modes");
      modes.setAttribute("role", "group");
      modes.setAttribute("aria-label", "File view");
      items.forEach((item, idx) => {
        const b = text("button", item.label);
        b.type = "button";
        b.onclick = () => selectMode(idx);
        modeButtons.push(b);
        modes.append(b);
      });
      head.prepend(meta, modes);
    } else {
      head.prepend(meta);
    }

    preview.before(stage);
    selectMode(0);
    if (hasSource) {
      actions.append(copyButton(typeof copyText === "string" ? copyText : sourceText, copyLabel, preview));
    }
    const footer = text("div", "", "html-footer");
    const details = text("div", "", "html-meta");
    path.title = filePath;
    details.append(path, status);
    footer.append(details, actions);
    dialog.append(footer);
  }
  return { dialog, title, controller, close, preview, status, actions, showHtml, showRich };
}

async function openLinkedFile(msg, href) {
  const { dialog, title, controller, close, preview, status, actions, showHtml, showRich } =
    fileDialog(mediaFileName(href), prettyMediaPath(stripFragmentQuery(href)));
  const save = text("button", "Save file", "btn primary");
  save.type = "button";
  save.hidden = true;
  const progress = document.createElement("progress");
  progress.setAttribute("aria-label", "File download");
  progress.style.cssText = "width:100%;accent-color:var(--sky)";
  progress.hidden = true;
  const cancel = text("button", "Cancel download", "btn");
  cancel.type = "button";
  cancel.hidden = true;
  cancel.onclick = close.onclick;
  actions.prepend(save, cancel);
  status.after(progress);

  const lineRange = parseLineFragment(href);
  const read = (offset, inspect = false) => api("chats/" + msg.chat_id + "/linked-file", {
    message_id: msg.id, href, offset, inspect,
  }, "POST", { signal: controller.signal });
  const readPdf = (page, text_only = false) => api("chats/" + msg.chat_id + "/linked-file/pdf", {
    message_id: msg.id, href, page, text_only,
  }, "POST", { signal: controller.signal });
  const readHtmlAsset = (asset) => api("chats/" + msg.chat_id + "/linked-file/asset", {
    message_id: msg.id, href, asset,
  }, "POST", { signal: controller.signal });

  const streamAllBytes = async (info, sizeLabel) => {
    const bytes = new Uint8Array(info.size);
    for await (const { data, offset, length } of fileChunks(info, read, controller.signal)) {
      bytes.set(decodeBase64Bytes(data), offset);
      status.textContent = "Opening " + fileSize(offset + length) + " of " + sizeLabel;
    }
    return bytes;
  };

  try {
    const info = await read(0, true);
    if (!dialog.open) return;
    checkFile(info);
    title.textContent = info.name;
    const size = fileSize(info.size);
    status.textContent = size;
    const plan = describePreview(info.name, info.size);
    let load;

    if (plan.kind === "html") {
      if (plan.auto) {
        showHtml(new TextDecoder().decode(decodeBase64Bytes(info.data)), readHtmlAsset);
      } else if (info.size > plan.maxBytes) {
        status.textContent = size + " · HTML previews are limited to " + plan.maxBytes / (1024 * 1024) + " MiB.";
      } else {
        // The inspection response only contains metadata for large files.
        // Wait for an explicit tap before transferring the full document.
        load = text("button", "Preview", "btn");
        actions.prepend(load);
        load.onclick = async () => {
          load.disabled = save.disabled = true;
          try {
            const bytes = await streamAllBytes(info, size);
            if (!dialog.open) return;
            load.remove();
            status.textContent = size;
            showHtml(new TextDecoder().decode(bytes), readHtmlAsset);
          } catch (e) {
            if (dialog.open) status.textContent = e.message || "Could not open preview.";
          } finally {
            load.disabled = save.disabled = false;
          }
        };
      }
    } else if (plan.kind === "pdf" && plan.auto) {
      try {
        status.textContent = size + " · Loading PDF…";
        const { node, stats } = await buildPdfViewer({
          info,
          readPdf,
          readBytes: () => streamAllBytes(info, size),
          signal: controller.signal,
        });
        if (!dialog.open) return;
        status.textContent = size;
        showRich({ views: [{ id: "pdf", label: "PDF", node }], caption: stats });
      } catch (e) {
        if (dialog.open && e.name !== "AbortError") {
          status.textContent = size + " · " + (e.message || "PDF preview unavailable.");
        }
      }
    } else if (plan.auto && info.size && info.data) {
      const bytes = decodeBase64Bytes(info.data);
      try {
        const spec = await buildRichPreview({
          kind: plan.kind,
          name: info.name,
          bytes,
          lineRange,
          signal: controller.signal,
        });
        if (!dialog.open) return;
        showRich(spec);
      } catch (e) {
        if (dialog.open && e.name !== "AbortError") {
          status.textContent = size + " · " + (e.message || "Preview unavailable.");
        }
      }
    } else if (plan.mode === "zip-tail" && info.size) {
      load = text("button", plan.label || "Preview contents", "btn");
      actions.prepend(load);
      load.onclick = async () => {
        load.disabled = save.disabled = true;
        status.textContent = "Reading archive index…";
        try {
          const zipRes = await inspectZipTail(info, read, controller.signal);
          if (!dialog.open) return;
          load.remove();
          status.textContent = size;
          showRich(buildArchiveTailPreview(zipRes, fileExtension(info.name), controller.signal));
        } catch (e) {
          if (dialog.open && e.name !== "AbortError") {
            status.textContent = size + " · " + (e.message || "Could not inspect archive.");
          }
        } finally {
          load.disabled = save.disabled = false;
        }
      };
    } else if ((plan.mode === "full" || plan.mode === "head") && info.size) {
      load = text("button", plan.label || "Preview", "btn");
      actions.prepend(load);
      load.onclick = async () => {
        load.disabled = save.disabled = true;
        try {
          let bytes;
          if (plan.mode === "head") {
            status.textContent = "Opening first 256 KiB…";
            const part = await read(0, false);
            if (!dialog.open) return;
            if (part?.revision !== info.revision || typeof part.data !== "string") {
              throw Error("The file changed. Reopen the link.");
            }
            bytes = decodeBase64Bytes(part.data).subarray(0, 256 * 1024);
          } else {
            bytes = await streamAllBytes(info, size);
            if (!dialog.open) return;
          }
          const spec = await buildRichPreview({
            kind: plan.kind,
            name: info.name,
            bytes,
            truncated: plan.mode === "head",
            lineRange,
            signal: controller.signal,
          });
          if (!dialog.open) return;
          load.remove();
          status.textContent = size;
          showRich(spec);
        } catch (e) {
          if (dialog.open && e.name !== "AbortError") {
            status.textContent = size + " · " + (e.message || "Could not open preview.");
          }
        } finally {
          load.disabled = save.disabled = false;
        }
      };
    }
    let share;
    save.hidden = false;
    save.onclick = async () => {
      if (save.disabled) return;
      save.disabled = true;
      if (load) load.hidden = true;
      const update = offset => {
        progress.value = offset;
        status.textContent = "Downloading " + Math.floor(100 * offset / info.size) + "% · " + fileSize(offset) + " of " + size;
      };
      try {
        if (share) return await share();
        if (info.size > chunkSize) {
          progress.max = info.size;
          progress.hidden = cancel.hidden = false;
          save.hidden = true;
          update(0);
        }
        const result = await downloadFile(info, read, update, controller.signal);
        if (typeof result === "function") {
          share = result;
          save.textContent = "Share file";
          status.textContent = size + " · Ready to share";
        } else {
          status.textContent = size + " · " + result;
        }
      } catch (e) {
        if (dialog.open && e.name !== "AbortError") status.textContent = e.message || "Download failed. Try again.";
        else if (!share) status.textContent = size;
      } finally {
        if (load) load.hidden = false;
        progress.hidden = cancel.hidden = true;
        save.hidden = save.disabled = false;
      }
    };
  } catch (e) {
    if (dialog.open) status.textContent = e.message || "Could not open file.";
  }
}

function runButton(script, workspaceId) {
  const btn = text("button", "", "run-code");
  btn.type = "button";
  btn.innerHTML = icon("play") + "<span>Run</span>";
  btn.title = "Run this script in a new Bash terminal in this workspace";
  btn.onclick = async () => {
    if (btn.disabled) return;
    btn.disabled = true;
    try {
      await runWorkspaceScript(workspaceId, script);
    } catch (e) {
      notice(e.message);
    } finally {
      btn.disabled = false;
    }
  };
  return btn;
}

function body(el, msg) {
  el.classList.remove("thinking", "is-streaming");
  if (msg.role === "user") {
    const wsId = (current ? spaceFor(current)?.id : activeSpace()?.id) || null;
    const lines = String(msg.text || "").split("\n");
    const prose = [];
    const attachments = [];
    for (const line of lines) {
      const m = line.trim().match(/^(!?)\[([^\]]+)\]\((file:\/\/[^)\s]+)\)$/);
      if (m) {
        attachments.push({ isBang: m[1] === "!", label: m[2], href: m[3] });
      } else {
        prose.push(line);
      }
    }
    if (!attachments.length) {
      el.textContent = msg.text;
      return;
    }
    el.replaceChildren();
    const proseText = prose.join("\n").trim();
    if (proseText) {
      el.append(text("div", proseText, "user-prose"));
    }
    const wrap = text("div", "", "user-attachments");
    for (const att of attachments) {
      const mediaKind = localMediaKind(att.href);
      if (msg.status === "sending") {
        // File actions need the saved message ID. Don't fetch media on the
        // same connection ahead of the actual send.
        const chip = text("span", "", "user-file-chip");
        chip.innerHTML = icon("file");
        chip.append(text("span", att.label));
        wrap.append(chip);
      } else if (mediaKind) {
        const { card } = createMediaCard(mediaKind, att.href, att.label, wsId, msg);
        wrap.append(card);
      } else {
        const chip = fileButton(msg, att.href, "");
        chip.classList.add("user-file-chip");
        chip.innerHTML = icon("file");
        chip.append(text("span", att.label));
        wrap.append(chip);
      }
    }
    el.append(wrap);
    return;
  }
  const reply = replyText(msg.text, msg.status === "running");
  if (msg.status === "skipped") {
    el.append(text("div", msg.error || "Update skipped.", "adjusted-label"));
    return;
  }
  if (msg.status === "adjusted") {
    el.textContent = reply;
    el.append(text("div", "Task adjusted", "adjusted-label"));
    return;
  }
  if (msg.status === "running") {
    if (!reply) {
      el.classList.add("thinking");
      el.textContent =
        msg.role === "check"
          ? msg.failure_verdict === "checking"
            ? "Checking whether the reported failure was legitimate or a false negative…"
            : "Checking progress…"
          : "Thinking…";
    } else {
      el.classList.add("is-streaming");
      el.textContent = reply;
    }
    return;
  }
  el.innerHTML = renderMarkdownCached(reply);
  if (msg.role === "check" && msg.failure_verdict) {
    const verdictBanner = buildFailureVerdictBanner(msg);
    if (verdictBanner) el.prepend(verdictBanner);
  }
  if (!reply && msg.status === "completed") el.textContent = "Agent returned without a message.";
  const wsId = (current ? spaceFor(current)?.id : activeSpace()?.id) || null;

  // 1. Render Markdown images/media (![alt](path)) from local host paths safely; keep remote images blocked.
  el.querySelectorAll("img").forEach((img) => {
    const rawSrc = (img.getAttribute("data-src") || "").trim();
    const alt = (img.getAttribute("alt") || "").trim();
    if (/^https?:\/\//i.test(rawSrc)) {
      const a = document.createElement("a");
      a.href = rawSrc;
      a.textContent = alt || rawSrc;
      img.replaceWith(a);
      return;
    }
    const generated = SANDBOX_FILE.test(rawSrc);
    if (!generated && !isLocalHref(rawSrc)) {
      img.replaceWith(document.createTextNode(alt || rawSrc));
      return;
    }
    if (generated || HTML_EXT.test(stripFragmentQuery(rawSrc))) {
      img.replaceWith(fileButton(msg, rawSrc, alt || mediaFileName(rawSrc)));
      return;
    }
    const kind = localMediaKind(rawSrc) || "image";
    const { card } = createMediaCard(kind, rawSrc, alt, wsId, msg);
    const parent = img.parentElement;
    if (
      parent?.tagName === "P" &&
      parent.childNodes.length === 1 &&
      parent.firstChild === img
    ) {
      parent.replaceWith(card);
    } else {
      img.replaceWith(card);
    }
  });

  // 2. Web links leave ACE. Local files go through the authenticated chat.
  const embeddedByHref = new Map();
  el.querySelectorAll("a").forEach((a) => {
    const href = (a.getAttribute("href") || "").trim();
    if (webLink(a, href)) return;
    const mediaKind = localMediaKind(href);
    if (mediaKind) {
      const label = (a.textContent || "").trim() || mediaFileName(href);
      let entry = embeddedByHref.get(href);
      if (!entry) {
        entry = createMediaCard(mediaKind, href, label, wsId, msg);
        embeddedByHref.set(href, entry);
        const block = a.closest("p, li, blockquote") || a;
        if (block.tagName === "P" && block.childNodes.length === 1 && block.firstChild === a) {
          block.replaceWith(entry.card);
          return;
        }
        block.after(entry.card);
      }
      const chip = document.createElement("button");
      chip.type = "button";
      chip.className = "md-file-chip md-media-chip";
      chip.title = prettyMediaPath(href);
      chip.textContent = label;
      chip.onclick = () => {
        if (entry.openZoom) entry.openZoom();
        else entry.card.scrollIntoView({ behavior: "smooth", block: "nearest" });
      };
      a.replaceWith(chip);
      return;
    }
    if (isLocalHref(href) || SANDBOX_FILE.test(href)) {
      a.replaceWith(fileButton(msg, href, (a.textContent || "").trim() || mediaFileName(href)));
      return;
    }
    a.replaceWith(...a.childNodes);
  });
  el.querySelectorAll("pre").forEach((pre) => {
    const code = pre.querySelector("code");
    const lang = code?.className?.replace("language-", "") || "";
    if (lang === "ace-ui" || lang === "ace-loop") {
      const uiNode = renderAceUiBlock(code.textContent, msg);
      if (uiNode) {
        pre.replaceWith(uiNode);
        return;
      }
    }
    const head = text("div", lang || "Code", "code-head");
    if (msg.status === "completed" && /^(bash|sh|shell)$/i.test(lang) && code.textContent.trim()) {
      head.append(runButton(code.textContent, wsId));
    } else if (msg.status === "completed" && /^html?$/i.test(lang) && code.textContent.trim()) {
      const button = text("button", "", "preview-code copy");
      button.type = "button";
      button.setAttribute("aria-haspopup", "dialog");
      button.innerHTML = icon("preview") + "<span>Preview</span>";
      button.onclick = () => {
        const dlg = fileDialog("HTML");
        const readSnippetImage = async (asset) => {
          const raw = unwrapApiMediaPath(asset);
          try {
            return await api(mediaQueryFor(raw, wsId) + "&encoding=base64", undefined, "GET", {
              signal: dlg.controller.signal,
            });
          } catch (e) {
            if (!dlg.controller.signal.aborted && raw.startsWith("/") && !raw.startsWith("//")) {
              const rel = raw.replace(/^\/+/, "");
              if (rel) {
                return api(mediaQueryFor(rel, wsId) + "&encoding=base64", undefined, "GET", {
                  signal: dlg.controller.signal,
                });
              }
            }
            throw e;
          }
        };
        dlg.showHtml(code.textContent, readSnippetImage);
      };
      head.append(button);
    } else if (msg.status === "completed" && /^(?:svg|mermaid|mmd|dot|gv|csv|tsv)$/i.test(lang) && code.textContent.trim()) {
      const button = text("button", "", "preview-code copy");
      button.type = "button";
      button.setAttribute("aria-haspopup", "dialog");
      button.innerHTML = icon("preview") + "<span>Preview</span>";
      button.onclick = async () => {
        const lower = lang.toLowerCase();
        const kind = lower === "svg" ? "svg" : (lower === "csv" || lower === "tsv") ? "csv" : "diagram";
        const dlg = fileDialog(lang.toUpperCase());
        const bytes = new TextEncoder().encode(code.textContent);
        const spec = await buildRichPreview({ kind, name: "snippet." + lower, bytes, signal: dlg.controller.signal });
        dlg.showRich(spec);
      };
      head.append(button);
    }
    head.append(copyButton(code.textContent));
    pre.before(head);
  });
  if (msg.status !== "completed") {
    if (msg.role === "check") {
      const issue = text("div", msg.error || "Reply stopped", "issue");
      if (msg.failure_verdict && !hasLaterRecovery(msg)) {
        const actions = buildFailureActions(msg);
        if (actions) issue.append(actions);
      }
      el.append(issue);
      return;
    }
    const resolution = failureResolutionFor(msg);
    const rawError = msg.error || "Reply stopped";
    if (resolution === "checking") {
      el.append(text("div", "Reported failure (verifying…): " + rawError, "issue is-checking"));
      return;
    }
    if (resolution === "false_negative") {
      el.append(text("div", "Cleared false negative: " + rawError, "issue is-resolved"));
      return;
    }
    if (resolution === "retried") {
      el.append(text("div", "Retried after: " + rawError, "issue is-resolved"));
      return;
    }
    if (resolution === "confirmed_failure") {
      el.append(text("div", "Reported failure: " + rawError, "issue is-superseded"));
      return;
    }
    const issue = text("div", "", "issue");
    const note = retryExhaustedNote(msg);
    issue.append(text("span", note ? rawError + " · " + note : rawError, "issue-text"));
    const actions = buildFailureActions(msg);
    if (actions) issue.append(actions);
    el.append(issue);
  } else if (
    msg.role === "check" &&
    msg.failure_verdict === "confirmed_failure" &&
    !msg.needs_input &&
    !hasLaterRecovery(msg)
  ) {
    const actions = buildFailureActions(msg);
    if (actions) el.append(actions);
  }
}

// Hide the welcome hero in open contexts without placing a logo in the app bar.
function setThreadMode(isThread, animate = true) {
  const view = $("view-prism");
  const wasThread = view.classList.contains("thread");
  if (wasThread === isThread) return;

  clearTimeout(morphTimer);
  const reduced = matchMedia("(prefers-reduced-motion: reduce)").matches;
  view.classList.toggle("thread", isThread);
  if (!isThread) prismController?.resize?.();
  if (!animate || reduced) {
    view.classList.remove("entering-thread", "entering-hero");
    return;
  }

  view.classList.remove("entering-thread", "entering-hero");
  view.classList.add(isThread ? "entering-thread" : "entering-hero");
  morphTimer = setTimeout(() => {
    view.classList.remove("entering-thread", "entering-hero");
  }, 430);
}

const atEnd = (box = scroll) => box.scrollHeight - box.scrollTop - box.clientHeight < 8;
let pinned = true;
function bottom() {
  scroll.scrollTop = scroll.scrollHeight;
  pinned = true;
}
scroll.addEventListener(
  "scroll",
  () => {
    pinned = Date.now() >= jumpingUntil && atEnd();
    if (internet || direct) scheduleMediaAfterScroll();
    scheduleRead();
  },
  { passive: true },
);
const topBar = document.querySelector(".top-bar");
const composeArea = document.querySelector(".compose-area");
// A background WebView, open terminal or phone drawer can leave a whole
// transcript mounted. Acknowledge only finished replies actually in view.
let readTimer, openedMarker;
function scheduleRead() {
  clearTimeout(readTimer);
  if (openedMarker !== current?.unread_marker) openedMarker = null;
  if (live && current && (openedMarker || messages.some((m) => m.unread)))
    readTimer = setTimeout(markVisibleRead, 300);
}
async function markVisibleRead() {
  if (!live || !current || document.hidden || !document.hasFocus() || !scroll.clientHeight ||
      scroll.closest("[inert]") || isComposerSheetOpen() || document.querySelector("dialog:modal")) return;
  // Only acknowledge the reminder seen when the user chose this context.
  // A chat already open here or on another device must not consume a new mark.
  if (openedMarker && openedMarker === current.unread_marker && messagesByChat.has(current.id)) {
    const marker = openedMarker;
    api("chats/" + current.id + "/read", { opened: marker }, "PATCH").then(() => {
      if (openedMarker === marker) openedMarker = null;
    }).catch(() => {}); // Retry on the next view change.
  }
  const top = Math.max(scroll.getBoundingClientRect().top, topBar.getBoundingClientRect().bottom);
  const bottom = composeArea.getBoundingClientRect().top;
  const visible = messages.filter((m) => {
    if (!m.unread || m.chat_id !== current.id) return false;
    const rect = rowById.get(m.id)?.getBoundingClientRect();
    return rect && Math.min(rect.bottom, bottom) - Math.max(rect.top, top) >= 12;
  });
  if (!visible.length) return;
  try {
    const readChatId = current.id;
    await api("chats/" + readChatId + "/read", visible.map((m) => m.id));
    for (const m of visible) m.unread = false;
    if (current?.id === readChatId) {
      cacheChatMessages(readChatId, messages, hasOlder, undefined);
    }
  } catch {
    // Reconnect or the next view change will retry. Never clear on failure.
  }
}
window.addEventListener("focus", scheduleRead);
document.addEventListener("visibilitychange", scheduleRead);
document.addEventListener("close", scheduleRead, true);
const readObserver = new MutationObserver(scheduleRead);
for (const id of ["view-prism", "conversation", "composerSheet"])
  readObserver.observe($(id), { attributeFilter: ["inert", "data-mode", "data-open"] });

const chatResize = new ResizeObserver((entries) => {
  if (entries.some((entry) => entry.target === topBar)) {
    scroll.style.setProperty("--bar-height", topBar.offsetHeight + "px");
  }
  if (entries.some((entry) => entry.target === composeArea)) {
    scroll.style.setProperty("--compose-height", composeArea.offsetHeight + "px");
  }
  if (pinned) bottom();
  scheduleRead();
});
chatResize.observe(scroll);
chatResize.observe(list);
chatResize.observe(topBar, { box: "border-box" });
chatResize.observe(composeArea, { box: "border-box" });

const sameTurnStream = (a, b) =>
  a.chat_id === b.chat_id && a.request_id === b.request_id && (a.task_id || null) === (b.task_id || null);

function failureResolutionFor(msg) {
  if (!msg || msg.role === "check" || msg.status !== "failed") return "";
  let retried = false;
  let confirmed = false;
  for (const other of messages) {
    if (other.id <= msg.id || !sameTurnStream(other, msg)) continue;
    if (other.role === "check") {
      if (other.failure_verdict === "checking" && other.status === "running") return "checking";
      if (other.failure_verdict === "false_negative") return "false_negative";
      if (other.failure_verdict === "retrying") retried = true;
      if (other.failure_verdict === "confirmed_failure") confirmed = true;
    } else if (other.role === "assistant") {
      retried = true;
    }
  }
  if (retried) return "retried";
  if (confirmed) return "confirmed_failure";
  return "";
}

function hasLaterRecovery(msg) {
  if (!msg) return false;
  if (msg.task_id) {
    return messages.some((o) => o.id > msg.id && o.chat_id === msg.chat_id && o.task_id === msg.task_id && isTaskPass(o));
  }
  return messages.some((o) => o.id > msg.id && o.chat_id === msg.chat_id && !o.task_id && o.role === "user");
}

function retryExhaustedNote(msg) {
  if (!msg || msg.status !== "failed") return "";
  let retries = 0;
  for (const other of messages) {
    if (other.id >= msg.id || !sameTurnStream(other, msg)) continue;
    if (other.role === "check" && other.failure_verdict === "retrying") retries++;
  }
  if (!retries) return "";
  return `Automatic retry stopped after ${retries} ${retries === 1 ? "attempt" : "attempts"}.`;
}

function buildFailureVerdictBanner(msg) {
  const verdict = msg.failure_verdict;
  if (!verdict) return null;
  const spec = {
    checking: {
      cls: "is-checking",
      icon: "working",
      tag: "Failure check",
      note: "Verifying whether the failure was legitimate or a false negative",
    },
    false_negative: {
      cls: "is-false-negative",
      icon: "check",
      tag: "False negative",
      note: "Work verified complete despite the reported error",
    },
    retrying: {
      cls: "is-retrying",
      icon: "refresh",
      tag: "Auto-retry",
      note: "Prompted the agent to continue cleanly",
    },
    confirmed_failure: {
      cls: "is-confirmed-failure",
      icon: "error",
      tag: "Confirmed failure",
      note: "Verified failure — choose how to proceed",
    },
  }[verdict];
  if (!spec) return null;
  const bar = text("div", "", "failure-verdict " + spec.cls);
  bar.dataset.verdict = verdict;
  const badge = text("span", "", "failure-verdict-badge");
  badge.innerHTML = icon(spec.icon) + "<span></span>";
  badge.querySelector("span").textContent = spec.tag;
  bar.append(badge, text("span", spec.note, "failure-verdict-note"));
  return bar;
}

function buildFailureActions(msg) {
  const request = taskRequest(msg);
  const actions = text("div", "", "failure-actions");

  const cont = text("button", "Continue", "copy failure-action-primary");
  cont.type = "button";
  cont.title = "Inspect current workspace state and continue remaining work";
  cont.onclick = async () => {
    if (cont.disabled || current?.id !== msg.chat_id) return;
    cont.disabled = true;
    const ok = await submitMessage(
      "Continue from the current workspace state, check what already succeeded, and finish the remaining work cleanly.",
      { taskId: msg.task_id || undefined },
    );
    if (!ok) cont.disabled = false;
  };
  actions.append(cont);

  if (request?.text) {
    const again = text("button", "Try again", "copy");
    again.type = "button";
    again.title = "Send this request again";
    again.onclick = async () => {
      if (again.disabled || current?.id !== msg.chat_id) return;
      again.disabled = true;
      const ok = await submitMessage(request.text, { taskId: msg.task_id || undefined });
      if (!ok) again.disabled = false;
    };
    actions.append(again);

    const edit = text("button", "Edit & retry", "copy");
    edit.type = "button";
    edit.onclick = () => {
      if (dictating) voiceBridge?.stopListening?.();
      addressTask(request.task_id || null, request.text.slice(0, 120));
      if (input.value && input.value !== request.text) {
        notice("There’s already a draft here. Save or send it before retrying.");
        return;
      }
      input.value = request.text;
      draftChanged(!!request.dictated);
      input.focus();
    };
    actions.append(edit);
  }
  return actions.childElementCount ? actions : null;
}

const msgSig = (m) =>
  `${m.status}:${m.text.length}:${m.error || ""}:${m.role}:${m.failure_verdict || ""}:${failureResolutionFor(m)}:${m.failure_verdict === "confirmed_failure" && hasLaterRecovery(m) ? "1" : "0"}`;

function isGreenCheck(m) {
  if (m.role !== "check" || m.status !== "completed" || m.error || m.needs_input || m.failure_verdict) return false;
  const raw = (m.text || "").trim();
  // A clean process exit alone says nothing about the result. Leave detailed
  // findings, questions and interactive cards open for the reader.
  if (!raw || raw.length > 320 || /\?|```|^Orchestrator sent subagent back\b/i.test(raw)) return false;
  const cleaned = raw.replace(
    /\b(?:no|none|zero|0|without)\s+(?:remaining|outstanding|open|blocking|failed|failing|errors?|issues?|blockers?|follow-?ups?)\b/gi,
    "",
  );
  const needsAttention =
    /\b(?:blocked|incomplete|not finished|not complete|failed|failing|error|needs?\s+(?:permission|input|approval|credentials|login|auth)|action required|remaining work|outstanding\s+(?:work|issues?)|could not|unable to)\b/i;
  return !needsAttention.test(cleaned) &&
    !/\b(?:not|never|unverified|unable|denied|skipped|pending|cannot|can't|didn't|couldn't)\b/i.test(cleaned) &&
    /\b(?:verified|passed|completed?|successful(?:ly)?|no (?:further|additional) work)\b/i.test(cleaned);
}

function checkPreviewText(raw) {
  const first = String(raw || "")
    .split(/\r?\n/)
    .map((l) => l.trim())
    .find(Boolean);
  if (!first) return "";
  return first
    .replace(/^#+\s*/, "")
    .replace(/[*_`~]/g, "")
    .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
    .trim();
}

function syncCheckCollapse(row, m, timeLabel) {
  if (m.role !== "check") return;
  if (m.failure_verdict) row.dataset.verdict = m.failure_verdict;
  else delete row.dataset.verdict;
  const green = isGreenCheck(m);
  const warn = m.status === "completed" && !m.error && !green && !m.failure_verdict;
  row.classList.toggle("is-green", green);
  row.classList.toggle("is-warn", warn);

  let bar = row.querySelector(":scope > .check-bar");
  const details = row.querySelector(":scope > .check-details");
  if (!green) {
    bar?.remove();
    row.classList.remove("is-expanded");
    if (details) details.hidden = false;
    return;
  }

  const expanded = row.classList.contains("is-expanded");
  if (!bar) {
    bar = document.createElement("button");
    bar.type = "button";
    bar.className = "check-bar";
    const badge = document.createElement("span");
    badge.className = "check-badge";
    badge.innerHTML = icon("check") + "<span>Check finished</span>";
    const preview = text("span", "", "check-preview");
    const tm = text("time", timeLabel);
    const chev = document.createElement("span");
    chev.className = "check-chev";
    chev.innerHTML = icon("down");
    bar.append(badge, preview, tm, chev);
    bar.onclick = () => {
      const next = !row.classList.contains("is-expanded");
      row.classList.toggle("is-expanded", next);
      bar.setAttribute("aria-expanded", String(next));
      if (details) details.hidden = !next;
    };
    row.prepend(bar);
  }
  bar.querySelector(".check-preview").textContent = checkPreviewText(replyText(m.text));
  bar.setAttribute("aria-expanded", String(expanded));
  if (details) details.hidden = !expanded;
}

function ensureAgentActions(container, m) {
  if (!m.text || m.status === "running" || m.role === "user") return;
  let actions = container.querySelector(":scope > .msg-actions");
  if (!actions) {
    actions = text("div", "", "msg-actions");
    container.append(actions);
  }
  if (!actions.querySelector(".speak-msg")) actions.append(speakButton(m));
  if (!actions.querySelector(".pause-msg")) actions.append(pauseButton(m));
  if (!actions.querySelector(".copy")) actions.append(copyButton(replyText(m.text)));
  if (m.task_id && m.role === "assistant" && m.status === "completed" && !actions.querySelector(".task-follow")) {
    const follow = text("button", "Follow up", "task-follow");
    follow.type = "button";
    follow.title = "Continue with this subagent’s history";
    follow.onclick = () => {
      if (current?.id !== m.chat_id) return;
      const request = taskRequest(m);
      addressTask(m.task_id, taskTitle(request || m));
      input.focus();
    };
    actions.append(follow);
  }
}

// Explicit follow-ups have their own drafts. Choosing a destination for an
// ambiguous send keeps the text and attachments the user just tried to send.
let taskRecipient = null;
let separateDraft = false;
let choosingForDraft = false;
function showRecipient(task, title, separate) {
  taskRecipient = task;
  separateDraft = separate;
  $("taskRecipient").hidden = !task;
  $("taskRecipientLabel").textContent = task === "new" ? "Separate task" : task ? "Follow up · " + title : "";
  $("taskRecipient").setAttribute("aria-label", "Clear task selection and return to the main chat");
}
function addressTask(task, title) {
  if (task === taskRecipient) return;
  if (dictating) voiceBridge?.stopListening?.();
  const before = draftKey();
  const key = draftRoot() + ".task";
  const separate = !!task && !choosingForDraft;
  if (task) localStorage.setItem(key, JSON.stringify({ task, title, separate }));
  else localStorage.removeItem(key);
  showRecipient(task, title, separate);
  if (before !== draftKey()) {
    loadDraft();
    updateTools();
  }
}
$("taskRecipient").onclick = () => {
  addressTask(null);
  input.focus();
};

// Split tasks share one user bubble. Use only the assigned part for
// task titles, retry drafts and the individual worker transcript.
function taskRequest(reply) {
  const original = messages.find((m) => m.role === "user" && m.request_id === reply.request_id);
  return original && reply.task_scope
    ? { ...original, task_id: reply.task_id, text: reply.task_scope }
    : original;
}

function taskTitle(request) {
  const raw = request?.text || "";
  const scheduled = raw.match(/^\[ACE scheduled run\] (.+)\n/);
  const goal = raw.replace(/^(?:new task\s*[:–-]\s*|go with\s+)/i, "").replace(/\s+/g, " ").trim();
  return scheduled?.[1] || (goal.length > 120 ? goal.slice(0, 119) + "…" : goal) || "Earlier request";
}

// A correction can be as short as "make it teal". Keep the original
// objective visible while still using the latest request for retries.
function taskObjective(reply) {
  const first = messages.find((m) => m.task_id === reply.task_id);
  return (first && taskRequest(first)) || taskRequest(reply);
}

// A task can change reply IDs during adjustments and completion checks.
let taskView = null;
const taskActions = {
  consult_parent: ["Asking main chat", "Main chat consultation finished"],
  wait_approval: ["Waiting for approval", "Approval resolved"],
  read_files: ["Reading files", "File read finished"],
  search_files: ["Searching files", "File search finished"],
  command: ["Running a command", "Command finished"],
  edit_files: ["Editing files", "File edit finished"],
  search_web: ["Searching the web", "Web search finished"],
  generate_image: ["Generating an image", "Image generation finished"],
  thinking: ["Thinking", "Thinking finished"],
  view_image: ["Viewing an image", "Viewed image"],
  tool: ["Using a tool", "Tool call finished"],
};

const adjustmentLabels = { queued: "Update queued", accepted: "Update accepted", restarting: "Restarting with update" };

function needsTaskInput(m) {
  return Boolean(
    liveApprovalForTask(m.task_id) ||
      reviews.pendingTask(m.task_id) ||
      pendingInputFor(m.id) ||
      current?.pending_clarification?.message_id === m.id ||
      (m.needs_input && !current?.pending_inputs && current?.attention === "needs_input"),
  );
}

// Keep volatile usage out of persisted transcripts and navigation caches.
// A live parent consultation can overlap the provider for the same task.
let workloadMemory = new Map();
function memoryLabel(bytes) {
  return bytes >= 1024 ** 3 ? (bytes / 1024 ** 3).toFixed(1) + " GiB" : Math.ceil(bytes / 1024 ** 2) + " MiB";
}

function memoryFor(m) {
  return live && m.status === "running" && workloadMemory.get(m.task_id || m.id);
}

function showMemory(el, sample) {
  if (!el) return;
  const label = sample?.waiting ? "Waiting for memory" : sample?.label || "";
  if (el.textContent !== label) el.textContent = label;
  el.hidden = !label;
  el.title = sample?.detail || "";
}

export function syncWorkloadMemory(samples = []) {
  if (!workloadMemory.size && !samples.length) return;
  const next = new Map();
  for (const sample of samples) {
    const key = sample.task_id || sample.message_id || sample.loop_id;
    if (!key) continue;
    const entry = next.get(key) || { bytes: 0, swap: 0, waiting: false, limits: [] };
    entry.waiting ||= sample.waiting;
    if (sample.current_bytes != null) {
      entry.bytes += sample.current_bytes;
      entry.swap += sample.swap_bytes || 0;
      entry.limits.push(memoryLabel(sample.limit_bytes));
    }
    next.set(key, entry);
  }
  for (const entry of next.values()) {
    if (!entry.limits.length) continue;
    entry.label = memoryLabel(entry.bytes) + " RAM";
    entry.detail = "Includes subprocesses · Limit per process group " + entry.limits.join(" + ") +
      (entry.swap ? " · " + memoryLabel(entry.swap) + " swap" : "");
  }
  workloadMemory = next;
  for (const el of document.querySelectorAll("[data-loop-memory]")) showMemory(el, next.get(el.dataset.loopMemory));
  for (const m of messages) {
    if (m.status !== "running" || m.chat_id !== current?.id || m.task_id) continue;
    showMemory(rowById.get(m.id)?.querySelector(".workload-memory"), memoryFor(m));
  }
  if (taskPanel.open && !taskView && current && taskIndex?.chat === current.id) {
    const latest = latestTasks();
    for (const view of $("taskList").querySelectorAll(".task-link[data-task]")) {
      const m = latest.get(view.dataset.task);
      if (m?.status === "running") updateTaskListStatus(view, m);
    }
  }
  if (taskPanel.open && taskView?.latest?.status === "running") updateTaskStatus();
}

function taskStatus(m) {
  if (m.status === "queued") return "Update queued";
  const approval = liveApprovalForTask(m.task_id);
  if (approval) {
    if (approval.handoff_kind === "screen") return "Screen handoff";
    return approval.browser_handoff ? "Browser handoff" : "Approval needed";
  }
  if (reviews.pendingTask(m.task_id)) return "Permission needed";
  if (m.status === "running") {
    if (!live) return "Reconnecting…";
    if (m.adjustment) return adjustmentLabels[m.adjustment];
    if (memoryFor(m)?.waiting) return "Waiting for memory";
    if (m.role === "check") return m.failure_verdict === "checking" ? "Checking failure" : "Checking";
    return "Running";
  }
  if (needsTaskInput(m)) return pendingInputFor(m.id)?.requires_approval ? "Approval needed" : "Needs input";
  if (m.failure_verdict === "confirmed_failure") return "Failure confirmed";
  if (m.failure_verdict === "false_negative") return "Verified";
  return m.status[0].toUpperCase() + m.status.slice(1);
}

function taskControls(m, request) {
  const adjust = text("button", m.status === "running" ? "Adjust" : "Follow up", "task-adjust");
  adjust.onclick = () => {
    if (current?.id !== m.chat_id) return;
    $("taskDialog").close();
    addressTask(m.task_id, taskTitle(request));
    input.focus();
  };
  if (m.status !== "running") return [adjust];
  const stop = text("button", "Stop", "task-stop");
  stop.title = "Stop only this task";
  stop.onclick = async () => {
    if (stop.disabled || current?.id !== m.chat_id) return;
    stop.disabled = true;
    try {
      await api("chats/" + m.chat_id + "/stop", { message_id: m.id, active_only: true });
    } catch (e) {
      $("taskDialog").close();
      notice(e.message);
    } finally {
      stop.disabled = false;
      if (current?.id === m.chat_id) refresh().catch((e) => notice(e.message));
    }
  };
  return [adjust, stop];
}

function updateTaskStatus() {
  if (!taskView?.latest) return;
  const m = taskView.latest;
  const running = m.status === "running";
  const status = taskStatus(m);
  if ($("taskStatus").textContent !== status) $("taskStatus").textContent = status;
  $("taskStatus").dataset.status = needsTaskInput(m)
    ? "waiting"
    : m.failure_verdict === "confirmed_failure"
      ? "failed"
      : m.status;
  const activity = running && live && m.activity;
  const labels = taskActions[activity?.action];
  const usage = memoryFor(m);
  showMemory($("taskMemory"), usage?.waiting ? null : usage);
  // A new activity line takes space from the transcript on short screens.
  const detail = labels ? labels[activity.finished ? 1 : 0] + " · " + contextTime.format(new Date(activity.at)) : "";
  if ($("taskActivity").hidden !== !detail || $("taskActivity").textContent !== detail) {
    updateTaskTranscript(() => {
      $("taskActivity").hidden = !detail;
      $("taskActivity").textContent = detail;
    });
  }
  $("taskActions").querySelector(".task-stop")?.toggleAttribute("inert", !live);
}

function tickTaskTimer() {
  const seconds = Math.max(0, Math.floor((Date.now() - taskView.started) / 1000));
  $("taskElapsed").textContent = Math.floor(seconds / 60) + ":" + String(seconds % 60).padStart(2, "0");
}

// A queued update can be withdrawn without stopping the original task. The
// host checks the exact ID and rejects cancellation once the update starts.
function cancelQueuedUpdate(m) {
  const button = text("button", "Cancel update", "btn");
  button.type = "button";
  button.onclick = async () => {
    if (button.disabled || current?.id !== m.chat_id || !live) return;
    button.disabled = true;
    try {
      await api("chats/" + m.chat_id + "/stop", { message_id: m.id, queued_only: true });
      if (taskView?.id === m.task_id) taskFeedback("Update cancelled");
    } catch (e) {
      if (taskView?.id === m.task_id) taskFeedback(e.message);
    } finally {
      button.disabled = false;
      if (current?.id === m.chat_id) refresh().catch((e) => notice(e.message));
    }
  };
  return button;
}

// Don't duplicate interactive cards, media requests or chat element IDs.
function taskMessage(m, previous) {
  const row = text("div", "", "task-message");
  row.dataset.message = m.id;
  row.dataset.role = m.role;
  const name = m.role === "user" ? (m.dictated ? "You · Dictated" : "You")
    : m.role === "orchestrator" ? "ACE · Main chat"
    : m.role === "check" ? (m.failure_verdict ? "Failure check" : "Completion check") : agentName(m);
  const label = text("div", "", "msg-meta");
  label.append(text("strong", name), text("time", contextTime.format(new Date(m.created_at))));
  if (m.status === "adjusted") label.append(text("span", "Adjusted"));
  const copy = text("div", m.text, "task-copy");
  if (m.status === "queued") {
    copy.textContent = "Update queued for when this task finishes.";
    label.append(cancelQueuedUpdate(m));
  } else if (m.role !== "user" && hasProgress(m)) {
    copy.className = "progress-pass";
    // Preserve open groups and scroll positions across a task refresh.
    const stream = previous?.querySelector(".progress-stream") || text("div", "", "progress-stream");
    copy.replaceChildren(stream);
    renderTimeline(stream, m);
  } else if (!m.text && m.status === "running") {
    copy.classList.add("thinking");
    copy.textContent = m.role === "check"
      ? (m.failure_verdict === "checking" ? "Checking reported failure…" : "Checking the reply…")
      : "Waiting for the first update…";
  }
  row.append(label);
  if (m.role === "check" && m.failure_verdict) {
    const verdictBanner = buildFailureVerdictBanner(m);
    if (verdictBanner) row.append(verdictBanner);
  }
  row.append(copy);
  if (m.error) {
    const res = failureResolutionFor(m);
    const label = res === "false_negative" ? "Cleared false negative: " + m.error
      : res === "retried" ? "Retried after: " + m.error
      : res === "checking" ? "Reported failure (verifying…): " + m.error
      : m.error;
    row.append(text("div", label, "issue" + (res ? " is-" + (res === "checking" ? "checking" : "resolved") : "")));
  }
  return row;
}

function updateTaskTranscript(render) {
  const box = $("taskTranscript");
  const follow = atEnd(box);
  render(box);
  if (follow) box.scrollTop = box.scrollHeight;
}

// Keep the task index independent of the chat's 30-message scrollback.
// Only the open context and selected transcript are cached in this panel.
const taskPanel = $("taskDialog");
const taskDraft = $("taskDraft");
const overlayTasks = matchMedia("(max-width: 1079px)");
const compactTasks = matchMedia("(max-width: 699px)");
let taskIndex = null;

function showTaskPanel() {
  if (!taskPanel.open) {
    closePanel();
    closeComposerSheet();
    if ($("view-prism").classList.contains("drawer")) closeDrawer();
    if (overlayTasks.matches) taskPanel.showModal();
    else taskPanel.show();
    $("tasksButton").setAttribute("aria-expanded", "true");
  }
  if (!taskIndex || taskIndex.chat !== current?.id) {
    taskIndex = { chat: current?.id, rows: new Map() };
    loadTaskIndex();
  }
}

overlayTasks.onchange = () => {
  if (!taskPanel.open) return;
  const focus = document.activeElement;
  const box = taskView ? $("taskTranscript") : $("taskList");
  const top = box.scrollTop;
  const follow = taskView && atEnd(box);
  taskPanel.classList.add("task-instant-close");
  taskPanel.close();
  void taskPanel.offsetHeight;
  taskPanel.classList.remove("task-instant-close");
  showTaskPanel();
  if (taskPanel.contains(focus)) focus.focus({ preventScroll: true });
  box.scrollTop = follow ? box.scrollHeight : top;
};

taskPanel.addEventListener("click", (event) => {
  if (
    event.target !== taskPanel ||
    !taskPanel.matches(":modal") ||
    event.detail === 0 ||
    $("view-prism").classList.contains("task-sliding")
  )
    return;
  const rect = taskPanel.getBoundingClientRect();
  if (
    event.clientX < rect.left ||
    event.clientX > rect.right ||
    event.clientY < rect.top ||
    event.clientY > rect.bottom
  ) {
    taskPanel.close();
  }
});

async function loadTaskIndex(before) {
  const index = taskIndex;
  if (!index?.chat || index.chat !== current?.id || !taskPanel.open) return;
  if (index.loading) {
    if (!before) index.again = true;
    return;
  }
  index.loading = true;
  index.error = "";
  try {
    const page = await api("chats/" + index.chat + "/tasks" + (before ? "?before=" + before : ""));
    if (index !== taskIndex || index.chat !== current?.id || !taskPanel.open) return;
    for (const t of page.items) {
      if (t.chat_id === index.chat && !(index.rows.get(t.task_id)?.id > t.id)) index.rows.set(t.task_id, t);
    }
    if (!index.paged || before) index.before = page.before;
    if (before) index.paged = true;
  } catch {
    index.error = "Couldn’t load saved tasks. Retry";
  } finally {
    index.loading = false;
    if (index === taskIndex && index.chat === current?.id && taskPanel.open) {
      if (index.again) {
        index.again = false;
        loadTaskIndex();
      }
      renderTasks();
    }
  }
}

function taskGoal(m) {
  const saved = taskIndex?.rows.get(m.task_id);
  return saved ? { id: saved.goal_message_id, text: saved.goal } : taskObjective(m);
}

function taskFeedback(value) {
  $("taskFeedback").hidden = !value;
  $("taskFeedback").textContent = value;
}

function updateTaskSend() {
  const space = current && spaceFor(current);
  $("taskSend").disabled = !taskView?.latest || taskView.chat !== current?.id || !taskDraft.value.trim() ||
    busy || !live || !space || space.archived || !!current?.archived || !available(target);
}
taskDraft.oninput = () => {
  if (!taskView) return;
  const key = taskView.draftKey;
  if (taskDraft.value) localStorage.setItem(key, taskDraft.value);
  else localStorage.removeItem(key);
  taskFeedback("");
  updateTaskSend();
};
taskDraft.onkeydown = (e) => {
  if (e.key !== "Enter" || e.shiftKey || e.isComposing || compactTasks.matches) return;
  e.preventDefault();
  $("taskSend").click();
};
$("taskComposer").onsubmit = async (event) => {
  event.preventDefault();
  const view = taskView;
  if (!view || $("taskSend").disabled || view.chat !== current?.id) return;
  const draft = taskDraft.value;
  taskFeedback("Sending…");
  let receipt = "Sent";
  const ok = await submitMessage(draft, {
    taskId: view.id,
    onAccepted: request => { if (request.queue_after_message_id) receipt = "Update queued"; },
  });
  if (ok && localStorage.getItem(view.draftKey) === draft) localStorage.removeItem(view.draftKey);
  if (taskView?.draftKey !== view.draftKey || taskDraft.value !== draft) return;
  if (ok) taskDraft.value = "";
  taskFeedback(ok ? receipt : $("notice").textContent || "Couldn’t send. Your draft is saved.");
  updateTaskSend();
};

async function loadTaskThread(view, before) {
  if (view.loading) return;
  view.loading = true;
  view.error = "";
  const path = "chats/" + view.chat;
  try {
    const [page, summary] = await Promise.all([
      api(path + "/messages?task_id=" + view.id + (before ? "&before=" + before : "")),
      !before && !taskIndex.rows.has(view.id) ? api(path + "/tasks?task_id=" + view.id) : null,
    ]);
    if (taskView !== view || view.chat !== current?.id || !taskPanel.open) return;
    const row = summary?.items.find((t) => t.chat_id === view.chat && t.task_id === view.id);
    if (row) taskIndex.rows.set(view.id, row);
    const own = page.filter((m) => m.chat_id === view.chat && m.task_id === view.id);
    if (!own.length && !before && !view.latest) throw Error("Task unavailable");
    for (const m of own) view.thread.set(m.id, m);
    view.before = page.length === 30 ? page[0].id : null;
  } catch {
    view.error = "Couldn’t load task history. Retry";
  } finally {
    view.loading = false;
    if (taskView === view && view.chat === current?.id && taskPanel.open) renderTaskDetail(!!before);
  }
}

function renderTaskDetail(prepending = false) {
  if (taskView.chat !== current?.id) return taskPanel.close();
  // Prefer streamed objects so a delayed history response cannot roll back
  // accepted steering or replace the object receiving live progress.
  for (const m of messages) {
    if (m.chat_id === taskView.chat && m.task_id === taskView.id) taskView.thread.set(m.id, m);
  }
  const thread = [...taskView.thread.values()].filter((m) => !(m.status === "adjusted" && !m.text))
    .sort((a, b) => a.id - b.id);
  const latest = thread.findLast(isTaskPass);
  const box = $("taskTranscript");
  const oldHeight = box.scrollHeight;
  const more = text("button", taskView.error || "Earlier activity", "more");
  more.onclick = () => loadTaskThread(taskView, taskView.before);
  if (!latest) {
    box.replaceChildren(taskView.error ? more : text("p", "Loading task…"));
    return;
  }
  const request = taskGoal(latest);
  const original = thread.find((m) => m.task_scope);
  if (original && !taskView.before && request?.id && !thread.some((m) => m.id === request.id)) {
    thread.unshift({ ...original, id: request.id, role: "user", text: original.task_scope, status: "completed", error: null });
  }
  const goal = taskTitle(request);
  $("taskGoal").textContent = goal;
  const pending = needsTaskInput(latest);
  const changed = taskView.latest?.id !== latest.id || taskView.latest.status !== latest.status ||
    taskView.pending !== pending || taskView.goalMessage !== request?.id;
  taskView.latest = latest;
  taskView.pending = pending;
  taskView.goalMessage = request?.id;
  if (changed) {
    $("taskAgent").textContent = [agentName(latest), modelName(latest)].filter(Boolean).join(" · ");
    const jump = text("button", pending && latest.status !== "running" ? "Review in chat" : "Show in chat", "task-jump");
    jump.onclick = () => {
      taskPanel.close();
      jumpToMessage(pending && latest.status !== "running" ? latest.id : request?.id || latest.id);
    };
    const [adjust, stop] = taskControls(latest, request);
    $("taskActions").replaceChildren(jump);
    if (choosingForDraft) $("taskActions").append(adjust);
    if (stop) $("taskActions").append(stop);
    taskDraft.placeholder = pending ? "Reply to this task…" : stop ? "Steer this task…" : "Continue this task…";
    clearInterval(taskView.timer);
    if (latest.status === "running") {
      taskView.started = Date.parse(latest.created_at);
      tickTaskTimer();
      taskView.timer = setInterval(tickTaskTimer, 1000);
    } else {
      $("taskElapsed").textContent = "";
    }
  }
  updateTaskTranscript((box) => {
    const previous = new Map(Array.from(box.children, (row) => [row.dataset.message, row]));
    const rows = thread.map((m) => taskMessage(m, previous.get(String(m.id))));
    if (taskView.before || taskView.error) rows.unshift(more);
    box.replaceChildren(...rows);
  });
  renderTaskApproval();
  updateTaskStatus();
  updateTaskSend();
  if (prepending) box.scrollTop += box.scrollHeight - oldHeight;
}

function selectTask(m) {
  clearInterval(taskView?.timer);
  taskView = m ? { id: m.task_id, chat: m.chat_id, thread: new Map(),
    draftKey: "ace.draft." + m.chat_id + ".steer." + m.task_id } : null;
  for (const id of ["taskHint", "taskList", "newTask"]) $(id).hidden = !!m;
  $("taskDetail").hidden = $("taskBack").hidden = !m;
  $("taskTitle").textContent = m ? "Task" : "Tasks";
  $("taskGoal").textContent = m?.goal || "";
  $("taskStatus").textContent = $("taskAgent").textContent = $("taskElapsed").textContent = "";
  $("taskActivity").hidden = true;
  showMemory($("taskMemory"), null);
  $("taskTranscript").replaceChildren();
  $("taskApproval")?.replaceChildren();
  if ($("taskApproval")) $("taskApproval").hidden = true;
  $("taskActions").replaceChildren();
  taskDraft.value = taskView ? localStorage.getItem(taskView.draftKey) || "" : "";
  taskFeedback("");
  updateTaskSend();
}

function openTask(m) {
  if (!m.task_id || !current || current.id !== m.chat_id) return;
  showTaskPanel();
  selectTask(m);
  loadTaskThread(taskView);
  renderTasks();
  $("taskBack").focus();
}

// Progress is read-only. Never fetch media or mount interactive cards from a preview.
const progressMd = markdownIt({ html: false, breaks: true }).disable(["image", "link", "autolink"]);
const progressFence = progressMd.renderer.rules.fence;
progressMd.renderer.rules.fence = (tokens, i, ...args) => {
  const token = tokens[i];
  if (token.info.trim() === "ace-ui") {
    try {
      const card = JSON.parse(token.content);
      const title = typeof card.title === "string" && card.title.trim();
      // Only the original chat card can act on a decision or grant approval.
      return "<p><strong>" + progressMd.utils.escapeHtml(title || "See details in chat") + "</strong></p>";
    } catch {}
  }
  return progressFence(tokens, i, ...args);
};

const stepLabels = {
  read_files: "Read files", search_files: "Search files", command: "Run command",
  edit_files: "Edit files", search_web: "Search web", generate_image: "Generate image",
  view_image: "View image", thinking: "Thinking", tool: "Tool call",
};
const stepTime = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit", second: "2-digit" });

function progressStep(step, running, summary) {
  const row = text("li", "", "progress-step");
  const name = step.name || stepLabels[step.action] || "Tool call";
  const status = step.failed ? "Failed" : step.finished ? "Finished" :
    !running ? "No result" : live ? "Running" : "Reconnecting…";
  const meta = [status];
  if (step.exit_code != null) meta.push("exit " + step.exit_code);
  const ms = step.duration_ms;
  if (ms != null) meta.push(ms < 1000 ? ms + " ms" : (ms / 1000).toFixed(1) + " s");
  row.dataset.state = step.failed ? "failed" : !step.finished && running ? "running" : "idle";
  const time = text("time", stepTime.format(new Date(step.at)));
  time.dateTime = step.at;
  row.append(text("strong", name), time, text("span", meta.join(" · ")));
  const pending = running && !step.finished;
  if (step.action === "thinking") {
    if (summary) {
      const body = text("div", "", "message-body progress-summary");
      progressMarkdown(body, summary);
      row.append(body);
    } else {
      row.append(text("div", pending ? "Waiting for a reasoning summary…" : "No reasoning summary was shared.", "progress-note"));
    }
  } else if (step.has_output) {
    row.append(text("pre", "Loading output…", "progress-result"));
  } else {
    row.append(text("div", pending ? "Waiting for output…" : "No text output was saved.", "progress-note"));
  }
  return row;
}

// Fetch only expanded results. Async replies target the original nodes, never
// a new task, chat or pass. Tool output is plain text even when it looks like HTML.
async function loadStepOutputs(m, pending) {
  const indices = [...pending.keys()];
  const path = "chats/" + m.chat_id + "/messages/" + m.id + "/tool-output";
  try {
    const results = new Map(await api(path + "?first=" + indices[0] + "&last=" + indices.at(-1)));
    for (const [index, box] of pending) {
      box.textContent = results.get(index) ?? "Output is no longer available.";
    }
  } catch {
    for (const box of pending.values()) box.textContent = "Couldn’t load output. Reopen Tool calls to retry.";
  }
}

function progressGroup(cls, glyph) {
  const group = text("details", "", cls);
  const header = text("summary", "");
  header.innerHTML = icon(glyph) + "<span></span>" + icon("chevronRight");
  group.append(header);
  if (cls === "progress-thinking") group.append(text("div", "", "message-body progress-standalone"));
  group.append(text("ol", "", "progress-steps"));
  return group;
}

function progressMarkdown(body, value) {
  if (body.renderedText === value) return;
  body.renderedText = value;
  body.hidden = !value;
  body.innerHTML = value ? progressMd.render(value) : "";
}

function updateGroup(group, label, entry, m, running) {
  const { steps, summaries, first } = entry;
  group.querySelector("summary span").textContent = label;
  const body = group.querySelector(".progress-standalone");
  if (body) progressMarkdown(body, steps.length ? "" : summaries[0]);
  const list = group.querySelector(".progress-steps");
  group.ontoggle = () => {
    if (!group.open) return list.replaceChildren();
    const pending = new Map();
    for (const [index, step] of steps.entries()) {
      // A later call finishing shouldn't replace a result being read or selected.
      const old = list.children[index];
      const version = [step.finished, step.has_output, !step.finished && running, !step.finished && live, summaries[index]].join("/");
      if (old?.stepVersion === version) continue;
      const row = progressStep(step, running, summaries[index]);
      row.stepVersion = version;
      if (step.has_output && entry.kind === "tools") pending.set(first + index, row.querySelector(".progress-result"));
      if (old) old.replaceWith(row);
      else list.append(row);
    }
    if (pending.size) loadStepOutputs(m, pending);
  };
  group.ontoggle();
}

function hasProgress(m) {
  return m.status === "running" || m.status === "queued" || m.progress?.steps.length || m.reasoning_summary || m.text;
}

// Positions are in UTF-16 units, just like chat_delta offsets. A completed
// tool keeps its original position even if other calls finished first.
function timeline(m) {
  const steps = m.progress?.steps || [];
  const summary = m.reasoning_summary || "";
  const entries = [];
  const boundaries = new Set([0, ...(m.progress?.responses || [])]);
  const groups = new Map();
  let hasRanges = false;
  for (const [index, step] of steps.entries()) {
    const offset = step.text_offset || 0;
    boundaries.add(offset);
    if (!groups.has(offset)) groups.set(offset, []);
    const at = groups.get(offset);
    const kind = step.action === "thinking" ? "thinking" : "tools";
    if (at.at(-1)?.kind !== kind) {
      const first = index + m.progress.omitted;
      at.push({ kind, first, key: "step-" + first, steps: [], summaries: [] });
    }
    const entry = at.at(-1);
    entry.steps.push(step);
    if (step.summary_range) {
      hasRanges = true;
      entry.summaries[entry.steps.length - 1] = summary.slice(...step.summary_range).trim();
    }
  }
  const positions = [...boundaries].sort((a, b) => a - b);
  for (const [index, offset] of positions.entries()) {
    entries.push(...(groups.get(offset) || []));
    const value = m.text.slice(offset, positions[index + 1]);
    if (value.trim()) entries.push({ kind: "response", key: "text-" + offset, value });
  }
  // Replies saved before timeline support may have only a standalone summary.
  if (summary && !hasRanges && !m.progress?.omitted) {
    let group = entries.findLast((e) => e.kind === "thinking");
    if (!group) {
      group = { kind: "thinking", key: "summary", steps: [], summaries: [] };
      entries.unshift(group);
    }
    group.summaries.push(summary);
  }
  return entries;
}

function renderTimeline(stream, m) {
  const running = m.status === "running";
  const version = [m.progress?.revision, m.reasoning_summary?.length, m.status, live].join("/");
  const previous = new Map(Array.from(stream.children, (el) => [el.dataset.entry, el]));
  let cursor = stream.firstElementChild;
  for (const entry of timeline(m)) {
    const thinking = entry.kind === "thinking";
    let node = previous.get(entry.key);
    if (!node) {
      node = entry.kind === "response" ? text("div", "", "message-body progress-output")
        : progressGroup("progress-" + entry.kind, thinking ? "sparkle" : "terminal");
      node.dataset.entry = entry.key;
    }
    if (node !== cursor) stream.insertBefore(node, cursor);
    cursor = node.nextElementSibling;
    previous.delete(entry.key);
    if (entry.kind === "response") {
      progressMarkdown(node, entry.value);
    } else if (node.dataset.version !== version) {
      node.dataset.version = version;
      const summary = entry.summaries.some(Boolean);
      const label = thinking ? (summary ? "Thinking summary" : "Thinking") : "Tool calls · " + entry.steps.length;
      updateGroup(node, label, entry, m, running);
      const active = running && entry.steps.some((s) => !s.finished);
      node.dataset.state = active ? "running" : entry.steps.some((s) => s.failed) ? "failed" : "done";
    }
  }
  for (const old of previous.values()) old.remove();
}

function renderProgress(panel, passes) {
  const follow = panel.childElementCount && atEnd(panel);
  const previous = new Map(Array.from(panel.children, (el) => [el.dataset.pass, el]));
  for (const m of passes.filter(hasProgress)) {
    const key = String(m.id);
    let pass = previous.get(key);
    if (!pass) {
      pass = text("div", "", "progress-pass");
      pass.dataset.pass = key;
      pass.append(text("div", "", "progress-status"), text("div", "", "progress-limit"),
        text("div", "", "progress-stream"));
      panel.append(pass);
    }
    previous.delete(key);
    const status = taskStatus(m);
    const label = pass.querySelector(".progress-status");
    const title = (m.role === "orchestrator" ? "Orchestrator" : m.role === "check" ? (m.failure_verdict ? "Failure check" : "Completion check") : agentName(m)) + " · " + status;
    if (label.textContent !== title) label.textContent = title;
    const omitted = pass.querySelector(".progress-limit");
    omitted.hidden = !m.progress?.omitted;
    if (!omitted.hidden) omitted.textContent = m.progress.omitted + " earlier activity steps omitted";
    renderTimeline(pass.querySelector(".progress-stream"), m);
  }
  for (const old of previous.values()) old.remove();
  if (follow) panel.scrollTop = panel.scrollHeight;
}

function updateDelegationLabel(link, reply) {
  const status = reply.status === "queued" ? taskStatus(reply)
    : reply.status !== "running" ? (reply.needs_input ? taskStatus(reply) : "Subagent progress")
    : !live || reply.adjustment || liveApprovalForTask(reply.task_id) ? taskStatus(reply)
    : reply.role === "check"
      ? (reply.failure_verdict === "checking" ? "Checking reported failure" : "Subagent checking work")
      : "Sent to subagent";
  const label = reply.task_scope ? status + " · " + taskTitle(taskRequest(reply)) : status;
  const span = link.querySelector("span");
  if (span.textContent !== label) span.textContent = label;
}

function syncDelegationLink(row, passes) {
  const reply = passes.at(-1);
  let details = row.querySelector(`.delegation[data-task="${CSS.escape(reply.task_id)}"]`);
  // Keep the timeline readable after the final interactive answer appears.
  if (!passes.some(hasProgress)) {
    details?.remove();
    return;
  }
  if (!details) {
    details = text("details", "", "delegation");
    details.dataset.task = reply.task_id;
    const link = text("summary", "", "delegation-link");
    link.innerHTML = icon("branch") + "<span></span>" + icon("chevronRight");
    const panel = text("div", "", "progress-body");
    panel.tabIndex = 0;
    panel.setAttribute("role", "region");
    panel.setAttribute("aria-label", "Subagent output");
    const full = text("button", "View full task", "task-jump");
    full.type = "button";
    full.setAttribute("aria-haspopup", "dialog");
    details.append(link, panel, full);
    row.append(details);
  }
  const link = details.querySelector("summary");
  link.dataset.task = reply.task_id;
  updateDelegationLabel(link, reply);
  details.querySelector("button").onclick = () => openTask(reply);
  const panel = details.querySelector(".progress-body");
  details.ontoggle = () => details.open ? renderProgress(panel, passes) : panel.replaceChildren();
  if (details.open) renderProgress(panel, passes);
}

function updateProgress(msg) {
  if (!msg.task_id) return;
  if (taskView?.latest === msg) {
    const stream = $("taskTranscript").querySelector(`[data-message="${msg.id}"] .progress-stream`);
    if (stream) updateTaskTranscript(() => renderTimeline(stream, msg));
  }
  const request = taskRequest(msg);
  const details = rowById.get(request?.id)?.querySelector(`.delegation[data-task="${CSS.escape(msg.task_id)}"]`);
  if (details && (msg.adjustment || !live)) updateDelegationLabel(details.firstElementChild, msg);
  if (details?.open) renderProgress(details.querySelector(".progress-body"), messages.filter((m) =>
    m.request_id === msg.request_id && m.task_id === msg.task_id && m.role !== "user"));
  if ($("taskDialog").open && !taskView) {
    const view = $("taskList").querySelector(`.task-link[data-task="${CSS.escape(msg.task_id)}"]`);
    if (view) updateTaskListStatus(view, msg);
  }
}

function updateTaskListStatus(view, m) {
  const when = new Date(m.created_at);
  const time = when.toDateString() === new Date().toDateString() ? contextTime.format(when) : contextDate.format(when);
  const usage = memoryFor(m);
  const meta = [taskStatus(m), usage?.label, agentName(m), !usage?.label && time].filter(Boolean).join(" · ");
  const activity = live && m.activity;
  const label = taskActions[activity?.action]?.[activity.finished ? 1 : 0];
  const steps = m.progress && m.progress.steps.length + m.progress.omitted;
  const liveApp = liveApprovalForTask(m.task_id);
  const progress = liveApp?.title || pendingInputFor(m.id)?.title || [label, steps && (steps + (steps === 1 ? " step" : " steps"))].filter(Boolean).join(" · ");
  const [status, , detail] = view.children;
  status.title = usage?.detail || "";
  if (status.textContent !== meta) status.textContent = meta;
  if (detail.textContent !== progress) detail.textContent = progress;
  detail.hidden = !progress;
}

// Keep offsets and speech current synchronously. Markdown, layout reads and
// scroll writes only need the last state of each visible reply in a frame.
const dirtyReplies = new Map();
function queueReply(msg) {
  if (!dirtyReplies.size) requestAnimationFrame(paintReplies);
  dirtyReplies.set(msg.id, msg);
}

function paintReplies() {
  const batch = [...dirtyReplies.values()];
  dirtyReplies.clear();
  let follow;
  for (const msg of batch) {
    // A snapshot, context switch or finished pass supersedes queued work.
    if (msg.chat_id !== current?.id || !messages.includes(msg) || msg.status !== "running") continue;
    if (msg.task_id) {
      updateProgress(msg);
      if (taskView?.latest === msg) updateTaskStatus();
      continue;
    }
    const row = rowById.get(msg.id);
    if (!row || row.dataset.sig === msgSig(msg)) continue;
    follow ??= Date.now() >= jumpingUntil && atEnd();
    body($("msg" + msg.id), msg);
    row.dataset.sig = msgSig(msg);
  }
  if (follow) bottom();
}

function isTaskPass(m) {
  return m.role !== "user" && m.status !== "queued" && m.status !== "skipped";
}

function latestTasks() {
  const latest = new Map(taskIndex.rows);
  for (const m of messages) {
    if (!m.task_id || m.chat_id !== current?.id || !isTaskPass(m)) continue;
    if (!(latest.get(m.task_id)?.id > m.id)) latest.set(m.task_id, m);
  }
  return latest;
}

function renderTasks() {
  const active = messages.filter((m) => m.task_id && m.chat_id === current?.id && m.status === "running");
  const jobs = pendingSchedules(current?.id);
  const pulses = jobs.filter((job) => job.kind === "heartbeat");
  const pill = $("heartbeats");
  pill.hidden = !pulses.length;
  pill.replaceChildren(...pulses.map((job) => {
    const button = text("button", "", "frosted-glass");
    button.type = "button";
    button.innerHTML = icon("calendar");
    button.append("Heartbeat · " + job.name + (job.paused ? " · Paused" : ""));
    button.setAttribute("aria-haspopup", "dialog");
    button.onclick = () => manageSchedule(job);
    return button;
  }));
  const button = $("tasksButton");
  const waiting =
    liveSubagentApprovals(current).length > 0 ||
    (current && reviews.pending(current.id)) ||
    current?.pending_inputs?.some((p) => p.task_id) ||
    (current?.pending_clarification && messages.some((m) => m.task_id && m.id === current.pending_clarification.message_id));
  button.dataset.running = String(active.length);
  button.dataset.schedules = String(jobs.length);
  button.classList.toggle("attention", !!waiting);
  button.title = waiting ? "Tasks · Needs your input" : active.length ? "Tasks · Working" : "Tasks";
  button.setAttribute("aria-description", button.title);
  if (!taskPanel.open) return;
  // On wide screens the first chat message can create the context while
  // its empty task list is already docked alongside the composer.
  if (!taskIndex?.chat && current && !taskView) showTaskPanel();
  if (taskIndex?.chat !== current?.id) return;
  $("taskPermissions").hidden = $("permissionBanner").hidden || !current || !reviews.pending(current.id);
  $("taskContext").textContent = [activeSpace()?.name, current?.title || "New context"].filter(Boolean).join(" · ");
  if (taskView) return renderTaskDetail();

  const latest = latestTasks();
  const rows = [];
  const groups = new Map([
    ["Needs your input", []], ["Working", []], ["Stopped or failed", []], ["Completed", []],
  ]);
  for (const m of latest.values()) {
    const heading = needsTaskInput(m) ? "Needs your input" : m.status === "running" ? "Working"
      : m.status === "completed" && m.failure_verdict !== "confirmed_failure" ? "Completed" : "Stopped or failed";
    groups.get(heading).push(m);
  }
  for (const [heading, group] of groups) {
    if (!group.length) continue;
    rows.push(text("h3", heading));
    group.sort((a, b) => heading === "Working" ? a.id - b.id : b.id - a.id);
    for (const m of group) {
      const row = text("div", "", "task-item task-turn");
      row.dataset.status = needsTaskInput(m)
        ? "waiting"
        : m.failure_verdict === "confirmed_failure"
          ? "failed"
          : m.status;
      const request = taskGoal(m);
      const view = text("button", "", "task-link");
      view.append(text("small", ""), text("span", taskTitle(request)), text("small", ""));
      updateTaskListStatus(view, m);
      view.insertAdjacentHTML("beforeend", icon("chevronRight"));
      view.title = "Open task";
      view.dataset.task = m.task_id;
      view.onclick = () => openTask(m);
      row.append(view);
      if (m.status === "running") row.append(...taskControls(m, request));
      rows.push(row);
    }
  }
  if (taskIndex.error || taskIndex.before) {
    const more = text("button", taskIndex.error || "Earlier tasks", "more");
    more.disabled = taskIndex.loading;
    more.onclick = () => loadTaskIndex(taskIndex.before);
    rows.push(more);
  } else if (!latest.size) {
    rows.push(text("p", taskIndex.loading ? "Loading tasks…" :
      "No tasks yet. Ask ACE to take on a goal in this context, or start a separate task.", "task-empty"));
  }
  if (jobs.length) rows.push(text("h3", "Schedules"), ...jobs.map(scheduleButton));
  const focused = document.activeElement?.closest(".task-link")?.dataset.task;
  $("taskList").replaceChildren(...rows);
  if (focused) $("taskList").querySelector(`[data-task="${CSS.escape(focused)}"]`)?.focus({ preventScroll: true });
}
$("taskBack").onclick = () => {
  if (!taskView) return;
  const id = taskView.id;
  selectTask(null);
  renderTasks();
  const link = Array.from($("taskList").querySelectorAll(".task-link")).find((el) => el.dataset.task === id);
  (link || taskPanel.querySelector("[data-close]")).focus();
};
taskPanel.oncancel = (event) => {
  if (!taskView) return;
  event.preventDefault();
  $("taskBack").click();
};
window.addEventListener("keydown", (e) => {
  if (e.key !== "Escape" || e.defaultPrevented || !taskPanel.open || document.querySelector("dialog:modal")) return;
  e.preventDefault();
  window.__aceTaskBack();
});
taskPanel.onclose = () => {
  if (taskPanel.open) return;
  $("tasksButton").setAttribute("aria-expanded", "false");
  choosingForDraft = false;
  taskIndex = null;
  selectTask(null);
};
window.__aceTaskBack = () => {
  const stats = $("statsDialog");
  if (stats.open && !document.querySelector("dialog:modal:not(#statsDialog, #taskDialog)")) {
    stats.close();
    return true;
  }
  const file = $("linkedFile");
  if (file?.open && !document.querySelector("dialog:modal:not(#linkedFile, #taskDialog)")) {
    file.close();
    return true;
  }
  if (!taskPanel.open || document.querySelector("dialog:modal:not(#taskDialog)")) return false;
  if (taskView) $("taskBack").click();
  else taskPanel.close();
  return true;
};
function showTasks(hint) {
  choosingForDraft = !!hint && !!input.value && !taskRecipient && busy;
  selectTask(null);
  $("taskHint").textContent = hint || "";
  showTaskPanel();
  renderTasks();
}
$("tasksButton").onclick = () => taskPanel.open ? taskPanel.close() : showTasks();
$("newTask").onclick = () => {
  taskPanel.close();
  addressTask("new");
  input.focus();
};

async function postTurn(path, request, fromVoice) {
  const pending = outgoing.get(request.request_id);
  const what = pendingDecisions.has(request.answer_to) ? "choice" : "message";

  // The event stream can deliver the saved turn before the POST returns.
  // A closed card alone proves nothing: another device may have answered.
  const receipt = new Promise((resolve) => {
    pending.check = (rows) => {
      if (hasReceipt(rows, pending.chatId, request.request_id)) resolve(true);
    };
  });
  // If both the response and live updates are delayed, check by ID.
  // Never resend an action to find out whether it was accepted.
  const check = () => api(path + "/messages?request_id=" + encodeURIComponent(request.request_id))
    .then(pending.check).catch(() => {});
  const timer = setTimeout(check, 1500);
  try {
    const accepted = api(path + (fromVoice ? "/voice" : "/messages"), request)
      .then((ack) => Number.isSafeInteger(ack?.message_id) && ack.message_id > 0);
    if (!await Promise.race([accepted, receipt])) throw Error("No confirmation received for this " + what + ".");
  } catch (e) {
    if (e.detail || !live) throw e;
    // An earlier lookup may have preceded the commit. On transport failure
    // give a fresh lookup or a late event a bounded chance to confirm it.
    clearTimeout(timer);
    check();
    let limit;
    try {
      const timeout = new Promise((resolve) => { limit = setTimeout(() => resolve(false), 2000); });
      if (!(await Promise.race([receipt, timeout]))) {
        throw Error("Couldn’t confirm your " + what + ". Check the chat before trying again.");
      }
    } finally {
      clearTimeout(limit);
    }
  } finally {
    clearTimeout(timer);
    delete pending.check;
  }
}

async function sendToAgent(path, request, key, fromVoice) {
  try {
    return await postTurn(path, request, fromVoice);
  } catch (e) {
    if (path !== "chats/" + current?.id) throw e;
    if (e.detail?.choose_task) {
      localStorage.removeItem(key);
      throw e;
    }
    if (!e.detail?.replace_message_id) throw e;
    const dialog = $("adjustDialog");
    if (dialog.open) throw Error("Finish the current decision before adjusting another task.");
    // Restore the original draft while the user chooses how to send it.
    const pending = outgoing.get(request.request_id);
    setSending(pending, false);
    $("adjustSubject").textContent = e.detail.subject;
    const canQueue = e.detail.can_queue === true;
    $("queueUpdate").hidden = !canQueue;
    $("adjustHint").textContent = canQueue
      ? "Queue the update to let this run finish first. Restart stops it now and applies your change to the same task. New task runs separately."
      : "This agent can’t read changes mid-run. Restarting stops this run and passes its progress and your change to a new run. Other tasks keep working.";
    dialog.returnValue = "cancel";
    dialog.showModal();
    await new Promise((resolve) => dialog.addEventListener("close", resolve, { once: true }));
    if (canQueue && dialog.returnValue === "queue") {
      request.task_id = e.detail.task_id;
      request.queue_after_message_id = e.detail.replace_message_id;
    } else if (dialog.returnValue === "restart") {
      request.task_id = e.detail.task_id;
      request.replace_message_id = e.detail.replace_message_id;
    } else if (dialog.returnValue === "new") {
      delete request.task_id;
      request.new_task = true;
    } else {
      throw Error("Message not sent. The agent is still working.");
    }
    setSending(pending, true);
    // Keep the original selection for idempotent retries after a lost
    // acknowledgement, even when the restart dialog changed the destination.
    return postTurn(path, request, fromVoice);
  }
}

function buildMessageRow(m) {
  const row = text("article", "", m.role);
  if (m.id != null) row.dataset.id = String(m.id);
  const timeLabel = new Date(m.created_at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  const meta = text("div", "", "msg-meta");
  if (m.role !== "user") {
    const dot = text("i", "", "msg-prov-dot");
    dot.setAttribute("aria-hidden", "true");
    if (m.provider) dot.dataset.provider = m.provider;
    meta.append(dot);
  }
  meta.append(
    text(
      "strong",
      m.role === "user"
        ? (m.dictated ? "You · Dictated" : "You")
        : (m.role === "orchestrator"
            ? "Orchestrator · "
            : m.role === "check"
              ? (m.failure_verdict ? "Failure check · " : "Completion check · ")
              : "") + display(m),
    ),
    text("time", timeLabel),
  );
  if (m.role !== "user" && m.status === "running" && !m.task_id) {
    const usage = text("span", "", "workload-memory");
    showMemory(usage, memoryFor(m));
    meta.append(usage);
  }
  if (m.role === "user" && m.text && m.status !== "running") {
    meta.append(copyButton(m.text));
  }
  const content = text("div", "", "message-body");
  if (m.id != null) content.id = "msg" + m.id;
  body(content, m);
  if (m.role === "check") {
    const details = text("div", "", "check-details");
    details.append(meta, content);
    ensureAgentActions(details, m);
    row.append(details);
    syncCheckCollapse(row, m, timeLabel);
  } else {
    row.append(meta);
    if (m.task_scope) row.append(text("div", taskTitle({ text: m.task_scope }), "task-scope"));
    row.append(content);
    ensureAgentActions(row, m);
  }
  row.dataset.sig = msgSig(m);
  row.dataset.status = m.status;
  return row;
}

function setSending({ row, draft }, sending) {
  if (row) row.hidden = !sending;
  if (!draft || sendingDraftKey !== draftKey()) return;
  input.value = sending ? "" : draft.text;
  draftDictated = !sending && draft.dictated;
  sizeInput();
  if (draft.files.length) {
    if (sending) pendingAttachments = pendingAttachments.filter((att) => !draft.files.includes(att));
    else pendingAttachments.unshift(...draft.files);
    renderAttachmentBar();
  }
}

function showOutgoing(request) {
  const row = buildMessageRow({
    role: "user", status: "sending", created_at: Date.now(), dictated: request.dictated,
    text: request.dictated ? request.text : request.text.trim(),
  });
  const status = text("span", "Sending…", "delivery-status");
  status.setAttribute("role", "status");
  row.querySelector("time").before(status);
  list.append(row);
  setThreadMode(true, false);
  bottom();
  return row;
}

// Promote the same bubble in place so a fast receipt never replays the
// entrance animation. Only the saved user row can supply IDs for file links.
function confirmOutgoing(row, saved) {
  row.dataset.status = "completed";
  row.querySelector(".delivery-status")?.remove();
  if (!saved) return;
  outgoing.delete(saved.request_id);
  row.dataset.id = String(saved.id);
  row.dataset.sig = msgSig(saved);
  row.querySelector("time").textContent = new Date(saved.created_at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  const content = row.querySelector(".message-body");
  content.id = "msg" + saved.id;
  if (content.textContent !== saved.text || content.children.length) body(content, saved);
}

function renderMessages(reset = false, { prepending = false } = {}) {
  const follow = reset || (!prepending && Date.now() >= jumpingUntil && atEnd());
  const desired = [];
  const activeIds = new Set();
  const delegated = new Map();
  for (const m of messages) {
    if (!m.task_id || m.role === "user") continue;
    if (!delegated.has(m.request_id)) delegated.set(m.request_id, new Map());
    const tasks = delegated.get(m.request_id);
    if (!tasks.has(m.task_id)) tasks.set(m.task_id, []);
    tasks.get(m.task_id).push(m);
  }
  let lastUser;

  for (const m of messages) {
    // Subagents stream into their own view. Only publish their finished replies
    // here, keeping every user message (including adjustments) in context.
    if (m.task_id && m.role !== "user" && (m.status === "running" || m.status === "queued" || m.status === "adjusted")) continue;
    if (m.status === "adjusted" && !m.text) continue;
    activeIds.add(m.id);
    if (lastUser && m.role === "user" && !same(lastUser, m)) {
      desired.push(text("div", "Switched to " + display(m), "handoff"));
    }
    let row = rowById.get(m.id);
    const sig = msgSig(m);
    const pending = m.role === "user" && outgoing.get(m.request_id);
    if (pending && pending.chatId === m.chat_id) {
      pending.check?.([m]);
      row ||= pending.row;
      confirmOutgoing(row, m);
      rowById.set(m.id, row);
    }
    if (!row) {
      row = buildMessageRow(m);
      rowById.set(m.id, row);
      if (!hydratingThread && !prepending && !seenIds.has(m.id)) {
        row.classList.add("msg-enter");
        row.addEventListener("animationend", () => row.classList.remove("msg-enter"), { once: true });
      }
    } else if (row.dataset.sig !== sig) {
      const wasPending = row.dataset.status === "running";
      const content = row.querySelector(".message-body");
      body(content, m);
      if (wasPending && m.status !== "running") {
        row.querySelector(".workload-memory")?.remove();
        content.classList.add("body-settled");
        content.addEventListener("animationend", () => content.classList.remove("body-settled"), {
          once: true,
        });
        if (m.role === "user") {
          const meta = row.querySelector(".msg-meta");
          if (m.text && !meta.querySelector(".copy")) meta.append(copyButton(m.text));
        } else {
          const hostBox = m.role === "check" ? row.querySelector(":scope > .check-details") || row : row;
          ensureAgentActions(hostBox, m);
        }
      }
      if (m.role === "check") {
        const timeLabel = new Date(m.created_at).toLocaleTimeString([], {
          hour: "2-digit",
          minute: "2-digit",
        });
        syncCheckCollapse(row, m, timeLabel);
      }
      row.dataset.sig = sig;
      row.dataset.status = m.status;
    }
    if (m.role === "user") {
      const tasks = delegated.get(m.request_id);
      for (const passes of tasks?.values() || []) syncDelegationLink(row, passes);
      for (const details of row.querySelectorAll(".delegation")) {
        if (!tasks?.has(details.dataset.task)) details.remove();
      }
    }
    desired.push(row);
    if (m.role === "user") lastUser = m;
  }

  for (const pending of outgoing.values()) {
    if (pending.chatId === current?.id) desired.push(pending.row);
  }
  for (const id of Array.from(rowById.keys())) {
    if (!activeIds.has(id)) rowById.delete(id);
  }

  // Reconcile children without destroying existing message elements
  let cursor = list.firstChild;
  for (const node of desired) {
    if (cursor === node) {
      cursor = cursor.nextSibling;
    } else {
      list.insertBefore(node, cursor);
    }
  }
  while (cursor) {
    const next = cursor.nextSibling;
    cursor.remove();
    cursor = next;
  }

  for (const m of messages) seenIds.add(m.id);
  if (messages.length > 0) hydratingThread = false;
  scheduleRead();

  setThreadMode(Boolean(current || desired.length), true);
  $("older").hidden = !hasOlder;
  renderTasks();
  updateTools();
  if (follow) bottom();
}

function mainReply() {
  return messages.find((m) => m.chat_id === current?.id && m.status === "running" && !m.task_id);
}

function renderArchivedBanner(space = current ? spaceFor(current) : activeSpace()) {
  const banner = $("archivedContextBanner");
  if (!banner) return;
  const isArchived = Boolean(current?.archived);
  banner.hidden = !isArchived;
  const btn = $("restoreContextBtn");
  if (btn) btn.disabled = !isArchived || busy || !live || !space || space.archived;
}

// Typing should never walk the transcript or restart approval countdowns.
function updateSend(space = current ? spaceFor(current) : activeSpace()) {
  const hasReadyAtt = pendingAttachments.some((a) => a.status === "ready");
  const isUploading = pendingAttachments.some((a) => a.status === "uploading");
  const disabled =
    busy ||
    !live ||
    isUploading ||
    // Send can finish capture before the first word appears. The submit
    // handler checks again once the recognizer has produced the draft.
    (!dictating && !input.value.trim() && !hasReadyAtt) ||
    !available(target) ||
    finishingSend ||
    !space ||
    space.archived ||
    !!current?.archived;
  if ($("send").disabled !== !!disabled) $("send").disabled = !!disabled;
}

function updateTools() {
  syncThinkingTone();
  scroll.setAttribute("aria-label", current?.title ? "Context messages · " + current.title : "Context messages");
  const running = !!current?.active_message;
  const foreground = running && !!mainReply();
  $("stop").hidden = !foreground && !(voiceMode && running);
  $("stop").title = !foreground && current?.active_messages?.length > 1 ? "Choose a task to stop" : "Stop reply";
  $("stop").setAttribute("aria-label", $("stop").title);
  const space = current ? spaceFor(current) : activeSpace();
  const isArchived = !!current?.archived;
  renderArchivedBanner(space);
  updateSend(space);
  if (taskView) updateTaskSend();
  if ($("attachBtn")) $("attachBtn").disabled = busy || !live || !space || space.archived || isArchived;
  $("tune").disabled = busy || !live || isArchived;
  $("composerOptionsBtn").disabled = busy || !live || isArchived;
  if ($("composerLoopBtn")) $("composerLoopBtn").disabled = busy || !live || isArchived;
  if ($("voiceModeBtn")) $("voiceModeBtn").disabled = !live || isArchived;
  $("chatAgent").disabled = busy || !target || !live || isArchived;
  $("turnOptions").disabled = busy || !available(target) || !live || isArchived;
  if ($("subagentFieldset")) $("subagentFieldset").disabled = $("turnOptions").disabled;
  $("chatModel").disabled = $("turnOptions").disabled || $("chatModel").dataset.fixed === "true";
  if ($("subagentModel")) {
    $("subagentModel").disabled =
      Boolean($("subagentFieldset")?.disabled) || $("subagentModel").dataset.fixed === "true";
  }
  if ($("chatModelTrigger")) $("chatModelTrigger").disabled = $("chatAgent").disabled;
  const autoCheckEnabled = current ? current.completion_check !== false : newCheck;
  $("autoCheck").setAttribute("aria-checked", String(autoCheckEnabled));
  syncAssumedControls();
  renderAssumedIntentBanner();
  syncLoopControls();
  renderContextLoopBanner();
  syncComposerSummary(target, autoCheckEnabled, activeAssumedIntent(), activeSubagentTarget());
  $("moveHint").hidden = !isScratchChat(current) || running || isArchived;
  $("moveHint").disabled = $("workspace").disabled = busy || !live || dictating;
  $("folderName").textContent = space
    ? (space.root !== space.path ? "Isolated · " : "") + space.name
    : "Choose workspace";
  $("workspace").title = space?.path || "Open workspace";
  const header = $("contextHeader");
  if (header) {
    const spaceLabel = space ? (space.root !== space.path ? "Isolated · " : "") + space.name : "";
    const titleLabel = current ? (current.title || "New context") : "New context";
    header.hidden = !space;
    header.dataset.hasContext = String(Boolean(current));
    $("contextCrumbSpace").textContent = spaceLabel;
    $("contextCrumbTitle").textContent = titleLabel;
    header.title = current
      ? `${spaceLabel} · ${titleLabel}${isArchived ? " (Archived)" : ""} — Context details`
      : `${spaceLabel} — Switch workspace`;
    header.setAttribute(
      "aria-label",
      current
        ? `Context details for ${titleLabel}${isArchived ? " (Archived)" : ""} in ${spaceLabel}`
        : `Workspace ${spaceLabel}`,
    );
  }
  if (isArchived) input.placeholder = "Restore this context to send messages";
  else if (dictating) input.placeholder = " "; // Reserve the empty line for the status indicator.
  else if (sharedWeb && !live) input.placeholder = "Write a draft…";
  else input.placeholder = target ? "Message " + agentName(target) + "…" : "Install a coding agent to chat";
}

const contextTime = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit" });
const contextDate = new Intl.DateTimeFormat(undefined, { day: "numeric", month: "short" });

let editingContext;
const contextRead = $("contextRead");
const contextDismissInput = $("contextDismissInput");
const archiveContextBtn = $("archiveContext");
const contextArchiveHint = $("contextArchiveHint");
function syncContextRead(chat) {
  contextRead.hidden = typeof chat.unread !== "boolean";
  editingContext.unread = chat.unread;
  contextRead.innerHTML = icon(chat.unread ? "mailOpen" : "mail");
  contextRead.append(chat.unread ? "Mark as read" : "Mark as unread");
}
function syncContextInput(chat) {
  if (!contextDismissInput) return;
  const count = Array.isArray(chat.pending_inputs) ? chat.pending_inputs.length : 0;
  editingContext.pendingInputCount = count;
  contextDismissInput.hidden = count === 0;
  if (!count) return;
  contextDismissInput.innerHTML = icon("check");
  contextDismissInput.append(count === 1 ? "Dismiss needs input" : `Dismiss ${count} input prompts`);
}
function syncContextArchive(chat) {
  if (!archiveContextBtn) return;
  const isArchived = Boolean(chat.archived);
  editingContext.archived = isArchived;
  archiveContextBtn.innerHTML = icon(isArchived ? "restore" : "archive");
  archiveContextBtn.append(isArchived ? "Restore context" : "Archive context");
  archiveContextBtn.classList.toggle("primary", isArchived);
  if (contextArchiveHint) {
    contextArchiveHint.textContent = isArchived
      ? "Returns this context to its workspace so you can continue the conversation."
      : "Hides this context on all devices, pauses attached schedules and keeps its history.";
  }
}
function syncEditingContext(chat) {
  if (!$("contextDialog").open || editingContext?.id !== chat?.id) return;
  if (chat.unread !== editingContext.unread) syncContextRead(chat);
  const count = Array.isArray(chat.pending_inputs) ? chat.pending_inputs.length : 0;
  if (count !== editingContext.pendingInputCount) syncContextInput(chat);
  if (Boolean(chat.archived) !== Boolean(editingContext.archived)) syncContextArchive(chat);
}
function contextDetails(chat) {
  const { id, title: original } = chat;
  editingContext = { id, original };
  contextRead.disabled = false;
  syncContextRead(chat);
  if (contextDismissInput) contextDismissInput.disabled = false;
  syncContextInput(chat);
  if (archiveContextBtn) archiveContextBtn.disabled = false;
  syncContextArchive(chat);
  const code = $("contextId");
  code.textContent = id;
  $("copyContextId").replaceChildren(copyButton(id, "Copy context ID", code));
  showContextSchedules(id);
  $("contextName").value = original || "";
  $("contextName").readOnly = false;
  $("contextError").textContent = "";
  $("renameContext").disabled = true;
  $("contextDialog").showModal();
}

function sortByUpdatedDesc(items) {
  return items.slice().sort((a, b) => {
    const dt = Date.parse(b.updated_at || "") - Date.parse(a.updated_at || "");
    return dt !== 0 ? dt : String(a.id).localeCompare(String(b.id));
  });
}

function applyArchivedState(chat) {
  const ws = spaceFor(chat);
  if (chat.archived) {
    for (const [spaceId, cached] of chatsBySpace) {
      if (cached.items.some((c) => c.id === chat.id)) {
        chatsBySpace.set(spaceId, { ...cached, items: cached.items.filter((c) => c.id !== chat.id) });
      }
    }
    const existing = archivedChatsState.items.find((c) => c.id === chat.id);
    const items = existing && existing.updated_at === chat.updated_at
      ? archivedChatsState.items.map((c) => (c.id === chat.id ? chat : c))
      : sortByUpdatedDesc([chat, ...archivedChatsState.items.filter((c) => c.id !== chat.id)]);
    archivedChatsState = { ...archivedChatsState, items };
  } else {
    if (archivedChatsState.items.some((c) => c.id === chat.id)) {
      archivedChatsState = {
        ...archivedChatsState,
        items: archivedChatsState.items.filter((c) => c.id !== chat.id),
      };
    }
    if (ws) {
      const cached = chatsBySpace.get(ws.id);
      if (cached) {
        if (cached.loading && !cached.items.length) {
          chatsBySpace.delete(ws.id);
        } else if (cached.items.some((c) => c.id === chat.id)) {
          cached.items = cached.items.map((c) => (c.id === chat.id ? chat : c));
        } else if (cached.hasMore) {
          chatsBySpace.delete(ws.id);
        } else {
          chatsBySpace.set(ws.id, {
            items: sortByUpdatedDesc([chat, ...cached.items]),
            hasMore: cached.hasMore,
          });
        }
      }
    }
  }
  syncEditingContext(chat);
  renderHistory();
}

async function setContextArchived(id, archived, { fromDialog = false } = {}) {
  const saved = await api("chats/" + id + "/archive", { archived }, "PATCH");
  if (saved?.id !== id) throw Error("Update the ACE host to archive contexts.");
  const wasCurrent = archived && current?.id === id;
  applyArchivedState(saved);
  if (wasCurrent) {
    if (voiceMode) setVoiceMode(false);
    open(null);
  } else if (!archived && current?.id === id) {
    current = saved;
    updateTools();
  }
  if (fromDialog && editingContext?.id === id && $("contextDialog").open) {
    $("contextDialog").close();
  }
  if (archived) {
    notice("Context archived.");
    const undo = text("button", "Undo", "copy");
    undo.type = "button";
    undo.onclick = () => {
      undo.disabled = true;
      setContextArchived(id, false)
        .then((restored) => {
          if (wasCurrent && !current && !input.value.trim()) {
            const ws = spaceFor(restored);
            if (ws && !ws.archived) openInWorkspace(ws.id, restored);
          }
        })
        .catch((e) => notice(e.message));
    };
    $("notice").append(" ", undo);
  } else {
    notice("Context restored.");
  }
  clearTimeout(catalogTimer);
  syncCatalog();
  return saved;
}

if (archiveContextBtn) {
  archiveContextBtn.onclick = async () => {
    const editing = editingContext;
    if (!editing) return;
    archiveContextBtn.disabled = true;
    $("contextError").textContent = "";
    try {
      await setContextArchived(editing.id, !editing.archived, { fromDialog: true });
    } catch (e) {
      if (editing === editingContext && $("contextDialog").open) $("contextError").textContent = e.message;
      else notice(e.message);
    } finally {
      if (editing === editingContext) archiveContextBtn.disabled = false;
    }
  };
}

$("restoreContextBtn")?.addEventListener("click", async () => {
  const targetChat = current;
  if (!targetChat?.archived) return;
  const btn = $("restoreContextBtn");
  btn.disabled = true;
  try {
    await setContextArchived(targetChat.id, false);
  } catch (e) {
    notice(e.message);
  } finally {
    updateTools();
  }
});

contextRead.onclick = async () => {
  const editing = editingContext;
  contextRead.disabled = true;
  $("contextError").textContent = "";
  try {
    const chat = await api("chats/" + editing.id + "/read", { unread: !editing.unread }, "PATCH");
    if (chat?.id !== editing.id) throw Error("Update the ACE host to change read status.");
    if (editing === editingContext && $("contextName").value === editing.original)
      $("contextDialog").close();
  } catch (e) {
    if (editing === editingContext && $("contextDialog").open) $("contextError").textContent = e.message;
    else notice(e.message);
  } finally {
    if (editing === editingContext) contextRead.disabled = false;
  }
};

if (contextDismissInput) {
  contextDismissInput.onclick = async () => {
    const editing = editingContext;
    contextDismissInput.disabled = true;
    $("contextError").textContent = "";
    try {
      const ok = await dismissNeedsInput(null, editing.id, { rethrow: true });
      if (ok && editing === editingContext && $("contextName").value === editing.original)
        $("contextDialog").close();
    } catch (e) {
      if (editing === editingContext && $("contextDialog").open) $("contextError").textContent = e.message;
      else notice(e.message);
    } finally {
      if (editing === editingContext) contextDismissInput.disabled = false;
    }
  };
}

$("contextName").oninput = () => {
  const name = $("contextName").value.trim();
  $("contextError").textContent = "";
  $("renameContext").disabled = !name || name === editingContext.original;
};
$("contextForm").onsubmit = async (event) => {
  event.preventDefault();
  const editing = editingContext;
  const submit = $("renameContext");
  if (!editing || submit.disabled) return;
  const title = $("contextName").value.trim();
  if ([...title].length > 100) {
    $("contextError").textContent = "Use up to 100 characters.";
    return;
  }
  submit.disabled = $("contextName").readOnly = true;
  $("contextError").textContent = "";
  try {
    const chat = await api("chats/" + editing.id + "/title", { title, expected_title: editing.original }, "PATCH");
    if (chat?.id !== editing.id) throw Error("Update the ACE host to rename contexts.");
    if (editing === editingContext) $("contextDialog").close();
  } catch (e) {
    if (editing === editingContext && $("contextDialog").open) {
      $("contextError").textContent = e.message;
      submit.disabled = $("contextName").readOnly = false;
    } else notice(e.message);
  }
};

function renderHistory() {
  for (const [space, group] of workspaceGroups()) {
    const entry = chatsBySpace.get(space.id);
    if ((!entry || entry.stale) && live && !entry?.loading) {
      loadSpaceChats(space.id, { background: space.id !== activeSpace()?.id });
    }
    renderSpaceHistory(space.id, group);
  }
  renderArchivedContexts();
}

async function loadArchivedChats(reset = false) {
  if (!live) return;
  if (archivedChatsState.loading && !reset) return;
  const offset = reset ? 0 : archivedChatsState.items.length;
  const pending = {
    items: archivedChatsState.items.slice(),
    hasMore: reset ? false : archivedChatsState.hasMore,
    loading: true,
    loaded: archivedChatsState.loaded,
    error: false,
  };
  archivedChatsState = pending;
  renderArchivedContexts();
  try {
    const page = await api(archivedChatsQuery(offset));
    if (archivedChatsState !== pending) return;
    const merged = reset ? page : pending.items.concat(page.filter((c) => !pending.items.some((p) => p.id === c.id)));
    archivedChatsState = {
      items: merged,
      hasMore: page.length === 50,
      loading: false,
      loaded: true,
      error: false,
    };
  } catch (e) {
    if (archivedChatsState !== pending) return;
    archivedChatsState = { ...pending, loading: false, error: true };
    if (!isAbortError(e)) notice(e.message);
  }
  renderArchivedContexts();
}

function renderArchivedContexts() {
  const details = $("archivedContexts");
  const host = $("archivedContextList");
  const more = $("moreArchivedChats");
  if (!details || !host || !more) return;
  const serverTotal = totalArchivedChats();
  const count = archivedChatsState.loaded
    ? Math.max(serverTotal, archivedChatsState.items.length)
    : serverTotal || archivedChatsState.items.length;
  details.hidden = count === 0;
  if (count === 0) details.open = false;
  const countEl = $("archivedContextCount");
  if (countEl) countEl.textContent = count ? `(${count})` : "";
  if (details.open && !archivedChatsState.loaded && !archivedChatsState.loading && !archivedChatsState.error && live) {
    loadArchivedChats(true);
  }
  const { items: chats, hasMore, loading, error } = archivedChatsState;
  if ($("contextDialog").open) {
    const editing = chats.find((c) => c.id === editingContext?.id);
    if (editing) syncEditingContext(editing);
  }
  host.setAttribute("aria-busy", String(!!loading));
  host.toggleAttribute("data-error", !!error);
  more.hidden = !hasMore && !error;
  more.disabled = !!loading;
  more.textContent = error ? "Retry" : "Load more";
  more.onclick = () => loadArchivedChats(error && !archivedChatsState.loaded);
  const today = new Date().toDateString();
  const listSig =
    today +
    "|" +
    chats
      .map((c) => `${c.id}\t${c.title || ""}\t${c.updated_at || ""}\t${spaceFor(c)?.name || ""}\t${display(c)}`)
      .join("\n");
  if (listSig === historySignatures.get(host) && host.children.length === chats.length) {
    const activeId = current?.id || "";
    for (const el of host.querySelectorAll(".history-row")) {
      el.classList.toggle("selected", el.dataset.chatId === activeId);
    }
    return;
  }
  historySignatures.set(host, listSig);
  host.replaceChildren(
    ...chats.map((c) => {
      const el = text("button", "", "history-row" + (current?.id === c.id ? " selected" : ""));
      el.type = "button";
      el.dataset.chatId = c.id;
      const updated = new Date(c.updated_at);
      const label =
        updated.toDateString() === today ? contextTime.format(updated) : contextDate.format(updated);
      const space = spaceFor(c);
      el.title = [c.title || "New context", space?.name, display(c), "Archived"].filter(Boolean).join(" · ");
      const mark = text("i", "", "archived-row-icon");
      mark.setAttribute("aria-hidden", "true");
      mark.innerHTML = icon("archive");
      const meta = text("small", [space?.name, agentName(c), label].filter(Boolean).join(" · "));
      el.append(mark, text("span", c.title || "New context"), meta);
      const latest = () => archivedChatsState.items.find((item) => item.id === c.id);
      el.onclick = () => {
        const chat = latest();
        if (!chat) return;
        const targetSpace = spaceFor(chat);
        if (!targetSpace || targetSpace.archived) {
          notice("Restore this workspace to open its context.");
          return;
        }
        openInWorkspace(targetSpace.id, chat);
      };
      return sidebarRow(el, "Manage archived context " + (c.title || "New context"), "Manage context", () => {
        const chat = latest();
        if (chat) contextDetails(chat);
      });
    }),
  );
}

$("archivedContexts")?.addEventListener("toggle", () => {
  if ($("archivedContexts").open && !archivedChatsState.loaded && !archivedChatsState.loading && live) {
    loadArchivedChats(true);
  }
});

const spaceLoadQueue = [];
let activeSpaceLoads = 0;

function persistSpaceChats(id, items, hasMore) {
  if (!id || !Array.isArray(items)) return;
  cacheSet(
    "space:" + id,
    { items: items.slice(0, 50), hasMore: Boolean(hasMore) || items.length > 50 },
    { group: "space", maxGroupItems: 24 },
  );
}

function pumpSpaceQueue() {
  if (!live) {
    spaceLoadQueue.length = 0;
    return;
  }
  while (activeSpaceLoads < 1 && spaceLoadQueue.length) {
    const next = spaceLoadQueue.shift();
    const cached = chatsBySpace.get(next.id);
    if (cached && !cached.stale && !next.more && !cached.error) continue;
    runLoadSpaceChats(next.id, next);
  }
}

function loadSpaceChats(id, { more = false, background = false } = {}) {
  const previous = chatsBySpace.get(id);
  if (previous?.loading) return;
  if (background && activeSpaceLoads >= 1) {
    if (!spaceLoadQueue.some((j) => j.id === id && j.more === more)) {
      spaceLoadQueue.push({ id, more });
    }
    return;
  }
  runLoadSpaceChats(id, { more });
}

async function runLoadSpaceChats(id, { more = false } = {}) {
  const previous = chatsBySpace.get(id);
  if (previous?.loading) return;
  const offset = more ? (previous?.items.length || 0) : 0;
  const pending = {
    items: previous?.items || [],
    hasMore: previous?.hasMore,
    loading: true,
    dirty: false,
  };
  chatsBySpace.set(id, pending);
  activeSpaceLoads++;
  try {
    const page = await api(chatsQuery(offset, id));
    // A newer chat event, move or reconnect may have replaced this list.
    if (chatsBySpace.get(id) !== pending) return;
    const merged = more
      ? pending.items.concat(page.filter((c) => !pending.items.some((p) => p.id === c.id)))
      : page;
    const hasMore = page.length === 50;
    chatsBySpace.set(id, { items: merged, hasMore });
    if (!more) persistSpaceChats(id, merged, hasMore);
    if (pending.dirty && live) {
      chatsBySpace.set(id, { items: merged, hasMore, stale: true });
    }
  } catch (e) {
    if (chatsBySpace.get(id) !== pending) return;
    chatsBySpace.set(id, { ...pending, loading: false, error: true });
    if (!isAbortError(e)) notice(e.message);
  } finally {
    activeSpaceLoads = Math.max(0, activeSpaceLoads - 1);
    renderHistory();
    pumpSpaceQueue();
  }
}

const statusLabels = {
  needs_input: "Needs input",
  error: "Failed",
  unread: "Unread",
  working: "Working",
};
function sidebarStatus(c) {
  if (
    liveSubagentApprovals(c).length > 0 ||
    reviews.pending(c.id) ||
    c.pending_clarification ||
    c.attention === "needs_input"
  ) {
    return "needs_input";
  }
  if (c.attention === "error") return "error";
  if (c.active_message || c.active_subagents) return "working";
  return c.attention === "unread" ? "unread" : "";
}

function renderSpaceHistory(id, group) {
  const { items: chats = [], hasMore, loading, error } = chatsBySpace.get(id) || {};
  if ($("contextDialog").open) {
    const editing = chats.find((c) => c.id === editingContext?.id);
    if (editing) syncEditingContext(editing);
  }
  const today = new Date().toDateString();
  const host = group.querySelector(".history-list");
  host.setAttribute("aria-busy", String(!!loading));
  host.toggleAttribute("data-error", !!error);
  const more = group.querySelector(".more-chats");
  more.hidden = !hasMore && !error;
  more.disabled = !!loading;
  more.textContent = error ? "Retry" : "Load more";
  more.onclick = () => {
    loadSpaceChats(id, { more: !error || chats.length > 0 });
    renderSpaceHistory(id, group);
  };
  const listSig =
    today +
    "|" +
    chats
      .map(
        (c) =>
          `${c.id}\t${c.title || ""}\t${c.updated_at || ""}\t${c.active_message || ""}\t${c.active_subagents || 0}\t${pendingSchedules(c.id).length}\t${display(c)}\t${sidebarStatus(c)}\t${!!c.unread_marker}\t${(c.pending_inputs || []).map((p) => p.message_id).join(",")}\t${(c.subagent_approvals || []).map((a) => a.id).join(",")}`,
      )
      .join("\n");
  if (listSig === historySignatures.get(host) && host.children.length === chats.length) {
    const activeId = current?.id || "";
    for (const el of host.querySelectorAll(".history-row")) {
      el.classList.toggle("selected", el.dataset.chatId === activeId);
    }
    return;
  }
  historySignatures.set(host, listSig);
  host.replaceChildren(
    ...chats.map((c) => {
      const el = text("button", "", "history-row" + (current?.id === c.id ? " selected" : ""));
      el.type = "button";
      el.dataset.chatId = c.id;
      const updated = new Date(c.updated_at);
      const label =
        updated.toDateString() === today ? contextTime.format(updated) : contextDate.format(updated);
      el.title = (c.title || "New context") + " · " + display(c);
      const status = sidebarStatus(c);
      const meta = text("small", "");
      if (status) {
        el.dataset.status = status;
        const firstLive = status === "needs_input" ? liveSubagentApprovals(c)[0] : null;
        const firstInput = status === "needs_input" ? (c.pending_inputs || [])[0] : null;
        el.title +=
          " · " +
          statusLabels[status] +
          (firstLive?.title ? ": " + firstLive.title : firstInput?.title ? ": " + firstInput.title : "") +
          (!firstLive && firstInput?.superseded ? " (may be superseded)" : "") +
          " · " +
          label;
        const mark = text("i", "", "chat-status");
        mark.setAttribute("aria-hidden", "true");
        if (status !== "unread") mark.innerHTML = icon(status);
        el.append(mark);
        meta.append(text("strong", statusLabels[status], "chat-status-label"), " · ");
        if (c.unread_marker && status !== "unread") {
          el.dataset.unread = "";
          el.title += " · Unread";
          el.setAttribute("aria-description", "Marked as unread");
        }
      }
      meta.append(agentName(c) + (status ? "" : " · " + label));
      const scheduled = pendingSchedules(c.id).length;
      if (scheduled) {
        const badge = text("b", "", "schedule-badge");
        badge.title = scheduled === 1 ? "1 schedule" : scheduled + " schedules";
        badge.setAttribute("aria-label", badge.title);
        badge.innerHTML = icon("calendar");
        badge.append(String(scheduled));
        meta.prepend(badge);
      }
      el.append(text("span", c.title || "New context"), meta);
      const latest = () => chatsBySpace.get(id)?.items.find((item) => item.id === c.id);
      el.onclick = () => {
        const chat = latest();
        if (chat) openInWorkspace(id, chat);
      };
      return sidebarRow(el, "Manage context " + (c.title || "New context"), "Manage context", () => {
        const chat = latest();
        if (chat) contextDetails(chat);
      });
    }),
  );
}
function activeSubagentTarget() {
  return current ? (current.subagent_target ? targetOf(current.subagent_target) : null) : newSubagentTarget;
}
function sameSubagent(a, b) {
  return (!a && !b) || same(a, b);
}
async function switchTo(next) {
  if (!target || same(next, target) || busy) return;
  const prior = target;
  busy = true;
  updateTools();
  try {
    if (current) {
      current = await api("chats/" + current.id, next, "PATCH");
      notice("Next turn with " + display(next) + ". Recent context and files are shared.");
    }
    target = next;
    remember(target);
  } catch (e) {
    target = prior;
    notice(e.message);
  } finally {
    busy = false;
    showTarget(target);
    showSubagentTarget(activeSubagentTarget(), target);
    updateTools();
  }
}
async function switchSubagentTo(next) {
  const prior = activeSubagentTarget();
  if (sameSubagent(next, prior) || busy) return;
  busy = true;
  updateTools();
  try {
    if (current) {
      current = await api("chats/" + current.id + "/subagent-target", { target: next || null }, "PATCH");
      subagentTarget = current.subagent_target ? targetOf(current.subagent_target) : null;
      notice(
        subagentTarget
          ? "Subagents will use " + display(subagentTarget) + "."
          : "Subagents will use the orchestrator model.",
      );
    } else {
      newSubagentTarget = next ? targetOf(next) : null;
      subagentTarget = newSubagentTarget;
    }
  } catch (e) {
    subagentTarget = prior;
    notice(e.message);
  } finally {
    busy = false;
    showSubagentTarget(activeSubagentTarget(), target);
    updateTools();
  }
}
initProfiles(api, switchTo, () => target, switchSubagentTo, () => activeSubagentTarget());

function showMovedChat(chat, items) {
  const dest = items.find((w) => w.path === chatPath(chat));
  if (chat.id !== current?.id || !dest || dest.archived) return;
  ++loadId;
  chatsBySpace.clear();
  current = chat;
  activateSpace(dest.id, items);
  // Bash buttons and relative media URLs capture a workspace when rendered.
  revokeMediaBlobs();
  rowById.clear();
  renderMessages();
  renderHistory();
  notice("Chat moved to " + dest.name);
  clearTimeout(catalogTimer);
  catalogTimer = setTimeout(syncCatalog, 120);
}

async function moveChat(id, destination) {
  if (current.active_message) throw Error("Wait for all replies to finish before moving this chat.");
  if (current.pending_clarification) throw Error("Answer or cancel the pending question first.");
  if (voiceMode) throw Error("End Voice Mode before moving this chat.");
  busy = true;
  updateTools();
  try {
    const { chat, items } = await api("chats/" + id + "/move", destination);
    showMovedChat(chat, items);
  } finally {
    busy = false;
    updateTools();
  }
}

function openInWorkspace(id, chat = null) {
  if (busy || dictating || !live) return false;
  // Save the outgoing draft under its original key before changing the workspace.
  if (activeSpace()?.id !== id) saveDraft(draftKey(), input.value, draftDictated);
  if (!activateSpace(id)) return false;
  open(chat);
  return true;
}

onSpaceChange(renderHistory);
initSchedules(api, openInWorkspace, notice, () => {
  renderHistory();
  renderTasks();
}, () => ({ chat: current, target }));
initSpaces(
  api,
  openInWorkspace,
  () => current,
  () => busy || dictating || !live,
  moveChat,
);
function sizeInput() {
  input.style.height = "auto";
  input.style.height = Math.min(input.scrollHeight, 132) + "px";
}
let draftDictated = false;
// Keep the original saved draft recoverable if the WebView closes mid-send.
// Typing a new draft takes ownership of its storage immediately.
let sendingDraftKey = null;
let replacingDraft = false;
// Keep existing plain-text draft keys readable across client versions.
function saveDraft(key, value, dictated) {
  if (value) localStorage.setItem(key, value);
  else localStorage.removeItem(key);
  if (value && dictated) localStorage.setItem(key + ".dictated", "1");
  else localStorage.removeItem(key + ".dictated");
}
// Another tab may have selected a different chat or edited the same draft.
// Never overwrite its localStorage or navigate away from unsaved work.
export function canRefreshChat() {
  if (!live || restoring || busy || pendingDecisions.size || dictating || finishingSend || voiceMode || pendingAttachments.length || parkedAttachments.size ||
      current?.active_message || messages.some((m) => m.status === "running") ||
      !$("loopQuickMenu").hidden || !atEnd() || list.querySelector("[data-edited]")) return false;
  if (!current && (!newCheck || newLoopConfig || newAssumedTouched || newSubagentTarget ||
      (target && !same(target, initialTarget())))) return false;
  const key = draftKey();
  return String(activeSpace()?.id) === localStorage.getItem("ace.workspace") &&
    (current?.id || "") === localStorage.getItem("ace.active") &&
    (localStorage.getItem(key) || "") === input.value &&
    (localStorage.getItem(key + ".dictated") === "1") === draftDictated &&
    (JSON.parse(localStorage.getItem(draftRoot() + ".task"))?.task || null) === taskRecipient;
}

// In-chat forms keep unsubmitted choices in the DOM until the card is replaced.
for (const event of ["input", "click"]) {
  list.addEventListener(event, (e) => {
    if (event === "click" && !e.target.closest(".genui-opt, .genui-switch, .genui-chip")) return;
    const card = e.target.closest(".genui-clarify, .genui-loop-launch");
    if (card) card.dataset.edited = "true";
  });
}

function restoreDraft() {
  let recipient;
  try {
    recipient = JSON.parse(localStorage.getItem(draftRoot() + ".task"));
  } catch {}
  showRecipient(recipient?.task || null, recipient?.title, !!recipient?.separate);
  loadDraft();
}
function loadDraft() {
  const key = draftKey();
  if (attachmentDraft !== key) {
    if (pendingAttachments.length) parkedAttachments.set(attachmentDraft, pendingAttachments);
    pendingAttachments = parkedAttachments.get(key) || [];
    parkedAttachments.delete(key);
    attachmentDraft = key;
    renderAttachmentBar();
  }
  input.value = key === sendingDraftKey ? "" : localStorage.getItem(key) || "";
  draftDictated = !!input.value && localStorage.getItem(key + ".dictated") === "1";
  replacingDraft = false;
  sizeInput();
}
function draftChanged(dictated) {
  if (draftKey() === sendingDraftKey) sendingDraftKey = null;
  draftDictated = dictated;
  replacingDraft = false;
  saveDraft(draftKey(), input.value, draftDictated);
  sizeInput();
  updateSend();
}
restoreDraft();
input.addEventListener("beforeinput", () => {
  replacingDraft = input.selectionStart === 0 && input.selectionEnd === input.value.length;
});
input.addEventListener("input", (e) => {
  // Corrections keep the speech hint. Clearing or replacing the entire draft starts fresh.
  draftChanged(draftDictated && !replacingDraft && e.data !== input.value && !!input.value.trim());
});
input.addEventListener("keydown", (e) => {
  if (e.key === "Enter" && !e.shiftKey && !e.isComposing && !matchMedia("(pointer: coarse)").matches) {
    e.preventDefault();
    if (!$("send").disabled) $("composer").requestSubmit();
  }
});
export function setDictationStatus(label) {
  const status = $("dictationStatus");
  status.hidden = !label;
  status.textContent = label;
  if (dictating === !!label) return;
  dictating = !!label;
  if (dictating) notice("");
  updateTools();
}

export function finishDictation(value, { focus = false } = {}) {
  setDictationStatus("");
  if (value) {
    const end = input.value.length;
    const space = /\S$/.test(input.value) ? " " : "";
    input.setRangeText(space + value, end, end, "end");
    draftChanged(true);
    input.scrollTop = input.scrollHeight;
  }
  if (focus && input.value && !document.hidden) input.focus();
}

// Deltas can outrun a reconnect snapshot. Repeated gaps must never invalidate a
// slow read. Retain only the furthest missing position for each live reply.
const streamGaps = new Map();
function recoverStream(evt) {
  // An unseen activity or summary needs a fresh snapshot even if its reply
  // appeared in a concurrent read that started before the event.
  const end = evt.type === "chat_delta" ? evt.offset + evt.text.length : Infinity;
  streamGaps.set(evt.message_id, Math.max(end, streamGaps.get(evt.message_id) || 0));
  if (pendingRefresh) return;
  const nonce = epoch;
  pendingRefresh = setTimeout(async () => {
    if (historyLoad?.epoch === nonce) await historyLoad.promise.catch(() => {});
    if (epoch !== nonce) return;
    const missing = [...streamGaps].some(([id, end]) => {
      const m = messages.find((item) => item.id === id);
      return !m || (m.status === "running" && m.text.length < end);
    });
    clearStreamGaps();
    if (missing) refresh().catch((e) => { if (!isAbortError(e)) notice(e.message); });
  }, 200);
}
function clearStreamGaps() {
  clearTimeout(pendingRefresh);
  pendingRefresh = null;
  streamGaps.clear();
}

function incrementalAnchor(items, chat) {
  if (!chat || !items.length || !Object.prototype.hasOwnProperty.call(chat, "last_message_id")) {
    return null;
  }
  const through = Math.min(chat.active_from || Infinity, chat.active_message || Infinity);
  let cut = -1;
  for (let i = 0; i < items.length; i++) {
    const m = items[i];
    if (
      m.status === "running" || m.status === "queued" ||
      (m.unread && chat.unread) ||
      (m.needs_input && !m.timed_approval && m.text?.includes("requires_approval")) ||
      m.id >= through
    ) {
      cut = i;
      break;
    }
  }
  if (cut === 0) return null;
  return cut === -1 ? items[items.length - 1].id : items[cut - 1].id;
}

// Sending, handoffs, completion and resync can all request the same history.
// Allow just one read at a time, with a trailing read for changes in flight.
function refresh(reset = false, { forceFull = false } = {}) {
  if (!current) return Promise.resolve();
  if (historyLoad?.epoch === epoch && historyLoad.id === current.id) {
    historyLoad.again = true;
    historyLoad.reset ||= reset;
    historyLoad.forceFull ||= forceFull;
    return historyLoad.promise;
  }
  historyLoad?.controller?.abort();
  const controller = new AbortController();
  const load = (historyLoad = { epoch, id: current.id, reset, forceFull, controller });
  load.promise = (async () => {
    try {
      do {
        load.again = false;
        await loadMessages(load);
        load.forceFull = false;
      } while (load.again && load.epoch === epoch && load.id === current?.id);
    } finally {
      if (load === historyLoad) historyLoad = null;
    }
  })();
  return load.promise;
}

async function loadMessages(load) {
  const { id, controller } = load;
  const signal = controller?.signal;
  const stale = () => current?.id !== id || load.epoch !== epoch || load.again || Boolean(signal?.aborted);
  const count = messages.length;
  const path = "chats/" + id + "/messages";
  const anchor = load.forceFull ? null : incrementalAnchor(messages, current);
  let newest;
  try {
    newest = await api(anchor != null ? path + "?after=" + anchor : path, undefined, "GET", { signal });
  } catch (e) {
    if (isAbortError(e) || current?.id !== id || load.epoch !== epoch) return;
    if (!messages.length) {
      setThreadState("error", "Couldn’t load conversation.", () => {
        setThreadState("loading", "Loading conversation…");
        refresh(true, { forceFull: true }).catch((err) => {
          if (!isAbortError(err)) notice(err.message);
        });
      });
    }
    throw e;
  }
  for (const pending of outgoing.values()) {
    if (pending.chatId === id) pending.check?.(newest);
  }
  if (stale()) return;

  if (anchor != null && newest.length === 0) {
    applyAuthoritativeNeedsInput(current, messages);
    if (!current.unread) {
      for (const m of messages) m.unread = false;
    }
    current.active_messages = messages.filter((m) => m.status === "running").map((m) => m.id);
    current.active_message = current.active_messages[0] ?? null;
    setThreadState(null);
    cacheChatMessages(id, messages, hasOlder, chatSyncMeta(current, messages));
    renderMessages(load.reset);
    if (taskPanel.open) loadTaskIndex();
    load.reset = false;
    return;
  }

  const incrementalMerge = anchor != null && newest.length < 30;
  // A long-running task can be many pages behind more recent work.
  const earliest = messages.find((m) => m.status === "running");
  const through = Math.min(earliest?.id || Infinity, current.active_from || current.active_message || Infinity);
  let fullPage = newest.length === 30;
  if (!incrementalMerge) {
    while (fullPage && newest[0].id >= through) {
      const page = await api(path + "?before=" + newest[0].id, undefined, "GET", { signal });
      if (stale()) return;
      newest.unshift(...page);
      fullPage = page.length === 30;
    }
  }
  const prior = incrementalMerge
    ? messages.filter((m) => m.id <= anchor)
    : count && newest.length
      ? messages.filter((m) => m.id < newest[0].id)
      : [];
  if (!incrementalMerge && !prior.length) hasOlder = fullPage;
  applyAuthoritativeNeedsInput(current, prior);
  if (!current.unread) {
    for (const m of prior) m.unread = false;
  }
  // An open approval can be older than the page refreshed by an answer.
  // Recheck just its request so another device can't keep a stale button.
  for (const m of prior) {
    if (!m.needs_input || m.timed_approval || !m.text.includes("requires_approval")) continue;
    const pass = await api(path + "?request_id=" + encodeURIComponent(m.request_id), undefined, "GET", { signal });
    if (stale()) return;
    const saved = pass.find((item) => item.id === m.id);
    if (saved) {
      m.needs_input = saved.needs_input;
      m.timed_approval = saved.timed_approval;
    }
  }
  // A live event can overtake the history snapshot, especially on a slow connection.
  for (const m of newest) {
    if (m.status !== "running") continue;
    const local = messages.find((item) => item.id === m.id);
    if (local?.adjustment && (!m.adjustment || m.adjustment === "queued")) m.adjustment = local.adjustment;
    if (local?.activity && (!m.activity || Date.parse(local.activity.at) > Date.parse(m.activity.at))) {
      m.activity = local.activity;
    }
    if (local?.text.length > m.text.length) m.text = local.text;
    if (local?.progress?.revision > (m.progress?.revision || 0)) m.progress = local.progress;
    if (local?.reasoning_summary?.length > (m.reasoning_summary?.length || 0))
      m.reasoning_summary = local.reasoning_summary;
  }
  messages = prior.concat(newest);
  if (Object.prototype.hasOwnProperty.call(current, "last_message_id") && messages.length) {
    const newestId = messages[messages.length - 1].id;
    if (!current.last_message_id || newestId > current.last_message_id) current.last_message_id = newestId;
  }
  current.active_messages = messages.filter((m) => m.status === "running").map((m) => m.id);
  current.active_message = current.active_messages[0] ?? null;
  setThreadState(null);
  cacheChatMessages(id, messages, hasOlder, chatSyncMeta(current, messages));
  renderMessages(load.reset);
  if (taskPanel.open) loadTaskIndex();
  load.reset = false;
  if (voiceMode && current?.active_message) {
    const foreground = voiceReplyId();
    const activeMsg = messages.find((m) => m.id === foreground);
    if (activeMsg && activeMsg.role === "assistant" && activeMsg.status === "running") {
      feedStreamingVoice(activeMsg, false);
    }
  }
}
$("older").onclick = async () => {
  const id = current.id,
    before = messages[0].id;
  try {
    const prev = await api("chats/" + id + "/messages?before=" + before);
    if (id !== current?.id || messages[0].id !== before) return;
    const height = scroll.scrollHeight;
    hasOlder = prev.length === 30;
    messages.unshift(...prev);
    cacheChatMessages(id, messages, hasOlder, undefined);
    renderMessages(false, { prepending: true });
    scroll.scrollTop += scroll.scrollHeight - height;
  } catch (e) {
    if (!isAbortError(e)) notice(e.message);
  }
};
function open(c, explicit = true) {
  if (busy || dictating) return;
  openedMarker = explicit ? c?.unread_marker : null;
  const wasRestoring = restoring;
  restoring = false;
  epoch++;
  const openEpoch = epoch;
  historyLoad?.controller?.abort();
  clearStreamGaps();
  jumpSeq++;
  jumpingUntil = 0;
  if (explicit) {
    closeComposerSheet({ restoreFocus: false });
    onChatFocus?.();
    closeDrawer();
  }
  const prevId = current?.id || null;
  const nextId = c?.id || null;
  const sameContext = Boolean(c && prevId === nextId && !wasRestoring && messages.length > 0);
  if (prevId !== nextId) {
    voiceRequestId = voicePlanMessage = null;
    cancelPendingMedia();
    for (const [id, pending] of outgoing) {
      if (pending.row.dataset.status !== "sending") outgoing.delete(id);
    }
    needsInputIndex = 0;
    $("taskDialog").close();
    clearTimeout(voiceAutoTimer);
    resetStreamVoice({ abort: true });
    lastVoiceBarDetail = "";
    voiceBridge?.stopListening?.();
    voiceBridge?.stopSpeaking?.();
    if (voiceMode) {
      voicePhase = voiceReplyId(c) ? "thinking" : "standby";
      renderVoiceBar(voicePhase === "thinking" ? "Waiting for reply to finish…" : "Tap Speak to talk here");
    }
  }
  const prevTarget = target;
  const prevSubagent = subagentTarget;
  current = c;
  setChatFocus(nextId);
  if (!current) {
    newCheck = true;
    newLoopConfig = null;
    newAssumedTouched = false;
    newAssumedIntent = { ...defaultAssumedIntent };
    newSubagentTarget = null;
  }
  closeLoopQuickMenu();
  target = c ? targetOf(c) : initialTarget();
  subagentTarget = activeSubagentTarget();
  localStorage.setItem("ace.active", c?.id || "");
  if (!c && activeSpace()) localStorage.setItem("ace.draftSpace", activeSpace().id);
  const needTargetRender = !same(prevTarget, target) || !$("chatAgent").options.length;
  const needSubagentRender = needTargetRender || !sameSubagent(prevSubagent, subagentTarget);
  if (sameContext) {
    setThreadState(null);
    renderHistory();
    if (needTargetRender) showTarget(target);
    if (needSubagentRender) showSubagentTarget(subagentTarget, target);
    updateTools();
    if (explicit || !isCacheFreshForChat(messagesByChat.get(c.id), c)) {
      refresh(false).catch((e) => {
        if (!isAbortError(e)) notice(e.message);
      });
    }
    return;
  }
  const cached = c ? messagesByChat.get(c.id) : null;
  messages = cached ? cached.items.slice() : [];
  if (c && messages.length) {
    applyAuthoritativeNeedsInput(c, messages);
    if (!c.unread) {
      for (const m of messages) m.unread = false;
    }
  }
  hasOlder = cached ? cached.hasOlder : false;
  rowById.clear();
  seenIds.clear();
  hydratingThread = true;
  setThreadState(null);
  restoreDraft();
  notice("");
  renderMessages(true);
  renderHistory();
  if (needTargetRender) showTarget(target);
  if (needSubagentRender) showSubagentTarget(subagentTarget, target);
  if (!c) return;
  if (cached) {
    if (!isCacheFreshForChat(cached, c)) {
      refresh(false).catch((e) => {
        if (!isAbortError(e)) notice(e.message);
      });
    } else if (cached.meta?.unread && !c.unread) {
      cacheChatMessages(c.id, messages, hasOlder, chatSyncMeta(c, messages));
    }
    return;
  }
  if (
    Object.prototype.hasOwnProperty.call(c, "last_message_id") &&
    c.last_message_id === null &&
    !c.active_message &&
    !c.active_messages?.length
  ) {
    cacheChatMessages(c.id, [], false, chatSyncMeta(c, []));
    return;
  }
  scheduleThreadLoadingState(openEpoch, c.id);
  cacheGet("chat:" + c.id).then((stored) => {
    if (epoch !== openEpoch || current?.id !== c.id) return;
    if (Array.isArray(stored?.items) && stored.items.length) {
      messages = stored.items.slice();
      hasOlder = Boolean(stored.hasOlder);
      applyAuthoritativeNeedsInput(c, messages);
      if (!c.unread) {
        for (const m of messages) m.unread = false;
      }
      cacheChatMessages(c.id, messages, hasOlder, stored.meta || null, { persist: false });
      setThreadState(null);
      renderMessages(true);
      if (isCacheFreshForChat(stored, c)) return;
      refresh(false).catch((e) => {
        if (!isAbortError(e)) notice(e.message);
      });
      return;
    }
    refresh(true).catch((e) => {
      if (!isAbortError(e)) notice(e.message);
    });
  });
}
$("newButton").onclick = () => open(null);
$("contextHeader")?.addEventListener("click", () => {
  if (current) contextDetails(current);
  else if (!$("workspace").disabled) $("workspace").click();
});
$("autoCheck").onclick = async () => {
  const enabled = $("autoCheck").getAttribute("aria-checked") !== "true";
  busy = true;
  updateTools();
  try {
    if (current) current = await api("chats/" + current.id + "/completion-check", { enabled }, "PATCH");
    else newCheck = enabled;
    notice(
      enabled
        ? "Auto-check on. One extra call to finish or verify each subagent task."
        : "Auto-check off for this context.",
    );
  } catch (e) {
    notice(e.message);
  } finally {
    busy = false;
    updateTools();
  }
};
$("stop").onclick = async () => {
  try {
    const reply = mainReply();
    if (!reply && current.active_messages?.length > 1) return showTasks("Choose the task to stop. Other subagents will keep working.");
    await api("chats/" + current.id + "/stop", { message_id: reply?.id ?? current.active_message, active_only: true });
  } catch (e) {
    notice(e.message);
  }
};
// Preserve focus until click. Otherwise Android dismisses the keyboard and
// moves the send button between pointerdown and pointerup.
let keyboardTimer;
input.addEventListener("focus", () => {
  clearTimeout(keyboardTimer);
  document.body.classList.add("typing");
});
input.addEventListener("blur", () => {
  keyboardTimer = setTimeout(() => document.body.classList.remove("typing"), 250);
});
for (const control of ["send", "stop", "voiceToggleBtn", "voiceModeBtn", "attachBtn"]) {
  $(control)?.addEventListener("pointerdown", (e) => {
    if (document.activeElement === input && e.button === 0) e.preventDefault();
  });
}
$("attachBtn")?.addEventListener("click", () => {
  if (!$("attachBtn").disabled) $("fileUploadInput")?.click();
});
$("fileUploadInput")?.addEventListener("change", (e) => {
  const files = e.target.files;
  if (files?.length) uploadSelectedFiles(files);
  e.target.value = "";
});
const composerEl = $("composer");
composerEl?.addEventListener("dragover", (e) => {
  if (e.dataTransfer?.types?.includes("Files")) {
    e.preventDefault();
    composerEl.classList.add("is-dragover");
  }
});
composerEl?.addEventListener("dragleave", (e) => {
  if (!composerEl.contains(e.relatedTarget)) composerEl.classList.remove("is-dragover");
});
composerEl?.addEventListener("drop", (e) => {
  composerEl.classList.remove("is-dragover");
  if (e.dataTransfer?.files?.length) {
    e.preventDefault();
    uploadSelectedFiles(e.dataTransfer.files);
  }
});
input.addEventListener("paste", (e) => {
  const files = e.clipboardData?.files;
  if (files?.length) {
    e.preventDefault();
    uploadSelectedFiles(files);
  }
});
$("voiceModeBtn").onclick = () => setVoiceMode(!voiceMode);
$("voiceModeClose").onclick = () => setVoiceMode(false);
$("voiceModeMute").onclick = handleVoiceMicTap;
$("voiceModeAction").onclick = () => handleVoicePrismTap();
$("voiceModePause").onclick = () => voiceBridge?.togglePauseSpeaking?.();

// Per-context Loop quick picker & composer menu controls
$("composerLoopBtn")?.addEventListener("click", (e) => {
  e.stopPropagation();
  toggleLoopQuickMenu();
});
document.addEventListener("click", (e) => {
  const menu = $("loopQuickMenu");
  if (menu && !menu.hidden && !e.target.closest(".loop-quick-wrap")) closeLoopQuickMenu();
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") closeLoopQuickMenu();
});
document.querySelectorAll("#loopQuickMenu [data-loop-preset]").forEach((btn) => {
  btn.addEventListener("click", () => {
    const preset = btn.dataset.loopPreset || "";
    closeLoopQuickMenu();
    if (!preset) {
      persistLoopConfig(null);
      return;
    }
    const existing = activeLoopConfig();
    persistLoopConfig(existing ? { ...existing, methodology: preset } : defaultLoopConfig(preset));
  });
});
$("loopQuickManage").onclick = () => {
  closeLoopQuickMenu();
  loopBridge?.openLoopsPanel?.();
};
$("loopQuickConfigure")?.addEventListener("click", () => {
  closeLoopQuickMenu();
  openComposerSheet();
  setTimeout(() => $("chatLoopSection")?.scrollIntoView({ behavior: "smooth", block: "nearest" }), 60);
});
$("chatLoopPreset")?.addEventListener("change", (e) => {
  const preset = e.target.value;
  if (!preset) {
    persistLoopConfig(null);
    return;
  }
  const existing = activeLoopConfig();
  persistLoopConfig(existing ? { ...existing, methodology: preset } : defaultLoopConfig(preset));
});
const saveLoopInputs = () => {
  clearTimeout(loopSaveTimer);
  const cfg = activeLoopConfig();
  if (!cfg) return;
  persistLoopConfig({
    ...cfg,
    verify_command: $("chatLoopVerify")?.value || null,
    max_iterations: cfg.infinite ? null : Number($("chatLoopMaxIter")?.value) || 8,
    iteration_timeout_minutes: Number($("chatLoopTimeout").value) || null,
  });
};
const scheduleLoopInputSave = () => {
  clearTimeout(loopSaveTimer);
  loopSaveTimer = setTimeout(saveLoopInputs, 260);
};
$("chatLoopVerify")?.addEventListener("input", scheduleLoopInputSave);
$("chatLoopMaxIter")?.addEventListener("input", scheduleLoopInputSave);
$("chatLoopTimeout")?.addEventListener("change", saveLoopInputs);
$("chatLoopInfinite")?.addEventListener("click", () => {
  const cfg = activeLoopConfig();
  if (!cfg) return;
  persistLoopConfig({ ...cfg, infinite: !cfg.infinite });
});
$("chatLoopClarify")?.addEventListener("click", () => {
  const cfg = activeLoopConfig();
  if (!cfg) return;
  persistLoopConfig({ ...cfg, clarify_before_run: cfg.clarify_before_run === false });
});
$("chatLoopReview")?.addEventListener("click", () => {
  const cfg = activeLoopConfig();
  if (!cfg) return;
  persistLoopConfig({ ...cfg, adversarial_review: cfg.adversarial_review === false });
});
$("chatLoopWorktree")?.addEventListener("click", () => {
  const cfg = activeLoopConfig();
  if (!cfg) return;
  persistLoopConfig({ ...cfg, isolate_worktree: !cfg.isolate_worktree });
});
function bindIntentTimeout(prefix, config, save) {
  const slider = $(prefix + "AssumedSlider");
  const apply = (minutes) => save({ enabled: minutes > 0, timeout_minutes: minutes || config().timeout_minutes });
  slider.addEventListener("input", () => renderIntentTimeout(prefix, slider.valueAsNumber));
  slider.addEventListener("change", () => apply(slider.valueAsNumber));
  $(prefix + "AssumedPresets").querySelectorAll("button").forEach((btn) => {
    btn.addEventListener("click", () => apply(Number(btn.dataset.mins)));
  });
}
bindIntentTimeout("chat", activeAssumedIntent, persistAssumedIntent);
bindIntentTimeout("default", () => defaultAssumedIntent, persistDefaultAssumedIntent);

async function controlCountdown(action) {
  const chat = current;
  const pending = chat?.pending_clarification;
  if (!pending || ((busy || pendingDecisions.has(pending.message_id)) && action !== "cancel")) return;
  const path = "chats/" + chat.id;
  const buttons = $("assumedIntentBanner").querySelectorAll("button");
  buttons.forEach((btn) => btn.disabled = true);
  try {
    const result = await api(path + "/assumed-intent/" + action, {
      message_id: pending.message_id, ...(action === "snooze" ? { minutes: 15 } : {}),
    });
    if (current?.id !== chat.id) return;
    const saved = action === "proceed" ? await api(path) : result;
    if (current?.id !== chat.id) return;
    current = saved;
    syncLoadedNeedsInput(saved);
    if (action === "proceed") await refresh(true);
    if (action === "snooze") notice("Snoozed Assumed Intent by 15 min.");
    if (action === "cancel") notice(pending.approved ? "Auto-approval cancelled." : "Countdown cancelled.");
    renderHistory();
  } catch (e) {
    if (current?.id === chat.id) notice(e.message);
  } finally {
    buttons.forEach((btn) => btn.disabled = false);
    updateTools();
  }
}
$("assumedProceedBtn")?.addEventListener("click", () => controlCountdown("proceed"));
$("assumedSnoozeBtn")?.addEventListener("click", () => controlCountdown("snooze"));
$("assumedCancelBtn")?.addEventListener("click", () => controlCountdown("cancel"));
$("assumedJumpBtn")?.addEventListener("click", () => {
  const mid = current?.pending_clarification?.message_id;
  if (mid) jumpToMessage(mid);
});
$("needsInputJumpBtn")?.addEventListener("click", () => {
  const items = openPendingInputs(current);
  const item = items[needsInputIndex] || items[0];
  if (item) jumpToMessage(item.message_id);
});
$("needsInputShowBtn")?.addEventListener("click", () => {
  const items = openPendingInputs(current);
  const item = items[needsInputIndex] || items[0];
  if (item) jumpToMessage(item.message_id);
});
$("needsInputNextBtn")?.addEventListener("click", () => {
  const items = openPendingInputs(current);
  if (items.length <= 1) return;
  needsInputIndex = (needsInputIndex + 1) % items.length;
  renderNeedsInputBanner();
  const item = items[needsInputIndex];
  if (item) jumpToMessage(item.message_id);
});
$("needsInputDismissBtn")?.addEventListener("click", async () => {
  const items = openPendingInputs(current);
  const item = items[needsInputIndex] || items[0];
  if (!item) return;
  const btns = $("needsInputBanner").querySelectorAll("button");
  btns.forEach((b) => (b.disabled = true));
  try {
    await dismissNeedsInput(item.message_id, current.id);
  } finally {
    btns.forEach((b) => (b.disabled = false));
    renderNeedsInputBanner();
  }
});
$("needsInputDismissAllBtn")?.addEventListener("click", async () => {
  const items = openPendingInputs(current);
  if (!items.length) return;
  const btns = $("needsInputBanner").querySelectorAll("button");
  btns.forEach((b) => (b.disabled = true));
  try {
    await dismissNeedsInput(
      items.map((p) => p.message_id),
      current.id,
    );
  } finally {
    btns.forEach((b) => (b.disabled = false));
    renderNeedsInputBanner();
  }
});
async function submitMessage(rawText, { fromVoice = false, fromComposer = false, taskId, answerTo, decision, onAccepted } = {}) {
  if (pendingDecisions.has(answerTo)) return false;
  const recipient = fromComposer ? taskRecipient : null;
  const newTask = recipient === "new";
  if (fromComposer) taskId = newTask ? undefined : recipient || undefined;
  const dictated = fromVoice || (fromComposer && draftDictated);
  let draft = String(rawText ?? "");
  const readyAtts = fromComposer ? pendingAttachments.filter((a) => a.status === "ready" && a.path) : [];
  if (readyAtts.length) {
    const attLines = readyAtts
      .map((a) => (["image", "video", "audio"].includes(a.kind) ? `![${a.name}](file://${a.path})` : `[${a.name}](file://${a.path})`))
      .join("\n");
    draft = draft.trim() ? `${draft.trimEnd()}\n\n${attLines}` : attLines;
  }
  const space = current ? spaceFor(current) : activeSpace();
  if (busy || !live || !draft.trim() || !available(target) || !space || space.archived || current?.archived) {
    if (decision) notice(live ? "Can’t send this choice right now." : "Reconnect to ACE to send your choice.");
    if (fromVoice && voiceMode) {
      voicePhase = current?.active_message ? "thinking" : "standby";
      renderVoiceBar("Unable to send right now");
    }
    return false;
  }
  if (!decision && !window.AceNative && "Notification" in window && Notification.permission === "default") {
    Notification.requestPermission().catch(() => {});
  }
  closeComposerSheet({ restoreFocus: false });
  closeLoopQuickMenu();
  if (voiceMode && voiceBridge.isListening()) voiceBridge.stopListening();
  if (decision) {
    pendingDecisions.set(answerTo, decision);
    syncMessageInputRow(rowById.get(answerTo), messages.find((m) => m.id === answerTo));
    renderNeedsInputBanner();
  } else {
    busy = true;
    updateTools();
  }
  notice("");
  let pending, request;
  try {
    const retryKey = () => "ace.retry." + current.id +
      (decision ? ".decision." + answerTo : taskId ? "." + taskId : newTask ? ".new" : fromVoice ? ".voice" : "");
    const prior = current && JSON.parse(localStorage.getItem(retryKey()) || "null");
    request =
      prior?.text === draft && prior.task_id === taskId && prior.answer_to === answerTo &&
        !!prior.new_task === newTask && !!prior.dictated === dictated && same(prior, target)
        ? prior
        : { ...target, text: draft, request_id: uuid(), task_id: taskId, answer_to: answerTo,
            ...(newTask ? { new_task: true } : {}), ...(dictated ? { dictated: true } : {}) };
    request.workspace_id = space.id;
    // A retry after a disconnect may already be in the reloaded history.
    // Acknowledge it locally without a second bubble or another POST.
    const saved = prior === request && hasReceipt(messages, current.id, request.request_id);
    pending = { chatId: current?.id, draft: fromComposer && { text: rawText, dictated, files: readyAtts } };
    if (fromComposer) sendingDraftKey = draftKey();
    setSending(pending, true);
    if (!saved) {
      pending.row = showOutgoing(request);
      outgoing.set(request.request_id, pending);
    }
    if (!current) {
      const key = draftKey();
      current = await api("chats", {
        ...target,
        ...(newSubagentTarget ? { subagent_target: newSubagentTarget } : {}),
        workspace_id: activeSpace().id,
        completion_check: newCheck,
        loop_config: newLoopConfig,
        assumed_intent: newAssumedIntent,
      });
      pending.chatId = current.id;
      setChatFocus(current.id);
      subagentTarget = current.subagent_target ? targetOf(current.subagent_target) : null;
      localStorage.setItem("ace.active", current.id);
      attachmentDraft = draftKey();
      if (sendingDraftKey === key) {
        sendingDraftKey = draftKey();
        saveDraft(sendingDraftKey, rawText, dictated);
      } else saveDraft(draftKey(), input.value, draftDictated);
      saveDraft(key, "", false);
    }
    const key = retryKey();
    const path = "chats/" + current.id;
    if (!saved) {
      localStorage.setItem(key, JSON.stringify(request));
      if (fromVoice && voiceMode) voiceRequestId = request.request_id;
      await sendToAgent(path, request, key, fromVoice);
      confirmOutgoing(pending.row);
    }
    if (JSON.parse(localStorage.getItem(key))?.request_id === request.request_id) localStorage.removeItem(key);
    onAccepted?.(request);
    // Decisions don't lock the composer. The user may already be elsewhere.
    if (decision && current?.id !== decision.chatId) {
      outgoing.delete(request.request_id);
      return true;
    }
    if (answerTo != null) {
      const answered = messages.find((m) => m.id === answerTo);
      if (answered) answered.needs_input = false;
      if (current?.pending_inputs?.length) {
        current.pending_inputs = current.pending_inputs.filter((p) => p.message_id !== answerTo);
      }
      if (current?.pending_clarification?.message_id === answerTo) {
        current.pending_clarification = null;
      }
    }
    if (readyAtts.length) clearPendingAttachments(readyAtts);
    if (fromComposer && sendingDraftKey) {
      if (localStorage.getItem(sendingDraftKey) === rawText) saveDraft(sendingDraftKey, "", false);
      sendingDraftKey = null;
      if (recipient === taskRecipient) {
        addressTask(null);
        if (window.AceNative) input.blur();
      }
    }
    hydratingThread = false;
    // The host has accepted the request. Don't keep Send disabled for two
    // more round trips or report an accepted message as failed on disconnect.
    const submitted = current;
    api(path).then((chat) => {
      if (current !== submitted) return;
      current = chat;
      syncLoadedNeedsInput(chat);
      renderHistory();
      updateTools();
    }).catch(() => {});
    refresh().catch((e) => {
      if (!isAbortError(e) && current?.id === submitted.id) notice("Message accepted. " + e.message);
    });
    // History can create a feeder before the send is acknowledged, even
    // when the agent hasn't produced a single speakable sentence yet.
    if (voiceMode && !streamVoice?.stream && !voiceSpeakingManual && (!fromVoice || voicePhase === "sending")) {
      lastVoiceBarDetail = "";
      voicePhase = "thinking";
      renderVoiceBar("Speaking live as reply streams…");
    }
    return true;
  } catch (e) {
    if (pending?.row?.dataset.status === "completed") {
      if (fromComposer) sendingDraftKey = null;
      if (pending.chatId === current?.id) notice("Message accepted. " + e.message);
      return true;
    }
    if (pending?.row) {
      outgoing.delete(request.request_id);
      pending.row.remove();
      if (!current) setThreadMode(false);
    }
    if (decision && current?.id !== decision.chatId) return false;
    notice(e.message, true);
    if (fromComposer && pending) {
      const key = sendingDraftKey;
      if (key === draftKey()) {
        if (!pending.row?.hidden) setSending(pending, false);
        if (e.detail?.choose_task) showTasks(e.message);
      } else if (key) {
        if (readyAtts.length) parkedAttachments.set(key, [...readyAtts, ...(parkedAttachments.get(key) || [])]);
      } else {
        // Never mix the unsent text or its files into a newer draft.
        if (readyAtts.length) clearPendingAttachments(readyAtts);
        $("notice").append(" ", copyButton(draft, "Copy original message"));
      }
      sendingDraftKey = null;
    }
    if (voiceMode) {
      voicePhase = "standby";
      renderVoiceBar("Send failed · tap Speak to retry");
    }
    return false;
  } finally {
    if (decision) pendingDecisions.delete(answerTo);
    else busy = false;
    updateTools();
  }
}

$("composer").onsubmit = async (e) => {
  e.preventDefault();
  if ($("send").disabled) return;
  if (dictating) {
    // Wait for the recognizer's last correction. Leaving the app, switching
    // voice modes or opening a terminal cancels the send and keeps the draft.
    finishingSend = true;
    input.readOnly = true;
    updateTools();
    let ready;
    try {
      ready = await voiceBridge.finishDraft();
    } finally {
      input.readOnly = false;
      finishingSend = false;
      updateTools();
    }
    if (!ready || dictating || $("send").disabled) return;
  }
  await submitMessage(input.value, { fromComposer: true });
};
let catalogTimer,
  loadId = 0,
  connectSeq = 0,
  connectRetryTimer = null,
  connectRetryDelay = 2000;
// Live totals can arrive while the workspace snapshot waits on other requests.
const unreadDuringCatalogLoad = new Map();
async function loadCatalog() {
  const seq = ++loadId;
  unreadDuringCatalogLoad.clear();
  const [providers, folders, defAssumed] = await Promise.all([
    api("catalog"),
    api("workspaces"),
    api("chats/assumed-intent-default").catch(() => null),
  ]);
  if (seq !== loadId) return false;
  if (defAssumed && typeof defAssumed === "object") {
    defaultAssumedIntent = {
      enabled: Boolean(defAssumed.enabled),
      timeout_minutes: Math.max(1, Math.min(120, Number(defAssumed.timeout_minutes) || 30)),
    };
    if (!current && !newAssumedTouched) newAssumedIntent = { ...defaultAssumedIntent };
    syncDefaultAssumedControls();
  }
  const previous =
    restoring && !Number(localStorage.getItem("ace.workspace")) && localStorage.getItem("ace.active");
  const restored = previous ? await api("chats/" + previous).catch(() => null) : null;
  if (seq !== loadId) return false;
  supportsLoopTimeout = !!providers.loop_iteration_timeout;
  setProviders(providers);
  loopBridge?.setLoopProviders?.(providers);
  for (const w of folders.items) {
    if (unreadDuringCatalogLoad.has(w.id)) w.unread_chats = unreadDuringCatalogLoad.get(w.id);
    const cached = chatsBySpace.get(w.id);
    if (!cached || cached.loading) continue;
    if (w.archived) {
      chatsBySpace.delete(w.id);
    } else if (cached.items.length > w.chats || (!cached.hasMore && cached.items.length !== w.chats)) {
      chatsBySpace.set(w.id, { ...cached, stale: true });
    }
  }
  cacheSet("meta:workspaces", folders, { group: "meta" });
  const prevArchivedTotal = totalArchivedChats();
  setSpaces(folders, restored);
  const nextArchivedTotal = totalArchivedChats();
  if (nextArchivedTotal === 0) {
    archivedChatsState = { items: [], hasMore: false, loading: false, loaded: false, error: false };
  } else if (
    archivedChatsState.loaded &&
    (prevArchivedTotal !== nextArchivedTotal ||
      archivedChatsState.items.length > nextArchivedTotal ||
      (!archivedChatsState.hasMore && archivedChatsState.items.length !== nextArchivedTotal))
  ) {
    if ($("archivedContexts")?.open && live) loadArchivedChats(true);
    else archivedChatsState = { items: [], hasMore: false, loading: false, loaded: false, error: false };
  }
  return true;
}
async function syncCatalog() {
  if (!live) return;
  try {
    if (!(await loadCatalog())) return;
    if (!current && !available(target)) target = initialTarget();
    if (current && !inView(current) && !busy) open(null, false);
    else {
      renderHistory();
      showTarget(target);
      showSubagentTarget(activeSubagentTarget(), target);
      updateTools();
    }
  } catch (e) {
    if (!isAbortError(e)) notice(e.message);
  }
}
const reviews = permissionQueue(api, () => {
  renderHistory();
  renderTasks();
  renderNeedsInputBanner();
});

async function hydrateFromLocalCache() {
  try {
    const savedActive = localStorage.getItem("ace.active") || "";
    const savedSpaceId = Number(localStorage.getItem("ace.workspace")) || 0;
    const [folders, spaceCache, chatCache] = await Promise.all([
      cacheGet("meta:workspaces"),
      savedSpaceId ? cacheGet("space:" + savedSpaceId) : Promise.resolve(null),
      savedActive ? cacheGet("chat:" + savedActive) : Promise.resolve(null),
    ]);
    if (live || !restoring) return;
    if (savedSpaceId && Array.isArray(spaceCache?.items) && !chatsBySpace.has(savedSpaceId)) {
      chatsBySpace.set(savedSpaceId, {
        items: spaceCache.items,
        hasMore: Boolean(spaceCache.hasMore),
        stale: true,
      });
    }
    if (savedActive && Array.isArray(chatCache?.items) && !messagesByChat.has(savedActive)) {
      cacheChatMessages(savedActive, chatCache.items, Boolean(chatCache.hasOlder), chatCache.meta || null, {
        persist: false,
      });
    }
    if (folders?.items?.length) {
      setSpaces(folders);
    }
  } catch {}
}
hydrateFromLocalCache();

export async function connected() {
  const seq = ++connectSeq;
  clearTimeout(connectRetryTimer);
  connectRetryTimer = null;
  reviews.refresh();
  const first = restoring;
  try {
    if (!(await loadCatalog()) || seq !== connectSeq) return;
    const activeId = activeSpace()?.id;
    const items = await api(chatsQuery());
    if (seq !== connectSeq) return;
    live = true;
    pumpMediaQueue();
    connectRetryDelay = 2000;
    loadSchedules();
    updateTaskStatus();
    if (busy) {
      updateTools();
      await refresh();
      return;
    }
    for (const [spaceId, entry] of chatsBySpace) {
      if (spaceId !== activeId) {
        chatsBySpace.set(spaceId, { ...entry, loading: false, stale: true });
      }
    }
    chatsBySpace.set(activeId, { items, hasMore: items.length === 50 });
    persistSpaceChats(activeId, items, items.length === 50);
    archivedChatsState = { items: [], hasMore: false, loading: false, loaded: false, error: false };
    if ($("archivedContexts")?.open && totalArchivedChats() > 0) loadArchivedChats(true);
    const [pendingChat, pendingTask] = notificationTarget(first ? window.AceNative?.consumePendingChat?.() : "");
    const id = pendingChat || (first ? localStorage.getItem("ace.active") : current?.id);
    const restored = id
      ? items.find((c) => c.id === id) || (await api("chats/" + id).catch(() => null))
      : null;
    if (seq !== connectSeq) return;
    const moved = restored && current?.id === restored.id && chatPath(current) !== chatPath(restored);
    if (restored && (pendingChat || moved || first) && !inView(restored)) {
      const ws = spaceFor(restored);
      if (ws) activateSpace(ws.id);
    }
    if (moved) {
      revokeMediaBlobs();
      rowById.clear();
    }
    if (first || (current && !inView(current))) {
      const old = localStorage.getItem("ace.draft.new");
      if (old && activeSpace()) {
        const key = "ace.draft.new." + activeSpace().id;
        if (!localStorage.getItem(key)) {
          saveDraft(key, old, localStorage.getItem("ace.draft.new.dictated") === "1");
          saveDraft("ace.draft.new", "", false);
        }
      }
      open(restored && inView(restored) ? restored : null, !!pendingChat);
      if (pendingTask && current?.id === pendingChat) openTask({ chat_id: pendingChat, task_id: pendingTask });
    } else {
      current = restored;
      setChatFocus(current?.id || null);
      if (current) {
        target = targetOf(current);
        subagentTarget = activeSubagentTarget();
        syncLoadedNeedsInput(current);
      }
      showTarget(target);
      showSubagentTarget(activeSubagentTarget(), target);
      renderHistory();
      if (current && !isCacheFreshForChat(messagesByChat.get(current.id), current)) {
        await refresh();
      }
    }
    if (!target)
      notice("Sign in to a coding CLI on your computer, then choose Scan for CLIs in Settings → Host.", true);
    else if (!available(target)) notice("This agent is unavailable. Choose an installed provider.", true);
    updateTools();
    api("handoff/status")
      .then((st) => {
        if (seq !== connectSeq) return;
        const active = st?.active;
        syncHostHandoffBanner(
          active?.claimed
            ? { active: true, id: active.id, chat_id: active.chat_id, kind: active.kind, claimed_by: active.claimed_by }
            : { active: false },
          api,
          notice,
        );
      })
      .catch(() => {});
  } catch (e) {
    if (seq !== connectSeq || isAbortError(e)) return;
    notice(e.message, true);
    const retry = text("button", "Retry", "copy");
    retry.type = "button";
    retry.onclick = () => {
      retry.disabled = true;
      connected();
    };
    $("notice").append(" ", retry);
    connectRetryTimer = setTimeout(() => {
      if (seq === connectSeq && !live) connected();
    }, connectRetryDelay);
    connectRetryDelay = Math.min(10000, connectRetryDelay * 2);
  }
}
export function disconnected() {
  connectSeq++;
  clearTimeout(connectRetryTimer);
  connectRetryTimer = null;
  connectRetryDelay = 2000;
  historyLoad?.controller?.abort();
  // Retry unfinished previews in the same chat when the connection returns.
  abortMediaRequests();
  spaceLoadQueue.length = 0;
  reviews.clear();
  live = false;
  syncWorkloadMemory();
  updateTaskStatus();
  for (const m of messages) {
    if (m.task_id && m.status === "running") updateProgress(m);
  }
  epoch++;
  clearStreamGaps();
  loadId++;
  jumpSeq++;
  jumpingUntil = 0;
  updateTools();
  if (!internet && !sharedWeb) authorize();
}
// Native clients carry the same opaque destination for warm and cold starts.
// Keep accepting older notifications that identify just the context.
function notificationTarget(value) {
  const [chat, task] = String(value || "").split("#");
  const uuid = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i;
  return [uuid.test(chat) ? chat : "", uuid.test(task) ? task : ""];
}
function notifyTurnCompleted(evt) {
  if (!evt.turn_done || evt.status === "stopped") return;
  const confirmedFailure = evt.failure_verdict === "confirmed_failure";
  const falseNegative = evt.failure_verdict === "false_negative";
  const failed = evt.status === "failed" || confirmedFailure;
  const prefix = evt.status === "failed"
    ? "ACE · Turn failed"
    : confirmedFailure
      ? "ACE · Failure confirmed"
      : evt.requires_approval
        ? "ACE · Approval needed"
        : evt.needs_input
          ? "ACE · Input needed"
          : falseNegative
            ? "ACE · False negative cleared"
            : evt.is_check
              ? "ACE · Check finished"
              : evt.task_id ? "ACE · Task finished" : "ACE · Reply ready";
  const heading = evt.title ? `${prefix} · ${evt.title}` : prefix;
  const summary =
    evt.summary || (failed ? "Turn failed — inspect the chat for details." : "Completion action finished.");

  notifyContext(evt, heading, summary, failed);
}

function notifyAssumedReminder(evt) {
  const mins = Math.max(1, Number(evt.minutes_left) || 5);
  const prefix = `ACE · Auto-proceeding in ${mins}m`;
  const heading = evt.title ? `${prefix} · ${evt.title}` : prefix;
  const body = `Recommended: ${evt.summary || "Agent's best option"} — open ACE to reply or cancel.`;
  notice(`${prefix}: ${evt.summary || "Reply or cancel before timeout"}`);

  notifyContext(evt, heading, body, false);
}

function notifyContext(evt, heading, body, failed) {
  const destination = (evt.chat_id || "") + (evt.task_id ? "#" + evt.task_id : "");
  // Direct TLS Android posts notifications natively from Java's TLS reader thread (even when locked/backgrounded).
  if (window.AceNative) {
    if (!internet) window.AceNative.notifyCompletion?.(heading, body, destination, failed);
    return;
  }
  // On localhost, the local ACE daemon already sends a native OS notification (notify-send / osascript).
  if (localDashboard) return;
  if ("Notification" in window && Notification.permission === "granted") {
    try {
      const n = new Notification(heading, {
        body,
        icon: "/icon.png",
        tag: "ace-turn-" + destination,
      });
      n.onclick = () => {
        window.focus();
        if (evt.chat_id) window.__aceOpenChat?.(destination);
        n.close();
      };
    } catch {}
  }
}

window.__aceOpenChat = async (destination) => {
  const [chatId, taskId] = notificationTarget(destination);
  if (!chatId || busy || dictating) return;
  try {
    const nonce = epoch;
    const existing = await api("chats/" + chatId);
    if (nonce !== epoch) return;
    const space = spaceFor(existing);
    if (space && openInWorkspace(space.id, existing) && taskId) openTask({ chat_id: chatId, task_id: taskId });
  } catch {}
};

export function chatEvent(evt) {
  if (evt.type === "chat_voice_plan") {
    speakVoicePlan(evt).catch(e => notice(e.message));
    return;
  }
  if (evt.type === "chat_permissions_changed") {
    if (evt.requested && !internet)
      window.AceNative?.notifyCompletion?.("ACE · Permission needed", "Open ACE to review an Antigravity request.", evt.chat_id || "", false);
    reviews.refresh();
    return;
  }
  if (evt.type === "chat_schedules_changed") {
    loadSchedules();
    return;
  }
  if (evt.type === "chat_catalog_changed") {
    clearTimeout(catalogTimer);
    catalogTimer = setTimeout(syncCatalog, 120);
    return;
  }
  if (evt.type === "chat_workspace_unread") {
    unreadDuringCatalogLoad.set(evt.workspace_id, evt.unread_chats);
    setWorkspaceUnread(evt.workspace_id, evt.unread_chats);
    return;
  }
  if (evt.type === "chat_finished") {
    notifyTurnCompleted(evt);
  }
  if (evt.type === "chat_assumed_intent_reminder") {
    notifyAssumedReminder(evt);
    return;
  }
  if (evt.type === "handoff_state_changed") {
    syncHostHandoffBanner(evt, api, notice);
    return;
  }
  if (evt.type === "chat_subagent_approval_requested") {
    if (evt.summary === "Browser handoff") {
      notifyContext(evt, "ACE · Browser handoff", "Open the paired local viewer for a simulated sign-in.", false);
      return;
    }
    if (evt.summary === "Screen handoff") {
      const heading = evt.chat_title ? `ACE · Screen handoff · ${evt.chat_title}` : "ACE · Screen handoff";
      notifyContext(evt, heading, evt.title || "Tap Take control to interact with your host screen.", false);
      return;
    }
    const prefix = "ACE · Approval needed";
    const heading = evt.chat_title ? `${prefix} · ${evt.chat_title}` : prefix;
    const body = evt.title
      ? `Subagent waiting: ${evt.title}`
      : "A running subagent is waiting for your approval.";
    notifyContext(evt, heading, body, false);
    return;
  }
  if (evt.type === "chat_updated") {
    updateScheduledChat(evt);
    const ws = spaceFor(evt);
    // A paired client can move a chat out of an expanded Scratch list.
    for (const [id, list] of chatsBySpace) {
      if ((evt.archived || id !== ws?.id) && list.items.some((item) => item.id === evt.id)) {
        if (evt.archived) {
          chatsBySpace.set(id, { ...list, items: list.items.filter((item) => item.id !== evt.id) });
        } else {
          chatsBySpace.delete(id);
        }
      }
    }
    if (evt.archived) {
      if (archivedChatsState.loaded || archivedChatsState.items.some((c) => c.id === evt.id)) {
        const existing = archivedChatsState.items.find((c) => c.id === evt.id);
        const items = existing && existing.updated_at === evt.updated_at
          ? archivedChatsState.items.map((c) => (c.id === evt.id ? evt : c))
          : sortByUpdatedDesc([evt, ...archivedChatsState.items.filter((c) => c.id !== evt.id)]);
        archivedChatsState = { ...archivedChatsState, items };
      }
    } else {
      if (archivedChatsState.items.some((c) => c.id === evt.id)) {
        archivedChatsState = {
          ...archivedChatsState,
          items: archivedChatsState.items.filter((c) => c.id !== evt.id),
        };
      }
      const cached = ws && chatsBySpace.get(ws.id);
      if (cached) {
        if (cached.loading && !cached.items.length) {
          cached.dirty = true;
        } else if (cached.items.some((c) => c.id === evt.id && c.updated_at === evt.updated_at)) {
          // Metadata-only changes keep the row in place, even during pagination.
          cached.items = cached.items.map((c) => c.id === evt.id ? evt : c);
          persistSpaceChats(ws.id, cached.items, cached.hasMore);
        } else if (
          cached.hasMore &&
          !cached.items.some((c) => c.id === evt.id) &&
          cached.items.length > 0 &&
          Date.parse(evt.updated_at || "") < Date.parse(cached.items[cached.items.length - 1].updated_at || "")
        ) {
          chatsBySpace.set(ws.id, { ...cached, stale: true });
        } else {
          const items = sortByUpdatedDesc([evt, ...cached.items.filter((c) => c.id !== evt.id)]);
          chatsBySpace.set(ws.id, { ...cached, items, hasMore: cached.hasMore });
          persistSpaceChats(ws.id, items, cached.hasMore);
        }
      }
    }
    syncEditingContext(evt);
    renderHistory();
    if (evt.id !== current?.id) syncLoadedNeedsInput(evt);
    if (!inView(evt)) {
      if (!busy && evt.id === current?.id && isScratchChat(current) && chatPath(evt) !== chatPath(current)) {
        // A paired device moved the open chat, possibly to a brand-new folder.
        api("workspaces").then(({ items }) => {
          if (isScratchChat(current)) showMovedChat(evt, items);
        }).catch((e) => notice(e.message));
      }
      return;
    }
    if (evt.id === current?.id) {
      const inputSig = (c) =>
        `${c.attention || ""}|${(c.pending_inputs || []).map((p) => `${p.message_id}:${p.superseded ? 1 : 0}`).join(",")}|${(c.subagent_approvals || []).map((a) => a.id).join(",")}|${c.pending_clarification?.message_id || ""}:${c.pending_clarification?.approved ? 1 : 0}`;
      const prevSig = inputSig(current);
      const nextSig = inputSig(evt);
      const changed = evt.active_message !== current.active_message || evt.active_subagents !== current.active_subagents ||
        evt.updated_at !== current.updated_at ||
        evt.active_messages?.join() !== current.active_messages?.join() ||
        (evt.last_message_id ?? null) !== (current.last_message_id ?? null);
      current = evt;
      const nextSub = evt.subagent_target ? targetOf(evt.subagent_target) : null;
      const mainChanged = !busy && !same(evt, target);
      const subChanged = !busy && !sameSubagent(nextSub, subagentTarget);
      if (mainChanged) {
        target = targetOf(evt);
        showTarget(target);
      }
      if (mainChanged || subChanged) {
        subagentTarget = nextSub;
        showSubagentTarget(subagentTarget, target);
      }
      if (prevSig !== nextSig) syncLoadedNeedsInput(evt);
      updateTools();
      if (changed) refresh().catch((e) => { if (!isAbortError(e)) notice(e.message); });
    }
  }
  if (!current || evt.chat_id !== current.id) return;
  if (evt.type === "chat_finished") {
    if (evt.turn_done && current.active_message === evt.message_id) {
      current.active_messages = current.active_messages?.filter((id) => id !== evt.message_id) || [];
      current.active_message = current.active_messages[0] ?? null;
      updateTools();
    }
    refresh()
      .then(() => handleVoiceFinishedPass(evt))
      .catch((e) => { if (!isAbortError(e)) notice(e.message); });
  }
  if (evt.type === "chat_delta" || evt.type === "chat_activity" || evt.type === "chat_summary" || evt.type === "chat_adjustment") {
    const msg = messages.find((m) => m.id === evt.message_id);
    if (!msg || (evt.type === "chat_delta" && msg.status === "running" && msg.text.length < evt.offset)) {
      recoverStream(evt);
    } else if (evt.type === "chat_adjustment") {
      if (msg.status !== "running" || msg.adjustment === evt.adjustment) return;
      msg.adjustment = evt.adjustment;
      queueReply(msg);
    } else if (msg.status === "running" && evt.type === "chat_summary") {
      if (evt.summary.length <= (msg.reasoning_summary?.length || 0)) return;
      msg.reasoning_summary = evt.summary;
      queueReply(msg);
    } else if (msg.status === "running" && evt.type === "chat_activity") {
      if (evt.progress && evt.progress.revision <= (msg.progress?.revision || 0)) return;
      if (evt.progress) msg.progress = evt.progress;
      if (!msg.activity || Date.parse(msg.activity.at) <= Date.parse(evt.activity.at)) msg.activity = evt.activity;
      queueReply(msg);
    } else if (msg.status === "running" && msg.text.length < evt.offset + evt.text.length) {
      if (evt.progress?.revision > (msg.progress?.revision || 0)) msg.progress = evt.progress;
      msg.text += evt.text.slice(msg.text.length - evt.offset);
      queueReply(msg);
      if (voiceMode && msg.id === voiceReplyId()) feedStreamingVoice(msg, false);
    }
  }
}
updateTools();
