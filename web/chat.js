import { permissionQueue } from "./permissions.js";
import { closeDrawer } from "./drawer.js";
import { openComposerSheet, closeComposerSheet, isComposerSheetOpen } from "./panel.js";
import { internet, internetSettings, request } from "./internet.js";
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
  setSpaces,
  initSpaces,
  onSpaceChange,
  workspaceGroups,
  sidebarRow,
  showSubagents,
} from "./workspaces.js";
import { direct, peerCall } from "./peer.js";
import { editor as manageSchedule, initSchedules, loadSchedules, pendingSchedules, scheduleButton, showContextSchedules, updateScheduledChat } from "./schedules.js";
import { runWorkspaceScript } from "./terminal.js";
import markdownIt from "./vendor/markdown-it.min.js";
import { icon } from "./icons.js";
import { checkFile, chunkSize, decodeBase64Bytes, downloadFile, fileSize } from "./downloads.js";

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
const VID_EXT = /\.(?:mp4|m4v|webm|mov|ogv)$/i;
const AUD_EXT = /\.(?:mp3|wav|ogg|opus|m4a|flac|aac)$/i;
const mediaBlobUrls = new Set();
const mediaCache = new Map(); // cacheKey -> Promise<string> (direct URL or object URL)

function revokeMediaBlobs() {
  for (const url of mediaBlobUrls) URL.revokeObjectURL(url);
  mediaBlobUrls.clear();
  mediaCache.clear();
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

function resolveMediaUrl(rawPath, workspaceId) {
  const key = (workspaceId || "") + "|" + rawPath;
  if (mediaCache.has(key)) return mediaCache.get(key);
  const query =
    "media?path=" +
    encodeURIComponent(rawPath) +
    (workspaceId ? "&workspace_id=" + encodeURIComponent(workspaceId) : "");
  if (!internet && !direct) {
    const p = Promise.resolve("/api/" + query);
    mediaCache.set(key, p);
    return p;
  }
  const p = api(query + "&encoding=base64")
    .then((payload) => {
      if (!payload?.data || !payload?.mime) throw Error("Invalid media payload");
      const blob = new Blob([decodeBase64Bytes(payload.data)], { type: payload.mime });
      const url = URL.createObjectURL(blob);
      mediaBlobUrls.add(url);
      return url;
    })
    .catch((err) => {
      mediaCache.delete(key);
      throw err;
    });
  mediaCache.set(key, p);
  return p;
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

    resolveMediaUrl(rawPath, wsId)
      .then((url) => {
        audio.onloadedmetadata = () => card.classList.remove("is-loading");
        audio.onerror = () => showFailure(card, "Audio file could not be played (" + displayPath + ")");
        audio.src = url;
      })
      .catch((e) => showFailure(card, e.message));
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

    resolveMediaUrl(rawPath, wsId)
      .then((url) => {
        resolvedUrl = url;
        video.onloadedmetadata = () => card.classList.remove("is-loading");
        video.onerror = () => showFailure(card, "Video file could not be played (" + displayPath + ")");
        video.src = url;
      })
      .catch((e) => showFailure(card, e.message));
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

    resolveMediaUrl(rawPath, wsId)
      .then((url) => {
        resolvedUrl = url;
        img.onload = () => card.classList.remove("is-loading");
        img.onerror = () => showFailure(card, "Image not found or unsupported (" + displayPath + ")");
        img.src = url;
      })
      .catch((e) => showFailure(card, e.message));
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
let newAssumedIntent = { enabled: false, timeout_minutes: 30 };
let defaultAssumedIntent = { enabled: false, timeout_minutes: 30 };
let newAssumedTouched = false;
let assumedCountdownTimer = null;
let voiceMode = false;
let voicePhase = "off"; // "off" | "listening" | "sending" | "thinking" | "speaking" | "standby"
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
  live = false,
  busy = false,
  dictating = false,
  finishingSend = false,
  newCheck = true;
let epoch = 0,
  revision = 0,
  timer,
  pendingRefresh = false,
  hydratingThread = true,
  morphTimer;

// Keyed DOM reconciliation caches (prevents flickering / re-animating during deltas & refreshes)
const rowById = new Map();
const seenIds = new Set();
const chatsBySpace = new Map(); // workspaceId -> { items, hasMore, loading?, error? }
const messagesByChat = new Map(); // chatId -> { items, hasOlder } (LRU, max 12)
const historySignatures = new WeakMap();

function cacheChatMessages(chatId, items, older) {
  if (!chatId) return;
  messagesByChat.delete(chatId);
  messagesByChat.set(chatId, { items: items.slice(), hasOlder: Boolean(older) });
  if (messagesByChat.size > 12) {
    const oldest = messagesByChat.keys().next().value;
    messagesByChat.delete(oldest);
  }
}

// Android may have reclaimed the WebView while ACE was in the background.
// Keep the draft tied to its original context until the host restores it.
const savedSpace = Number(localStorage.getItem("ace.workspace")) || localStorage.getItem("ace.draftSpace");
const savedDraft = localStorage.getItem("ace.active") || (savedSpace ? "new." + savedSpace : "new");
const draftKey = () =>
  "ace.draft." + (restoring ? savedDraft : current?.id || "new." + (activeSpace()?.id || 0));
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
  for (const file of files) {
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
          if (!pendingAttachments.some((x) => x.id === id)) break;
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

export async function api(path, body, method = body ? "POST" : "GET") {
  if (direct && /^(chats|schedules|loop-configs|workspaces|profiles|folders|catalog|uploads|providers\/|media\?)/.test(path)) {
    const result = await peerCall(path, body, method);
    if (result.status >= 400) throw Object.assign(Error(result.body?.error || "Chat request failed"), { detail: result.body });
    return result.body;
  }
  const res = await request("/api/" + path, {
    method,
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
    cache: "no-store",
  });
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
  if (!$("pairDialog").open) $("pairDialog").showModal();
}
async function redeem(token) {
  try {
    await api("pair/redeem", {
      token,
      label: window.AceNative ? "Android · ACE" : navigator.platform + " · Browser",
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
    if (res.ok) window.AceNative?.savePairing?.();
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
  if (!["127.0.0.1", "localhost", "[::1]"].includes(location.hostname)) {
    box.textContent =
      "Paired with " + (internet?.host() || location.host) + ". Manage devices from ACE on your computer.";
    return;
  }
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

function defaultLoopConfig(methodology = "ralph_perpetual") {
  return {
    methodology,
    verify_command: null,
    infinite: false,
    max_iterations: 8,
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
    button.append(text("strong", config.name), text("small", LOOP_PRESETS[config.methodology].label + " · " + limit));
    button.onclick = async () => {
      closeLoopQuickMenu();
      clearTimeout(loopSaveTimer);
      // Copy the policy only. Leave the draft, workspace and provider alone.
      const applied = await persistLoopConfig({
        methodology: config.methodology,
        verify_command: config.verify_command,
        infinite: config.infinite,
        max_iterations: config.max_iterations,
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
    copy.append(text("span", "", "needs-input-dot"), text("strong", "Needs input"));
    const stale = text("span", "May be superseded", "genui-stale-pill");
    stale.hidden = !meta?.superseded;
    copy.append(stale);
    const acts = text("div", "", "msg-input-actions");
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
  const banner = $("needsInputBanner");
  if (!banner) return;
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
  const pending = current?.pending_clarification || null;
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

function syncInlineLoopCards() {
  document.querySelectorAll(".genui-loop-live[data-loop-id]").forEach((card) => {
    const lp = lookupLoop(card.dataset.loopId);
    if (!lp) return;
    card.dataset.status = lp.status;
    const badge = card.querySelector(".genui-status-badge");
    if (badge) badge.textContent = lp.status.replace(/_/g, " ");
    const meta = card.querySelector(".genui-live-meta");
    if (meta) {
      const iterCap = lp.config?.infinite ? "∞" : String(lp.config?.max_iterations || 8);
      meta.textContent = `Iteration ${lp.iteration}/${iterCap} · ${String(lp.stage || "plan").replace(/_/g, " ")}`;
    }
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
  const iterCap = (lp?.config || fallbackCfg)?.infinite
    ? "∞"
    : String((lp?.config || fallbackCfg)?.max_iterations || 8);
  const meta = text(
    "div",
    `Iteration ${lp?.iteration ?? 0}/${iterCap} · ${String(lp?.stage || "plan").replace(/_/g, " ")}`,
    "genui-live-meta",
  );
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
        localStorage.setItem(answeredKey, summaryText);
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
  card.append(goalWrap, verifyWrap, row, chips, actions);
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
  headRight.append(stale, badge);
  head.append(text("span", approval ? "Approval required" : spec.badge || "Decision", "genui-tag"), headRight);
  card.append(head, text("strong", spec.title || "Choose an approach", "genui-title"));
  if (spec.summary) card.append(text("p", spec.summary, "genui-summary"));

  card._syncInput = (latest) => {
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
    const name = String(opt?.name || opt?.title || "Option");
    const summary = (opt.recommended && opt.recommended_summary) || opt.summary;
    const isSimpleAction = compact && !closed && !summary && !opt.recommended;
    const box = text(
      "div",
      "",
      "genui-dec-opt" + (picked === name ? " is-selected" : "") + (isSimpleAction ? " is-simple-action" : ""),
    );
    const top = text("div", "", "genui-dec-top");
    top.append(text("strong", name));
    if (opt.recommended) top.append(text("span", "Recommended", "genui-rec"));
    box.append(top);
    if (summary && (!spec.summary || String(summary).trim() !== String(spec.summary).trim())) {
      box.append(text("p", String(summary), "genui-step-detail"));
    }
    if (Array.isArray(opt.pros) && opt.pros.length) {
      for (const p of opt.pros.slice(0, 4)) box.append(text("div", "+ " + String(p), "genui-pro"));
    }
    if (Array.isArray(opt.cons) && opt.cons.length) {
      for (const c of opt.cons.slice(0, 4)) box.append(text("div", "− " + String(c), "genui-con"));
    }
    if (!closed) {
      const btn = text("button", name, "genui-btn" + (opt.recommended ? " genui-primary" : ""));
      btn.type = "button";
      btn.setAttribute("aria-label", "Choose " + name);
      btn.onclick = async () => {
        if (busy) return;
        btn.disabled = true;
        const ok = await submitMessage(opt.prompt || `Go with ${name}.`, {
          taskId: msg.task_id,
          answerTo: msg.id,
          onAccepted: () => {
            localStorage.setItem(pickKey, name);
            msg.needs_input = false;
          },
        });
        if (ok) {
          if (card.isConnected) card.replaceWith(renderDecisionCard(spec, msg));
        } else btn.disabled = false;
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
        renderVoiceBar("Tap Speak, Mic, or Prism");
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

function extractStreamingSegments(fullText, feeder, flush = false) {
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
      const re = /[.!?…]["'”’)\]]*(?=\s)/g;
      let match;
      while ((match = re.exec(tail))) {
        const end = match.index + match[0].length;
        const candidate = tail.slice(0, end);
        if (candidate.trim().length >= 16 && hasBalancedDelimiters(candidate)) {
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

function feedStreamingVoice(msg, flush = false) {
  if (!voiceMode || voiceSpeakingManual || !msg || msg.role !== "assistant" || !current || !voiceBridge?.beginSpeechStream) {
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

  const segments = extractStreamingSegments(replyText(msg.text, !flush), streamVoice, flush);
  for (const seg of segments) {
    const clean = prepareSpeechText(seg, { maxChars: 600 });
    if (!clean) continue;
    if (!streamVoice.stream) {
      streamVoice.stream = voiceBridge.beginSpeechStream({
        sourceId: "msg-" + msg.id,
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

function renderVoiceBar(detail = "") {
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
  if (!voiceMode) return;
  const labels = {
    listening: "Listening",
    sending: "Sending",
    thinking: "Thinking",
    speaking: "Speaking",
    paused: "Paused",
    standby: "Voice ready",
  };
  const defaults = {
    listening: "Speak now — sends automatically",
    sending: "Sending to agent…",
    thinking: "Speaking live as reply streams…",
    speaking: "Tap Pause or Interrupt",
    paused: "Speech paused · tap Resume",
    standby: "Tap Speak, Mic, or Prism",
  };
  $("voiceModeLabel").textContent = labels[voicePhase] || "Voice mode";
  $("voiceModeTranscript").textContent = detail || defaults[voicePhase] || "";
  const pauseBtn = $("voiceModePause");
  const act = $("voiceModeAction");
  if (pauseBtn) {
    const showPause = voicePhase === "speaking" || voicePhase === "paused";
    pauseBtn.hidden = !showPause;
    pauseBtn.textContent = voicePhase === "paused" ? "Resume" : "Pause";
    pauseBtn.setAttribute("aria-pressed", String(voicePhase === "paused"));
  }
  if (voicePhase === "speaking") {
    act.hidden = false;
    act.textContent = "Interrupt";
  } else if (voicePhase === "paused") {
    act.hidden = false;
    act.textContent = "Speak";
  } else if (voicePhase === "listening") {
    act.hidden = false;
    act.textContent = "Pause";
  } else if (voicePhase === "standby") {
    act.hidden = false;
    act.textContent = "Speak";
  } else {
    act.hidden = true;
  }
}

function beginVoiceModeListen() {
  if (!voiceMode || busy || current?.active_message || !live) return;
  const space = current ? spaceFor(current) : activeSpace();
  if (!space || space.archived || !available(target)) {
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
  resetStreamVoice({ abort: true });
  lastVoiceBarDetail = "";
  if (!enabled) {
    voiceMode = false;
    voicePhase = "off";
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
  voiceBridge?.stopSpeaking?.();
  if (current?.active_message) {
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

export function handleThreadVoiceResult(transcript, final, opts = {}) {
  if (!voiceMode) return;
  if (!final) {
    if (transcript) renderVoiceBar(transcript);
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
    renderVoiceBar("Tap Speak, Mic, or Prism");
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
    if (current?.active_message) {
      voicePhase = "thinking";
      renderVoiceBar("Speech stopped · agent still working");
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
  return handleVoicePrismTap();
}

function scheduleVoiceRelisten(chatId) {
  if (
    voiceMode &&
    !voiceSpeakingManual &&
    current?.id === chatId &&
    !current?.active_message &&
    !busy &&
    !document.hidden &&
    voiceBridge?.canListen?.()
  ) {
    voicePhase = "standby";
    renderVoiceBar("Listening next…");
    clearTimeout(voiceAutoTimer);
    voiceAutoTimer = setTimeout(() => {
      if (voiceMode && current?.id === chatId && !current?.active_message && !busy && !document.hidden) {
        beginVoiceModeListen();
      }
    }, 350);
  } else if (voiceMode) {
    voicePhase = "standby";
    renderVoiceBar("Tap Speak, Mic, or Prism");
  }
}

async function handleVoiceFinishedPass(evt) {
  if (!voiceMode || !current || evt.chat_id !== current.id) return;
  if (current.active_message && current.active_message !== evt.message_id && streamVoice?.messageId !== evt.message_id) {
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
    const checkGreen = evt.status === "completed" && finishedMsg && isGreenCheck(finishedMsg);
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
  const res = await voiceBridge.speakText(fallback, { sourceId: "msg-" + evt.message_id });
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

async function openLinkedFile(msg, href) {
  const dialog = document.createElement("dialog");
  dialog.id = "linkedFile";
  dialog.setAttribute("aria-labelledby", "linkedFileTitle");
  dialog.style.width = "min(92%, 720px)";
  const head = text("div", "", "card-head");
  const title = text("h2", mediaFileName(href));
  title.id = "linkedFileTitle";
  title.style.overflowWrap = "anywhere";
  const close = text("button", "", "icon-button");
  close.setAttribute("aria-label", "Close file");
  close.innerHTML = icon("close");
  const controller = new AbortController();
  close.onclick = () => {
    controller.abort();
    dialog.close();
  };
  head.append(title, close);
  const path = text("p", prettyMediaPath(stripFragmentQuery(href)), "card-sub");
  path.style.userSelect = "text";
  const preview = text("pre", "");
  preview.style.cssText = "max-height:52dvh;overflow:auto;white-space:pre-wrap;overflow-wrap:anywhere;" +
    "padding:12px;border-radius:10px;background:var(--surface-well);font:13px/1.55 monospace;user-select:text";
  preview.hidden = true;
  const status = text("p", "Opening file…");
  status.setAttribute("role", "status");
  const actions = text("div", "", "btn-row");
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
  actions.append(save, cancel, copyButton(path.textContent, "Copy path", path));
  dialog.append(head, path, preview, status, progress, actions);
  dialog.onclose = () => {
    controller.abort();
    dialog.remove();
  };
  document.body.append(dialog);
  dialog.showModal();

  const read = (offset, inspect = false) => api("chats/" + msg.chat_id + "/linked-file", {
    message_id: msg.id, href, offset, inspect,
  });
  try {
    const info = await read(0, true);
    if (!dialog.open) return;
    checkFile(info);
    title.textContent = info.name;
    const size = fileSize(info.size);
    status.textContent = size;
    if (info.size && info.size <= 256 * 1024 && !localMediaKind(href) &&
        !/\.(apk|gz|tgz|tar|zip|pdf|docx|xlsx|pptx)$/i.test(info.name)) {
      // Treat the contents as plain text. Never mount scripts, cards or nested media.
      preview.textContent = new TextDecoder().decode(decodeBase64Bytes(info.data));
      preview.hidden = false;
    }
    let share;
    save.hidden = false;
    save.onclick = async () => {
      if (save.disabled) return;
      save.disabled = true;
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
      if (mediaKind) {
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
  if (msg.status === "adjusted") {
    el.textContent = reply;
    el.append(text("div", "Task adjusted", "adjusted-label"));
    return;
  }
  if (msg.status === "running") {
    if (!reply) {
      el.classList.add("thinking");
      el.textContent = msg.role === "check" ? "Checking progress…" : "Thinking…";
    } else {
      el.classList.add("is-streaming");
      el.textContent = reply;
    }
    return;
  }
  el.innerHTML = md.render(reply);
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
    if (!isLocalHref(rawSrc)) {
      img.replaceWith(document.createTextNode(alt || rawSrc));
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
    if (isLocalHref(href)) {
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
    }
    head.append(copyButton(code.textContent));
    pre.before(head);
  });
  if (msg.status !== "completed") {
    const issue = text("div", msg.error || "Reply stopped", "issue");
    if (msg.role === "check") {
      el.append(issue);
      return;
    }
    const retry = text("button", "Edit & retry", "copy");
    retry.type = "button";
    retry.onclick = () => {
      const request = taskRequest(msg);
      if (request) {
        if (dictating) voiceBridge?.stopListening?.();
        addressTask(request.task_id || null, request.text.slice(0, 120));
        input.value = request.text;
        draftChanged(!!request.dictated);
        input.focus();
      }
    };
    issue.append(retry);
    el.append(issue);
  }
}

// Keep voice commands available in the app bar without taking a row from the chat.
function setThreadMode(isThread, animate = true) {
  const view = $("view-prism");
  const wasThread = view.classList.contains("thread");
  if (wasThread === isThread) return;

  const stage = $("prismStage");
  const destination = isThread ? $("brand") : $("welcome");
  const reduced = matchMedia("(prefers-reduced-motion: reduce)").matches;
  if (!animate || reduced || !stage.offsetWidth) {
    destination.prepend(stage);
    view.classList.toggle("thread", isThread);
    prismController?.resize?.();
    return;
  }

  clearTimeout(morphTimer);
  const first = stage.getBoundingClientRect();

  if (isThread) prismController?.setResizingSuspended?.(true);
  destination.prepend(stage);
  view.classList.toggle("thread", isThread);
  if (!isThread) prismController?.resize?.();

  const last = stage.getBoundingClientRect();
  const dx = first.left + first.width / 2 - (last.left + last.width / 2);
  const dy = first.top + first.height / 2 - (last.top + last.height / 2);
  const scale = Math.max(0.12, first.height / Math.max(1, last.height));

  stage.classList.add("is-morphing");
  stage.style.transition = "none";
  stage.style.transform = `translate3d(${dx}px, ${dy}px, 0) scale(${scale})`;
  stage.getBoundingClientRect();

  view.classList.remove("entering-thread", "entering-hero");
  view.classList.add(isThread ? "entering-thread" : "entering-hero");
  stage.style.transition = "";
  stage.style.transform = "";

  const done = () => {
    clearTimeout(morphTimer);
    stage.classList.remove("is-morphing");
    view.classList.remove("entering-thread", "entering-hero");
    if (isThread) {
      prismController?.setResizingSuspended?.(false);
      prismController?.resize?.();
    }
  };
  stage.addEventListener("transitionend", done, { once: true });
  morphTimer = setTimeout(done, 430);
}

const atEnd = () => scroll.scrollHeight - scroll.scrollTop - scroll.clientHeight < 85;
let pinned = true;
function bottom() {
  scroll.scrollTop = scroll.scrollHeight;
  pinned = true;
}
scroll.addEventListener(
  "scroll",
  () => {
    pinned = Date.now() >= jumpingUntil && atEnd();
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
      scroll.closest("[inert]") || isComposerSheetOpen() || document.querySelector("dialog[open]")) return;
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
    await api("chats/" + current.id + "/read", visible.map((m) => m.id));
    for (const m of visible) m.unread = false;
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

const msgSig = (m) => `${m.status}:${m.text.length}:${m.error || ""}:${m.role}`;

function isGreenCheck(m) {
  if (m.role !== "check" || m.status !== "completed" || m.error) return false;
  const raw = (m.text || "").trim();
  if (!raw) return true;
  const cleaned = raw.replace(
    /\b(?:no|none|zero|0|without)\s+(?:remaining|outstanding|open|blocking|failed|failing|errors?|issues?|blockers?|follow-?ups?)\b/gi,
    "",
  );
  const needsAttention =
    /\b(?:blocked|incomplete|not finished|not complete|failed|failing|error|needs?\s+(?:permission|input|approval|credentials|login|auth)|action required|remaining work|outstanding\s+(?:work|issues?)|could not|unable to)\b/i;
  return !needsAttention.test(cleaned);
}

function checkPreviewText(raw) {
  const first = String(raw || "")
    .split(/\r?\n/)
    .map((l) => l.trim())
    .find(Boolean);
  if (!first) return "No additional work needed";
  return first
    .replace(/^#+\s*/, "")
    .replace(/[*_`~]/g, "")
    .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
    .trim();
}

function syncCheckCollapse(row, m, timeLabel) {
  if (m.role !== "check") return;
  const green = isGreenCheck(m);
  const warn = m.status === "completed" && !m.error && !green;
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
    badge.innerHTML = icon("check") + "<span>Verified</span>";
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

// A follow-up is addressed for one send. It never changes the context's provider.
let taskRecipient = null;
function addressTask(task, title) {
  const key = draftKey() + ".task";
  if (task) localStorage.setItem(key, JSON.stringify({ task, title }));
  else localStorage.removeItem(key);
  taskRecipient = task;
  $("taskRecipient").hidden = !task;
  $("taskRecipientLabel").textContent = task === "new" ? "Separate task" : task ? "Follow up · " + title : "";
  $("taskRecipient").setAttribute("aria-label", "Clear task selection and return to the main chat");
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
  const scheduled = request?.text.match(/^\[ACE scheduled run\] (.+)\n/);
  return scheduled?.[1] || request?.text.replace(/\s+/g, " ").slice(0, 120) || "Earlier request";
}

// A task can change reply IDs during adjustments and completion checks.
let taskView = null;
const taskActions = {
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

function taskStatus(m) {
  if (m.status === "running") return m.role === "check" ? "Checking" : "Running";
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
  const status = running && !live ? "Reconnecting…" : taskStatus(m);
  $("taskStatus").textContent = status;
  $("taskStatus").dataset.status = m.status;
  const activity = running && live && m.activity;
  const labels = taskActions[activity?.action];
  // A new activity line takes space from the transcript on short screens.
  updateTaskTranscript(() => {
    $("taskActivity").hidden = !labels;
    $("taskActivity").textContent = labels
      ? labels[activity.finished ? 1 : 0] + " · " + contextTime.format(new Date(activity.at))
      : "";
  });
  $("taskActions").querySelector(".task-stop")?.toggleAttribute("inert", !live);
}

function tickTaskTimer() {
  const seconds = Math.max(0, Math.floor((Date.now() - taskView.started) / 1000));
  $("taskElapsed").textContent = Math.floor(seconds / 60) + ":" + String(seconds % 60).padStart(2, "0");
}

// Read-only transcript. Don't duplicate interactive cards, media requests or chat element IDs.
function taskMessage(m, previous) {
  const row = text("div", "", "task-message");
  row.dataset.message = m.id;
  row.dataset.role = m.role;
  const name = m.role === "user" ? (m.dictated ? "You · Dictated" : "You")
    : m.role === "check" ? "Completion check" : agentName(m);
  const label = text("div", "", "msg-meta");
  label.append(text("strong", name), text("time", contextTime.format(new Date(m.created_at))));
  if (m.status === "adjusted") label.append(text("span", "Adjusted"));
  const copy = text("div", m.text, "task-copy");
  if (m.role !== "user" && hasProgress(m)) {
    copy.className = "progress-pass";
    // Preserve open groups and scroll positions across a task refresh.
    const stream = previous?.querySelector(".progress-stream") || text("div", "", "progress-stream");
    copy.replaceChildren(stream);
    renderTimeline(stream, m);
  } else if (!m.text && m.status === "running") {
    copy.classList.add("thinking");
    copy.textContent = m.role === "check" ? "Checking the reply…" : "Waiting for the first update…";
  }
  row.append(label, copy);
  if (m.error) row.append(text("div", m.error, "issue"));
  return row;
}

function updateTaskTranscript(render) {
  const box = $("taskTranscript");
  const follow = box.scrollHeight - box.scrollTop - box.clientHeight < 35;
  render(box);
  if (follow) box.scrollTop = box.scrollHeight;
}

function renderTaskDetail() {
  const thread = messages.filter((m) => m.chat_id === current?.id && m.task_id === taskView.id &&
    !(m.status === "adjusted" && !m.text));
  const latest = thread.at(-1);
  if (!latest || taskView.chat !== current?.id) return $("taskDialog").close();
  const request = taskRequest(latest);
  const firstPart = thread.find((item) => item.task_scope);
  const original = firstPart && taskRequest(firstPart);
  if (original) thread.unshift(original);
  if (!taskView.latest) $("taskTitle").textContent = taskTitle(request);
  const changed = taskView.latest?.id !== latest.id || taskView.latest.status !== latest.status;
  taskView.latest = latest;
  if (changed) {
    $("taskAgent").textContent = [agentName(latest), modelName(latest)].filter(Boolean).join(" · ");
    const jump = text("button", "Show in chat", "task-jump");
    jump.onclick = () => {
      $("taskDialog").close();
      rowById.get(request?.id || latest.id)?.scrollIntoView({ block: "start" });
    };
    $("taskActions").replaceChildren(jump, ...taskControls(latest, request));
    if (latest.status === "running" && !taskView.timer) {
      tickTaskTimer();
      taskView.timer = setInterval(tickTaskTimer, 1000);
    } else if (latest.status !== "running") {
      clearInterval(taskView.timer);
      taskView.timer = null;
      $("taskElapsed").textContent = "";
    }
  }
  updateTaskTranscript((box) => {
    const previous = new Map(Array.from(box.children, (row) => [row.dataset.message, row]));
    box.replaceChildren(...thread.map((m) => taskMessage(m, previous.get(String(m.id)))));
  });
  updateTaskStatus();
}

function selectTask(m) {
  clearInterval(taskView?.timer);
  taskView = m ? { id: m.task_id, chat: m.chat_id, started: Date.parse(m.created_at) } : null;
  for (const id of ["taskHint", "taskList", "newTask"]) $(id).hidden = !!m;
  $("taskDetail").hidden = $("taskBack").hidden = !m;
  if (!m) {
    $("taskTitle").textContent = "Active subagents";
    $("taskTranscript").replaceChildren();
    $("taskActions").replaceChildren();
  }
}

function openTask(m) {
  selectTask(m);
  if (!$("taskDialog").open) $("taskDialog").showModal();
  renderTaskDetail();
  $("taskBack").focus();
}

// Progress is read-only. Never fetch media or mount interactive cards from a preview.
const progressMd = markdownIt({ html: false, breaks: true }).disable(["image", "link", "autolink"]);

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
  body.hidden = !value;
  if (body.renderedText === value) return;
  body.renderedText = value;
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
  return m.status === "running" || m.progress?.steps.length || m.reasoning_summary || m.text;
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
  const follow = panel.childElementCount && panel.scrollHeight - panel.clientHeight - panel.scrollTop < 35;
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
    const status = m.status === "running" && !live ? "Reconnecting…" : taskStatus(m);
    pass.querySelector(".progress-status").textContent =
      (m.role === "check" ? "Completion check" : agentName(m)) + " · " + status;
    const omitted = pass.querySelector(".progress-limit");
    omitted.hidden = !m.progress?.omitted;
    if (!omitted.hidden) omitted.textContent = m.progress.omitted + " earlier activity steps omitted";
    renderTimeline(pass.querySelector(".progress-stream"), m);
  }
  for (const old of previous.values()) old.remove();
  if (follow) panel.scrollTop = panel.scrollHeight;
}

function syncDelegationLink(row, passes) {
  const reply = passes.at(-1);
  let details = row.querySelector(`.delegation[data-task="${CSS.escape(reply.task_id)}"]`);
  const running = reply.status === "running";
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
  const status = !running ? "Subagent progress" :
    reply.role === "check" ? "Subagent checking work" : "Sent to subagent";
  link.querySelector("span").textContent = reply.task_scope ? status + " · " + taskTitle(taskRequest(reply)) : status;
  details.querySelector("button").onclick = () => openTask(reply);
  const panel = details.querySelector(".progress-body");
  details.ontoggle = () => details.open ? renderProgress(panel, passes) : panel.replaceChildren();
  if (details.open) renderProgress(panel, passes);
}

function updateProgress(msg) {
  if (!msg.task_id) return;
  if (taskView?.latest === msg) {
    const stream = $("taskTranscript").lastElementChild?.querySelector(".progress-stream");
    if (stream) updateTaskTranscript(() => renderTimeline(stream, msg));
  }
  const request = taskRequest(msg);
  const panel = rowById.get(request?.id)?.querySelector(`.delegation[open][data-task="${CSS.escape(msg.task_id)}"] .progress-body`);
  if (panel) renderProgress(panel, messages.filter((m) =>
    m.request_id === msg.request_id && m.task_id === msg.task_id && m.role !== "user"));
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
  const schedulesOnly = !active.length && !!jobs.length;
  const label = active.length === 1 ? "subagent" : "subagents";
  const scheduleLabel = jobs.length === 1 ? "schedule" : "schedules";
  button.hidden = !active.length && !jobs.length;
  button.setAttribute("aria-label", "Show " + [
    active.length && `${active.length} active ${label}`,
    jobs.length && `${jobs.length} ${scheduleLabel}`,
  ].filter(Boolean).join(" and "));
  button.querySelector('[data-icon="agents"]').hidden = $("taskCount").hidden = schedulesOnly;
  button.querySelector('[data-icon="calendar"]').hidden = $("pendingScheduleCount").hidden = !schedulesOnly;
  $("taskCount").textContent = String(active.length);
  $("pendingScheduleCount").textContent = String(jobs.length);
  $("taskLabel").textContent = schedulesOnly ? scheduleLabel : label;
  if (!$("taskDialog").open) return;
  if (taskView) return renderTaskDetail();

  $("taskTitle").textContent = jobs.length ? "Tasks in this context" : "Active subagents";
  const rows = active.map((m) => {
    const row = text("div", "", "task-item task-turn");
    row.dataset.status = m.status;
    const request = taskRequest(m);
    const view = text("button", "", "task-link");
    const meta = taskStatus(m) + " · " + agentName(m) + " · " + contextTime.format(new Date(m.created_at));
    view.append(text("small", meta), text("span", taskTitle(request)));
    view.insertAdjacentHTML("beforeend", icon("chevronRight"));
    view.title = "View subagent activity";
    view.dataset.task = m.task_id;
    view.onclick = () => openTask(m);
    row.append(view, ...taskControls(m, request));
    return row;
  });
  if (jobs.length) {
    rows.push(text("h3", "Schedules"), ...jobs.map(scheduleButton));
  }
  if (!rows.length) rows.push(text("p", "No active subagents in this chat."));
  $("taskList").replaceChildren(...rows);
}
$("taskBack").onclick = () => {
  const id = taskView.id;
  selectTask(null);
  renderTasks();
  const link = Array.from($("taskList").querySelectorAll(".task-link")).find((el) => el.dataset.task === id);
  (link || $("taskDialog").querySelector("[data-close]")).focus();
};
$("taskDialog").oncancel = (event) => {
  if (!taskView) return;
  event.preventDefault();
  $("taskBack").click();
};
$("taskDialog").onclose = () => {
  if (!$("taskDialog").open) selectTask(null);
};
function showTasks(hint) {
  selectTask(null);
  $("taskHint").textContent = hint || (pendingSchedules(current?.id).length
    ? "Tap a schedule to change when it runs or pause it."
    : "Tap a task to see live updates, or adjust it here.");
  $("taskDialog").showModal();
  renderTasks();
}
$("tasksButton").onclick = () => showTasks();
$("newTask").onclick = () => {
  $("taskDialog").close();
  addressTask("new");
  input.focus();
};

async function sendToAgent(path, request, key) {
  try {
    return await api(path + "/messages", request);
  } catch (e) {
    if (e.detail?.choose_task) {
      localStorage.removeItem(key);
      showTasks(e.message);
      throw e;
    }
    if (!e.detail?.replace_message_id) throw e;
    const dialog = $("adjustDialog");
    $("adjustSubject").textContent = e.detail.subject;
    dialog.returnValue = "cancel";
    dialog.showModal();
    await new Promise((resolve) => dialog.addEventListener("close", resolve, { once: true }));
    if (dialog.returnValue === "restart") {
      request.task_id = e.detail.task_id;
      request.replace_message_id = e.detail.replace_message_id;
    } else if (dialog.returnValue === "new") {
      delete request.task_id;
      request.new_task = true;
    } else {
      throw Error("Message not sent. The agent is still working.");
    }
    // Keep the original selection for idempotent retries after a lost
    // acknowledgement, even when the restart dialog changed the destination.
    return api(path + "/messages", request);
  }
}

function buildMessageRow(m) {
  const row = text("article", "", m.role);
  row.dataset.id = String(m.id);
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
        : (m.role === "check" ? "Completion check · " : "") + display(m),
    ),
    text("time", timeLabel),
  );
  if (m.role === "user" && m.text && m.status !== "running") {
    meta.append(copyButton(m.text));
  }
  const content = text("div", "", "message-body");
  content.id = "msg" + m.id;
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
  let last;

  for (const m of messages) {
    // Subagents stream into their own view. Only publish their finished replies
    // here, keeping every user message (including adjustments) in context.
    if (m.task_id && m.role !== "user" && (m.status === "running" || m.status === "adjusted")) continue;
    if (m.status === "adjusted" && !m.text) continue;
    activeIds.add(m.id);
    if (last && m.role === "user" && !same(last, m)) {
      desired.push(text("div", "Switched to " + display(m), "handoff"));
    }
    let row = rowById.get(m.id);
    const sig = msgSig(m);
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
    if (m.role === "assistant") last = m;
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
  syncAllMessageInputRows();
  scheduleRead();

  setThreadMode(Boolean(current || messages.length > 0), true);
  $("older").hidden = !hasOlder;
  renderTasks();
  updateTools();
  if (follow) bottom();
}

function mainReply() {
  return messages.find((m) => m.chat_id === current?.id && m.status === "running" && !m.task_id);
}

function updateTools() {
  scroll.setAttribute("aria-label", current?.title ? "Context messages · " + current.title : "Context messages");
  const running = !!current?.active_message;
  const foreground = running && !!mainReply();
  $("stop").hidden = !foreground && !(voiceMode && running);
  $("stop").title = !foreground && current?.active_messages?.length > 1 ? "Choose a task to stop" : "Stop reply";
  $("stop").setAttribute("aria-label", $("stop").title);
  const space = current ? spaceFor(current) : activeSpace();
  const hasReadyAtt = pendingAttachments.some((a) => a.status === "ready");
  const isUploading = pendingAttachments.some((a) => a.status === "uploading");
  $("send").disabled =
    busy ||
    !live ||
    isUploading ||
    (!input.value.trim() && !hasReadyAtt) ||
    !available(target) ||
    finishingSend ||
    !space ||
    space.archived;
  if ($("attachBtn")) $("attachBtn").disabled = busy || !live || !space || space.archived;
  $("tune").disabled = busy || !live;
  $("composerOptionsBtn").disabled = busy || !live;
  if ($("composerLoopBtn")) $("composerLoopBtn").disabled = busy || !live;
  if ($("voiceModeBtn")) $("voiceModeBtn").disabled = !live;
  $("chatAgent").disabled = busy || !target || !live;
  $("turnOptions").disabled = busy || !available(target) || !live;
  $("chatModel").disabled = $("turnOptions").disabled || $("chatModel").dataset.fixed === "true";
  if ($("chatModelTrigger")) $("chatModelTrigger").disabled = $("chatAgent").disabled;
  const autoCheckEnabled = current ? current.completion_check !== false : newCheck;
  $("autoCheck").setAttribute("aria-checked", String(autoCheckEnabled));
  syncAssumedControls();
  renderAssumedIntentBanner();
  syncLoopControls();
  renderContextLoopBanner();
  syncComposerSummary(target, autoCheckEnabled, activeAssumedIntent());
  $("moveHint").hidden = !isScratchChat(current) || running;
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
    header.title = current ? `${spaceLabel} · ${titleLabel} — Context details` : `${spaceLabel} — Switch workspace`;
    header.setAttribute("aria-label", current ? `Context details for ${titleLabel} in ${spaceLabel}` : `Workspace ${spaceLabel}`);
  }
  input.placeholder = dictating ? "Listening…" : target ? "Message " + agentName(target) + "…" : "Install a coding agent to chat";
}

const contextTime = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit" });
const contextDate = new Intl.DateTimeFormat(undefined, { day: "numeric", month: "short" });

let editingContext;
const contextRead = $("contextRead");
const contextDismissInput = $("contextDismissInput");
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
function contextDetails(chat) {
  const { id, title: original } = chat;
  editingContext = { id, original };
  contextRead.disabled = false;
  syncContextRead(chat);
  if (contextDismissInput) contextDismissInput.disabled = false;
  syncContextInput(chat);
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
    if (!chatsBySpace.has(space.id) && live) loadSpaceChats(space.id);
    renderSpaceHistory(space.id, group);
  }
}

async function loadSpaceChats(id) {
  const previous = chatsBySpace.get(id);
  if (previous?.loading) return;
  const pending = { items: previous?.items || [], hasMore: previous?.hasMore, loading: true };
  chatsBySpace.set(id, pending);
  try {
    const page = await api(chatsQuery(pending.items.length, id));
    // A newer chat event, move or reconnect may have replaced this list.
    if (chatsBySpace.get(id) !== pending) return;
    chatsBySpace.set(id, { items: pending.items.concat(page), hasMore: page.length === 50 });
  } catch (e) {
    if (chatsBySpace.get(id) !== pending) return;
    chatsBySpace.set(id, { ...pending, loading: false, error: true });
    notice(e.message);
  }
  renderHistory();
}

const statusLabels = {
  needs_input: "Needs input",
  error: "Failed",
  unread: "Unread",
  working: "Working",
};
function sidebarStatus(c) {
  if (reviews.pending(c.id) || c.pending_clarification || c.attention === "needs_input") return "needs_input";
  if (c.attention === "error") return "error";
  if (c.active_message || c.active_subagents) return "working";
  return c.attention === "unread" ? "unread" : "";
}

function renderSpaceHistory(id, group) {
  const { items: chats = [], hasMore, loading, error } = chatsBySpace.get(id) || {};
  if ($("contextDialog").open) {
    const editing = chats.find((c) => c.id === editingContext?.id);
    if (editing) {
      if (editing.unread !== editingContext.unread) syncContextRead(editing);
      const count = Array.isArray(editing.pending_inputs) ? editing.pending_inputs.length : 0;
      if (count !== editingContext.pendingInputCount) syncContextInput(editing);
    }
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
    loadSpaceChats(id);
    renderSpaceHistory(id, group);
  };
  const listSig =
    today +
    "|" +
    chats
      .map(
        (c) =>
          `${c.id}\t${c.title || ""}\t${c.updated_at || ""}\t${c.active_message || ""}\t${c.active_subagents || 0}\t${pendingSchedules(c.id).length}\t${display(c)}\t${sidebarStatus(c)}\t${!!c.unread_marker}\t${(c.pending_inputs || []).map((p) => p.message_id).join(",")}`,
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
        const firstInput = status === "needs_input" ? (c.pending_inputs || [])[0] : null;
        el.title +=
          " · " +
          statusLabels[status] +
          (firstInput?.title ? ": " + firstInput.title : "") +
          (firstInput?.superseded ? " (may be superseded)" : "") +
          " · " +
          label;
        const mark = text("i", "", "chat-status");
        mark.setAttribute("aria-hidden", "true");
        if (status !== "unread") mark.innerHTML = icon(status);
        el.append(mark);
        if (status !== "working" || !c.active_subagents)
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
      showSubagents(meta, c.active_subagents);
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
    updateTools();
  }
}
initProfiles(api, switchTo, () => target);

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
let interimStart = null;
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
  if (!live || restoring || busy || dictating || finishingSend || voiceMode || pendingAttachments.length ||
      current?.active_message || messages.some((m) => m.status === "running") ||
      !$("loopQuickMenu").hidden || !atEnd() || list.querySelector("[data-edited]")) return false;
  if (!current && (!newCheck || newLoopConfig || newAssumedTouched ||
      (target && !same(target, initialTarget())))) return false;
  const key = draftKey();
  return String(activeSpace()?.id) === localStorage.getItem("ace.workspace") &&
    (current?.id || "") === localStorage.getItem("ace.active") &&
    (localStorage.getItem(key) || "") === input.value &&
    (localStorage.getItem(key + ".dictated") === "1") === draftDictated &&
    (JSON.parse(localStorage.getItem(key + ".task"))?.task || null) === taskRecipient;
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
  const key = draftKey();
  input.value = localStorage.getItem(key) || "";
  draftDictated = !!input.value && localStorage.getItem(key + ".dictated") === "1";
  replacingDraft = false;
  let recipient;
  try {
    recipient = JSON.parse(localStorage.getItem(key + ".task"));
  } catch {}
  addressTask(recipient?.task || null, recipient?.title);
  sizeInput();
}
function draftChanged(dictated) {
  draftDictated = dictated;
  replacingDraft = false;
  saveDraft(draftKey(), input.value, draftDictated);
  sizeInput();
  updateTools();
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
export function dictate(value, { commit = false, finished = false, focus = false } = {}) {
  if (!dictating) notice("");
  dictating = !finished;
  if (value) {
    // Only the current phrase can be revised. Keep typed text, spacing and
    // previously confirmed phrases intact across recognizer restarts.
    const start = interimStart ?? input.value.length;
    const space = interimStart === null && /\S$/.test(input.value) ? " " : "";
    input.setRangeText(space + value, start, input.value.length, "end");
    interimStart = start + space.length;
    draftChanged(true);
    input.scrollTop = input.scrollHeight;
  } else updateTools();
  if (commit || finished) interimStart = null;
  if (focus && input.value && !document.hidden) input.focus();
}

async function refresh(reset = false) {
  if (!current) return;
  const id = current.id,
    seq = ++revision;
  const count = messages.length;
  const path = "chats/" + id + "/messages";
  const newest = await api(path);
  if (current?.id !== id || seq !== revision) return;
  // A long-running task can be many pages behind more recent work.
  const earliest = messages.find((m) => m.status === "running");
  const through = Math.min(earliest?.id || Infinity, current.active_from || current.active_message || Infinity);
  let fullPage = newest.length === 30;
  while (fullPage && newest[0].id >= through) {
    const page = await api(path + "?before=" + newest[0].id);
    if (current?.id !== id || seq !== revision) return;
    newest.unshift(...page);
    fullPage = page.length === 30;
  }
  const prior = count && newest.length ? messages.filter((m) => m.id < newest[0].id) : [];
  if (!prior.length) hasOlder = fullPage;
  applyAuthoritativeNeedsInput(current, prior);
  // An open approval can be older than the page refreshed by an answer.
  // Recheck just its request so another device can't keep a stale button.
  for (const m of prior) {
    if (!m.needs_input || m.timed_approval || !m.text.includes("requires_approval")) continue;
    const pass = await api(path + "?request_id=" + encodeURIComponent(m.request_id));
    if (current?.id !== id || seq !== revision) return;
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
    if (local?.activity && (!m.activity || Date.parse(local.activity.at) > Date.parse(m.activity.at))) {
      m.activity = local.activity;
    }
    if (local?.text.length > m.text.length) m.text = local.text;
    if (local?.progress?.revision > (m.progress?.revision || 0)) m.progress = local.progress;
    if (local?.reasoning_summary?.length > (m.reasoning_summary?.length || 0))
      m.reasoning_summary = local.reasoning_summary;
  }
  messages = prior.concat(newest);
  current.active_messages = messages.filter((m) => m.status === "running").map((m) => m.id);
  current.active_message = current.active_messages[0] ?? null;
  cacheChatMessages(id, messages, hasOlder);
  renderMessages(reset);
  if (voiceMode && current?.active_message) {
    const activeMsg = messages.find((m) => m.id === current.active_message);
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
    cacheChatMessages(id, messages, hasOlder);
    renderMessages(false, { prepending: true });
    scroll.scrollTop += scroll.scrollHeight - height;
  } catch (e) {
    notice(e.message);
  }
};
function open(c, explicit = true) {
  if (busy || dictating) return;
  openedMarker = explicit ? c?.unread_marker : null;
  const wasRestoring = restoring;
  restoring = false;
  epoch++;
  revision++;
  jumpSeq++;
  jumpingUntil = 0;
  closeComposerSheet({ restoreFocus: false });
  onChatFocus?.();
  closeDrawer();
  const prevId = current?.id || null;
  const nextId = c?.id || null;
  const sameContext = Boolean(c && prevId === nextId && !wasRestoring && messages.length > 0);
  if (prevId !== nextId) {
    needsInputIndex = 0;
    $("taskDialog").close();
    clearTimeout(voiceAutoTimer);
    resetStreamVoice({ abort: true });
    lastVoiceBarDetail = "";
    voiceBridge?.stopListening?.();
    voiceBridge?.stopSpeaking?.();
    if (voiceMode) {
      voicePhase = c?.active_message ? "thinking" : "standby";
      renderVoiceBar(c?.active_message ? "Waiting for reply to finish…" : "Tap Speak to talk here");
    }
  }
  const prevTarget = target;
  current = c;
  if (!current) {
    newCheck = true;
    newLoopConfig = null;
    newAssumedTouched = false;
    newAssumedIntent = { ...defaultAssumedIntent };
  }
  closeLoopQuickMenu();
  target = c ? targetOf(c) : initialTarget();
  localStorage.setItem("ace.active", c?.id || "");
  if (!c && activeSpace()) localStorage.setItem("ace.draftSpace", activeSpace().id);
  const needTargetRender = !same(prevTarget, target) || !$("chatAgent").options.length;
  if (sameContext) {
    renderHistory();
    if (needTargetRender) showTarget(target);
    updateTools();
    refresh(false).catch((e) => notice(e.message));
    return;
  }
  const cached = c ? messagesByChat.get(c.id) : null;
  messages = cached ? cached.items.slice() : [];
  if (c && messages.length) applyAuthoritativeNeedsInput(c, messages);
  hasOlder = cached ? cached.hasOlder : false;
  revokeMediaBlobs();
  rowById.clear();
  seenIds.clear();
  hydratingThread = true;
  restoreDraft();
  notice("");
  renderMessages(true);
  renderHistory();
  if (needTargetRender) showTarget(target);
  if (c) refresh(!cached).catch((e) => notice(e.message));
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
const scheduleLoopInputSave = () => {
  clearTimeout(loopSaveTimer);
  loopSaveTimer = setTimeout(() => {
    const cfg = activeLoopConfig();
    if (!cfg) return;
    persistLoopConfig({
      ...cfg,
      verify_command: $("chatLoopVerify")?.value || null,
      max_iterations: cfg.infinite ? null : Number($("chatLoopMaxIter")?.value) || 8,
    });
  }, 260);
};
$("chatLoopVerify")?.addEventListener("input", scheduleLoopInputSave);
$("chatLoopMaxIter")?.addEventListener("input", scheduleLoopInputSave);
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
  if (!pending || (busy && action !== "cancel")) return;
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
async function submitMessage(rawText, { fromVoice = false, fromComposer = false, taskId, answerTo, onAccepted } = {}) {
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
  if (busy || !live || !draft.trim() || !available(target) || !space || space.archived) {
    if (fromVoice && voiceMode) {
      voicePhase = current?.active_message ? "thinking" : "standby";
      renderVoiceBar("Unable to send right now");
    }
    return false;
  }
  if (!window.AceNative && "Notification" in window && Notification.permission === "default") {
    Notification.requestPermission().catch(() => {});
  }
  closeComposerSheet({ restoreFocus: false });
  closeLoopQuickMenu();
  busy = true;
  updateTools();
  notice("");
  try {
    if (!current) {
      const key = draftKey();
      current = await api("chats", {
        ...target,
        workspace_id: activeSpace().id,
        completion_check: newCheck,
        loop_config: newLoopConfig,
        assumed_intent: newAssumedIntent,
      });
      localStorage.setItem("ace.active", current.id);
      saveDraft(draftKey(), input.value, draftDictated);
      saveDraft(key, "", false);
    }
    const key = "ace.retry." + current.id;
    const prior = JSON.parse(localStorage.getItem(key) || "null");
    const request =
      prior?.text === draft && prior.task_id === taskId && prior.answer_to === answerTo &&
        !!prior.new_task === newTask && !!prior.dictated === dictated && same(prior, target)
        ? prior
        : { ...target, text: draft, request_id: uuid(), task_id: taskId, answer_to: answerTo,
            ...(newTask ? { new_task: true } : {}), ...(dictated ? { dictated: true } : {}) };
    request.workspace_id = space.id;
    localStorage.setItem(key, JSON.stringify(request));
    const path = "chats/" + current.id;
    await sendToAgent(path, request, key);
    localStorage.removeItem(key);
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
    onAccepted?.();
    if (fromComposer && recipient === taskRecipient) addressTask(null);
    if (fromComposer && input.value === rawText && draftDictated === dictated) {
      input.value = "";
      draftChanged(false);
      if (window.AceNative) input.blur();
    }
    if (readyAtts.length) clearPendingAttachments(readyAtts);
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
    // A simultaneous chat event can supersede this history request. Follow
    // the sent message even if the event's refresh is the one that renders.
    bottom();
    refresh().catch((e) => {
      if (current?.id === submitted.id) notice("Message accepted. " + e.message);
    });
    if (voiceMode && !streamVoice) {
      resetStreamVoice({ abort: false });
      lastVoiceBarDetail = "";
      voicePhase = "thinking";
      renderVoiceBar("Speaking live as reply streams…");
    }
    return true;
  } catch (e) {
    notice(e.message, true);
    if (voiceMode) {
      voicePhase = "standby";
      renderVoiceBar("Send failed · tap Speak to retry");
    }
    return false;
  } finally {
    busy = false;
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
  loadId = 0;
async function loadCatalog() {
  const seq = ++loadId;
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
  setProviders(providers);
  loopBridge?.setLoopProviders?.(providers);
  for (const w of folders.items) {
    const cached = chatsBySpace.get(w.id);
    if (!cached || cached.loading) continue;
    if (w.archived || cached.items.length > w.chats || (!cached.hasMore && cached.items.length !== w.chats))
      chatsBySpace.delete(w.id);
  }
  setSpaces(folders, restored);
  return true;
}
async function syncCatalog() {
  if (!live) return;
  try {
    if (!(await loadCatalog())) return;
    if (!current && !available(target)) target = initialTarget();
    if (current && !inView(current) && !busy) open(null);
    else {
      renderHistory();
      showTarget(target);
      updateTools();
    }
  } catch (e) {
    notice(e.message);
  }
}
const reviews = permissionQueue(api, () => {
  renderHistory();
  renderNeedsInputBanner();
});
export async function connected() {
  reviews.refresh();
  const nonce = epoch;
  const first = restoring;
  try {
    if (!(await loadCatalog())) return;
    const items = await api(chatsQuery());
    live = true;
    loadSchedules();
    updateTaskStatus();
    if (nonce !== epoch || busy) {
      updateTools();
      return;
    }
    chatsBySpace.clear();
    chatsBySpace.set(activeSpace().id, { items, hasMore: items.length === 50 });
    const pendingChat = first ? window.AceNative?.consumePendingChat?.() || "" : "";
    const id = pendingChat || (first ? localStorage.getItem("ace.active") : current?.id);
    const restored = id
      ? items.find((c) => c.id === id) || (await api("chats/" + id).catch(() => null))
      : null;
    if (nonce !== epoch) return;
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
    } else {
      current = restored;
      if (current) {
        target = targetOf(current);
        syncLoadedNeedsInput(current);
      }
      showTarget(target);
      renderHistory();
      await refresh();
    }
    if (!target)
      notice("Sign in to a coding CLI on your computer, then choose Scan for CLIs in Settings → Host.", true);
    else if (!available(target)) notice("This agent is unavailable. Choose an installed provider.", true);
    updateTools();
  } catch (e) {
    notice(e.message, true);
  }
}
export function disconnected() {
  reviews.clear();
  live = false;
  updateTaskStatus();
  for (const m of messages) {
    if (m.task_id && m.status === "running") updateProgress(m);
  }
  epoch++;
  loadId++;
  jumpSeq++;
  jumpingUntil = 0;
  updateTools();
  if (!internet) authorize();
}
function notifyTurnCompleted(evt) {
  if (!evt.turn_done || evt.status === "stopped") return;
  const failed = evt.status === "failed";
  const prefix = failed ? "ACE · Turn failed" : evt.is_check ? "ACE · Verified" : "ACE · Reply ready";
  const heading = evt.title ? `${prefix} · ${evt.title}` : prefix;
  const summary =
    evt.summary || (failed ? "Turn failed — inspect the chat for details." : "Completion action finished.");

  // Direct TLS Android posts notifications natively from Java's TLS reader thread (even when locked/backgrounded).
  if (window.AceNative) {
    if (!internet) window.AceNative.notifyCompletion?.(heading, summary, evt.chat_id || "", failed);
    return;
  }
  // On localhost, the local ACE daemon already sends a native OS notification (notify-send / osascript).
  const isLoopback = ["127.0.0.1", "localhost", "[::1]"].includes(location.hostname);
  if (isLoopback) return;
  if ("Notification" in window && Notification.permission === "granted") {
    try {
      const n = new Notification(heading, {
        body: summary,
        icon: "/icon.png",
        tag: "ace-turn-" + (evt.chat_id || ""),
      });
      n.onclick = () => {
        window.focus();
        if (evt.chat_id) window.__aceOpenChat?.(evt.chat_id);
        n.close();
      };
    } catch {}
  }
}

function notifyAssumedReminder(evt) {
  const mins = Math.max(1, Number(evt.minutes_left) || 5);
  const prefix = `ACE · Auto-proceeding in ${mins}m`;
  const heading = evt.title ? `${prefix} · ${evt.title}` : prefix;
  const body = `Recommended: ${evt.summary || "Agent's best option"} — open ACE to reply or cancel.`;
  notice(`${prefix}: ${evt.summary || "Reply or cancel before timeout"}`);

  if (window.AceNative) {
    if (!internet) window.AceNative.notifyCompletion?.(heading, body, evt.chat_id || "", false);
    return;
  }
  const isLoopback = ["127.0.0.1", "localhost", "[::1]"].includes(location.hostname);
  if (isLoopback) return;
  if ("Notification" in window && Notification.permission === "granted") {
    try {
      const n = new Notification(heading, {
        body,
        icon: "/icon.png",
        tag: "ace-assumed-reminder-" + (evt.chat_id || ""),
      });
      n.onclick = () => {
        window.focus();
        if (evt.chat_id) window.__aceOpenChat?.(evt.chat_id);
        n.close();
      };
    } catch {}
  }
}

window.__aceOpenChat = async (chatId) => {
  if (!chatId || busy || dictating) return;
  try {
    const existing = await api("chats/" + chatId);
    const space = spaceFor(existing);
    if (space) openInWorkspace(space.id, existing);
  } catch {}
};

export function chatEvent(evt) {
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
  if (evt.type === "chat_finished") {
    notifyTurnCompleted(evt);
  }
  if (evt.type === "chat_assumed_intent_reminder") {
    notifyAssumedReminder(evt);
    return;
  }
  if (evt.type === "chat_updated") {
    updateScheduledChat(evt);
    const ws = spaceFor(evt);
    // A paired client can move a chat out of an expanded Scratch list.
    for (const [id, list] of chatsBySpace) {
      if (id !== ws?.id && list.items.some((item) => item.id === evt.id)) {
        chatsBySpace.delete(id);
      }
    }
    const cached = ws && chatsBySpace.get(ws.id);
    if (cached) {
      if (cached.loading && !cached.items.length) {
        chatsBySpace.delete(ws.id);
      } else if (cached.items.some((c) => c.id === evt.id && c.updated_at === evt.updated_at)) {
        // Metadata-only changes keep the row in place, even during pagination.
        cached.items = cached.items.map((c) => c.id === evt.id ? evt : c);
      } else {
        const items = [evt, ...cached.items.filter((c) => c.id !== evt.id)];
        chatsBySpace.set(ws.id, { items, hasMore: cached.hasMore });
      }
    }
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
        `${c.attention || ""}|${(c.pending_inputs || []).map((p) => `${p.message_id}:${p.superseded ? 1 : 0}`).join(",")}|${c.pending_clarification?.message_id || ""}:${c.pending_clarification?.approved ? 1 : 0}`;
      const prevSig = inputSig(current);
      const nextSig = inputSig(evt);
      const changed = evt.active_message !== current.active_message || evt.active_subagents !== current.active_subagents ||
        evt.updated_at !== current.updated_at ||
        evt.active_messages?.join() !== current.active_messages?.join();
      current = evt;
      if (!busy && !same(evt, target)) {
        target = targetOf(evt);
        showTarget(target);
      }
      if (prevSig !== nextSig) syncLoadedNeedsInput(evt);
      updateTools();
      if (changed) refresh().catch((e) => notice(e.message));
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
      .catch((e) => notice(e.message));
  }
  if (evt.type === "chat_delta" || evt.type === "chat_activity" || evt.type === "chat_summary") {
    const msg = messages.find((m) => m.id === evt.message_id);
    if (!msg || (evt.type === "chat_delta" && msg.text.length < evt.offset)) {
      if (!pendingRefresh) {
        pendingRefresh = true;
        setTimeout(() => {
          pendingRefresh = false;
          refresh().catch((e) => notice(e.message));
        }, 200);
      }
    } else if (msg.status === "running" && evt.type === "chat_summary") {
      if (evt.summary.length > (msg.reasoning_summary?.length || 0)) msg.reasoning_summary = evt.summary;
      updateProgress(msg);
    } else if (msg.status === "running" && evt.type === "chat_activity") {
      if (evt.progress && evt.progress.revision <= (msg.progress?.revision || 0)) return;
      if (evt.progress) msg.progress = evt.progress;
      if (!msg.activity || Date.parse(msg.activity.at) <= Date.parse(evt.activity.at)) msg.activity = evt.activity;
      updateProgress(msg);
      if (taskView?.latest === msg) updateTaskStatus();
    } else if (msg.status === "running" && msg.text.length === evt.offset) {
      if (evt.progress?.revision > (msg.progress?.revision || 0)) msg.progress = evt.progress;
      msg.text += evt.text;
      updateProgress(msg);
      const el = $("msg" + msg.id);
      if (el) {
        const follow = Date.now() >= jumpingUntil && atEnd();
        body(el, msg);
        const row = rowById.get(msg.id);
        if (row) row.dataset.sig = msgSig(msg);
        if (follow) bottom();
      }
      if (msg.id === current.active_message) feedStreamingVoice(msg, false);
    }
  }
}
updateTools();
