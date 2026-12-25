// Only the workspace name starts a move. Keep the row/context pairs in place
// until drop so a cancelled gesture never changes navigation or saved state.
export function enableWorkspaceReorder(list, move) {
  const scroller = list.closest(".sidebar-scroll");
  let drag, suppressClick = false;

  function source(target) {
    const row = target.closest("[data-order-group] > .space-link")?.parentElement;
    if (!row) return;
    const rows = [...list.querySelectorAll(`[data-order-group="${row.dataset.orderGroup}"]`)];
    return { row, rows, from: rows.indexOf(row) };
  }

  function cancel() {
    if (!drag) return;
    const { id, timer, frame, row, rows, active } = drag;
    drag = null;
    clearTimeout(timer);
    if (!active) return;
    cancelAnimationFrame(frame);
    if (list.hasPointerCapture(id)) list.releasePointerCapture(id);
    list.style.minHeight = "";
    list.classList.remove("reordering");
    row.classList.remove("space-lifted");
    for (const item of rows) {
      item.style.translate = "";
      item.nextElementSibling.style.translate = "";
    }
  }

  function preview() {
    const { row, rows, from, y, grab, step } = drag;
    // offsetTop ignores preview transforms, so crossing a row can't make
    // the destination oscillate. The lifted row's own contexts are folded.
    const top = y - list.getBoundingClientRect().top - grab;
    const first = rows[0].offsetTop;
    const last = rows.at(-1);
    const end = last.offsetTop + last.nextElementSibling.offsetHeight;
    let to = from;
    while (to > 0 && top < rows[to - 1].offsetTop + step / 2) to--;
    while (to < rows.length - 1 && top > rows[to + 1].offsetTop - step / 2) to++;
    row.style.translate = `0 ${Math.max(first, Math.min(top, end)) - row.offsetTop}px`;
    if (drag.to === to) return;
    drag.to = to;
    rows.forEach((item, i) => {
      if (i === from) return;
      const shift = i >= to && i < from ? step : i <= to && i > from ? -step : 0;
      item.style.translate = item.nextElementSibling.style.translate = shift ? `0 ${shift}px` : "";
    });
  }

  function scroll() {
    drag.frame = null;
    const bounds = scroller.getBoundingClientRect();
    const edge = 48;
    const dy = Math.max(0, drag.y - bounds.bottom + edge) - Math.max(0, bounds.top + edge - drag.y);
    if (dy && (dy < 0 ? drag.to > 0 : drag.to < drag.rows.length - 1)) {
      const before = scroller.scrollTop;
      scroller.scrollTop += Math.sign(dy) * Math.min(14, Math.ceil(Math.abs(dy) / 4));
      if (scroller.scrollTop === before) return;
      preview();
      drag.frame = requestAnimationFrame(scroll);
    }
  }

  function lift() {
    clearTimeout(drag.timer);
    list.setPointerCapture(drag.id);
    drag.active = true;
    suppressClick = true;
    drag.to = drag.from;
    drag.step = drag.row.getBoundingClientRect().height + parseFloat(getComputedStyle(drag.row).marginBottom);
    list.style.minHeight = list.offsetHeight + "px";
    list.classList.add("reordering");
    drag.row.classList.add("space-lifted");
    window.AceNative?.haptic?.("tap");
  }

  list.addEventListener("pointerdown", (e) => {
    if (e.button !== 0 || !e.isPrimary) return;
    const item = source(e.target);
    if (!item) return;
    drag = {
      ...item, id: e.pointerId, x: e.clientX, startY: e.clientY,
      grab: e.clientY - item.row.getBoundingClientRect().top, timer: setTimeout(lift, 350),
    };
    if (e.pointerType === "mouse") item.row.querySelector(".space-link").setPointerCapture(e.pointerId);
  });
  // A quick swipe still belongs to the drawer or native scrolling. Only
  // intercept touch scrolling after a hold or a horizontal drawer swipe.
  list.addEventListener("touchmove", (e) => {
    if (e.cancelable && (drag?.active || list.closest(".prism-view.dragging"))) e.preventDefault();
  }, { passive: false });
  list.addEventListener("contextmenu", (e) => {
    if (drag) e.preventDefault();
  });
  list.addEventListener("pointermove", (e) => {
    if (e.pointerId !== drag?.id) return;
    if (!drag.active) {
      if (Math.hypot(e.clientX - drag.x, e.clientY - drag.startY) < 8) return;
      if (e.pointerType !== "mouse") return cancel();
      lift();
    }
    e.stopPropagation();
    // A stationary hold near either edge must never start auto-scrolling.
    if (drag.y == null && Math.abs(e.clientY - drag.startY) < 5) return;
    drag.y = e.clientY;
    preview();
    drag.frame ??= requestAnimationFrame(scroll);
  });
  list.addEventListener("pointerup", (e) => {
    if (e.pointerId !== drag?.id) return;
    const { active, rows, from, to } = drag;
    cancel();
    if (active && from !== to) move(rows, from, to);
  });
  list.addEventListener("lostpointercapture", (e) => {
    if (e.target === list && e.pointerId === drag?.id) cancel();
  });
  list.addEventListener("pointercancel", cancel);
  // Touch can synthesize a click on the original button even after capture
  // moved to the list. Always allow the next tap and keyboard activation.
  list.addEventListener("click", (e) => {
    if (suppressClick && e.detail) {
      e.preventDefault();
      e.stopPropagation();
    }
  }, true);
  window.addEventListener("pointerdown", () => {
    suppressClick = false;
    cancel();
  }, true);
  window.addEventListener("blur", cancel);
  window.addEventListener("resize", cancel);
  window.addEventListener("keydown", (e) => {
    if (drag && e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      cancel();
    }
  }, true);
  list.addEventListener("keydown", (e) => {
    if (!e.altKey || !["ArrowUp", "ArrowDown"].includes(e.key) || drag) return;
    const item = source(e.target);
    if (!item) return;
    e.preventDefault();
    const to = item.from + (e.key === "ArrowUp" ? -1 : 1);
    if (item.rows[to]) move(item.rows, item.from, to, { focus: true });
  });
  return cancel;
}
