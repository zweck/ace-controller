// Unified Right Slide-Out Settings/Ops Panel & Contextual Composer Controls Sheet.
// Coordinates mutual exclusion, swipe-to-dismiss gestures, segmented tab pill motion,
// keyboard shortcuts (Cmd/Ctrl+, and Escape stack), and Host polling activation.
import { configureHosts, showHostMenu } from "./hosts.js";

const $ = (id) => document.getElementById(id);

const panelRoot = $("panelRoot");
const panel = $("controlPanel");
const panelScrim = $("panelScrim");
const panelButton = $("panelButton");
const closePanelBtn = $("closePanel");
const panelTabs = $("panelTabs");
const panelBody = $("panelBody");
const viewPrism = $("view-prism");

const sheet = $("composerSheet");
const sheetScrim = $("composerSheetScrim");
const sheetBtn = $("composerOptionsBtn");

const tabs = Array.from(panelTabs.querySelectorAll("[role=tab]"));
panelTabs.style.setProperty("--seg-count", String(tabs.length));
const mobile = matchMedia("(max-width: 929px)");
let activeTab = "host";
let activeIdx = 0;
let onDrawerClose = null;
let lastPanelTrigger = panelButton;
let panelDrag = null;
let panelOpenDrag = null;
let sheetDrag = null;
let settlePanelTimer;

const haptic = () => window.AceNative?.haptic?.("tap");

export const isPanelOpen = () => panelRoot.classList.contains("open");
export const isHostActive = () => isPanelOpen() && activeTab === "host" && !$("hostPage").hidden && !$("hostSettings").hidden;
export const isComposerSheetOpen = () => sheet.dataset.open === "true";

export function configurePanels({ loadHost, closeLeftDrawer } = {}) {
  if (loadHost) configureHosts(loadHost);
  if (closeLeftDrawer) onDrawerClose = closeLeftDrawer;
}

export function selectPanelTab(tab, { scrollTop = true } = {}) {
  const idx = tabs.findIndex((btn) => btn.dataset.view === tab);
  if (idx < 0) return;
  const dir = idx >= activeIdx ? "forward" : "back";
  activeTab = tab;
  activeIdx = idx;
  panel.dataset.tab = tab;
  panelTabs.style.setProperty("--seg-idx", String(idx));
  tabs.forEach((btn, i) => {
    btn.setAttribute("aria-selected", String(i === idx));
  });
  panelBody.querySelectorAll(".panel-pane").forEach((pane) => {
    const on = pane.dataset.pane === tab;
    pane.classList.toggle("active", on);
    pane.inert = !on;
    if (on) pane.dataset.dir = dir;
  });
  if (scrollTop) panelBody.scrollTop = 0;
  if (isPanelOpen() && tab === "host") showHostMenu();
}

function settlePanel(open, { duration } = {}) {
  panelDrag = null;
  panelOpenDrag = null;
  clearTimeout(settlePanelTimer);
  panelRoot.classList.remove("dragging");
  panelRoot.style.removeProperty("--panel-p");
  panelRoot.style.removeProperty("--panel-over");
  if (duration) panelRoot.style.setProperty("--panel-dur", duration + "ms");
  else panelRoot.style.removeProperty("--panel-dur");

  const wasOpen = isPanelOpen();
  if (open) {
    closeComposerSheet({ restoreFocus: false });
    onDrawerClose?.();
  }
  panelRoot.classList.toggle("open", open);
  panel.dataset.open = String(open);
  panel.inert = !open;
  panelScrim.inert = !open;
  viewPrism.inert = open;
  panelButton.setAttribute("aria-expanded", String(open));
  if (open !== wasOpen) haptic();

  panelRoot.classList.add("settling");
  settlePanelTimer = setTimeout(() => {
    panelRoot.classList.remove("settling");
    panelRoot.style.removeProperty("--panel-dur");
  }, (duration || 320) + 40);

  if (open && !wasOpen && activeTab === "host") showHostMenu();
  if (!open) $("hostAddress").value = "";
}

export function openPanel(tab = activeTab, { trigger = panelButton, scrollTop = true } = {}) {
  lastPanelTrigger = trigger || panelButton;
  selectPanelTab(tab, { scrollTop });
  settlePanel(true);
}

