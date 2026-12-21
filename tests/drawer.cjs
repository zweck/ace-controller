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
        document.querySelector("#composer").getBoundingClientRect().width === rect.width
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
  // At 384px, swipe from either side to open the drawer or settings.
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
    assert.equal(await page.locator("#history .sidebar-footer").count(), 0);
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
    assert.notEqual(await page.locator("#history").evaluate((el) => getComputedStyle(el).boxShadow), "none");
    const all = await page.locator(".space-link").first().boundingBox();
    await swipe(254, Math.round(all.y + all.height / 2), -210);
    await check(false);
    await checkPanel(false);
    await page.waitForFunction(() => !document.querySelector("#view-prism.settling"));
    assert.equal(await page.locator("#history").evaluate((el) => getComputedStyle(el).boxShadow), "none");
    // Symmetrical swipe-left from right side opens Settings & Ops panel; swipe-right closes it.
    await swipe(width - 42, y, -24);
    await checkPanel(false);
    await swipe(width - 42, y, -24, 130);
    await checkPanel(false);
    await touch("touchStart", width - 42, y);
    await touch("touchMove", width - 150, y);
    await page.waitForFunction(
      () => document.querySelector("#controlPanel").getBoundingClientRect().left < window.innerWidth - 40,
    );
    await touch("touchCancel");
    await checkPanel(false);
    await swipe(width - 42, y, -230);
    await checkPanel(true);
    assert.notEqual(await page.locator("#controlPanel").evaluate((el) => getComputedStyle(el).boxShadow), "none");
    await swipe(width - 220, y, 210);
    await checkPanel(false);
    await page.waitForFunction(() => !document.querySelector("#panelRoot.settling"));
    assert.equal(await page.locator("#controlPanel").evaluate((el) => getComputedStyle(el).boxShadow), "none");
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
  await page.tap("#scrim", { position: { x: 350, y: 250 } });
  await check(false);
  await page.fill("#draft", "preserved during a swipe");
  await page.evaluate(() => document.querySelector("#draft").blur());
  await swipe(50, 260, 210);
  await check(true);
  // On wide screens the collapsed rail and its gap must give way to the chat.
  await page.setViewportSize({ width: 802, height: 890 });
  await checkRail(true);
  await page.click("#historyButton");
  await checkRail(false);
  await page.click("#historyButton");
  await checkRail(true);
  // A swipe from the right still opens Settings & Ops on wide screens.
  const wideStage = await page.locator("#prismStage").boundingBox();
  const wideY = Math.round(wideStage.y + wideStage.height / 2);
  await swipe(802 - 42, wideY, -230);
  await checkPanel(true);
  await swipe(802 - 220, wideY, 210);
  await checkPanel(false);
  await page.setViewportSize({ width: 1200, height: 820 });
  await checkRail(true);
  await swipe(230, 200, -200);
  assert((await page.locator("#history").boundingBox()).x >= 0);
  assert.equal(await page.inputValue("#draft"), "preserved during a swipe");
  // Desktop left rail collapses smoothly and exposes #newButton, then expands back.
  assert.ok(await page.isHidden("#newButton"));
  await page.click("#historyButton");
  await checkRail(false);
  assert.ok(await page.isVisible("#newButton"));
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
  await swipe(x, y, 202);
  await check(true);
  await page.keyboard.press("Escape");
  await check(false);
  await page.click("#newButton");
  await session.detach();
};
