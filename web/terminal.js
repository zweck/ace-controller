// Interactive Workspace TTY (xterm.js + FitAddon + WebLinksAddon).
// Terminals live directly inside each workspace (listed in the sidebar just like contexts)
// and open full-stage with direct PTY keyboard input — no separate command box.
import { internet, request, setDirectFocus } from "./internet.js";
import { direct, peerCall, setPeerFocus } from "./peer.js";
import { icon } from "./icons.js";
import { activeSpace, chooseWorkspace, onSpaceChange, workspaceGroups } from "./workspaces.js";
import { closeDrawer } from "./drawer.js";
import { closePanel, closeComposerSheet } from "./panel.js";

const $ = (id) => document.getElementById(id);

const XTERM_THEME = {
  background: "#141414",
  foreground: "#eaeaea",
  cursor: "#f2f2f2",
  cursorAccent: "#141414",
  selectionBackground: "rgba(110, 185, 255, 0.36)",
  selectionInactiveBackground: "rgba(110, 185, 255, 0.2)",
  selectionForeground: "#ffffff",
  black: "#303030",
  red: "#ff6b6b",
  green: "#6ce8a0",
  yellow: "#ffe07d",
  blue: "#7aa8ff",
  magenta: "#d8a8ff",
  cyan: "#6ceef0",
  white: "#e8e8e8",
  brightBlack: "#888888",
  brightRed: "#ff8787",
  brightGreen: "#8cf5ba",
  brightYellow: "#ffed9f",
  brightBlue: "#9bc0ff",
  brightMagenta: "#e7c7ff",
  brightCyan: "#96f5f7",
  brightWhite: "#ffffff",
};

const lightMode = matchMedia("(prefers-color-scheme: light)");
const lightTerminal = {
  background: "#f5f6f8", foreground: "#152239", cursor: "#006a71", cursorAccent: "#f5f6f8",
  selectionBackground: "#a9dfe8", selectionInactiveBackground: "#d4edf1", selectionForeground: "#0f1d30",
  black: "#172136", red: "#ac1b34", green: "#136237", yellow: "#795100",
  blue: "#184ba3", magenta: "#853995", cyan: "#006470", white: "#48586e",
  brightBlack: "#63718b", brightRed: "#bc2542", brightGreen: "#087747", brightYellow: "#935500",
  brightBlue: "#145fc3", brightMagenta: "#9e3383", brightCyan: "#007582", brightWhite: "#32445c",
};
// Keep paths (/ - . _ ~ : @), flags, UUIDs, and URLs intact on double-click / long-press,
// while breaking cleanly on quotes, brackets, operators, and TUI box-drawing borders.
const WORD_SEPARATORS =
  " ()[]{}',\"`<>|;=\t\u00a0\u2018\u2019\u201c\u201d\u2022\u00b7" +
  "─━│┃┄┅┆┇┈┉┊┋┌┍┎┏┐┑┒┓└┕┖┗┘┙┚┛├┝┞┟┠┡┢┣┤┥┦┧┨┩┪┫┬┭┮┯┰┱┲┳┴┵┶┷┸┹┺┻┼┽┾┿╀╁╂╃╄╅╆╇╈╉╊╋═║╔╗╚╝╠╣╦╩╬╭╮╯╰";