export function closePanel({ restoreFocus = false } = {}) {
  if (!isPanelOpen()) return;
  settlePanel(false);
  if (restoreFocus) lastPanelTrigger?.focus?.({ preventScroll: true });
}

export function openComposerSheet() {
  if (isComposerSheetOpen()) return;
  closePanel({ restoreFocus: false });
  // A settling drawer briefly transforms the parent of the fixed mobile sheet.
  if (viewPrism.classList.contains("drawer")) onDrawerClose?.();
  sheet.dataset.open = "true";
  sheet.inert = false;
  sheetScrim.dataset.open = "true";
  sheetScrim.inert = false;
  sheetBtn.setAttribute("aria-expanded", "true");
}

export function closeComposerSheet({ restoreFocus = false } = {}) {
  if (!isComposerSheetOpen()) return;
  sheetDrag = null;
  const mp = $("modelPickerPanel");
  if (mp) {
    mp.dataset.open = "false";
    mp.inert = true;
    $("chatModelTrigger")?.setAttribute("aria-expanded", "false");
  }
  sheet.style.removeProperty("transform");
  sheet.dataset.open = "false";
  sheet.inert = true;
  sheetScrim.dataset.open = "false";
  sheetScrim.inert = true;
  sheetBtn.setAttribute("aria-expanded", "false");
  if (restoreFocus) sheetBtn.focus({ preventScroll: true });
}

export function toggleComposerSheet() {
  if (isComposerSheetOpen()) closeComposerSheet();
  else openComposerSheet();
}

// Button & tab listeners
panelButton.addEventListener("click", () => {
  if (isPanelOpen()) closePanel();
  else openPanel(activeTab, { trigger: panelButton });
});
closePanelBtn.addEventListener("click", () => closePanel({ restoreFocus: true }));
panelScrim.addEventListener("click", () => closePanel());

tabs.forEach((btn) => {
  btn.addEventListener("click", () => {
    const next = btn.dataset.view;
    if (next && (next !== activeTab || next === "host")) {
      haptic();
      selectPanelTab(next);
    }
  });
});

sheetBtn.addEventListener("click", toggleComposerSheet);
sheetScrim.addEventListener("click", () => closeComposerSheet());
$("closeComposerSheet").addEventListener("click", () => closeComposerSheet({ restoreFocus: true }));

// Close desktop popover on outside click
document.addEventListener("pointerdown", (e) => {
  if (!isComposerSheetOpen()) return;
  if (sheet.contains(e.target) || sheetBtn.contains(e.target)) return;
  if (e.target === sheetScrim) return;
  closeComposerSheet();
});

// Swipe-right to dismiss the Right Control Panel on touch
panel.addEventListener("pointerdown", (e) => {
  if (!isPanelOpen() || e.pointerType !== "touch" || !e.isPrimary) return;
  if (e.target.closest("input, select, textarea, pre, code")) return;
  const width = panel.offsetWidth;
  if (!width) return;
  panelDrag = {
    id: e.pointerId,
    x0: e.clientX,
    y0: e.clientY,
    lastX: e.clientX,
    lastT: e.timeStamp,
    vx: 0,
    width,
    moving: false,
  };
});

panel.addEventListener("pointermove", (e) => {
  if (panelDrag?.id !== e.pointerId) return;
  const dx = e.clientX - panelDrag.x0;
  const dy = e.clientY - panelDrag.y0;
  if (!panelDrag.moving) {
    if (Math.max(Math.abs(dx), Math.abs(dy)) < 12) return;
    if (dx <= 0 || Math.abs(dx) < Math.abs(dy) * 1.35) {
      panelDrag = null;
      return;
    }
    panel.setPointerCapture(e.pointerId);
    panelDrag.moving = true;
    panelRoot.classList.add("dragging");
  }
  const dt = Math.max(1, e.timeStamp - panelDrag.lastT);
  panelDrag.vx = panelDrag.vx * 0.6 + ((e.clientX - panelDrag.lastX) / dt) * 0.4;
  panelDrag.lastX = e.clientX;
  panelDrag.lastT = e.timeStamp;
  const p = Math.max(0, Math.min(1, 1 - dx / panelDrag.width));
  panelRoot.style.setProperty("--panel-p", p.toFixed(4));
});

