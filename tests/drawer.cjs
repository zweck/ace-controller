// Run with a Playwright Chromium page containing a loaded ACE workspace.
// Drive real touch contacts so the browser can cancel gestures for scrolling.
const assert = require("node:assert/strict");

module.exports = async function testDrawer(page) {
  const session = await page.context().newCDPSession(page);
  const touch = (type, x, y) =>
    session.send("Input.dispatchTouchEvent", {
      type,
      touchPoints: x === undefined ? [] : [{ x, y, id: 1 }],
    });
  const swipe = async (x, y, dx, dy = 0) => {
    await touch("touchStart", x, y);
    for (let i = 1; i <= 6; i++) await touch("touchMove", x + (dx * i) / 6, y + (dy * i) / 6);
    await touch("touchEnd");
  };
  const check = async (open) => {
    await page.waitForFunction((open) => {
      const panel = document.querySelector("#history");
      const rect = panel.getBoundingClientRect();
      return (
        panel.inert === !open &&
        document.querySelector(".conversation").inert === open &&
        document.querySelector("#historyButton").getAttribute("aria-expanded") === String(open) &&
        !document.querySelector(".dragging") &&
        (open ? Math.abs(rect.x) < 0.5 : rect.right < 0.1)
      );
    }, open);
  };
  const checkRail = (open) =>
    page.waitForFunction((open) => {
      const view = document.querySelector("#view-prism");
      const rail = document.querySelector("#history");
      const chat = document.querySelector(".conversation");
      const panel = rail.getBoundingClientRect();
      const rect = chat.getBoundingClientRect();
      const style = getComputedStyle(view);
      const chatStyle = getComputedStyle(chat);
      const chatInner = rect.width - parseFloat(chatStyle.paddingLeft) - parseFloat(chatStyle.paddingRight);
      const inset = open ? panel.right + parseFloat(style.columnGap) : parseFloat(style.paddingLeft);
      return (
        !view.classList.contains("drawer") &&
        view.classList.contains("rail-collapsed") === !open &&
        rail.inert === !open &&
        !chat.inert &&
        !rail.getAnimations().length &&
        (open ? panel.width > 0 : panel.width === 0) &&
        Math.abs(rect.left - inset) < 0.5 &&
        Math.abs(innerWidth - rect.right - parseFloat(style.paddingRight)) < 0.5 &&
        Math.abs(document.querySelector("#composer").getBoundingClientRect().width - chatInner) < 1
      );
    }, open);
  const checkPanel = async (open) => {
    await page.waitForFunction((open) => {
      const root = document.querySelector("#panelRoot");
      const panel = document.querySelector("#controlPanel");
      const rect = panel.getBoundingClientRect();
      return (
        root.classList.contains("open") === open &&
        panel.inert === !open &&
        document.querySelector("#panelButton").getAttribute("aria-expanded") === String(open) &&
        !root.classList.contains("dragging") &&
        (open ? rect.right <= window.innerWidth + 1 && rect.left < window.innerWidth - 100 : rect.left >= window.innerWidth - 1)
      );
    }, open);
  };
  await page.evaluate(() => {
    window.prismTaps = 0;
    document.querySelector("#prismStage").addEventListener("click", () => window.prismTaps++);
  });
  const checkTasks = async (open) => {
    await page.waitForFunction((open) => {
      const tasks = document.getElementById("taskDialog");
      return tasks.open === open && document.getElementById("tasksButton").getAttribute("aria-expanded") === String(open) &&
        !document.querySelector(".task-sliding") && (!open || Math.abs(tasks.getBoundingClientRect().right - innerWidth) < 1);
    }, open);
    await checkPanel(false);
  };
  // Check the actual position with the finger still down. A swipe that only
  // toggles the dialog on release, or starts a canned animation, won't pass.
  const checkReveal = async (pixels) => {
    await page.waitForFunction((pixels) => {
      const tasks = document.getElementById("taskDialog");
      return tasks.open && Math.abs(innerWidth - tasks.getBoundingClientRect().left - pixels) < 1;
    }, pixels);
    const state = await page.evaluate(() => {
      const tasks = document.getElementById("taskDialog");
      const rect = tasks.getBoundingClientRect();
      return {
        revealed: innerWidth - rect.left,
        width: rect.width,
        modal: tasks.matches(":modal"),
        gap: rect.left - document.querySelector(".conversation").getBoundingClientRect().right,
        dim: tasks.matches(":modal") ? Number(getComputedStyle(tasks, "::backdrop").opacity) : null,
      };
    });
    assert(Math.abs(state.revealed - pixels) < 1, JSON.stringify(state));
    assert(state.gap < 1, JSON.stringify(state));
    if (state.dim !== null) assert(Math.abs(state.dim - pixels / state.width) < 0.02, JSON.stringify(state));
  };
  // At 384px, swipe from either side to open contexts or tasks.
  {
    const width = 384;
    await page.setViewportSize({ width, height: 822 });
    await check(false);
    await checkPanel(false);
    assert.equal(await page.innerText(".space-row.selected + .context-group .side-new"), "New context");
    assert.deepEqual(
      await page.locator("#sidebarSwitcher [data-sidebar-tab]").evaluateAll((items) => items.map((el) => el.dataset.sidebarTab)),
      ["chats", "schedules"],
    );
    assert.equal(await page.locator("#sidebarLoopsBadge").count(), 0);
    assert.equal(await page.locator("#history [data-open-panel]").count(), 0);
    assert.equal(await page.locator("#history .sidebar-footer #panelButton").count(), 1);
    assert.equal(await page.locator(".top-bar :is(#panelButton,#terminalButton,#newButton,#taskCount)").count(), 0);
    assert(await page.isVisible("#tasksButton"));
    assert(await page.isDisabled("#connection"));
    await page.waitForFunction(() => !document.querySelector("#panelRoot.settling, #view-prism.settling"));
    assert.equal(await page.locator("#history").evaluate((el) => getComputedStyle(el).boxShadow), "none");
    assert.equal(await page.locator("#controlPanel").evaluate((el) => getComputedStyle(el).boxShadow), "none");
    // Model settings open in place, and a drag on the handle still dismisses the sheet.
    await page.tap("#composerOptionsBtn");
    const sheet = page.locator("#composerSheet");
    await sheet.waitFor();
    assert.equal(await sheet.evaluate((el) => getComputedStyle(el).transform), "none");
    assert(await sheet.evaluate((el) => Math.abs(el.getBoundingClientRect().bottom - innerHeight) < 1));
    const handle = await sheet.locator(".sheet-handle").boundingBox();
    await swipe(Math.round(handle.x + handle.width / 2), Math.round(handle.y + handle.height / 2), 0, 155);
    await sheet.waitFor({ state: "hidden" });
    assert.equal(await page.getAttribute("#composerOptionsBtn", "aria-expanded"), "false");
    const row = await page.locator("#prismStage").boundingBox();
    const y = Math.round(row.y + row.height / 2);
    await swipe(96, y, 25);
    await check(false);
    await swipe(80, y, 24, 130);
    await check(false);
    await touch("touchStart", 72, y);
    await touch("touchMove", 160, y);
    await page.waitForFunction(() => document.querySelector("#history").getBoundingClientRect().right > 50);
    assert((await page.locator("#history").boundingBox()).x < 0);
    await touch("touchCancel");
    await check(false);
    await swipe(80, y, 230);
    await check(true);
    assert.equal(await page.locator("#history").evaluate((el) => getComputedStyle(el).boxShadow), "none");
    const all = await page.locator(".space-link").first().boundingBox();
    await swipe(254, Math.round(all.y + all.height / 2), -210);
    await check(false);
    await checkPanel(false);
    await page.waitForFunction(() => !document.querySelector("#view-prism.settling"));
    assert.equal(await page.locator("#history").evaluate((el) => getComputedStyle(el).boxShadow), "none");
    await swipe(width - 42, y, -24);
    await checkTasks(false);
    await swipe(width - 42, y, -24, 130);
    await checkTasks(false);
    await touch("touchStart", width - 42, y);
    await touch("touchMove", width - 150, y);
    await checkReveal(108);
    await touch("touchMove", width - 250, y);
    await checkReveal(208);
    await touch("touchMove", width - 100, y);
    await checkReveal(58);
    await touch("touchCancel");
    await checkTasks(false);
    await swipe(width - 42, y, -230);
    await checkTasks(true);
    assert(await page.locator("#taskDialog").evaluate((el) => el.matches(":modal")));
    // The browser mustn't consume the first tap after a fast swipe.
    await page.tap("#taskDialog [data-close]");
    await checkTasks(false);
    await page.tap("#tasksButton");
    await checkTasks(true);
    await touch("touchStart", 40, y);
    await touch("touchMove", 200, y);
    await checkReveal(width - 160);
    await touch("touchMove", 62, y);
    await checkReveal(width - 22);
    await touch("touchEnd");
    await checkTasks(true);
    await swipe(width - 220, y, 210);
    await checkTasks(false);
    assert((await page.locator(".space-row.selected").count()) === 1);
    assert.equal(await page.evaluate(() => window.prismTaps), 0);
    assert.equal(await page.inputValue("#draft"), "");
    if (process.env.ACE_DRAWER_SHOTS) {
      await page.click("#historyButton");
      await check(true);
      await page.screenshot({ path: process.env.ACE_DRAWER_SHOTS + "/drawer-" + width + ".png" });
      await page.keyboard.press("Escape");
      await check(false);
    }
  }
  const prismTaps = () => page.evaluate(() => window.prismTaps);
  await page.click("#historyButton");
  await check(true);
  await page.waitForFunction(() => !document.querySelector("#view-prism.settling"));
  await page.tap("#scrim", { position: { x: 350, y: 250 } });
  await check(false);
  await page.fill("#draft", "preserved during a swipe");
  await page.evaluate(() => document.querySelector("#draft").blur());
  await swipe(50, 260, 210);
  await check(true);
  // On tablet / unfolded Fold (640-1079px), both sidebars overlay without reflowing the conversation.
  await page.setViewportSize({ width: 802, height: 890 });
  await check(true);
  const measureConversation = () =>
    page.evaluate(() => {
      const conv = document.querySelector(".conversation");
      const comp = document.querySelector("#composer");
      const scroller = document.querySelector("#scrollback");
      const rect = conv.getBoundingClientRect();
      const style = getComputedStyle(conv);
      const compRect = comp.getBoundingClientRect();
      return {
        x: Math.round(rect.x * 10) / 10,
        width: Math.round(rect.width * 10) / 10,
        padL: parseFloat(style.paddingLeft),
        padR: parseFloat(style.paddingRight),
        transform: style.transform,
        composerW: Math.round(compRect.width * 10) / 10,
        scrollHeight: scroller.scrollHeight,
      };
    });
  // Unfolding keeps the overlay drawer open without scaling or resizing the conversation.
  assert.ok(
    await page.locator("#sidebarSwitcher .sidebar-tab > span:last-of-type").evaluateAll((spans) =>
      spans.every((el) => el.scrollWidth <= el.clientWidth + 1),
    ),
  );
  const tabletBase = await measureConversation();
  assert.equal(tabletBase.x, 0);
  assert.equal(tabletBase.width, 802);
  assert.equal(tabletBase.transform, "none");
  await page.click("#sidebarCloseBtn");
  await check(false);
  assert.deepEqual(await measureConversation(), tabletBase);
  await page.click("#historyButton");
  await check(true);
  assert.deepEqual(await measureConversation(), tabletBase);
  await page.keyboard.press("Escape");
  await check(false);
  assert.deepEqual(await measureConversation(), tabletBase);
  // Dragging and toggling the left drawer in tablet mode keeps conversation geometry identical.
  await touch("touchStart", 72, 260);
  await touch("touchMove", 210, 260);
  await page.waitForFunction(() => document.querySelector("#history").getBoundingClientRect().right > 80);
  assert.deepEqual(await measureConversation(), tabletBase);
  await touch("touchMove", 310, 260);
  await touch("touchEnd");
  await check(true);
  assert.deepEqual(await measureConversation(), tabletBase);
  await page.waitForFunction(() => !document.querySelector("#view-prism.settling"));
  await page.tap("#scrim", { position: { x: 560, y: 250 } });
  await check(false);
  assert.deepEqual(await measureConversation(), tabletBase);
  // Swiping or tapping Tasks in tablet mode overlays from the right with zero conversation reflow.
  const wideStage = await page.locator("#prismStage").boundingBox();
  const wideY = Math.round(wideStage.y + wideStage.height / 2);
  await touch("touchStart", 802 - 42, wideY);
  await touch("touchMove", 802 - 156, wideY);
  await checkReveal(114);
  assert.deepEqual(await measureConversation(), tabletBase);
  await touch("touchMove", 802 - 272, wideY);
  await checkReveal(230);
  assert.deepEqual(await measureConversation(), tabletBase);
  await touch("touchEnd");
  await checkTasks(true);
  assert.deepEqual(await measureConversation(), tabletBase);
  assert(await page.locator("#taskDialog").evaluate((el) => {
    const r = el.getBoundingClientRect();
    return el.matches(":modal") && r.left > 200 && Math.abs(r.right - innerWidth) < 1;
  }));
  const taskWidth = (await page.locator("#taskDialog").boundingBox()).width;
  await touch("touchStart", 802 - 220, wideY);
  await touch("touchMove", 802 - 112, wideY);
  await checkReveal(taskWidth - 108);
  assert.deepEqual(await measureConversation(), tabletBase);
  await touch("touchMove", 802 - 10, wideY);
  await touch("touchEnd");
  await checkTasks(false);
  assert.deepEqual(await measureConversation(), tabletBase);
  // Tapping outside the right-side Tasks sheet in tablet mode dismisses it cleanly.
  await page.click("#tasksButton");
  await checkTasks(true);
  assert.deepEqual(await measureConversation(), tabletBase);
  await page.mouse.click(120, 240);
  await checkTasks(false);
  assert.deepEqual(await measureConversation(), tabletBase);
  // On wide desktop screens (>= 1080px) the docked rail and side-by-side Tasks remain available.
  await page.setViewportSize({ width: 1200, height: 820 });
  await checkRail(true);
  await touch("touchStart", 1148, 300);
  await touch("touchMove", 1064, 300);
  await checkReveal(84);
  // Pausing after a short pull removes flick momentum.
  await page.waitForTimeout(120);
  await touch("touchEnd");
  await checkTasks(false);
  await checkRail(true);
  await swipe(230, 200, -200);
  assert((await page.locator("#history").boundingBox()).x >= 0);
  assert.equal(await page.inputValue("#draft"), "preserved during a swipe");
  // The active workspace already offers New context inside the sidebar.
  assert.ok(await page.isHidden("#newButton"));
  await page.click("#historyButton");
  await checkRail(false);
  assert.ok(await page.isHidden("#newButton"));
  await page.click("#historyButton");
  await checkRail(true);
  assert.ok(await page.isHidden("#newButton"));
  // Switching to the Schedules tab keeps #newButton accessible and shows #schedules expanded.
  await page.click('#sidebarSwitcher [data-sidebar-tab="schedules"]');
  assert.ok(await page.isVisible("#newButton"));
  assert.ok(await page.isVisible("#schedules"));
  assert.ok(await page.isVisible("#scheduleList"));
  await page.click("#scheduleToggle");
  assert.ok(await page.isHidden("#scheduleList"));
  await page.click('#sidebarSwitcher [data-sidebar-tab="chats"]');
  assert.ok(await page.isHidden("#newButton"));
  await page.click('#sidebarSwitcher [data-sidebar-tab="schedules"]');
  assert.ok(await page.isVisible("#scheduleList"));
  assert.ok(await page.isVisible("#newButton"));
  await page.click('#sidebarSwitcher [data-sidebar-tab="chats"]');
  assert.ok(await page.isHidden("#newButton"));
  await page.click("#composerOptionsBtn");
  await page.locator("#composerSheet").waitFor();
  assert.equal(await page.locator("#composerSheet").evaluate((el) => getComputedStyle(el).transform), "none");
  await page.keyboard.press("Escape");
  // Right slide-out settings panel opens, switches segmented tabs, and dismisses on Escape.
  if (await page.locator("#history").evaluate((el) => el.inert)) await page.click("#historyButton");
  await page.click("#panelButton");
  await page.waitForFunction(
    () =>
      document.querySelector("#panelRoot").classList.contains("open") &&
      document.querySelector("#controlPanel").inert === false,
  );
  const tabs = page.locator("#panelTabs [role=tab]");
  assert.deepEqual(await tabs.evaluateAll((items) => items.map((el) => el.dataset.view)), ["host", "loops", "memory"]);
  assert.equal(await page.locator("#view-agents, #agentForm, #tabAgentsCount").count(), 0);
  for (const name of ["loops", "memory", "host"]) {
    await page.click(`#panelTabs [data-view="${name}"]`);
    assert.equal(await page.getAttribute("#panelTabs [aria-selected=true]", "data-view"), name);
    assert.equal(await page.getAttribute(".panel-pane.active:not([inert])", "data-pane"), name);
  }
  await page.keyboard.press("Escape");
  await page.waitForFunction(
    () =>
      !document.querySelector("#panelRoot").classList.contains("open") &&
      document.querySelector("#controlPanel").inert === true,
  );
  await page.fill("#draft", "");
  await page.setViewportSize({ width: 384, height: 822 });
  await check(false);
  assert.equal(await prismTaps(), 0);
  // Restore a saved context from the sidebar and verify native touch scrolling
  // inside its code block, then open from the message area.
  await page.click("#historyButton");
  await page.click(".space-row.selected + .context-group .history-list .history-row");
  await check(false);
  const pre = page.locator("pre").first();
  await pre.waitFor();
  // Let the expanded Prism finish collapsing before calculating touch coordinates.
  await page
    .locator("#prismStage")
    .evaluate((stage) => Promise.all(stage.getAnimations().map((a) => a.finished)));
  await pre.evaluate((block) => {
    block.querySelector("code").textContent = "word ".repeat(110);
    block.scrollIntoView({ block: "center" });
    block.scrollLeft = 460;
  });
  const codeRect = await pre.boundingBox();
  await swipe(Math.round(codeRect.x + 32), Math.round(codeRect.y + codeRect.height / 2), 180);
  await page.waitForFunction(() => document.querySelector("pre").scrollLeft < 440);
  await check(false);
  await swipe(Math.round(codeRect.x + codeRect.width - 32), Math.round(codeRect.y + codeRect.height / 2), -160);
  await checkPanel(false);
  const area = await page.locator("#scrollback").boundingBox();
  await page.evaluate(() => {
    document.getElementById("scrollback").scrollTop = 0;
  });
  const x = Math.round(area.x + 5),
    y = Math.round(area.y + area.height * 0.62);
  await swipe(x, y, 10, -135);
  await page.waitForFunction(() => document.querySelector("#scrollback").scrollTop > 20);
  await check(false);
  await page.waitForTimeout(300);
  // Pick a point in the visible message area outside horizontally scrollable
  // blocks (pre/table/links) where drawer.js intentionally lets native touch win.
  const openPoint = await page.evaluate(() => {
    const rect = document.querySelector("#scrollback").getBoundingClientRect();
    const px = Math.round(rect.x + 12);
    for (let frac = 0.62; frac >= 0.15; frac -= 0.06) {
      const py = Math.round(rect.y + rect.height * frac);
      const el = document.elementFromPoint(px, py);
      if (el && !el.closest(".compose-area, pre, table, a, .copy, .run-code, input, select, textarea")) {
        return { x: px, y: py };
      }
    }
    for (let frac = 0.68; frac <= 0.92; frac += 0.06) {
      const py = Math.round(rect.y + rect.height * frac);
      const el = document.elementFromPoint(px, py);
      if (el && !el.closest(".compose-area, pre, table, a, .copy, .run-code, input, select, textarea")) {
        return { x: px, y: py };
      }
    }
    return { x: Math.round(rect.x + 5), y: Math.round(rect.y + rect.height * 0.62) };
  });
  await swipe(openPoint.x, openPoint.y, 202);
  await check(true);
  await page.keyboard.press("Escape");
  await check(false);
  // With a loaded multi-line transcript in tablet mode, opening/closing either sidebar never reflows text.
  await page.setViewportSize({ width: 802, height: 890 });
  await check(false);
  await page.waitForFunction(() => {
    const scroller = document.querySelector("#scrollback");
    return parseFloat(getComputedStyle(scroller).scrollPaddingBottom) === document.querySelector(".compose-area").offsetHeight;
  });
  const measureTranscript = () =>
    page.evaluate(() => {
      const conv = document.querySelector(".conversation").getBoundingClientRect();
      const scroller = document.querySelector("#scrollback");
      const bodies = Array.from(document.querySelectorAll("#messages .message-body"));
      const rects = bodies.map((el) => {
        const range = document.createRange();
        range.selectNodeContents(el);
        return {
          lines: range.getClientRects().length,
          height: Math.round(el.getBoundingClientRect().height * 10) / 10,
        };
      });
      return {
        convW: Math.round(conv.width * 10) / 10,
        clientW: scroller.clientWidth,
        scrollH: scroller.scrollHeight,
        scrollTop: scroller.scrollTop,
        rects,
      };
    });
  const transcriptBase = await measureTranscript();
  assert(transcriptBase.rects.length > 0);
  await page.click("#historyButton");
  await check(true);
  assert.deepEqual(await measureTranscript(), transcriptBase);
  await page.click("#sidebarCloseBtn");
  await check(false);
  assert.deepEqual(await measureTranscript(), transcriptBase);
  await page.click("#tasksButton");
  await checkTasks(true);
  assert.deepEqual(await measureTranscript(), transcriptBase);
  await page.click("#taskDialog [data-close]");
  await checkTasks(false);
  assert.deepEqual(await measureTranscript(), transcriptBase);
  await page.setViewportSize({ width: 384, height: 822 });
  await check(false);
  if (await page.locator("#history").evaluate((el) => el.inert)) await page.click("#historyButton");
  await page.click("#newButton");
  await session.detach();
};
