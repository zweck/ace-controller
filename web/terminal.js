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
  selectionBackground: "rgba(255, 255, 255, 0.28)",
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
  selectionBackground: "#bfe6ec", selectionForeground: "#152239",
  black: "#172136", red: "#ac1b34", green: "#136237", yellow: "#795100",
  blue: "#184ba3", magenta: "#853995", cyan: "#006470", white: "#48586e",
  brightBlack: "#63718b", brightRed: "#bc2542", brightGreen: "#087747", brightYellow: "#935500",
  brightBlue: "#145fc3", brightMagenta: "#9e3383", brightCyan: "#007582", brightWhite: "#32445c",
};
const terminalTheme = () => lightMode.matches ? lightTerminal : XTERM_THEME;
lightMode.addEventListener("change", () => {
  for (const { term } of instances.values()) term.options.theme = terminalTheme();
});

const MAX_RAW_BUF = 64 * 1024;
const sessions = new Map(); // id -> TerminalSession
const rawBuffers = new Map(); // id -> recent raw PTY bytes (for OAuth URL/code detection)
const seqById = new Map(); // id -> latest seq seen over WS/snapshot
const instances = new Map(); // id -> { term, fit, host, syncScroll, writtenSeq, cols, rows }
const mounting = new Map(); // id -> Promise
const inputQueues = new Map(); // id -> input waiting behind a PTY write
const closedIds = new Set(); // permanently ignore explicitly closed UUIDs

let xtermMod = null;
let activeId = null;
let terminalMode = false;
let onEnterTerminal;
let ctrlArmed = false;
let resizeTimer = null;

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
    if (result.status >= 400) throw Error(result.body?.error || "Terminal request failed");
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
  if (!res.ok) throw Error(data?.error || raw.slice(0, 160) || "Terminal request failed");
  return data;
}

function appendRaw(id, text) {
  let next = (rawBuffers.get(id) || "") + text;
  if (next.length > MAX_RAW_BUF) next = next.slice(next.length - MAX_RAW_BUF);
  rawBuffers.set(id, next);
}

function rememberSession(session) {
  // A short script can exit before its create response or snapshot arrives.
  if (sessions.get(session.id)?.status === "exited" && session.status === "running") return;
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

function extractAuthHelpers(raw) {
  const plain = raw
    .replace(/\x1b\[[0-9;?]*[ -/]*[@-~]/g, "")
    .replace(/\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g, "");
  const urls = plain.match(/https?:\/\/[^\s"'<>)\]]+/g) || [];
  const authUrl =
    [...urls]
      .reverse()
      .map((u) => u.replace(/[.,;:!?]+$/, ""))
      .find((u) => /auth|login|oauth|device|signin|verify|activate/i.test(u)) ||
    urls.at(-1)?.replace(/[.,;:!?]+$/, "") ||
    null;
  const codeMatch = plain.match(/\b([A-Z0-9]{4}-[A-Z0-9]{4,5})\b/);
  return { url: authUrl, code: codeMatch?.[1] || null };
}

function updateAuthBanner(session, raw) {
  const banner = $("termAuthBanner");
  if (!banner) return;
  if (!session) {
    banner.hidden = true;
    return;
  }
  const { url, code } = extractAuthHelpers(raw || "");
  if (!url && !code && session.kind !== "reauth") {
    banner.hidden = true;
    return;
  }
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
      try {
        await navigator.clipboard?.writeText(code);
        copyBtn.innerHTML = icon("check") + "<span>Copied</span>";
        setTimeout(() => (copyBtn.innerHTML = idleLabel), 1600);
      } catch {}
    };
    actions.append(copyBtn);
  }
  if (url) {
    const link = document.createElement("a");
    link.className = "btn primary term-mini-btn";
    link.href = url;
    link.target = "_blank";
    link.rel = "noopener noreferrer";
    link.innerHTML = icon("external") + "<span>Open sign-in</span>";
    actions.append(link);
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
    setTerminalFocus(null);
  }
  updateRunningIndicators();
  renderSidebarTerminals();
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
    inst.term.dispose();
  } catch {}
  inst.host.remove();
}

function reconcileTerminalSnapshot(id) {
  termApi("terminals/" + id)
    .then((snap) => {
      const inst = instances.get(id);
      if (!snap || !inst) return;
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
    if (!sessions.has(id)) return null;

    const stage = $("termStage");
    const host = document.createElement("div");
    host.className = "term-mount";
    host.dataset.terminalId = id;
    host.hidden = id !== activeId;
    stage.append(host);

    const compact = matchMedia("(max-width: 639px)").matches;
    const term = new Terminal({
      cursorBlink: true,
      cursorStyle: "bar",
      fontFamily: '"JetBrains Mono", "SF Mono", Menlo, Consolas, ui-monospace, monospace',
      fontSize: compact ? 12.5 : 13.5,
      lineHeight: 1.12,
      letterSpacing: -1,
      scrollback: 5000,
      convertEol: false,
      theme: terminalTheme(),
    });
    const fit = new FitAddon();
    const links = new WebLinksAddon((_ev, uri) => {
      window.open(uri, "_blank", "noopener,noreferrer");
    });
    term.loadAddon(fit);
    term.loadAddon(links);
    term.open(host);
    term.onData((data) => handleTermData(id, data));

    const preRaw = rawBuffers.get(id) || "";
    const preSeq = seqById.get(id) || 0;
    const inst = { term, fit, host, writtenSeq: preSeq, cols: 0, rows: 0, syncScroll: attachScrollback(term, host) };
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
  if (!sessions.has(id)) return;
  const alreadyMounted = instances.has(id);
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

export async function closeTerminal(id) {
  if (!id || closedIds.has(id)) return;
  closedIds.add(id);
  const wasActive = id === activeId;
  const inst = instances.get(id);
  if (inst) {
    disposeInstance(inst);
    instances.delete(id);
  }
  sessions.delete(id);
  rawBuffers.delete(id);
  seqById.delete(id);
  inputQueues.delete(id);

  const remaining = sessionsForWorkspace();
  if (wasActive) {
    if (remaining.length) {
      openTerminalSession(remaining[0].id, { focus: true });
    } else {
      activeId = null;
      exitTerminalMode();
    }
  }
  updateRunningIndicators();
  renderSidebarTerminals();

  try {
    await termApi("terminals/" + id + "/close", {}, "POST");
  } catch {}
}

export async function refreshTerminals() {
  try {
    const list = (await termApi("terminals")).filter((s) => !closedIds.has(s.id));
    const nextIds = new Set(list.map((s) => s.id));
    for (const id of Array.from(sessions.keys())) {
      if (!nextIds.has(id)) {
        const inst = instances.get(id);
        if (inst) {
          disposeInstance(inst);
          instances.delete(id);
        }
        sessions.delete(id);
        rawBuffers.delete(id);
        seqById.delete(id);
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
    }
  } catch {}
}

export function terminalEvent(evt) {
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
  $("termStage").addEventListener("click", (event) => {
    if (!event.target.closest(".scrollbar")) instances.get(activeId)?.term.focus();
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

  // Shortcuts: Ctrl+` / Cmd+` always toggles workspace TTY; Cmd+J toggles; Ctrl+J toggles outside TTY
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
    }
  });
}
