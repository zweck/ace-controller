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
let activeTab = "host";
let activeIdx = 0;
let onDrawerClose = null;
let lastPanelTrigger = panelButton;
let panelDrag = null;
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
  if (tab !== "host") $("hostResources").open = false;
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
  if (!open) {
    $("hostResources").open = false;
    $("hostAddress").value = "";
  }
}

export function openPanel(tab = activeTab, { trigger = panelButton, scrollTop = true } = {}) {
  $("taskDialog").close();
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

// Drag the real task list (or the selected task) so updates, scroll position
// and drafts survive reversing direction. Keep the dialog mounted through exit.
const tasks = $("taskDialog");
let swipe;
let taskSettle;

// Chromium can consume the next tap to stop a native fling. Only suppress
// touch scrolling after the horizontal drag wins over scrolling or zooming.
function preventTaskFling(e) {
  if (e.cancelable && e.touches.length === 1) e.preventDefault();
}

function clearTaskSwipe() {
  swipe = null;
  viewPrism.removeEventListener("touchmove", preventTaskFling);
}

function finishTaskSlide(open) {
  taskSettle = null;
  viewPrism.classList.remove("task-sliding");
  viewPrism.style.removeProperty("--task-p");
  viewPrism.style.removeProperty("--task-dur");
  if (!open) {
    tasks.classList.add("task-instant-close");
    tasks.close();
    void tasks.offsetHeight;
    tasks.classList.remove("task-instant-close");
  }
}

function settleTasks(open) {
  const gesture = swipe;
  clearTaskSwipe();
  if (!gesture?.moving) return;
  if (!tasks.open) return finishTaskSlide(false);
  if (open !== gesture.open) haptic();
  // Read the last dragged position before enabling transitions, including
  // when the final move and lift arrive in the same frame.
  const revealed = (innerWidth - tasks.getBoundingClientRect().left) / gesture.width;
  const remaining = open ? 1 - revealed : revealed;
  viewPrism.style.setProperty("--task-dur", Math.round(120 + remaining * 160) + "ms");
  viewPrism.style.setProperty("--task-p", open ? "1" : "0");
  const settle = taskSettle = { open };
  Promise.allSettled(tasks.getAnimations().map((a) => a.finished)).then(() => {
    if (taskSettle === settle) finishTaskSlide(open);
  });
}

viewPrism.addEventListener("pointerdown", (e) => {
  if (e.pointerType !== "touch") return;
  if (!e.isPrimary) {
    if (swipe) settleTasks(swipe.open);
    return;
  }
  if (isPanelOpen() || isComposerSheetOpen() ||
      viewPrism.classList.contains("drawer") || document.querySelector("dialog[open]:not(#taskDialog)") ||
      e.target.closest("#history, .workspace-terminal, .compose-area, #taskComposer, .voice-chips, pre, table, a, input, select, textarea") ||
      !window.getSelection()?.isCollapsed) return;
  if (tasks.open ? !tasks.contains(e.target) : e.clientX < innerWidth * 0.5) return;
  swipe = { id: e.pointerId, x: e.clientX, y: e.clientY, open: taskSettle?.open ?? tasks.open,
    lastX: e.clientX, lastT: e.timeStamp, vx: 0 };
});
viewPrism.addEventListener("pointermove", (e) => {
  if (swipe?.id !== e.pointerId) return;
  const dx = e.clientX - swipe.x;
  if (!swipe.moving) {
    const dy = Math.abs(e.clientY - swipe.y);
    if (Math.max(Math.abs(dx), dy) < 10) return;
    if ((swipe.open ? dx : -dx) < dy * 1.3 || !window.getSelection()?.isCollapsed ||
        (!taskSettle && tasks.open !== swipe.open) || document.querySelector("dialog[open]:not(#taskDialog)")) {
      swipe = null;
      return;
    }
    // Catch a panel still settling at its visible edge. Capture on the dialog
    // itself so a refresh of the task rows can't turn a drag into a tap.
    swipe.start = tasks.open ? innerWidth - tasks.getBoundingClientRect().left : 0;
    taskSettle = null;
    viewPrism.classList.add("task-sliding");
    viewPrism.style.removeProperty("--task-dur");
    if (!tasks.open) {
      viewPrism.style.setProperty("--task-p", "0");
      $("tasksButton").click();
    }
    tasks.setPointerCapture(e.pointerId);
    swipe.width = tasks.getBoundingClientRect().width;
    swipe.moving = true;
    viewPrism.addEventListener("touchmove", preventTaskFling, { passive: false });
  }
  const dt = Math.max(1, e.timeStamp - swipe.lastT);
  swipe.vx = (dt < 90 ? swipe.vx * 0.5 : 0) + (e.clientX - swipe.lastX) / dt * 0.5;
  swipe.lastX = e.clientX;
  swipe.lastT = e.timeStamp;
  const p = Math.max(0, Math.min(1, (swipe.start - dx) / swipe.width));
  viewPrism.style.setProperty("--task-p", p.toFixed(4));
});
viewPrism.addEventListener("pointerup", (e) => {
  if (swipe?.id !== e.pointerId) return;
  if (!swipe.moving) {
    swipe = null;
    return;
  }
  const dx = e.clientX - swipe.x;
  // A short flick should finish the slide, but a pause loses momentum.
  const flick = Math.abs(dx) >= 40 && e.timeStamp - swipe.lastT < 90 && Math.abs(swipe.vx) > 0.45;
  const open = flick ? swipe.vx < 0 : (swipe.start - dx) / swipe.width > (swipe.open ? 0.68 : 0.32);
  settleTasks(open);
});
viewPrism.addEventListener("pointercancel", (e) => {
  if (swipe?.id === e.pointerId) settleTasks(swipe.open);
});
tasks.addEventListener("lostpointercapture", (e) => {
  if (e.target === tasks && swipe?.id === e.pointerId) settleTasks(swipe.open);
});
tasks.addEventListener("close", () => {
  if (!tasks.open) cancelTaskSlide();
});
function cancelTaskSlide() {
  if (swipe?.moving || taskSettle) finishTaskSlide(taskSettle?.open ?? swipe.open);
  clearTaskSwipe();
}
function cancelGestures() {
  cancelPanelDrag();
  cancelTaskSlide();
}
window.addEventListener("blur", cancelGestures);
window.addEventListener("resize", cancelGestures);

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
  if (event.key !== "Escape" || document.querySelector("dialog:modal")) return;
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
