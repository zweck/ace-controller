// Built-in cross-platform Native Screen Handoff viewer and host controls.
// Uses ACE's existing authenticated RPC transport (Direct TLS, WebRTC P2P,
// iPhone PWA HTTPS, or localhost HTTP) with pull-paced adaptive JPEG frames.
// Session tokens stay strictly in closure memory; never stored in web storage,
// URLs, chat history, or service worker caches.

import { localDashboard } from "./pwa.js";

const $ = (id) => document.getElementById(id);

function base64ToBlob(b64, mime = "image/jpeg") {
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  return new Blob([bytes], { type: mime });
}

function clamp01(v) {
  return Math.max(0, Math.min(1, v));
}

function normalizeKey(e) {
  const allowed = new Set([
    "Enter", "Tab", "Backspace", "Delete", "Escape",
    "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight",
    "Home", "End", "PageUp", "PageDown",
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
  ]);
  if (allowed.has(e.key)) return e.key;
  if (e.key === " ") return "Space";
  if ((e.ctrlKey || e.altKey || e.metaKey) && e.key.length === 1 && /^[\x20-\x7e]$/.test(e.key)) {
    return e.key;
  }
  return null;
}

export function openScreenHandoff(approval, api, notice) {
  if (document.hidden || window.top !== window || document.getElementById("screenHandoffViewer")) return;

  const dialog = document.createElement("dialog");
  dialog.id = "screenHandoffViewer";
  dialog.dataset.handoffId = approval.id;
  dialog.setAttribute("aria-labelledby", "screenHandoffTitle");
  dialog.innerHTML = `
    <header class="sh-header">
      <div class="sh-heading">
        <strong id="screenHandoffTitle">Screen handoff</strong>
        <span class="sh-reason"></span>
      </div>
      <div class="sh-header-controls">
        <select class="sh-display" aria-label="Display" hidden></select>
        <label class="sh-lowdata"><input type="checkbox"> Low data</label>
      </div>
    </header>
    <p class="sh-status" role="status">Connecting to host display…</p>
    <div class="sh-stage" data-zoom="fit">
      <canvas width="640" height="360" tabindex="0" aria-label="Live host screen"></canvas>
    </div>
    <input class="sh-keys" type="text" inputmode="text" enterkeyhint="send"
      autocapitalize="off" autocorrect="off" autocomplete="off" spellcheck="false"
      aria-label="Send keyboard input to host screen">
    <div class="sh-toolbar" role="toolbar" aria-label="Screen handoff input controls">
      <button type="button" class="sh-tool" data-tool="keyboard" aria-pressed="false">Keyboard</button>
      <button type="button" class="sh-tool" data-tool="rightclick" aria-pressed="false">Right click</button>
      <button type="button" class="sh-tool" data-tool="drag" aria-pressed="false">Drag</button>
      <button type="button" class="sh-tool" data-tool="zoom" aria-pressed="false">Zoom 2×</button>
      <button type="button" class="sh-tool" data-key="Escape">Esc</button>
      <button type="button" class="sh-tool" data-key="Tab">Tab</button>
      <button type="button" class="sh-tool" data-key="Enter">Enter</button>
      <button type="button" class="sh-tool" data-key="Backspace" aria-label="Backspace">⌫</button>
      <button type="button" class="sh-tool sh-arrow" data-key="ArrowLeft" aria-label="Left">◀</button>
      <button type="button" class="sh-tool sh-arrow" data-key="ArrowUp" aria-label="Up">▲</button>
      <button type="button" class="sh-tool sh-arrow" data-key="ArrowDown" aria-label="Down">▼</button>
      <button type="button" class="sh-tool sh-arrow" data-key="ArrowRight" aria-label="Right">▶</button>
    </div>
    <aside class="sh-note">Interactive control is live on your computer. The agent receives only your handback status—never screenshots or keystrokes.</aside>
    <footer class="sh-footer">
      <button type="button" class="genui-btn sh-cancel">Cancel</button>
      <button type="button" class="genui-btn genui-primary sh-return" disabled>Return to agent</button>
    </footer>`;

  dialog.querySelector(".sh-reason").textContent = approval.question || "";
  const statusEl = dialog.querySelector(".sh-status");
  const displaySelect = dialog.querySelector(".sh-display");
  const lowData = dialog.querySelector(".sh-lowdata input");
  const stage = dialog.querySelector(".sh-stage");
  const canvas = dialog.querySelector("canvas");
  const ctx = canvas.getContext("2d");
  const keysInput = dialog.querySelector(".sh-keys");
  const cancelBtn = dialog.querySelector(".sh-cancel");
  const returnBtn = dialog.querySelector(".sh-return");
  const keyboardBtn = dialog.querySelector('[data-tool="keyboard"]');
  const rightClickBtn = dialog.querySelector('[data-tool="rightclick"]');
  const dragBtn = dialog.querySelector('[data-tool="drag"]');
  const zoomBtn = dialog.querySelector('[data-tool="zoom"]');

  lowData.checked = !!navigator.connection?.saveData;
  document.body.append(dialog);
  dialog.showModal();

  const basePath = `chats/${approval.chat_id}/handoff/${approval.id}`;
  let sessionToken = null;
  let selectedDisplay = null;
  let ended = false;
  let visible = false;
  let returning = false;
  let pullInFlight = false;
  let discardFrame = false;
  let idleCount = 0;
  let pullTimer = null;
  let frameAbort = null;
  let rightClickArmed = false;
  let dragMode = false;
  let zoomed = false;
  let lastClickTime = 0;
  let lastClickPos = null;
  let lastMoveSent = 0;

  // Ordered input batch queue so fast typing / mouse movement never drops or reorders events.
  const inputQueue = [];
  let inputFlushing = false;

  function wipeCanvas() {
    ctx.clearRect(0, 0, canvas.width, canvas.height);
  }

  function syncDisplays(displays, activeId) {
    if (!Array.isArray(displays) || displays.length <= 1) {
      displaySelect.hidden = true;
      if (activeId) selectedDisplay = activeId;
      return;
    }
    const sig = displays.map((d) => `${d.id}:${d.name}`).join("|");
    if (displaySelect.dataset.sig !== sig) {
      displaySelect.dataset.sig = sig;
      displaySelect.replaceChildren();
      for (const d of displays) {
        displaySelect.append(new Option(d.name || d.id, d.id));
      }
    }
    if (activeId && (!selectedDisplay || !displays.some((d) => d.id === selectedDisplay))) {
      selectedDisplay = activeId;
    }
    if (selectedDisplay) displaySelect.value = selectedDisplay;
    displaySelect.hidden = false;
  }

  function closeViewer(message, { notifyCancel = false } = {}) {
    if (ended) return;
    ended = true;
    const token = sessionToken;
    sessionToken = null;
    clearTimeout(pullTimer);
    frameAbort?.abort();
    document.removeEventListener("visibilitychange", onVisibility);
    window.removeEventListener("pagehide", onPageHide);
    window.removeEventListener("ace-handoff-ended", onHostEnded);
    keysInput.value = "";
    keysInput.blur();
    wipeCanvas();
    canvas.width = 0;
    dialog.close();
    dialog.remove();
    if (notifyCancel) {
      api(`${basePath}/cancel`, token ? { session_token: token } : {}, "POST").catch(() => {});
    }
    if (message) notice(message);
  }

  function onPageHide() {
    closeViewer(null, { notifyCancel: true });
  }

  function onVisibility() {
    if (document.hidden) {
      discardFrame = true;
      visible = false;
      clearTimeout(pullTimer);
      frameAbort?.abort();
      keysInput.value = "";
      keysInput.blur();
      keyboardBtn.setAttribute("aria-pressed", "false");
      wipeCanvas();
    } else if (sessionToken && !ended && !returning) {
      discardFrame = false;
      schedulePull(0, true);
    }
  }

  function schedulePull(delayMs, forceRefresh = false) {
    clearTimeout(pullTimer);
    if (ended || returning || !sessionToken || document.hidden) return;
    pullTimer = setTimeout(() => pullFrame(forceRefresh), delayMs);
  }

  async function pullFrame(forceRefresh = false) {
    if (ended || returning || pullInFlight || !sessionToken || document.hidden) return;
    pullInFlight = true;
    discardFrame = false;
    const ac = new AbortController();
    frameAbort = ac;
    try {
      const res = await api(
        `${basePath}/frame`,
        {
          session_token: sessionToken,
          low_data: lowData.checked,
          refresh: forceRefresh || !visible,
          display: selectedDisplay || undefined,
        },
        "POST",
        { signal: ac.signal, timeoutMs: 12000 },
      );
      if (ended || discardFrame || document.hidden) return;
      syncDisplays(res.displays, res.display);
      if (res.unchanged) {
        idleCount++;
      } else if (res.data) {
        const blob = base64ToBlob(res.data, res.mime || "image/jpeg");
        const bitmap = await createImageBitmap(blob);
        if (!ended && !discardFrame && !document.hidden) {
          if (canvas.width !== bitmap.width || canvas.height !== bitmap.height) {
            canvas.width = bitmap.width;
            canvas.height = bitmap.height;
          }
          ctx.drawImage(bitmap, 0, 0);
          visible = true;
          returnBtn.disabled = false;
          const dims = res.source_width && res.source_height
            ? `${res.source_width}×${res.source_height}`
            : `${bitmap.width}×${bitmap.height}`;
          statusEl.textContent = lowData.checked
            ? `Live · ${dims} · Low data`
            : `Live · ${dims}`;
        }
        bitmap.close();
        idleCount = 0;
      }
    } catch (e) {
      if (e?.name === "AbortError" || ended) return;
      const msg = e?.message || "Screen handoff disconnected.";
      if (/ended|revoked|invalid|not claimed|gone/i.test(msg)) {
        return closeViewer(msg);
      }
      statusEl.textContent = msg;
      idleCount = Math.min(idleCount + 1, 6);
    } finally {
      if (frameAbort === ac) frameAbort = null;
      pullInFlight = false;
      if (!ended && !returning && !document.hidden) {
        const nextDelay = idleCount >= 4 ? 900 : lowData.checked ? 480 : 120;
        schedulePull(nextDelay, false);
      }
    }
  }

  function enqueueInput(ev) {
    if (!sessionToken || !visible || returning || ended || document.hidden) return;
    // Coalesce consecutive pointer moves so we only send the latest position.
    if (
      ev.type === "pointer_move" &&
      inputQueue.length > 0 &&
      inputQueue[inputQueue.length - 1].type === "pointer_move"
    ) {
      inputQueue[inputQueue.length - 1] = ev;
    } else {
      inputQueue.push(ev);
    }
    idleCount = 0;
    flushInput();
  }

  async function flushInput() {
    if (inputFlushing || !sessionToken || ended || returning) return;
    inputFlushing = true;
    try {
      while (inputQueue.length > 0 && sessionToken && !ended && !returning) {
        const batch = inputQueue.splice(0, 16);
        await api(
          `${basePath}/input`,
          { session_token: sessionToken, events: batch },
          "POST",
          { timeoutMs: 8000 },
        );
      }
      if (!ended && !returning && !pullInFlight) schedulePull(40, false);
    } catch (e) {
      if (ended) return;
      const msg = e?.message || "Input delivery failed.";
      if (/ended|revoked|invalid|not claimed|gone/i.test(msg)) {
        return closeViewer(msg);
      }
      statusEl.textContent = msg;
    } finally {
      inputFlushing = false;
    }
  }

  function canvasCoords(e) {
    const rect = canvas.getBoundingClientRect();
    if (!rect.width || !rect.height || !canvas.width || !canvas.height) return null;
    const intrinsic = canvas.width / canvas.height;
    const rendered = rect.width / rect.height;
    let drawW = rect.width;
    let drawH = rect.height;
    let offX = 0;
    let offY = 0;
    if (Math.abs(intrinsic - rendered) > 0.001) {
      if (rendered > intrinsic) {
        drawW = rect.height * intrinsic;
        offX = (rect.width - drawW) / 2;
      } else {
        drawH = rect.width / intrinsic;
        offY = (rect.height - drawH) / 2;
      }
    }
    return {
      x: clamp01((e.clientX - rect.left - offX) / drawW),
      y: clamp01((e.clientY - rect.top - offY) / drawH),
    };
  }

  // Pointer & touch handling.
  let activePointer = null;
  let dragging = false;

  canvas.oncontextmenu = (e) => e.preventDefault();
  canvas.onpointerdown = (e) => {
    if (!e.isTrusted || !visible || !e.isPrimary) return;
    canvas.focus({ preventScroll: true });
    const pos = canvasCoords(e);
    if (!pos) return;
    canvas.setPointerCapture(e.pointerId);
    const isTouch = e.pointerType === "touch";
    const button = rightClickArmed || e.button === 2
      ? "right"
      : e.button === 1
        ? "middle"
        : "left";
    activePointer = {
      id: e.pointerId,
      startX: e.clientX,
      startY: e.clientY,
      pos,
      isTouch,
      button,
      moved: false,
    };
    dragging = !isTouch || dragMode;
    if (dragging) {
      enqueueInput({ type: "pointer_down", x: pos.x, y: pos.y, button });
    }
  };

  canvas.onpointermove = (e) => {
    if (!e.isTrusted || !visible) return;
    const pos = canvasCoords(e);
    if (!pos) return;
    const now = performance.now();
    if (activePointer && e.pointerId === activePointer.id) {
      const dist = Math.hypot(e.clientX - activePointer.startX, e.clientY - activePointer.startY);
      if (dist > 8) activePointer.moved = true;
      if (dragging && now - lastMoveSent >= 40) {
        lastMoveSent = now;
        enqueueInput({ type: "pointer_move", x: pos.x, y: pos.y });
      }
      return;
    }
    if (e.pointerType === "mouse" && now - lastMoveSent >= 60) {
      lastMoveSent = now;
      enqueueInput({ type: "pointer_move", x: pos.x, y: pos.y });
    }
  };

  canvas.onpointercancel = () => {
    if (activePointer && dragging) {
      enqueueInput({
        type: "pointer_up",
        x: activePointer.pos.x,
        y: activePointer.pos.y,
        button: activePointer.button,
      });
    }
    activePointer = null;
    dragging = false;
  };

  canvas.onpointerup = (e) => {
    if (!e.isTrusted || !activePointer || e.pointerId !== activePointer.id) return;
    const ptr = activePointer;
    activePointer = null;
    const pos = canvasCoords(e) || ptr.pos;
    if (dragging) {
      dragging = false;
      enqueueInput({ type: "pointer_up", x: pos.x, y: pos.y, button: ptr.button });
      if (rightClickArmed) {
        rightClickArmed = false;
        rightClickBtn.setAttribute("aria-pressed", "false");
      }
      return;
    }
    // Touch gesture without Drag mode: swipe scrolls, tap clicks (double-tap double-clicks).
    const dx = ptr.startX - e.clientX;
    const dy = ptr.startY - e.clientY;
    if (Math.hypot(dx, dy) > 12) {
      enqueueInput({
        type: "scroll",
        x: pos.x,
        y: pos.y,
        dx: Math.round(dx * 2),
        dy: Math.round(dy * 2),
      });
      return;
    }
    const now = Date.now();
    const isDouble =
      ptr.button === "left" &&
      lastClickPos &&
      now - lastClickTime < 360 &&
      Math.hypot(pos.x - lastClickPos.x, pos.y - lastClickPos.y) < 0.04;
    lastClickTime = isDouble ? 0 : now;
    lastClickPos = pos;
    enqueueInput({ type: "click", x: pos.x, y: pos.y, button: ptr.button, double: isDouble });
    if (rightClickArmed) {
      rightClickArmed = false;
      rightClickBtn.setAttribute("aria-pressed", "false");
    }
  };

  canvas.onwheel = (e) => {
    e.preventDefault();
    if (!e.isTrusted || !visible) return;
    const pos = canvasCoords(e) || { x: 0.5, y: 0.5 };
    enqueueInput({
      type: "scroll",
      x: pos.x,
      y: pos.y,
      dx: Math.round(e.deltaX),
      dy: Math.round(e.deltaY),
    });
  };

  // Mobile keyboard input (full text, cleared immediately on every edit).
  keysInput.onfocus = () => keyboardBtn.setAttribute("aria-pressed", "true");
  keysInput.onblur = () => keyboardBtn.setAttribute("aria-pressed", "false");
  keysInput.onkeydown = (e) => {
    e.stopPropagation();
    if (!e.isTrusted) return;
    const special = normalizeKey(e);
    if (special) {
      e.preventDefault();
      enqueueInput({
        type: "key",
        key: special,
        ctrl: e.ctrlKey,
        alt: e.altKey,
        meta: e.metaKey,
        shift: e.shiftKey,
      });
    }
  };
  keysInput.onbeforeinput = (e) => {
    if (e.isTrusted && e.inputType === "deleteContentBackward") {
      e.preventDefault();
      enqueueInput({ type: "key", key: "Backspace" });
    }
  };
  keysInput.oninput = (e) => {
    const val = keysInput.value;
    keysInput.value = "";
    if (!e.isTrusted || !val) return;
    for (let i = 0; i < val.length; i += 128) {
      enqueueInput({ type: "text", text: val.slice(i, i + 128) });
    }
  };

  // Desktop keyboard capture when dialog/canvas is focused.
  dialog.onkeydown = (e) => {
    e.stopPropagation();
    if (!e.isTrusted || e.target === keysInput || e.target === displaySelect) return;
    if (e.key === "Escape" && e.target !== canvas) return;
    const mapped = normalizeKey(e);
    if (mapped) {
      e.preventDefault();
      enqueueInput({
        type: "key",
        key: mapped,
        ctrl: e.ctrlKey,
        alt: e.altKey,
        meta: e.metaKey,
        shift: e.shiftKey,
      });
      return;
    }
    if (!e.ctrlKey && !e.altKey && !e.metaKey && e.key.length === 1) {
      e.preventDefault();
      enqueueInput({ type: "text", text: e.key });
    }
  };

  dialog.onpaste = (e) => {
    e.stopPropagation();
    if (!e.isTrusted || !visible) return;
    const text = e.clipboardData?.getData("text/plain");
    if (!text) return;
    e.preventDefault();
    keysInput.value = "";
    const capped = text.replace(/\0/g, "").slice(0, 1024);
    for (let i = 0; i < capped.length; i += 128) {
      enqueueInput({ type: "text", text: capped.slice(i, i + 128) });
    }
  };

  // Toolbar buttons.
  keyboardBtn.onclick = () => {
    if (document.activeElement === keysInput) {
      keysInput.blur();
    } else {
      keysInput.focus({ preventScroll: true });
    }
  };
  rightClickBtn.onclick = () => {
    rightClickArmed = !rightClickArmed;
    rightClickBtn.setAttribute("aria-pressed", String(rightClickArmed));
  };
  dragBtn.onclick = () => {
    dragMode = !dragMode;
    dragBtn.setAttribute("aria-pressed", String(dragMode));
  };
  zoomBtn.onclick = () => {
    zoomed = !zoomed;
    stage.dataset.zoom = zoomed ? "2x" : "fit";
    zoomBtn.setAttribute("aria-pressed", String(zoomed));
    zoomBtn.textContent = zoomed ? "Fit screen" : "Zoom 2×";
  };
  dialog.querySelectorAll("[data-key]").forEach((btn) => {
    btn.onclick = (e) => {
      if (!e.isTrusted) return;
      enqueueInput({ type: "key", key: btn.dataset.key });
    };
  });

  displaySelect.onchange = () => {
    selectedDisplay = displaySelect.value || null;
    schedulePull(0, true);
  };
  lowData.onchange = () => schedulePull(0, true);

  cancelBtn.onclick = () => closeViewer("Screen handoff cancelled.", { notifyCancel: true });
  dialog.oncancel = (e) => {
    e.preventDefault();
    closeViewer("Screen handoff cancelled.", { notifyCancel: true });
  };
  returnBtn.onclick = async (e) => {
    if (!e.isTrusted || !sessionToken || returning || returnBtn.disabled) return;
    returning = true;
    returnBtn.disabled = true;
    cancelBtn.disabled = true;
    clearTimeout(pullTimer);
    frameAbort?.abort();
    statusEl.textContent = "Returning control to agent…";
    try {
      await api(`${basePath}/return`, { session_token: sessionToken }, "POST", { timeoutMs: 10000 });
      closeViewer("Control returned to the agent.");
    } catch (err) {
      returning = false;
      returnBtn.disabled = false;
      cancelBtn.disabled = false;
      statusEl.textContent = err?.message || "Could not return control.";
      schedulePull(100, true);
    }
  };

  function onHostEnded(e) {
    if (!e?.detail?.id || e.detail.id === approval.id) {
      closeViewer("Screen handoff ended on the host.");
    }
  }

  document.addEventListener("visibilitychange", onVisibility);
  window.addEventListener("pagehide", onPageHide);
  window.addEventListener("ace-handoff-ended", onHostEnded);

  // Claim the handoff session atomically before pulling the first frame.
  api(`${basePath}/claim`, {}, "POST", { timeoutMs: 15000 })
    .then((claimed) => {
      if (ended) {
        api(`${basePath}/cancel`, { session_token: claimed.session_token }, "POST").catch(() => {});
        return;
      }
      sessionToken = claimed.session_token;
      syncDisplays(claimed.displays, claimed.active_display);
      statusEl.textContent = "Connected · Loading host display…";
      schedulePull(0, true);
    })
    .catch((e) => {
      closeViewer(e?.message || "This handoff is unavailable, expired, or already claimed.");
    });
}

