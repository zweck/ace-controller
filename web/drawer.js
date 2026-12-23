// Left Workspaces & Contexts Slide-Out Drawer (phone/tablet touch-swipe overlay + desktop collapsible rail).
// Uses normalized --sheet-p progress, rubber-band overscroll, velocity-scaled spring settle,
// phone conversation depth scale-back, and one-shot row entrance stagger.
import { closeComposerSheet, closePanel, isComposerSheetOpen, isPanelOpen } from "./panel.js";

const view = document.getElementById("view-prism");
const sidebar = document.getElementById("history");
const toggle = document.getElementById("historyButton");
const sidebarCloseBtn = document.getElementById("sidebarCloseBtn");
const sidebarSwitcher = document.getElementById("sidebarSwitcher");
const scrim = document.getElementById("scrim");
const content = view.querySelector(".conversation");
const overlay = matchMedia("(max-width: 1079px)");

const isOpen = () => view.classList.contains("drawer");
let drag = null;
let settleTimer;
let staggerTimer;
let desktopCollapsed = localStorage.getItem("ace.railCollapsed") === "true";

function syncDesktopRail() {
  if (overlay.matches) {
    view.classList.remove("rail-collapsed");
    return;
  }
  view.classList.toggle("rail-collapsed", desktopCollapsed);
  sidebar.inert = desktopCollapsed;
  scrim.inert = true;
  content.inert = false;
  toggle.setAttribute("aria-expanded", String(!desktopCollapsed));
}

function triggerRowStagger() {
  clearTimeout(staggerTimer);
  const rows = sidebar.querySelectorAll("#spaces > .space-row, .context-group:not([hidden]) .history-list > .context-row");
  rows.forEach((row, idx) => row.style.setProperty("--i", String(Math.min(idx, 8))));
  view.classList.add("drawer-stagger");
  staggerTimer = setTimeout(() => view.classList.remove("drawer-stagger"), 420);
}

function settle(open, { duration } = {}) {
  drag = null;
  clearTimeout(settleTimer);
  view.classList.remove("dragging");
  view.style.removeProperty("--sheet-p");
  view.style.removeProperty("--sheet-over");
  if (duration) view.style.setProperty("--sheet-dur", duration + "ms");
  else view.style.removeProperty("--sheet-dur");

  if (!overlay.matches) {
    view.classList.remove("drawer");
    syncDesktopRail();
    return;
  }

  const wasOpen = isOpen();
  if (open) {
    closeComposerSheet({ restoreFocus: false });
    closePanel({ restoreFocus: false });
    const tasks = document.getElementById("taskDialog");
    if (tasks?.open) tasks.close();
  }
  view.classList.toggle("drawer", open);
  sidebar.inert = !open;
  scrim.inert = !open;
  content.inert = open;
  toggle.setAttribute("aria-expanded", String(open));

  if (open && !wasOpen) {
    triggerRowStagger();
    window.AceNative?.haptic?.("tap");
  } else if (!open && wasOpen) {
    window.AceNative?.haptic?.("tap");
  }

  view.classList.add("settling");
  settleTimer = setTimeout(() => {
    view.classList.remove("settling");
    view.style.removeProperty("--sheet-dur");
  }, (duration || 320) + 40);
}

export function closeDrawer() {
  if (overlay.matches) settle(false);
}

export function setSidebarSection(section) {
  if (section !== "chats" && section !== "schedules") return;
  sidebar.dataset.section = section;
  sidebarSwitcher?.querySelectorAll("[data-sidebar-tab]").forEach((btn) => {
    btn.setAttribute("aria-pressed", String(btn.dataset.sidebarTab === section));
  });
  sidebar.dispatchEvent(new CustomEvent("ace-sidebar-section", { detail: section }));
}

sidebarSwitcher?.addEventListener("click", (event) => {
  const btn = event.target.closest("[data-sidebar-tab]");
  if (!btn) return;
  const tab = btn.dataset.sidebarTab;
  if (tab === "chats" || tab === "schedules") {
    setSidebarSection(tab);
    window.AceNative?.haptic?.("tap");
  }
});

sidebarCloseBtn?.addEventListener("click", () => {
  if (overlay.matches) settle(false);
  else toggle.click();
});

toggle.onclick = () => {
  if (overlay.matches) {
    settle(!isOpen());
  } else {
    desktopCollapsed = !desktopCollapsed;
    localStorage.setItem("ace.railCollapsed", String(desktopCollapsed));
    syncDesktopRail();
  }
};