const finishPanelDrag = (e) => {
  if (panelDrag?.id !== e.pointerId) return;
  if (!panelDrag.moving) {
    panelDrag = null;
    return;
  }
  const p = parseFloat(panelRoot.style.getPropertyValue("--panel-p")) || 0;
  const close = panelDrag.vx > 0.45 || p < 0.7;
  const remaining = close ? p : 1 - p;
  const duration = Math.round(Math.max(145, Math.min(300, 240 * (0.45 + 0.55 * remaining))));
  settlePanel(!close, { duration });
};
panel.addEventListener("pointerup", finishPanelDrag);
const cancelPanelDrag = () => {
  if (panelDrag) settlePanel(true);
};
panel.addEventListener("pointercancel", cancelPanelDrag);
panel.addEventListener("lostpointercapture", (e) => {
  if (e.target === panel && e.pointerId === panelDrag?.id) cancelPanelDrag();
});

// Swipe-left from the main screen on touch layouts (clear of Android's right-edge back gesture)
// to open the Right Settings & Ops panel symmetrically opposite the Workspaces drawer.
viewPrism.addEventListener("pointerdown", (e) => {
  if (!mobile.matches || e.pointerType !== "touch") return;
  if (!e.isPrimary) {
    if (panelOpenDrag?.moving) settlePanel(false);
    panelOpenDrag = null;
    return;
  }
  if (
    isPanelOpen() ||
    isComposerSheetOpen() ||
    viewPrism.classList.contains("drawer") ||
    viewPrism.classList.contains("dragging") ||
    document.querySelector("dialog[open]")
  )
    return;
  if (
    e.target.closest(
      ".workspace-terminal, .compose-area, .voice-chips, pre, table, a, .copy, .run-code, input, select, textarea",
    ) ||
    !window.getSelection()?.isCollapsed
  )
    return;
  const width = panel.offsetWidth;
  if (!width) return;
  panelOpenDrag = {
    id: e.pointerId,
    x0: e.clientX,
    y0: e.clientY,
    lastX: e.clientX,
    lastT: e.timeStamp,
    vx: 0,
    width,
    moving: false,
  };
});

viewPrism.addEventListener("pointermove", (e) => {
  if (panelOpenDrag?.id !== e.pointerId) return;
  if (viewPrism.classList.contains("dragging")) {
    panelOpenDrag = null;
    return;
  }
  const dx = e.clientX - panelOpenDrag.x0;
  if (!panelOpenDrag.moving) {
    const dy = e.clientY - panelOpenDrag.y0;
    if (Math.max(Math.abs(dx), Math.abs(dy)) < 10) return;
    if (dx >= 0 || Math.abs(dx) < Math.abs(dy) * 1.3 || !window.getSelection()?.isCollapsed) {
      panelOpenDrag = null;
      return;
    }
    viewPrism.setPointerCapture(e.pointerId);
    panelOpenDrag.moving = true;
    panelRoot.classList.add("dragging");
  }
  const dt = Math.max(1, e.timeStamp - panelOpenDrag.lastT);
  panelOpenDrag.vx = panelOpenDrag.vx * 0.6 + ((e.clientX - panelOpenDrag.lastX) / dt) * 0.4;
  panelOpenDrag.lastX = e.clientX;
  panelOpenDrag.lastT = e.timeStamp;

  const rawP = -dx / panelOpenDrag.width;
  const p = Math.max(0, Math.min(1, rawP));
  const over = rawP > 1 ? 14 * Math.tanh(((rawP - 1) * panelOpenDrag.width) / 90) : 0;
  panelRoot.style.setProperty("--panel-p", p.toFixed(4));
  panelRoot.style.setProperty("--panel-over", over.toFixed(1) + "px");
});