let handoffSettingsGen = 0;

export async function handoffSettings(api) {
  const card = $("handoffCard");
  if (!card) return;
  if (!localDashboard) {
    card.hidden = true;
    return;
  }
  const gen = ++handoffSettingsGen;
  card.hidden = false;
  const meta = $("handoffMeta");
  const toggleBtn = $("handoffToggleBtn");
  const statusEl = $("handoffPreflightStatus");
  const permsEl = $("handoffPermissions");
  const displaysEl = $("handoffDisplays");
  const guidanceEl = $("handoffGuidance");
  const issueEl = $("handoffIssue");
  const recheckBtn = $("handoffRecheckBtn");

  const render = (cfg) => {
    if (gen !== handoffSettingsGen) return;
    const enabled = !!cfg.enabled;
    const managed = !!cfg.managed;
    const pre = cfg.preflight || {};
    meta.textContent = enabled
      ? (pre.available && pre.permissions_ok ? "On · Ready" : "On · Check host")
      : "Off";
    toggleBtn.setAttribute("aria-checked", String(enabled));
    toggleBtn.disabled = managed;
    issueEl.textContent = managed
      ? "Managed by the ACE_SCREEN_HANDOFF launch environment variable."
      : "";

    const platformName = pre.platform === "macos"
      ? "macOS"
      : pre.platform === "linux"
        ? "Linux"
        : (pre.platform || "Host");
    statusEl.textContent = `${platformName} (${pre.backend || "unknown"}) · ${pre.message || ""}`;
    statusEl.dataset.ready = String(!!pre.available && !!pre.permissions_ok);

    permsEl.replaceChildren();
    if (typeof pre.screen_recording === "boolean" || typeof pre.accessibility === "boolean") {
      const mkBadge = (label, ok) => {
        const span = document.createElement("span");
        span.className = "sh-perm-badge " + (ok ? "ok" : "missing");
        span.textContent = `${label}: ${ok ? "Granted" : "Missing"}`;
        return span;
      };
      if (typeof pre.screen_recording === "boolean") {
        permsEl.append(mkBadge("Screen capture", pre.screen_recording));
      }
      if (typeof pre.accessibility === "boolean") {
        permsEl.append(mkBadge("Input control", pre.accessibility));
      }
      permsEl.hidden = false;
    } else {
      permsEl.hidden = true;
    }

    displaysEl.replaceChildren();
    if (Array.isArray(pre.displays) && pre.displays.length) {
      const label = document.createElement("small");
      label.className = "card-sub";
      label.textContent = "Displays: " + pre.displays.map((d) => d.name || d.id).join(" · ");
      displaysEl.append(label);
      displaysEl.hidden = false;
    } else {
      displaysEl.hidden = true;
    }

    guidanceEl.replaceChildren();
    if (Array.isArray(pre.guidance) && pre.guidance.length) {
      for (const line of pre.guidance) {
        const p = document.createElement("p");
        p.className = "card-sub sh-guidance-line";
        p.textContent = line;
        guidanceEl.append(p);
      }
      guidanceEl.hidden = false;
    } else {
      guidanceEl.hidden = true;
    }
  };

  const refresh = async () => {
    issueEl.textContent = "";
    try {
      const cfg = await api("handoff/config");
      render(cfg);
    } catch (e) {
      if (gen !== handoffSettingsGen) return;
      meta.textContent = "Unavailable";
      issueEl.textContent = e?.message || "Could not load screen handoff settings.";
    }
  };

  toggleBtn.onclick = async () => {
    const currentlyOn = toggleBtn.getAttribute("aria-checked") === "true";
    const next = !currentlyOn;
    if (
      next &&
      !confirm(
        "Enable Native Screen Handoff on this computer? Paired devices will be able to view and control your screen only when an agent pauses and asks for handoff. You can cancel immediately from this computer at any time.",
      )
    ) {
      return;
    }
    toggleBtn.disabled = true;
    issueEl.textContent = "";
    try {
      const cfg = await api("handoff/config", { enabled: next }, "PUT");
      render(cfg);
    } catch (e) {
      if (gen === handoffSettingsGen) {
        toggleBtn.disabled = false;
        issueEl.textContent = e?.message || "Could not update screen handoff setting.";
      }
    }
  };

  recheckBtn.onclick = () => refresh();
  await refresh();
}