const WORD_SEP_SET = new Set(WORD_SEPARATORS);
const INLINE_URL_RE = /(https?|HTTPS?):\/\/[^\s"'!*(){}|\\^<>`\u2500-\u257f]*[^\s"':,.!?{}|\\^~[\]`()<>\u2500-\u257f]/g;
const LONG_PRESS_MS = 380;
const LONG_PRESS_SLOP_PX = 8;
const EDGE_SCROLL_PX = 34;
const terminalTheme = () => lightMode.matches ? lightTerminal : XTERM_THEME;
lightMode.addEventListener("change", () => {
  for (const { term } of instances.values()) term.options.theme = terminalTheme();
});

const MAX_RAW_BUF = 64 * 1024;
const sessions = new Map(); // id -> TerminalSession
const sessionGen = new Map(); // id -> refreshGen when locally added
const rawBuffers = new Map(); // id -> recent raw PTY bytes (for OAuth URL/code detection)
const seqById = new Map(); // id -> latest seq seen over WS/snapshot
const instances = new Map(); // id -> { term, fit, host, syncScroll, writtenSeq, cols, rows }
const mounting = new Map(); // id -> Promise
const inputQueues = new Map(); // id -> input waiting behind a PTY write
const closedIds = new Set(); // permanently ignore explicitly closed/removed UUIDs
const pendingCloses = new Set(); // closed locally, awaiting host confirmation (200 or 404)
const flushingCloses = new Set(); // close requests currently in flight
const pendingCloseTimers = new Map(); // id -> retry timeout handle

let xtermMod = null;
let activeId = null;
let terminalMode = false;
let onEnterTerminal;
let ctrlArmed = false;
let resizeTimer = null;
let refreshGen = 0;
let selectMode = false;
let handlesActive = false;
let selectionUiVisible = false;
let copyToastTimer = null;
let copyToastState = false;
let suppressStageClickUntil = 0;
let autoScrollTimer = null;
let autoScrollTick = null;
let activeTouchLongPress = null;
let activeSelectDrag = null;
let activeHandleDrag = null;
let lastSelectTap = null;

async function loadXterm() {
  if (!xtermMod) {
    const [{ Terminal }, { FitAddon }, { WebLinksAddon }] = await Promise.all([
      import("./vendor/xterm.js"),
      import("./vendor/xterm-fit.js"),
      import("./vendor/xterm-links.js"),
    ]);
    xtermMod = { Terminal, FitAddon, WebLinksAddon };
  }
  return xtermMod;
}

async function termApi(path, body, method = body !== undefined ? "POST" : "GET") {
  if (direct) {
    const result = await peerCall(path, body, method);
    if (result.status >= 400) {
      const err = Error(result.body?.error || "Terminal request failed");
      err.status = result.status;
      throw err;
    }
    return result.body;
  }
  const init = { method, cache: "no-store" };
  if (body !== undefined) {
    init.headers = { "Content-Type": "application/json" };
    init.body = JSON.stringify(body);
  }
  const res = await request("/api/" + path, init);
  if (res.status === 204) return null;
  const raw = await res.text();
  let data = null;
  try {
    data = JSON.parse(raw);
  } catch {}
  if (!res.ok) {
    const err = Error(data?.error || raw.slice(0, 160) || "Terminal request failed");
    err.status = res.status;
    throw err;
  }
  return data;
}

function appendRaw(id, text) {
  let next = (rawBuffers.get(id) || "") + text;
  if (next.length > MAX_RAW_BUF) next = next.slice(next.length - MAX_RAW_BUF);
  rawBuffers.set(id, next);
}

function rememberSession(session) {
  if (!session?.id || closedIds.has(session.id)) return;
  // A short script can exit before its create response or snapshot arrives.
  if (sessions.get(session.id)?.status === "exited" && session.status === "running") return;
  if (!sessions.has(session.id)) sessionGen.set(session.id, refreshGen);
  sessions.set(session.id, session);
}

function shortenPath(path) {
  if (!path) return "";
  return path.replace(/^\/(?:home|Users)\/[^/]+/, "~");
}

function updateRunningIndicators() {
  let running = 0;
  for (const s of sessions.values()) if (s.status === "running") running++;
  const dot = $("termActiveDot");
  if (dot) dot.hidden = running <= 0;
  const topBtn = $("terminalButton");
  if (topBtn) {
    topBtn.dataset.active = String(terminalMode);
    topBtn.setAttribute("aria-pressed", String(terminalMode));
  }
}

function sessionsForWorkspace(space = activeSpace()) {
  const list = Array.from(sessions.values()).filter((s) => {
    if (s.kind === "reauth") return space?.id === activeSpace()?.id;
    if (!space) return true;
    if (s.workspace_id != null && space.id != null) return s.workspace_id === space.id;
    return s.workspace_path === space.path;
  });
  return list.sort((a, b) => {
    const ar = a.status === "running",
      br = b.status === "running";
    if (ar !== br) return Number(br) - Number(ar);
    return b.created_at.localeCompare(a.created_at);
  });
}

function renderSidebarTerminals() {
  for (const [space, group] of workspaceGroups()) {
    const select = () => space.id === activeSpace()?.id || chooseWorkspace(space.id);
    group.querySelector(".side-term-new").onclick = () => {
      if (select()) spawnWorkspaceTerminal();
    };
    group.classList.toggle("term-mode-active", terminalMode && space.id === activeSpace()?.id);
    renderTerminalList(group.querySelector(".workspace-term-list"), sessionsForWorkspace(space), select);
  }
}

function renderTerminalList(host, list, select) {
  host.hidden = !list.length;
  if (!list.length) {
    host.replaceChildren();
    return;
  }

  const nodes = list.map((s) => {
    const wrap = document.createElement("div");
    wrap.className = "term-row-wrap";

    const row = document.createElement("button");
    row.type = "button";
    const isSelected = terminalMode && s.id === activeId;
    row.className = "history-row term-row" + (isSelected ? " selected" : "");
    row.dataset.terminalId = s.id;
    row.title = s.title + " · " + s.workspace_path;

    const head = document.createElement("span");
    head.className = "term-row-head";
    const dot = document.createElement("i");
    dot.className = "term-dot" + (s.status === "exited" ? " exited" : "");
    const ico = document.createElement("span");
    ico.className = "term-row-ico";
    ico.innerHTML = icon(s.kind === "reauth" ? "key" : "terminal");
    const name = document.createElement("span");
    name.className = "term-row-name";
    name.textContent = s.title;
    head.append(dot, ico, name);

    const meta = document.createElement("small");
    const kindLabel = s.kind === "reauth" ? "Re-auth" : "Terminal";
    meta.textContent =
      s.status === "running"
        ? kindLabel + "  ·  Running"
        : kindLabel + "  ·  Exited" + (s.exit_code != null ? ` (${s.exit_code})` : "");

    row.append(head, meta);
    row.onclick = () => {
      if (select()) openTerminalSession(s.id);
    };

    const closeBtn = document.createElement("button");
    closeBtn.type = "button";
    closeBtn.className = "term-row-close";
    closeBtn.innerHTML = icon("close");
    closeBtn.setAttribute("aria-label", "Close " + s.title);
    closeBtn.title = "Close terminal";
    closeBtn.onclick = (e) => {
      e.stopPropagation();
      closeTerminal(s.id);
    };

    wrap.append(row, closeBtn);
    return wrap;
  });

  host.replaceChildren(...nodes);
}

function safeWebUrl(href) {
  if (typeof href !== "string" || !/^https?:\/\/[^/\\\s]/i.test(href)) return null;
  let url;
  try {
    url = new URL(href);
  } catch {
    return null;
  }
  if ((url.protocol !== "http:" && url.protocol !== "https:") || !url.hostname || url.username || url.password) {
    return null;
  }
  return url.href;
}

function configureExternalLink(anchor, href) {
  const safeUrl = safeWebUrl(href);
  if (!safeUrl) return false;
  anchor.href = safeUrl;
  anchor.rel = "noopener noreferrer";
  // Embedded browsers intercept a main-frame tap. Android Direct cannot
  // navigate at all, so hand the tap to the offline app's browser launcher.
  anchor.target = window.AceNative ? "_self" : "_blank";
  anchor.onclick = (event) => {
    if (!window.AceDirect?.openWebLink) return;
    event.preventDefault();
    if (event.isTrusted) window.AceDirect.openWebLink(safeUrl);
  };
  return true;
}

function openExternalWebLink(event, href) {
  const safeUrl = safeWebUrl(href);
  if (!safeUrl) return;
  if (window.AceDirect?.openWebLink) {
    if (event?.isTrusted) window.AceDirect.openWebLink(safeUrl);
    return;
  }
  if (window.AceNative) {
    if (event?.isTrusted) {
      const link = document.createElement("a");
      link.href = safeUrl;
      link.target = "_self";
      link.rel = "noopener noreferrer";
      link.click();
    }
    return;
  }
  window.open(safeUrl, "_blank", "noopener,noreferrer");
}

function extractAuthHelpers(raw) {
  const plain = raw
    // Preserve OSC-8 hyperlink targets before stripping OSC control sequences.
    .replace(/\x1b\]8;[^;\x07\x1b]*;([^\x07\x1b]+)(?:\x07|\x1b\\)/g, " $1 ")
    .replace(/\x1b\[[0-9;?]*[ -/]*[@-~]/g, "")
    .replace(/\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g, "");
  const rawUrls = plain.match(/https?:\/\/[^\s"'<>)\]`\x00-\x1f\x7f\u2500-\u257f]+/g) || [];
  const urls = rawUrls
    .map((u) => safeWebUrl(u.replace(/[.,;:!?]+$/, "")))
    .filter(Boolean);
  const authUrl =
    [...urls]
      .reverse()
      .find((u) => /auth|login|oauth|device|signin|verify|activate/i.test(u)) ||
    urls.at(-1) ||
    null;
  const codeMatch = plain.match(/\b([A-Z0-9]{4}-[A-Z0-9]{4,5})\b/);
  return { url: authUrl, code: codeMatch?.[1] || null };
}

function updateAuthBanner(session, raw) {
  const banner = $("termAuthBanner");
  if (!banner) return;
  if (!session) {
    banner.hidden = true;
    delete banner.dataset.renderKey;
    banner.replaceChildren();
    return;
  }
  const { url, code } = extractAuthHelpers(raw || "");
  if (!url && !code && session.kind !== "reauth") {
    banner.hidden = true;
    delete banner.dataset.renderKey;
    banner.replaceChildren();
    return;
  }
  const renderKey = JSON.stringify([
    session.id,
    session.kind,
    session.status,
    session.exit_code ?? null,
    url || "",
    code || "",
    Boolean(window.AceNative),
  ]);
  if (!banner.hidden && banner.dataset.renderKey === renderKey) return;
  banner.dataset.renderKey = renderKey;
  banner.hidden = false;
  banner.replaceChildren();

  const lead = document.createElement("div");
  lead.className = "term-auth-lead";
  lead.innerHTML = icon("key");
  const msg = document.createElement("span");
  if (session.kind === "reauth" && session.status === "exited") {
    msg.textContent =
      session.exit_code === 0
        ? "Sign-in finished · providers rescanned"
        : `Sign-in exited (code ${session.exit_code ?? "?"})`;
  } else if (url || code) {
    msg.textContent = code ? `Device code: ${code}` : "Sign-in link detected";
  } else {
    msg.textContent = "Waiting for sign-in prompt…";
  }
  lead.append(msg);
  banner.append(lead);

  const actions = document.createElement("div");
  actions.className = "term-auth-actions";
  if (code) {
    const copyBtn = document.createElement("button");
    copyBtn.type = "button";
    copyBtn.className = "btn term-mini-btn";
    const idleLabel = icon("copy") + "<span>Copy " + code + "</span>";
    copyBtn.innerHTML = idleLabel;
    copyBtn.onclick = async () => {
      if (await copyTextToClipboard(code, { fallbackDialog: false })) {
        copyBtn.innerHTML = icon("check") + "<span>Copied</span>";
        setTimeout(() => (copyBtn.innerHTML = idleLabel), 1600);
      }
    };
    actions.append(copyBtn);
  }
  if (url) {
    const link = document.createElement("a");
    link.className = "btn primary term-mini-btn";
    if (configureExternalLink(link, url)) {
      link.innerHTML = icon("external") + "<span>Open sign-in</span>";
      actions.append(link);
    }
  }
  if (actions.childNodes.length) banner.append(actions);
}

function updateTopbar(session) {
  const titleEl = $("termTitle");
  const cwdEl = $("termCwd");
  const dotEl = $("termLiveDot");
  if (!session) return;
  $("termPasteBtn").hidden = session.status !== "running";
  if (titleEl) titleEl.textContent = session.title;
  if (cwdEl) {
    const statusText =
      session.status === "running"
        ? shortenPath(session.workspace_path)
        : `Exited${session.exit_code != null ? ` (${session.exit_code})` : ""} · ${shortenPath(session.workspace_path)}`;
    cwdEl.textContent = statusText;
    cwdEl.title = session.workspace_path;
  }
  if (dotEl) dotEl.classList.toggle("exited", session.status === "exited");
}

function triggerHaptic() {
  if (window.AceNative?.haptic) {
    window.AceNative.haptic("tap");
  } else if (typeof navigator.vibrate === "function") {
    try {
      navigator.vibrate(12);
    } catch {}
  }
}

function manualCopy(text) {
  const dialog = $("termCopyDialog");
  const field = $("termCopyText");
  if (!dialog || !field || dialog.open) return;
  field.value = text;
  dialog.showModal();
  field.focus();
  field.select();
}

async function copyTextToClipboard(text, { fallbackDialog = true } = {}) {
  if (!text) return false;
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      triggerHaptic();
      return true;
    }
  } catch {
    // Non-HTTPS LAN connections and some WebViews reject navigator.clipboard.
  }
  const prevActive = document.activeElement;
  const field = document.createElement("textarea");
  field.value = text;
  field.readOnly = true;
  field.setAttribute("aria-hidden", "true");
  field.style.cssText = "position:fixed;top:0;left:-9999px;opacity:0;pointer-events:none;";
  document.body.append(field);
  let ok = false;
  try {
    field.select();
    field.setSelectionRange(0, text.length);
    ok = Boolean(document.execCommand("copy"));
  } catch {
    ok = false;
  } finally {
    field.remove();
    if (prevActive && prevActive !== document.body && prevActive.isConnected && !handlesActive && !selectMode) {
      try {
        prevActive.focus({ preventScroll: true });
      } catch {}
    }
  }
  if (ok) {
    triggerHaptic();
    return true;
  }
  if (fallbackDialog) manualCopy(text);
  return false;
}

function stopAutoScroll() {
  if (autoScrollTimer) {
    clearInterval(autoScrollTimer);
    autoScrollTimer = null;
  }
  autoScrollTick = null;
}

function updateAutoScroll(inst, clientY, onScrolled) {
  const screen = inst?.host?.querySelector(".xterm-screen");
  if (!screen) {
    stopAutoScroll();
    return;
  }
  const rect = screen.getBoundingClientRect();
  let delta = 0;
  if (clientY < rect.top + EDGE_SCROLL_PX) {
    const dist = rect.top + EDGE_SCROLL_PX - clientY;
    delta = dist > EDGE_SCROLL_PX + 36 ? -3 : dist > EDGE_SCROLL_PX ? -2 : -1;
  } else if (clientY > rect.bottom - EDGE_SCROLL_PX) {
    const dist = clientY - (rect.bottom - EDGE_SCROLL_PX);
    delta = dist > EDGE_SCROLL_PX + 36 ? 3 : dist > EDGE_SCROLL_PX ? 2 : 1;
  }
  if (!delta) {
    stopAutoScroll();
    return;
  }
  autoScrollTick = () => {
    const buf = inst.term.buffer.active;
    if ((delta < 0 && buf.viewportY <= 0) || (delta > 0 && buf.viewportY >= buf.baseY)) return;
    inst.term.scrollLines(delta);
    onScrolled();
  };
  if (!autoScrollTimer) {
    autoScrollTimer = setInterval(() => autoScrollTick?.(), 55);
  }
}

function cancelTouchLongPress() {
  if (!activeTouchLongPress) return;
  clearTimeout(activeTouchLongPress.timer);
  if (activeTouchLongPress.active) {
    $("termStage")?.classList.remove("is-touch-dragging");
    stopAutoScroll();
  }
  activeTouchLongPress = null;
}

function cancelActiveSelectionGestures() {
  cancelTouchLongPress();
  if (activeSelectDrag) {
    activeSelectDrag = null;
    stopAutoScroll();
  }
  if (activeHandleDrag) {
    activeHandleDrag.el?.classList.remove("is-dragging");
    $("termStage")?.classList.remove("is-touch-dragging");
    activeHandleDrag = null;
    stopAutoScroll();
  }
}

function blurTerminalTextarea() {
  if (document.activeElement?.classList?.contains("xterm-helper-textarea")) {
    document.activeElement.blur();
  }
}

function comparePoints(a, b) {
  return a.y - b.y || a.x - b.x;
}

function selectRange(term, a, b) {
  if (!term || !a || !b) return;
  const cols = term.cols;
  const buf = term.buffer.active;
  const maxRow = Math.max(0, buf.length - 1);
  let start = { x: Math.max(0, Math.min(cols, a.x)), y: Math.max(0, Math.min(maxRow, a.y)) };
  let end = { x: Math.max(0, Math.min(cols, b.x)), y: Math.max(0, Math.min(maxRow, b.y)) };
  if (comparePoints(start, end) > 0) [start, end] = [end, start];
  if (start.x >= cols && start.y < end.y) {
    start = { x: 0, y: start.y + 1 };
  }
  // Keep wide characters (CJK/emoji) intact at selection boundaries.
  const startLine = buf.getLine(start.y);
  if (startLine && start.x > 0 && start.x < cols) {
    const cell = startLine.getCell(start.x);
    if (cell && cell.getWidth() === 0) start.x--;
  }
  const endLine = buf.getLine(end.y);
  if (endLine && end.x > 0 && end.x < cols) {
    const cell = endLine.getCell(end.x);
    if (cell && cell.getWidth() === 0) end.x++;
  }
  const length = cols * (end.y - start.y) + (end.x - start.x);
  if (length <= 0) {
    term.clearSelection();
    return;
  }
  term.select(start.x, start.y, length);
}

function pointToCell(inst, clientX, clientY, { roundCol = false, clampEdgeCol = false } = {}) {
  const screen = inst?.host?.querySelector(".xterm-screen");
  if (!screen) return null;
  const rect = screen.getBoundingClientRect();
  const cols = inst.term.cols;
  const rows = inst.term.rows;
  if (!rect.width || !rect.height || !cols || !rows) return null;
  const cellW = rect.width / cols;
  const cellH = rect.height / rows;
  const relX = clientX - rect.left;
  const relY = clientY - rect.top;
  const visRow = Math.max(0, Math.min(rows - 1, Math.floor(relY / cellH)));
  const buf = inst.term.buffer.active;
  const y = Math.max(0, Math.min(buf.length - 1, buf.viewportY + visRow));
  let x;
  if (clampEdgeCol && relY < 0) {
    x = 0;
  } else if (clampEdgeCol && relY > rect.height) {
    x = cols;
  } else if (roundCol) {
    x = Math.max(0, Math.min(cols, Math.round(relX / cellW)));
  } else {
    x = Math.max(0, Math.min(cols - 1, Math.floor(relX / cellW)));
  }
  return { x, y };
}

function wrappedLineRange(buf, row) {
  let first = Math.max(0, Math.min(buf.length - 1, row));
  let last = first;
  while (first > 0 && buf.getLine(first)?.isWrapped) first--;
  while (last + 1 < buf.length && buf.getLine(last + 1)?.isWrapped) last++;
  return { first, last };
}

function selectWrappedLineAt(term, row) {
  const { first, last } = wrappedLineRange(term.buffer.active, row);
  term.selectLines(first, last);
}

function expandSelectionToWrappedLines(term) {
  const pos = term.getSelectionPosition();
  if (!pos) return false;
  const buf = term.buffer.active;
  const endRow = pos.end.x === 0 && pos.end.y > pos.start.y ? pos.end.y - 1 : pos.end.y;
  const first = wrappedLineRange(buf, pos.start.y).first;
  const last = wrappedLineRange(buf, endRow).last;
  term.selectLines(first, last);
  return true;
}

function selectWordAt(term, col, row) {
  const buf = term.buffer.active;
  const { first, last } = wrappedLineRange(buf, row);
  const cells = [];
  let text = "";
  const charToCell = [];
  let targetIdx = -1;
  const workCell = buf.getNullCell();
  for (let r = first; r <= last; r++) {
    const line = buf.getLine(r);
    if (!line) continue;
    for (let c = 0; c < term.cols; c++) {
      const cell = line.getCell(c, workCell);
      if (!cell) continue;
      const w = cell.getWidth();
      if (w === 0) continue;
      const ch = cell.getChars() || " ";
      const cellIdx = cells.length;
      cells.push({ row: r, col: c, endCol: Math.min(term.cols, c + w), ch });
      if (r === row && col >= c && col < c + w) targetIdx = text.length;
      for (let k = 0; k < ch.length; k++) charToCell.push(cellIdx);
      text += ch;
    }
  }
  if (!cells.length) return false;
  if (targetIdx < 0) targetIdx = Math.min(text.length - 1, Math.max(0, col));

  const selectSpan = (charStart, charEnd) => {
    const firstCell = cells[charToCell[charStart]];
    const lastCell = cells[charToCell[charEnd - 1]];
    if (!firstCell || !lastCell) return false;
    selectRange(term, { x: firstCell.col, y: firstCell.row }, { x: lastCell.endCol, y: lastCell.row });
    return true;
  };

  // 1. If the tap landed on a URL, select the full URL just like desktop double-click.
  INLINE_URL_RE.lastIndex = 0;
  let match;
  while ((match = INLINE_URL_RE.exec(text))) {
    const start = match.index;
    const end = start + match[0].length;
    if (targetIdx >= start && targetIdx < end) {
      return selectSpan(start, end);
    }
  }

  const isBlank = (i) => i < 0 || i >= text.length || /\s/.test(text[i]);
  const isSep = (i) => i < 0 || i >= text.length || WORD_SEP_SET.has(text[i]);
  const expandWord = (idx) => {
    let s = idx;
    let e = idx + 1;
    while (s > 0 && !isSep(s - 1)) s--;
    while (e < text.length && !isSep(e)) e++;
    return [s, e];
  };

  // 2. Direct hit on a word character.
  if (!isSep(targetIdx)) {
    const [s, e] = expandWord(targetIdx);
    return selectSpan(s, e);
  }

  // 3. Slightly off a word on mobile (within 2 cells) or on a border/separator adjacent to a word.
  for (const offset of [-1, 1, -2, 2]) {
    const probe = targetIdx + offset;
    if (probe >= 0 && probe < text.length && !isSep(probe) && cells[charToCell[probe]]?.row === row) {
      const [s, e] = expandWord(probe);
      return selectSpan(s, e);
    }
  }

  // 4. Long-pressed trailing blank space on a non-empty line -> select the trimmed line content.
  let trimStart = 0;
  while (trimStart < text.length && isBlank(trimStart)) trimStart++;
  let trimEnd = text.length;
  while (trimEnd > trimStart && isBlank(trimEnd - 1)) trimEnd--;
  if (trimEnd > trimStart) {
    return selectSpan(trimStart, trimEnd);
  }

  // 5. Completely blank line -> place a 1-cell selection so handles appear and can be dragged to nearby text.
  const c = Math.max(0, Math.min(term.cols - 1, col));
  selectRange(term, { x: c, y: row }, { x: c + 1, y: row });
  return true;
}

function formatSelectionMeta(text) {
  if (!text) return selectMode ? "Drag to select" : "";
  const lines = text.split(/\r?\n/).length;
  if (lines > 1) return `${lines} lines · ${text.length} chars`;
  return text.length === 1 ? "1 char" : `${text.length} chars`;
}

function clearCopyToast() {
  clearTimeout(copyToastTimer);
  copyToastTimer = null;
  copyToastState = false;
}

function showCopyToast(id) {
  clearTimeout(copyToastTimer);
  copyToastState = true;
  syncSelectionUI(id);
  copyToastTimer = setTimeout(() => {
    copyToastTimer = null;
    copyToastState = false;
    syncSelectionUI(activeId);
  }, 1300);
}

async function copyTerminalSelection(id, { clear = false, exitMode = false } = {}) {
  const inst = instances.get(id);
  const text = inst?.term?.getSelection() || "";
  if (!text) return false;
  const ok = await copyTextToClipboard(text, { fallbackDialog: true });
  if (!ok) return false;
  if (exitMode) {
    setSelectMode(false, { clearSelection: false });
  }
  if (clear) {
    handlesActive = false;
    inst.term.clearSelection();
  }
  showCopyToast(id);
  return true;
}

function setSelectMode(on, { clearSelection = false } = {}) {
  const next = Boolean(on && terminalMode && activeId);
  selectMode = next;
  const btn = $("termSelectBtn");
  if (btn) btn.setAttribute("aria-pressed", String(selectMode));
  const stage = $("termStage");
  if (stage) stage.classList.toggle("is-selecting", selectMode);
  if (selectMode) {
    setCtrlArmed(false);
    blurTerminalTextarea();
    handlesActive = true;
  } else {
    cancelActiveSelectionGestures();
    if (clearSelection) {
      handlesActive = false;
      instances.get(activeId)?.term.clearSelection();
    }
  }
  syncSelectionUI(activeId);
}

function clearSelectionAndExitMode() {
  cancelActiveSelectionGestures();
  clearCopyToast();
  handlesActive = false;
  selectMode = false;
  $("termSelectBtn")?.setAttribute("aria-pressed", "false");
  $("termStage")?.classList.remove("is-selecting", "is-touch-dragging");
  instances.get(activeId)?.term.clearSelection();
  syncSelectionUI(activeId);
}

function syncSelectionUI(id = activeId) {
  const bar = $("termSelectBar");
  const overlay = $("termSelOverlay");
  const startHandle = $("termSelStart");
  const endHandle = $("termSelEnd");
  if (!bar || !overlay || !startHandle || !endHandle) return;

  const inst = terminalMode && id && id === activeId ? instances.get(id) : null;
  const term = inst?.term;
  const hasSel = Boolean(term?.hasSelection());
  const text = hasSel ? term.getSelection() : "";
  const hasText = text.length > 0;

  // Fast exit when idle so high-throughput terminal rendering pays zero layout cost.
  if (!hasSel && !selectMode && !copyToastState) {
    if (selectionUiVisible) {
      handlesActive = false;
      bar.hidden = true;
      bar.classList.remove("is-top", "is-toast", "is-copied");
      overlay.hidden = true;
      startHandle.hidden = true;
      endHandle.hidden = true;
      selectionUiVisible = false;
    }
    return;
  }

  if (!hasSel && !selectMode && handlesActive) {
    handlesActive = false;
  }

  const toastOnly = copyToastState && !hasSel && !selectMode;
  const showBar = Boolean(inst && (selectMode || hasText || handlesActive || copyToastState));
  selectionUiVisible = showBar;
  bar.hidden = !showBar;
  bar.classList.toggle("is-toast", toastOnly);
  bar.classList.toggle("is-copied", copyToastState);

  const meta = $("termSelectMeta");
  const copyBtn = $("termSelectCopyBtn");
  const lineBtn = $("termSelectLineBtn");
  const allBtn = $("termSelectAllBtn");
  const doneBtn = $("termSelectDoneBtn");

  if (meta) {
    const nextMeta = copyToastState ? "Copied to clipboard" : formatSelectionMeta(text);
    if (meta.textContent !== nextMeta) meta.textContent = nextMeta;
  }
  if (copyBtn) {
    copyBtn.hidden = toastOnly || !hasText;
    copyBtn.classList.toggle("copied", copyToastState);
    const copiedState = String(copyToastState);
    if (copyBtn.dataset.copied !== copiedState) {
      copyBtn.dataset.copied = copiedState;
      copyBtn.innerHTML = copyToastState
        ? icon("check") + "<span>Copied</span>"
        : icon("copy") + "<span>Copy</span>";
    }
  }
  if (lineBtn) lineBtn.hidden = toastOnly || !hasSel;
  if (allBtn) allBtn.hidden = toastOnly;
  if (doneBtn) doneBtn.hidden = toastOnly;

  const pos = hasSel ? term.getSelectionPosition() : null;
  const stage = $("termStage");
  const screen = inst?.host?.querySelector(".xterm-screen");
  let flipTop = false;

  if (pos && stage && screen && term.cols > 0 && term.rows > 0) {
    const stageRect = stage.getBoundingClientRect();
    const screenRect = screen.getBoundingClientRect();
    const cellW = screenRect.width / term.cols;
    const cellH = screenRect.height / term.rows;
    const ox = screenRect.left - stageRect.left;
    const oy = screenRect.top - stageRect.top;
    const viewportY = term.buffer.active.viewportY;
    const endPos =
      pos.end.x === 0 && pos.end.y > pos.start.y
        ? { x: term.cols, y: pos.end.y - 1 }
        : pos.end;
    const visStartRow = pos.start.y - viewportY;
    const visEndRow = endPos.y - viewportY;

    // Move the floating bar to the top when the selection sits near the bottom edge.
    const bottomEdgeY = oy + (Math.min(term.rows, visEndRow + 1)) * cellH;
    const topEdgeY = oy + Math.max(0, visStartRow) * cellH;
    if (bottomEdgeY > stageRect.height - 76 && topEdgeY > 56) {
      flipTop = true;
    }

    const showHandles = Boolean(handlesActive || selectMode);
    overlay.hidden = !showHandles;
    if (showHandles) {
      const startVisible = visStartRow >= 0 && visStartRow < term.rows;
      startHandle.hidden = !startVisible;
      if (startVisible) {
        const sx = Math.max(4, Math.min(stageRect.width - 4, ox + pos.start.x * cellW));
        const sy = Math.max(4, Math.min(stageRect.height - 4, oy + (visStartRow + 1) * cellH));
        startHandle.classList.toggle("is-edge-left", sx < 18);
        startHandle.style.left = sx + "px";
        startHandle.style.top = sy + "px";
      }
      const endVisible = visEndRow >= 0 && visEndRow < term.rows;
      endHandle.hidden = !endVisible;
      if (endVisible) {
        const ex = Math.max(4, Math.min(stageRect.width - 4, ox + endPos.x * cellW));
        const ey = Math.max(4, Math.min(stageRect.height - 4, oy + (visEndRow + 1) * cellH));
        endHandle.classList.toggle("is-edge-right", ex > stageRect.width - 18);
        endHandle.style.left = ex + "px";
        endHandle.style.top = ey + "px";
      }
    } else {
      startHandle.hidden = true;
      endHandle.hidden = true;
    }
  } else {
    overlay.hidden = true;
    startHandle.hidden = true;
    endHandle.hidden = true;
  }

  bar.classList.toggle("is-top", flipTop);
}

function attachSelectionGestures(id, term, host) {
  let mouseDownPos = null;
  const onDocMouseMove = (e) => {
    if (!mouseDownPos) return;
    if (Math.hypot(e.clientX - mouseDownPos.x, e.clientY - mouseDownPos.y) >= 4) {
      const inst = instances.get(id);
      if (inst) {
        inst.mouseDragged = true;
        inst.suppressNextLink = true;
      }
    }
  };
  const onDocMouseUp = () => {
    if (!mouseDownPos) return;
    mouseDownPos = null;
    const inst = instances.get(id);
    if (inst?.suppressNextLink) {
      setTimeout(() => {
        inst.mouseDragged = false;
        inst.suppressNextLink = false;
      }, 0);
    }
  };

  host.addEventListener(
    "mousedown",
    (e) => {
      if (e.button !== 0 || selectMode || Date.now() < suppressStageClickUntil) return;
      const inst = instances.get(id);
      if (!inst) return;
      mouseDownPos = { x: e.clientX, y: e.clientY };
      inst.mouseDragged = false;
      inst.suppressNextLink = false;
      if (handlesActive) handlesActive = false;
    },
    true,
  );
  window.addEventListener("mousemove", onDocMouseMove, true);
  window.addEventListener("mouseup", onDocMouseUp, true);

  // Touch long-press selection (without blocking native touch scroll + momentum).
  host.addEventListener(
    "touchstart",
    (e) => {
      if (selectMode) return;
      if (e.touches.length !== 1) {
        cancelTouchLongPress();
        return;
      }
      if (e.target.closest(".scrollbar, #termSelectBar, .term-sel-handle")) return;
      cancelTouchLongPress();
      const t = e.touches[0];
      const lp = {
        id,
        touchId: t.identifier,
        startX: t.clientX,
        startY: t.clientY,
        lastX: t.clientX,
        lastY: t.clientY,
        active: false,
        wordStart: null,
        wordEnd: null,
        timer: setTimeout(() => {
          if (activeTouchLongPress !== lp || !terminalMode || activeId !== id) return;
          const inst = instances.get(id);
          if (!inst) return;
          lp.active = true;
          blurTerminalTextarea();
          $("termStage")?.classList.add("is-touch-dragging");
          triggerHaptic();
          const pt = pointToCell(inst, lp.lastX, lp.lastY, { roundCol: false });
          if (pt && selectWordAt(inst.term, pt.x, pt.y)) {
            const pos = inst.term.getSelectionPosition();
            if (pos) {
              lp.wordStart = pos.start;
              lp.wordEnd =
                pos.end.x === 0 && pos.end.y > pos.start.y
                  ? { x: inst.term.cols, y: pos.end.y - 1 }
                  : pos.end;
            }
            handlesActive = true;
            suppressStageClickUntil = Date.now() + 700;
            syncSelectionUI(id);
          }
        }, LONG_PRESS_MS),
      };
      activeTouchLongPress = lp;
    },
    { passive: true },
  );

  host.addEventListener(
    "touchmove",
    (e) => {
      const lp = activeTouchLongPress;
      if (!lp || lp.id !== id) return;
      const touch = Array.from(e.touches).find((t) => t.identifier === lp.touchId);
      if (!touch) return;
      if (!lp.active) {
        if (Math.hypot(touch.clientX - lp.startX, touch.clientY - lp.startY) > LONG_PRESS_SLOP_PX) {
          cancelTouchLongPress();
        } else {
          lp.lastX = touch.clientX;
          lp.lastY = touch.clientY;
        }
        return;
      }
      if (e.cancelable) e.preventDefault();
      e.stopPropagation();
      lp.lastX = touch.clientX;
      lp.lastY = touch.clientY;
      const inst = instances.get(id);
      if (!inst || !lp.wordStart || !lp.wordEnd) return;
      const applyDrag = () => {
        const cur = pointToCell(inst, lp.lastX, lp.lastY, { roundCol: true, clampEdgeCol: true });
        if (!cur) return;
        const anchor = comparePoints(cur, lp.wordStart) < 0 ? lp.wordEnd : lp.wordStart;
        selectRange(inst.term, anchor, cur);
        syncSelectionUI(id);
      };
      applyDrag();
      updateAutoScroll(inst, lp.lastY, applyDrag);
    },
    { passive: false },
  );

  const finishLongPress = (e) => {
    const lp = activeTouchLongPress;
    if (!lp || lp.id !== id) return;
    if (lp.active) {
      if (e.cancelable) e.preventDefault();
      suppressStageClickUntil = Date.now() + 650;
    } else if (
      e.type === "touchend" &&
      handlesActive &&
      Math.hypot(lp.lastX - lp.startX, lp.lastY - lp.startY) <= LONG_PRESS_SLOP_PX
    ) {
      // Short touch tap outside an active handle selection dismisses it cleanly
      // without summoning the mobile keyboard.
      const inst = instances.get(id);
      if (inst?.term.hasSelection()) {
        if (e.cancelable) e.preventDefault();
        handlesActive = false;
        inst.term.clearSelection();
        suppressStageClickUntil = Date.now() + 450;
      }
    }
    cancelTouchLongPress();
    syncSelectionUI(id);
  };
  host.addEventListener("touchend", finishLongPress, { passive: false });
  host.addEventListener("touchcancel", finishLongPress, { passive: true });
  host.addEventListener("scroll", () => {
    if (activeTouchLongPress?.id === id && !activeTouchLongPress.active) {
      cancelTouchLongPress();
    }
  });
  host.addEventListener("contextmenu", (e) => {
    if (selectMode || handlesActive || activeTouchLongPress?.active || Date.now() < suppressStageClickUntil) {
      e.preventDefault();
    }
  });

  return () => {
    window.removeEventListener("mousemove", onDocMouseMove, true);
    window.removeEventListener("mouseup", onDocMouseUp, true);
    if (activeTouchLongPress?.id === id) cancelTouchLongPress();
  };
}

function setCtrlArmed(on) {
  ctrlArmed = !!on;
  const btn = $("termCtrlKey");
  if (btn) {
    btn.classList.toggle("armed", ctrlArmed);
    btn.setAttribute("aria-pressed", String(ctrlArmed));
  }
}

async function queueInput(id, data) {
  if (!data || sessions.get(id)?.status !== "running") return;
  const pending = inputQueues.get(id);
  if (pending) {
    pending.buf += data;
    return;
  }
  const queue = { buf: data };
  inputQueues.set(id, queue);
  try {
    while (queue.buf && inputQueues.has(id) && sessions.get(id)?.status === "running") {
      // The PTY accepts 16 KiB per write. Leave room for UTF-8 and never
      // split a surrogate pair when a large paste spans requests.
      let end = Math.min(queue.buf.length, 4096);
      if (end < queue.buf.length && /[\uD800-\uDBFF]/.test(queue.buf[end - 1])) end--;
      const chunk = queue.buf.slice(0, end);
      queue.buf = queue.buf.slice(end);
      await termApi("terminals/" + id + "/input", { data: chunk }, "POST");
    }
  } catch (e) {
    if (activeId === id) $("termError").textContent = e.message;
  } finally {
    inputQueues.delete(id);
  }
}

function manualPaste() {
  const dialog = $("termPasteDialog");
  const field = $("termPasteText");
  if (dialog.open) return "";
  dialog.returnValue = "";
  dialog.showModal();
  return new Promise((resolve) => {
    dialog.addEventListener(
      "close",
      () => {
        resolve(dialog.returnValue === "paste" ? field.value : "");
        field.value = "";
      },
      { once: true },
    );
  });
}

async function pasteIntoTerminal(id) {
  const term = instances.get(id)?.term;
  const current = () => terminalMode && id === activeId && sessions.get(id)?.status === "running";
  if (!current()) return;
  if (!term) {
    $("termError").textContent = "Terminal is still opening. Try Paste again.";
    return;
  }
  $("termError").textContent = "";
  let text;
  try {
    text = await navigator.clipboard?.readText();
  } catch {
    // Some WebViews and private HTTP connections block clipboard reads.
  }
  if (!current()) return;
  if (!text) text = await manualPaste();
  if (!current()) return;
  if (text) {
    setCtrlArmed(false);
    term.paste(text);
  }
  term.focus();
}

function handleTermData(id, data) {
  if (!data) return;
  if (ctrlArmed && data.length === 1) {
    const code = data.toUpperCase().charCodeAt(0);
    setCtrlArmed(false);
    if (code >= 64 && code <= 95) {
      queueInput(id, String.fromCharCode(code - 64));
      return;
    }
  }
  queueInput(id, data);
}

function setTerminalFocus(id) {
  if (direct) setPeerFocus({ terminalId: id || null });
  if (internet) setDirectFocus({ terminalId: id || null });
}

function setTerminalMode(on) {
  if (on && !terminalMode) onEnterTerminal?.();
  terminalMode = !!on;
  const conv = $("conversation");
  const pane = $("workspaceTerminal");
  if (conv) conv.dataset.mode = terminalMode ? "terminal" : "chat";
  if (pane) {
    pane.hidden = !terminalMode;
    pane.inert = !terminalMode;
  }
  if (terminalMode) {
    $("taskDialog").close();
    closeComposerSheet({ restoreFocus: false });
    closePanel({ restoreFocus: false });
    setTerminalFocus(activeId);
  } else {
    setCtrlArmed(false);
    setSelectMode(false, { clearSelection: false });
    clearCopyToast();
    setTerminalFocus(null);
  }
  updateRunningIndicators();
  renderSidebarTerminals();
  syncSelectionUI(activeId);
}

export function exitTerminalMode() {
  if (!terminalMode) return;
  setTerminalMode(false);
}

export function isTerminalMode() {
  return terminalMode;
}

async function syncResize(id) {
  const inst = instances.get(id);
  const s = sessions.get(id);
  if (!inst || !s) return;
  try {
    inst.fit.fit();
  } catch {
    return;
  }
  inst.syncScroll();
  const cols = inst.term.cols;
  const rows = inst.term.rows;
  if (s.status !== "running" || !cols || !rows || (inst.cols === cols && inst.rows === rows)) return;
  inst.cols = cols;
  inst.rows = rows;
  try {
    await termApi("terminals/" + id + "/resize", { cols, rows }, "POST");
  } catch {}
}

function scheduleFit() {
  clearTimeout(resizeTimer);
  resizeTimer = setTimeout(() => {
    if (terminalMode && activeId) syncResize(activeId);
  }, 60);
}

// xterm renders only the visible rows. Give the browser a real scroll range
// behind that fixed grid so trackpads and touch use native momentum and braking.
function attachScrollback(term, host) {
  const screen = host.querySelector(".xterm-screen");
  const button = $("termBottomBtn");
  let cellHeight = 0;
  let scrollRange = 0;
  let row = 0;

  function sync() {
    if (!cellHeight || host.hidden || !terminalMode) return;
    const { baseY, viewportY } = term.buffer.active;
    const range = Math.round(baseY * cellHeight);
    if (range !== scrollRange) {
      scrollRange = range;
      host.style.setProperty("--scrollback", range + "px");
      host.classList.toggle("is-scrollable", range > 0);
    }
    // Don't snap a native gesture to row boundaries. Only move the browser
    // when xterm scrolled independently (output, keyboard, scrollbar or resize).
    if (row !== viewportY) {
      row = viewportY;
      host.scrollTop = row * cellHeight;
    }
    const atBottom = viewportY >= baseY;
    if (button.hidden !== atBottom) button.hidden = atBottom;
    if (selectionUiVisible || selectMode) syncSelectionUI(activeId);
  }

  host.addEventListener("scroll", () => {
    if (!cellHeight || host.hidden || !terminalMode) return;
    const { baseY, viewportY } = term.buffer.active;
    const next = Math.max(0, Math.min(baseY, Math.round(host.scrollTop / cellHeight)));
    // A scroll event from sync() can arrive after the next scrollbar drag.
    if (next === row) return;
    row = next;
    if (row !== viewportY) term.scrollToLine(row);
  });
  host.addEventListener("wheel", (event) => {
    // Leave wheel reporting and alternate-screen navigation to the application.
    if (term.buffer.active.type === "normal" && term.modes.mouseTrackingMode === "none") {
      event.stopPropagation();
    }
  }, { capture: true, passive: true });
  // xterm handles the thumb with pointer capture. A second browser fling
  // on this narrow track can swallow the first tap after a fast drag.
  host.querySelector(".scrollbar.vertical")?.addEventListener("touchstart", (event) => {
    event.preventDefault();
  }, { passive: false });
  term.onRender(sync);
  // New output below the viewport can extend history without a repaint.
  term.onWriteParsed(sync);
  // Measure once per fit, outside the scroll and output paths.
  return () => {
    const height = screen.clientHeight / term.rows;
    if (height !== cellHeight) row = -1;
    cellHeight = height;
    sync();
  };
}

function disposeInstance(inst) {
  try {
    inst.cleanupSelection?.();
  } catch {}
  try {
    inst.term.dispose();
  } catch {}
  inst.host.remove();
}

function reconcileTerminalSnapshot(id) {
  termApi("terminals/" + id)
    .then((snap) => {
      const inst = instances.get(id);
      if (!snap || !inst || closedIds.has(id)) return;
      if (snap.session) {
        rememberSession(snap.session);
        updateRunningIndicators();
        renderSidebarTerminals();
      }
      if (snap.seq > inst.writtenSeq) {
        const buffer = snap.buffer || "";
        rawBuffers.set(id, buffer.slice(-MAX_RAW_BUF));
        seqById.set(id, Math.max(seqById.get(id) || 0, snap.seq));
        inst.term.reset();
        if (buffer) inst.term.write(buffer);
        inst.writtenSeq = snap.seq;
      }
      if (terminalMode && activeId === id) {
        updateTopbar(sessions.get(id));
        updateAuthBanner(sessions.get(id), rawBuffers.get(id) || "");
      }
    })
    .catch(() => {});
}

async function ensureMounted(id) {
  if (instances.has(id)) return instances.get(id);
  if (mounting.has(id)) return mounting.get(id);

  const p = (async () => {
    const { Terminal, FitAddon, WebLinksAddon } = await loadXterm();
    if (!sessions.has(id) || closedIds.has(id)) return null;

    const stage = $("termStage");
    const host = document.createElement("div");
    host.className = "term-mount";
    host.dataset.terminalId = id;
    host.hidden = id !== activeId;
    stage.append(host);

    const compact = matchMedia("(max-width: 639px)").matches;
    const canOpenLink = () => {
      const cur = instances.get(id);
      return !selectMode && !cur?.mouseDragged && !cur?.suppressNextLink && !term.hasSelection();
    };
    const term = new Terminal({
      cursorBlink: true,
      cursorStyle: "bar",
      fontFamily: '"JetBrains Mono", "SF Mono", Menlo, Consolas, ui-monospace, monospace',
      fontSize: compact ? 12.5 : 13.5,
      lineHeight: 1.12,
      letterSpacing: -1,
      scrollback: 5000,
      convertEol: false,
      wordSeparator: WORD_SEPARATORS,
      macOptionClickForcesSelection: true,
      theme: terminalTheme(),
      linkHandler: {
        activate: (event, uri) => {
          if (canOpenLink()) openExternalWebLink(event, uri);
        },
      },
    });
    const fit = new FitAddon();
    const links = new WebLinksAddon((event, uri) => {
      if (canOpenLink()) openExternalWebLink(event, uri);
    });
    term.loadAddon(fit);
    term.loadAddon(links);
    term.open(host);
    term.attachCustomKeyEventHandler((e) => {
      if (e.type !== "keydown") return true;
      const key = e.key.toLowerCase();
      if (e.key === "Escape" && selectMode) {
        e.preventDefault();
        clearSelectionAndExitMode();
        return false;
      }
      if (e.ctrlKey && e.shiftKey && !e.altKey && !e.metaKey && key === "c") {
        e.preventDefault();
        if (term.hasSelection()) copyTerminalSelection(id, { clear: false });
        return false;
      }
      if (e.ctrlKey && !e.shiftKey && !e.altKey && !e.metaKey && key === "c") {
        if (term.hasSelection()) {
          e.preventDefault();
          copyTerminalSelection(id, { clear: true });
          return false;
        }
        return true;
      }
      if (e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey && key === "c") {
        if (term.hasSelection()) {
          e.preventDefault();
          copyTerminalSelection(id, { clear: false });
          return false;
        }
        return true;
      }
      if (e.ctrlKey && e.shiftKey && !e.altKey && !e.metaKey && key === "v") {
        e.preventDefault();
        pasteIntoTerminal(id);
        return false;
      }
      if (e.ctrlKey && e.shiftKey && !e.altKey && !e.metaKey && key === "a") {
        e.preventDefault();
        term.selectAll();
        return false;
      }
      return true;
    });
    term.onData((data) => handleTermData(id, data));
    term.onSelectionChange(() => {
      if (id === activeId) {
        if (copyToastState && term.hasSelection()) clearCopyToast();
        syncSelectionUI(id);
      }
    });

    const preRaw = rawBuffers.get(id) || "";
    const preSeq = seqById.get(id) || 0;
    const inst = {
      term,
      fit,
      host,
      writtenSeq: preSeq,
      cols: 0,
      rows: 0,
      mouseDragged: false,
      suppressNextLink: false,
      syncScroll: attachScrollback(term, host),
      cleanupSelection: attachSelectionGestures(id, term, host),
    };
    instances.set(id, inst);
    if (preRaw) term.write(preRaw);

    // Reconcile snapshot in background for sessions that existed before page load
    reconcileTerminalSnapshot(id);

    return inst;
  })();

  mounting.set(id, p);
  try {
    return await p;
  } finally {
    mounting.delete(id);
  }
}

export async function openTerminalSession(id, { focus = true } = {}) {
  if (!sessions.has(id) || closedIds.has(id)) return;
  const alreadyMounted = instances.has(id);
  const switching = activeId !== id;
  if (switching) {
    setSelectMode(false, { clearSelection: false });
    handlesActive = false;
    clearCopyToast();
  }
  activeId = id;
  if ($("termError")) $("termError").textContent = "";
  closeDrawer();
  setTerminalMode(true);
  setTerminalFocus(id);

  const session = sessions.get(id);
  updateTopbar(session);
  updateAuthBanner(session, rawBuffers.get(id) || "");

  for (const [otherId, inst] of instances.entries()) {
    inst.host.hidden = otherId !== id;
  }

  const inst = await ensureMounted(id);
  if (!inst || activeId !== id) return;
  inst.host.hidden = false;
  if (alreadyMounted) reconcileTerminalSnapshot(id);
  updateTopbar(sessions.get(id));
  updateAuthBanner(sessions.get(id), rawBuffers.get(id) || "");

  requestAnimationFrame(() => {
    if (activeId !== id || !terminalMode) return;
    syncResize(id);
    syncSelectionUI(id);
    if (focus) inst.term.focus();
  });
}

function estimateInitialSize() {
  const stage = $("termStage") || $("conversation");
  const w = stage?.clientWidth || window.innerWidth - 280;
  const h = stage?.clientHeight || window.innerHeight - 160;
  const cols = Math.max(40, Math.min(220, Math.floor((w - 24) / 8.2)));
  const rows = Math.max(12, Math.min(80, Math.floor((h - 24) / 18)));
  return { cols, rows };
}

async function createWorkspaceTerminal(workspaceId, script) {
  const data = await termApi(script ? "terminals/run" : "terminals", {
    workspace_id: workspaceId,
    script,
    ...estimateInitialSize(),
  });
  if (closedIds.has(data.id)) return null;
  rememberSession(data);
  updateRunningIndicators();
  renderSidebarTerminals();
  if (workspaceId === (activeSpace()?.id ?? null)) {
    await openTerminalSession(data.id, { focus: !script });
  }
  return data;
}

export function runWorkspaceScript(workspaceId, script) {
  if (!workspaceId || workspaceId !== activeSpace()?.id) throw Error("Open the chat’s workspace first.");
  return createWorkspaceTerminal(workspaceId, script);
}

export async function spawnWorkspaceTerminal() {
  if ($("termError")) $("termError").textContent = "";
  try {
    return await createWorkspaceTerminal(activeSpace()?.id ?? null);
  } catch (e) {
    if ($("termError")) $("termError").textContent = e.message;
    return null;
  }
}

export async function openOrToggleWorkspaceTerminal() {
  if (terminalMode) {
    exitTerminalMode();
    return;
  }
  const wsList = sessionsForWorkspace();
  const running = wsList.find((s) => s.status === "running");
  if (running) {
    await openTerminalSession(running.id, { focus: true });
    return;
  }
  await spawnWorkspaceTerminal();
}

export async function startProviderReauth(provider, launcher = null, trigger = null) {
  const space = activeSpace();
  const { cols, rows } = estimateInitialSize();
  if (trigger) trigger.disabled = true;
  if ($("termError")) $("termError").textContent = "";
  try {
    const data = await termApi(
      "providers/reauth",
      {
        provider,
        launcher,
        workspace_id: space?.id ?? null,
        cols,
        rows,
      },
      "POST",
    );
    if (closedIds.has(data.id)) return null;
    rememberSession(data);
    if (!rawBuffers.has(data.id)) rawBuffers.set(data.id, "");
    if (!seqById.has(data.id)) seqById.set(data.id, 0);
    closePanel({ restoreFocus: false });
    updateRunningIndicators();
    renderSidebarTerminals();
    await openTerminalSession(data.id, { focus: true });
    return data;
  } catch (e) {
    if ($("providerIssue")) $("providerIssue").textContent = e.message;
    return null;
  } finally {
    if (trigger) trigger.disabled = false;
  }
}

function removeLocalTerminal(id) {
  if (!id) return;
  closedIds.add(id);
  const wasActive = id === activeId;
  const inst = instances.get(id);
  if (inst) {
    disposeInstance(inst);
    instances.delete(id);
  }
  sessions.delete(id);
  sessionGen.delete(id);
  rawBuffers.delete(id);
  seqById.delete(id);
  inputQueues.delete(id);

  if (wasActive) {
    if (terminalMode) {
      const remaining = sessionsForWorkspace();
      if (remaining.length) {
        openTerminalSession(remaining[0].id, { focus: true });
      } else {
        activeId = null;
        exitTerminalMode();
      }
    } else {
      activeId = null;
    }
  }
  updateRunningIndicators();
  renderSidebarTerminals();
}

function clearPendingClose(id) {
  pendingCloses.delete(id);
  const timer = pendingCloseTimers.get(id);
  if (timer) {
    clearTimeout(timer);
    pendingCloseTimers.delete(id);
  }
}

async function syncCloseToServer(id, attempt = 0) {
  if (!id || !pendingCloses.has(id) || flushingCloses.has(id)) return;
  const existingTimer = pendingCloseTimers.get(id);
  if (existingTimer) {
    clearTimeout(existingTimer);
    pendingCloseTimers.delete(id);
  }
  flushingCloses.add(id);
  let retry = false;
  try {
    await termApi("terminals/" + id + "/close", { remove: true }, "POST");
    clearPendingClose(id);
  } catch (e) {
    if (e?.status === 404 || (e?.status >= 400 && e?.status < 500 && e?.status !== 408 && e?.status !== 429)) {
      clearPendingClose(id);
    } else if (pendingCloses.has(id) && attempt < 4) {
      retry = true;
    }
  } finally {
    flushingCloses.delete(id);
    if (retry && pendingCloses.has(id) && !pendingCloseTimers.has(id)) {
      const delay = Math.min(10000, 1000 * 2 ** attempt);
      pendingCloseTimers.set(
        id,
        setTimeout(() => {
          pendingCloseTimers.delete(id);
          syncCloseToServer(id, attempt + 1);
        }, delay),
      );
    }
  }
}

export async function closeTerminal(id) {
  if (!id || closedIds.has(id)) return;
  pendingCloses.add(id);
  removeLocalTerminal(id);
  await syncCloseToServer(id);
}

export async function refreshTerminals() {
  const gen = ++refreshGen;
  try {
    const rawList = await termApi("terminals");
    if (gen !== refreshGen) return;
    const serverIds = new Set(rawList.map((s) => s.id));
    for (const id of Array.from(pendingCloses)) {
      if (serverIds.has(id)) {
        syncCloseToServer(id, 0);
      } else {
        clearPendingClose(id);
      }
    }
    const list = rawList.filter((s) => !closedIds.has(s.id));
    const nextIds = new Set(list.map((s) => s.id));
    for (const id of Array.from(sessions.keys())) {
      if (!nextIds.has(id) && (sessionGen.get(id) ?? 0) < gen) {
        const inst = instances.get(id);
        if (inst) {
          disposeInstance(inst);
          instances.delete(id);
        }
        sessions.delete(id);
        sessionGen.delete(id);
        rawBuffers.delete(id);
        seqById.delete(id);
        inputQueues.delete(id);
        if (activeId === id) activeId = null;
      }
    }
    for (const s of list) rememberSession(s);
    updateRunningIndicators();
    renderSidebarTerminals();
    if (terminalMode && activeId) {
      if (sessions.has(activeId)) {
        updateTopbar(sessions.get(activeId));
        updateAuthBanner(sessions.get(activeId), rawBuffers.get(activeId) || "");
      } else {
        activeId = null;
        exitTerminalMode();
      }
    } else if (terminalMode && !activeId) {
      exitTerminalMode();
    }
  } catch {}
}

export function terminalEvent(evt) {
  if (evt.type === "terminal_removed") {
    clearPendingClose(evt.id);
    if (!closedIds.has(evt.id) || sessions.has(evt.id) || instances.has(evt.id) || activeId === evt.id) {
      removeLocalTerminal(evt.id);
    }
    return;
  }
  if (closedIds.has(evt.id)) return;
  if (evt.type === "terminal_updated") {
    rememberSession(evt);
    updateRunningIndicators();
    renderSidebarTerminals();
    if (terminalMode && evt.id === activeId) {
      updateTopbar(sessions.get(evt.id));
      updateAuthBanner(sessions.get(evt.id), rawBuffers.get(evt.id) || "");
    }
    return;
  }
  if (evt.type === "terminal_output") {
    const prevSeq = seqById.get(evt.id) || 0;
    if (evt.seq <= prevSeq) return;
    seqById.set(evt.id, evt.seq);
    appendRaw(evt.id, evt.data);

    const inst = instances.get(evt.id);
    if (inst && evt.seq > inst.writtenSeq) {
      inst.term.write(evt.data);
      inst.writtenSeq = evt.seq;
    }

    if (terminalMode && evt.id === activeId) {
      updateAuthBanner(sessions.get(evt.id), rawBuffers.get(evt.id) || "");
    }
    return;
  }
  if (evt.type === "terminal_closed") {
    const existing = sessions.get(evt.id);
    if (existing) {
      existing.status = "exited";
      existing.exit_code = evt.exit_code ?? null;
      sessions.set(evt.id, existing);
    }
    updateRunningIndicators();
    renderSidebarTerminals();
    if (terminalMode && evt.id === activeId) {
      updateTopbar(sessions.get(evt.id));
      updateAuthBanner(sessions.get(evt.id), rawBuffers.get(evt.id) || "");
    }
  }
}

const KEY_SEQUENCES = {
  esc: "\x1b",
  tab: "\t",
  up: "\x1b[A",
  down: "\x1b[B",
  left: "\x1b[D",
  right: "\x1b[C",
  ctrlc: "\x03",
};

export function initTerminalUI({ onEnter } = {}) {
  onEnterTerminal = onEnter;
  $("terminalButton")?.addEventListener("click", () => openOrToggleWorkspaceTerminal());
  $("termNewBtn")?.addEventListener("click", () => spawnWorkspaceTerminal());
  $("termBackBtn")?.addEventListener("click", () => exitTerminalMode());
  $("termCloseBtn")?.addEventListener("click", () => {
    if (activeId) closeTerminal(activeId);
  });

  $("termBottomBtn").addEventListener("pointerdown", (e) => e.preventDefault());
  $("termBottomBtn").addEventListener("click", () => instances.get(activeId)?.term.scrollToBottom());
  $("termSelectBtn")?.addEventListener("pointerdown", (e) => e.preventDefault());
  $("termSelectBtn")?.addEventListener("click", () => {
    if (!activeId) return;
    setSelectMode(!selectMode, { clearSelection: selectMode });
  });

  // Selection floating bar actions (pointerdown preventDefault preserves selection & focus).
  $("termSelectBar")?.addEventListener("pointerdown", (e) => {
    e.preventDefault();
    e.stopPropagation();
  });
  $("termSelectCopyBtn")?.addEventListener("click", async () => {
    if (!activeId) return;
    await copyTerminalSelection(activeId, { clear: true, exitMode: true });
  });
  $("termSelectLineBtn")?.addEventListener("click", () => {
    const inst = instances.get(activeId);
    if (!inst) return;
    if (expandSelectionToWrappedLines(inst.term)) syncSelectionUI(activeId);
  });
  $("termSelectAllBtn")?.addEventListener("click", () => {
    const inst = instances.get(activeId);
    if (!inst) return;
    inst.term.selectAll();
    syncSelectionUI(activeId);
  });
  $("termSelectDoneBtn")?.addEventListener("click", () => clearSelectionAndExitMode());

  // Draggable teardrop handles for fine touch & Select-mode boundary adjustment.
  [$("termSelStart"), $("termSelEnd")].filter(Boolean).forEach((btn) => {
    for (const ev of ["touchstart", "touchmove", "touchend"]) {
      btn.addEventListener(
        ev,
        (e) => {
          if (e.cancelable) e.preventDefault();
          e.stopPropagation();
        },
        { passive: false },
      );
    }
    btn.addEventListener("pointerdown", (e) => {
      if (e.button !== 0 && e.pointerType === "mouse") return;
      const inst = instances.get(activeId);
      const pos = inst?.term.getSelectionPosition();
      const screen = inst?.host.querySelector(".xterm-screen");
      if (!inst || !pos || !screen) return;
      e.preventDefault();
      e.stopPropagation();
      blurTerminalTextarea();

      const cols = inst.term.cols;
      const rows = inst.term.rows;
      const rect = screen.getBoundingClientRect();
      const cellW = rect.width / cols;
      const cellH = rect.height / rows;
      const endPos =
        pos.end.x === 0 && pos.end.y > pos.start.y
          ? { x: cols, y: pos.end.y - 1 }
          : pos.end;
      const which = btn.dataset.selHandle;
      const grabbed = which === "start" ? pos.start : endPos;
      const fixedAnchor = which === "start" ? endPos : pos.start;
      const visRow = grabbed.y - inst.term.buffer.active.viewportY;
      const anchorPxX = rect.left + grabbed.x * cellW;
      const anchorPxY = rect.top + (visRow + 0.5) * cellH;

      activeHandleDrag = {
        id: activeId,
        el: btn,
        pointerId: e.pointerId,
        fixedAnchor,
        grabDx: e.clientX - anchorPxX,
        grabDy: e.clientY - anchorPxY,
        lastX: e.clientX,
        lastY: e.clientY,
      };
      btn.classList.add("is-dragging");
      $("termStage")?.classList.add("is-touch-dragging");
      try {
        btn.setPointerCapture(e.pointerId);
      } catch {}
    });

    btn.addEventListener("pointermove", (e) => {
      const drag = activeHandleDrag;
      if (!drag || drag.el !== btn || drag.pointerId !== e.pointerId) return;
      e.preventDefault();
      e.stopPropagation();
      drag.lastX = e.clientX;
      drag.lastY = e.clientY;
      const inst = instances.get(drag.id);
      if (!inst) return;
      const apply = () => {
        const tx = drag.lastX - drag.grabDx;
        const ty = drag.lastY - drag.grabDy;
        const pt = pointToCell(inst, tx, ty, { roundCol: true, clampEdgeCol: true });
        if (!pt) return;
        if (pt.x === drag.fixedAnchor.x && pt.y === drag.fixedAnchor.y) {
          pt.x = pt.x < inst.term.cols ? pt.x + 1 : Math.max(0, pt.x - 1);
        }
        selectRange(inst.term, drag.fixedAnchor, pt);
        syncSelectionUI(drag.id);
      };
      apply();
      updateAutoScroll(inst, drag.lastY - drag.grabDy, apply);
    });

    const endHandleDrag = (e) => {
      const drag = activeHandleDrag;
      if (!drag || drag.el !== btn || drag.pointerId !== e.pointerId) return;
      e.preventDefault();
      e.stopPropagation();
      btn.classList.remove("is-dragging");
      $("termStage")?.classList.remove("is-touch-dragging");
      stopAutoScroll();
      activeHandleDrag = null;
      suppressStageClickUntil = Date.now() + 450;
      syncSelectionUI(activeId);
    };
    btn.addEventListener("pointerup", endHandleDrag);
    btn.addEventListener("pointercancel", endHandleDrag);
  });

  // Select-mode capture drag (works for touch & desktop, and bypasses TUI mouse reporting).
  const stage = $("termStage");
  const isStageChrome = (target) => Boolean(target?.closest?.(".scrollbar, #termSelectBar, .term-sel-handle"));

  for (const evtName of ["mousedown", "mousemove", "mouseup"]) {
    stage.addEventListener(
      evtName,
      (e) => {
        if (!selectMode || isStageChrome(e.target)) return;
        if (evtName === "mousedown" && e.button !== 0) return;
        e.preventDefault();
        e.stopPropagation();
      },
      true,
    );
  }
  for (const evtName of ["touchstart", "touchmove", "touchend"]) {
    stage.addEventListener(
      evtName,
      (e) => {
        if (!selectMode || isStageChrome(e.target)) return;
        if (e.cancelable) e.preventDefault();
        e.stopPropagation();
      },
      { capture: true, passive: false },
    );
  }

  stage.addEventListener(
    "pointerdown",
    (e) => {
      if (!selectMode || isStageChrome(e.target)) return;
      if (e.pointerType === "mouse" && e.button !== 0) return;
      if (!e.isPrimary) {
        if (activeSelectDrag) {
          activeSelectDrag = null;
          stopAutoScroll();
        }
        return;
      }
      const inst = instances.get(activeId);
      if (!inst) return;
      e.preventDefault();
      e.stopPropagation();
      if (e.pointerType !== "mouse") blurTerminalTextarea();

      const now = Date.now();
      const nearPrev =
        lastSelectTap &&
        now - lastSelectTap.time < 340 &&
        Math.hypot(e.clientX - lastSelectTap.x, e.clientY - lastSelectTap.y) < 26;
      const tapCount = nearPrev ? ((lastSelectTap.count % 3) + 1) : 1;
      lastSelectTap = { time: now, x: e.clientX, y: e.clientY, count: tapCount };

      const cellPt = pointToCell(inst, e.clientX, e.clientY, { roundCol: false });
      const boundaryPt = pointToCell(inst, e.clientX, e.clientY, { roundCol: true });
      if (!cellPt || !boundaryPt) return;
      handlesActive = true;

      if (tapCount === 2) {
        selectWordAt(inst.term, cellPt.x, cellPt.y);
        syncSelectionUI(activeId);
        return;
      }
      if (tapCount === 3) {
        selectWrappedLineAt(inst.term, cellPt.y);
        syncSelectionUI(activeId);
        return;
      }

      activeSelectDrag = {
        id: activeId,
        pointerId: e.pointerId,
        startX: e.clientX,
        startY: e.clientY,
        lastX: e.clientX,
        lastY: e.clientY,
        anchor: boundaryPt,
        moved: false,
      };
      try {
        stage.setPointerCapture(e.pointerId);
      } catch {}
    },
    true,
  );

  stage.addEventListener(
    "pointermove",
    (e) => {
      const drag = activeSelectDrag;
      if (!drag || drag.pointerId !== e.pointerId) return;
      e.preventDefault();
      e.stopPropagation();
      drag.lastX = e.clientX;
      drag.lastY = e.clientY;
      if (!drag.moved && Math.hypot(e.clientX - drag.startX, e.clientY - drag.startY) >= 4) {
        drag.moved = true;
      }
      if (!drag.moved) return;
      const inst = instances.get(drag.id);
      if (!inst) return;
      const apply = () => {
        const cur = pointToCell(inst, drag.lastX, drag.lastY, { roundCol: true, clampEdgeCol: true });
        if (!cur) return;
        selectRange(inst.term, drag.anchor, cur);
        syncSelectionUI(drag.id);
      };
      apply();
      updateAutoScroll(inst, drag.lastY, apply);
    },
    true,
  );

  const finishSelectDrag = (e) => {
    const drag = activeSelectDrag;
    if (!drag || drag.pointerId !== e.pointerId) return;
    e.preventDefault();
    e.stopPropagation();
    stopAutoScroll();
    activeSelectDrag = null;
    if (!drag.moved) {
      const inst = instances.get(drag.id);
      if (inst?.term.hasSelection()) inst.term.clearSelection();
    }
    suppressStageClickUntil = Date.now() + 400;
    syncSelectionUI(activeId);
  };
  stage.addEventListener("pointerup", finishSelectDrag, true);
  stage.addEventListener("pointercancel", finishSelectDrag, true);

  stage.addEventListener("click", (event) => {
    if (isStageChrome(event.target) || selectMode || Date.now() < suppressStageClickUntil) return;
    const inst = instances.get(activeId);
    if (!inst) return;
    if (handlesActive && inst.term.hasSelection()) {
      handlesActive = false;
      inst.term.clearSelection();
      syncSelectionUI(activeId);
      return;
    }
    inst.term.focus();
  });

  // Touch accessory keys (preventDefault on pointerdown keeps Android soft keyboard open)
  document.querySelectorAll("[data-term-key]").forEach((btn) => {
    btn.addEventListener("pointerdown", (e) => {
      e.preventDefault();
    });
    btn.addEventListener("click", async () => {
      if (!activeId) return;
      const key = btn.dataset.termKey;
      if (key === "ctrl") {
        setCtrlArmed(!ctrlArmed);
        instances.get(activeId)?.term.focus();
        return;
      }
      if (key === "paste") {
        btn.disabled = true;
        try {
          await pasteIntoTerminal(activeId);
        } catch (e) {
          $("termError").textContent = e.message || "Couldn’t paste into this terminal.";
        } finally {
          btn.disabled = false;
        }
        return;
      }
      const seq = KEY_SEQUENCES[key];
      if (seq) {
        setCtrlArmed(false);
        queueInput(activeId, seq);
      }
      instances.get(activeId)?.term.focus();
    });
  });

  // Keep sidebar terminal list synced when user switches workspaces
  onSpaceChange((space) => {
    if (terminalMode && activeId) {
      const s = sessions.get(activeId);
      if (s && s.kind !== "reauth" && space && s.workspace_id != null && s.workspace_id !== space.id) {
        exitTerminalMode();
      }
    }
    renderSidebarTerminals();
  });

  // Auto-fit PTY dimensions when container or mobile virtual keyboard resizes
  if ("ResizeObserver" in window && $("termStage")) {
    const ro = new ResizeObserver(() => scheduleFit());
    ro.observe($("termStage"));
  }
  window.visualViewport?.addEventListener("resize", () => scheduleFit());

  // Shortcuts: Ctrl+` / Cmd+` always toggles workspace TTY; Cmd+J toggles; Ctrl+J toggles outside TTY.
  // Also handle terminal selection copy/select-all/escape when focus is outside xterm's textarea.
  window.addEventListener("keydown", (e) => {
    if (document.querySelector("dialog:modal")) return;
    if ((e.metaKey || e.ctrlKey) && e.key === "`") {
      e.preventDefault();
      openOrToggleWorkspaceTerminal();
      return;
    }
    if ((e.metaKey || (e.ctrlKey && !terminalMode)) && e.key.toLowerCase() === "j") {
      e.preventDefault();
      openOrToggleWorkspaceTerminal();
      return;
    }
    if (!terminalMode || !activeId) return;
    if (e.target?.closest?.(".xterm-helper-textarea, input, textarea, select")) return;
    const inst = instances.get(activeId);
    if (!inst) return;
    const key = e.key.toLowerCase();
    if (e.key === "Escape" && (selectMode || inst.term.hasSelection())) {
      e.preventDefault();
      clearSelectionAndExitMode();
      return;
    }
    if (e.ctrlKey && e.shiftKey && !e.altKey && !e.metaKey && key === "c") {
      e.preventDefault();
      if (inst.term.hasSelection()) copyTerminalSelection(activeId, { clear: false });
      return;
    }
    if (e.ctrlKey && !e.shiftKey && !e.altKey && !e.metaKey && key === "c" && inst.term.hasSelection()) {
      e.preventDefault();
      copyTerminalSelection(activeId, { clear: true });
      return;
    }
    if (e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey && key === "c" && inst.term.hasSelection()) {
      e.preventDefault();
      copyTerminalSelection(activeId, { clear: false });
      return;
    }
    if (e.ctrlKey && e.shiftKey && !e.altKey && !e.metaKey && key === "a") {
      e.preventDefault();
      inst.term.selectAll();
    }
  });
}