viewPrism.addEventListener("pointerup", (e) => {
  if (panelOpenDrag?.id !== e.pointerId) return;
  if (!panelOpenDrag.moving) {
    panelOpenDrag = null;
    return;
  }
  const p = parseFloat(panelRoot.style.getPropertyValue("--panel-p")) || 0;
  const v = panelOpenDrag.vx;
  const open = v < -0.42 || p > 0.3;
  const remaining = open ? 1 - p : p;
  const baseMs = open ? 300 : 230;
  const speed = 1 / (1 + Math.abs(v) * 0.8);
  const duration = Math.round(Math.max(145, Math.min(320, baseMs * (0.45 + 0.55 * remaining) * speed)));
  settlePanel(open, { duration });
});

const cancelPanelOpenDrag = () => {
  if (panelOpenDrag?.moving) settlePanel(false);
  else panelOpenDrag = null;
};
viewPrism.addEventListener("pointercancel", cancelPanelOpenDrag);
viewPrism.addEventListener("lostpointercapture", (e) => {
  if (e.target === viewPrism && e.pointerId === panelOpenDrag?.id) cancelPanelOpenDrag();
});
window.addEventListener("blur", () => {
  cancelPanelDrag();
  cancelPanelOpenDrag();
});
window.addEventListener("resize", () => {
  cancelPanelDrag();
  cancelPanelOpenDrag();
});

// Swipe-down to dismiss mobile Composer Options bottom sheet
sheet.addEventListener("pointerdown", (e) => {
  if (!isComposerSheetOpen() || e.pointerType !== "touch" || !e.isPrimary) return;
  if (!matchMedia("(max-width: 639px)").matches) return;
  if (e.target.closest("select, input, textarea")) return;
  sheetDrag = { id: e.pointerId, y0: e.clientY, lastY: e.clientY, lastT: e.timeStamp, vy: 0, moving: false };
});
sheet.addEventListener("pointermove", (e) => {
  if (sheetDrag?.id !== e.pointerId) return;
  const dy = e.clientY - sheetDrag.y0;
  if (!sheetDrag.moving) {
    if (Math.abs(dy) < 10) return;
    if (dy <= 0) {
      sheetDrag = null;
      return;
    }
    sheet.setPointerCapture(e.pointerId);
    sheetDrag.moving = true;
  }
  const dt = Math.max(1, e.timeStamp - sheetDrag.lastT);
  sheetDrag.vy = sheetDrag.vy * 0.6 + ((e.clientY - sheetDrag.lastY) / dt) * 0.4;
  sheetDrag.lastY = e.clientY;
  sheetDrag.lastT = e.timeStamp;
  sheet.style.transform = `translate3d(0, ${Math.max(0, dy)}px, 0)`;
});
const finishSheetDrag = (e) => {
  if (sheetDrag?.id !== e.pointerId) return;
  if (!sheetDrag.moving) {
    sheetDrag = null;
    return;
  }
  const dy = e.clientY - sheetDrag.y0;
  const shouldClose = sheetDrag.vy > 0.45 || dy > Math.min(110, sheet.offsetHeight * 0.32);
  sheet.style.removeProperty("transform");
  sheetDrag = null;
  if (shouldClose) closeComposerSheet();
};
sheet.addEventListener("pointerup", finishSheetDrag);
sheet.addEventListener("pointercancel", () => {
  if (!sheetDrag) return;
  sheet.style.removeProperty("transform");
  sheetDrag = null;
});

// Unified keyboard shortcuts & Escape stack (dialog > composerSheet > controlPanel)
window.addEventListener("keydown", (event) => {
  if ((event.metaKey || event.ctrlKey) && event.key === ",") {
    event.preventDefault();
    if (isPanelOpen()) closePanel({ restoreFocus: true });
    else openPanel(activeTab, { trigger: panelButton });
    return;
  }
  if (event.key !== "Escape" || document.querySelector("dialog[open]")) return;
  if (isComposerSheetOpen()) {
    event.preventDefault();
    closeComposerSheet({ restoreFocus: true });
  } else if (isPanelOpen()) {
    event.preventDefault();
    if (activeTab === "host" && !$("hostPage").hidden) $("backToHosts").click();
    else closePanel({ restoreFocus: true });
  }
});

// Ensure inert defaults on initial load
panel.inert = true;
panelScrim.inert = true;
sheet.inert = true;
sheetScrim.inert = true;