export function syncHostHandoffBanner(evt, api, notice) {
  const banner = $("handoffHostBanner");
  if (!evt?.active) {
    if (banner) {
      banner.hidden = true;
      banner.dataset.handoffId = "";
    }
    if (evt?.id) {
      window.dispatchEvent(new CustomEvent("ace-handoff-ended", { detail: { id: evt.id } }));
    }
    return;
  }
  if (!banner) return;
  const textEl = $("handoffHostBannerText");
  const cancelBtn = $("handoffHostCancelBtn");
  const who = evt.claimed_by || "Remote viewer";
  textEl.textContent = `Screen handoff active · Controlled by ${who}`;
  banner.dataset.handoffId = evt.id || "";
  banner.hidden = false;
  cancelBtn.disabled = false;
  cancelBtn.onclick = async () => {
    cancelBtn.disabled = true;
    try {
      if (localDashboard) {
        await api("handoff/cancel", {}, "POST");
      } else if (evt.chat_id && evt.id) {
        await api(`chats/${evt.chat_id}/handoff/${evt.id}/cancel`, {}, "POST");
      }
      banner.hidden = true;
      notice("Screen handoff cancelled.");
    } catch (e) {
      cancelBtn.disabled = false;
      notice(e?.message || "Could not cancel screen handoff.");
    }
  };
}
