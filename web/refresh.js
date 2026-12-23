// Desktops and the HTTPS web app follow host updates. The document may have come from
// the offline cache, so never use the first connection as its version.
const validRevision = (v) => /^[a-f0-9]{64}$/.test(v);
const stamp = document.querySelector('meta[name="ace-ui"]')?.content;
export const uiRevision = validRevision(stamp) ? stamp : null;
const idleMs = 12000;
const attemptKey = "ace.uiRefresh";

// A reload racing skipWaiting()/clients.claim() can leave a navigation
// pending across two workers. Recheck on the next telemetry frame.
async function workerChanging() {
  if (!navigator.serviceWorker) return false;
  try {
    const registration = await navigator.serviceWorker.getRegistration();
    return !!(registration?.installing || registration?.waiting ||
      registration?.active?.state === "activating");
  } catch {
    return false;
  }
}

export function hostRefresh(canReload) {
  if (!uiRevision) return;
  const draft = document.getElementById("draft");
  let pending = false, checking = false, composing = false, pickingFile = false, restore;
  let lastActivity = performance.now();
  try {
    const attempt = JSON.parse(sessionStorage.getItem(attemptKey));
    if (attempt?.revision === uiRevision) {
      restore = attempt.selection;
      sessionStorage.removeItem(attemptKey);
    }
  } catch {
    return; // No reliable way to prevent a stale cache from looping.
  }

  function activity() {
    lastActivity = performance.now();
    restore = null;
  }
  for (const name of ["keydown", "pointerdown", "pointerup", "wheel", "input", "click", "drop", "visibilitychange"])
    document.addEventListener(name, activity, { capture: true, passive: true });
  document.addEventListener("compositionstart", () => { composing = true; });
  document.addEventListener("compositionend", () => {
    composing = false;
    activity();
  });
  const picker = document.getElementById("fileUploadInput");
  picker.addEventListener("click", () => { pickingFile = true; });
  for (const name of ["cancel", "change"]) picker.addEventListener(name, () => {
    pickingFile = false;
    activity();
  });

  function idle() {
    return !document.hidden && !composing && !pickingFile && performance.now() - lastActivity >= idleMs &&
      !document.querySelector('dialog[open], :active:is(button, a), #view-prism.drawer, .is-dragover') &&
      !document.activeElement?.matches("input, select, textarea:not(#draft), [contenteditable]") &&
      (document.activeElement === draft || window.getSelection()?.isCollapsed !== false) &&
      !Array.from(document.querySelectorAll("audio, video")).some((m) => !m.paused) &&
      canReload();
  }

  return {
    connected() {
      pending = true;
      lastActivity = performance.now();
    },
    restored() {
      if (restore && restore.chat === localStorage.getItem("ace.active") &&
          restore.workspace === localStorage.getItem("ace.workspace") && document.activeElement === document.body) {
        draft.focus({ preventScroll: true });
        draft.setSelectionRange(restore.start, restore.end, restore.direction);
      }
      restore = null;
    },
    // The host already emits telemetry every two seconds. Retry there while
    // waiting for a safe opportunity, without a separate background poll.
    async telemetry(evt, socket) {
      if (!pending) return;
      if (evt.active_agents || evt.active_loops) {
        lastActivity = performance.now();
        return;
      }
      if (checking) return;
      checking = true;
      try {
        if (!idle() || await workerChanging()) return;
        const res = await fetch("/api/metrics", { cache: "no-store", signal: AbortSignal.timeout(5000) });
        const revision = res.headers.get("x-ace-ui");
        if (!res.ok || !validRevision(revision)) {
          // A rollback can reconnect us to an older host without a UI stamp.
          if (res.ok && socket.readyState === WebSocket.OPEN) pending = false;
          lastActivity = performance.now();
          return;
        }
        const metrics = await res.json();
        if (socket.readyState !== WebSocket.OPEN) return;
        if (revision === uiRevision || JSON.parse(sessionStorage.getItem(attemptKey))?.revision === revision) {
          pending = false;
          return;
        }
        // A send, edit, disconnect or new job can race the request.
        if (socket.readyState !== WebSocket.OPEN || metrics.active_agents !== 0 || metrics.active_loops !== 0 || !idle()) return;
        const selection = document.activeElement === draft ? {
          chat: localStorage.getItem("ace.active"), workspace: localStorage.getItem("ace.workspace"),
          start: draft.selectionStart, end: draft.selectionEnd, direction: draft.selectionDirection,
        } : null;
        sessionStorage.setItem(attemptKey, JSON.stringify({ revision, selection }));
        pending = false;
        location.reload();
      } catch {
        // Stay on the working page if the host is down or storage is unavailable.
        lastActivity = performance.now();
      } finally {
        checking = false;
      }
    },
  };
}