scrim.onclick = closeDrawer;
overlay.onchange = () => {
  view.classList.remove("drawer", "dragging", "settling", "drawer-stagger");
  view.style.removeProperty("--sheet-p");
  view.style.removeProperty("--sheet-over");
  view.style.removeProperty("--sheet-dur");
  if (overlay.matches) settle(false);
  else syncDesktopRail();
};

window.addEventListener("keydown", (event) => {
  if ((event.metaKey || event.ctrlKey) && event.key === "\\") {
    event.preventDefault();
    toggle.click();
    return;
  }
  if (
    event.key === "Escape" &&
    isOpen() &&
    !document.querySelector("dialog[open]") &&
    !isComposerSheetOpen() &&
    !isPanelOpen()
  ) {
    closeDrawer();
    toggle.focus({ preventScroll: true });
  }
});

// Allow a swipe to start inside the screen, clear of Android's back gesture.
// The browser still owns vertical scrolling, pinch zoom and text selection.
view.addEventListener("pointerdown", (event) => {
  if (!overlay.matches || event.pointerType !== "touch") return;
  if (isPanelOpen() || isComposerSheetOpen() || document.querySelector("dialog[open]")) return;
  if (!event.isPrimary) {
    settle(isOpen());
    return;
  }
  if (
    event.target.closest(".workspace-terminal, .compose-area, pre, table, a, .copy, .run-code, input, select, textarea") ||
    !window.getSelection()?.isCollapsed
  )
    return;
  const distance = sidebar.offsetWidth;
  if (!distance) return;
  drag = {
    id: event.pointerId,
    open: isOpen(),
    start: event.clientX,
    y: event.clientY,
    lastX: event.clientX,
    lastT: event.timeStamp,
    vx: 0,
    distance,
    moving: false,
  };
});

view.addEventListener("pointermove", (event) => {
  if (drag?.id !== event.pointerId) return;
  const dx = event.clientX - drag.start;
  if (!drag.moving) {
    const dy = event.clientY - drag.y;
    if (Math.max(Math.abs(dx), Math.abs(dy)) < 10) return;
    if (
      Math.abs(dx) < Math.abs(dy) * 1.3 ||
      (drag.open ? dx > 0 : dx < 0) ||
      !window.getSelection()?.isCollapsed
    ) {
      drag = null;
      return;
    }
    // Capture on the container so releasing a swipe over a context or the
    // Prism cannot activate it, even if the list updates during the gesture.
    view.setPointerCapture(event.pointerId);
    drag.moving = true;
    view.classList.add("dragging");
  }
  const dt = Math.max(1, event.timeStamp - drag.lastT);
  drag.vx = drag.vx * 0.6 + ((event.clientX - drag.lastX) / dt) * 0.4;
  drag.lastX = event.clientX;
  drag.lastT = event.timeStamp;

  const rawP = (drag.open ? 1 : 0) + dx / drag.distance;
  const p = Math.max(0, Math.min(1, rawP));
  const over = rawP > 1 ? 14 * Math.tanh(((rawP - 1) * drag.distance) / 90) : 0;
  view.style.setProperty("--sheet-p", p.toFixed(4));
  view.style.setProperty("--sheet-over", over.toFixed(1) + "px");
});

view.addEventListener("pointerup", (event) => {
  if (drag?.id !== event.pointerId) return;
  if (!drag.moving) {
    drag = null;
    return;
  }
  const p = parseFloat(view.style.getPropertyValue("--sheet-p")) || 0;
  const v = drag.vx;
  const next = Math.abs(v) > 0.42 ? v > 0 : p > (drag.open ? 0.68 : 0.3);
  const remaining = next ? 1 - p : p;
  const baseMs = next ? 300 : 230;
  const speed = 1 / (1 + Math.abs(v) * 0.8);
  const duration = Math.round(Math.max(145, Math.min(320, baseMs * (0.45 + 0.55 * remaining) * speed)));
  settle(next, { duration });
});

function cancelDrag() {
  if (drag) settle(drag.open);
}
view.addEventListener("pointercancel", cancelDrag);
view.addEventListener("lostpointercapture", (event) => {
  if (event.target === view && event.pointerId === drag?.id) cancelDrag();
});
window.addEventListener("blur", cancelDrag);
window.addEventListener("resize", cancelDrag);

if (overlay.matches) settle(false);
else syncDesktopRail();
