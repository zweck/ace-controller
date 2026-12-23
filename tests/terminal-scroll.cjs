// Workspace terminal scrollback behaves like a normal scrollable container:
// visible scrollbar, pixel-accurate wheel scrolling and touch drag + inertia.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { mkdtempSync, mkdirSync, writeFileSync, rmSync } = require("node:fs");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const dir = mkdtempSync("/tmp/ace-terminal-scroll-");
const port = Number(process.env.ACE_TEST_PORT || 17885);
const origin = "http://127.0.0.1:" + port;
const bin = process.env.ACE_TEST_BIN || "./target/debug/ace";
let host, browser;

async function start() {
  host = spawn(bin, ["daemon", "--host", "127.0.0.1", "--port", String(port), "--workspace", dir, "--no-qr"], {
    env: { ...process.env, SHELL: "/bin/sh", HOME: dir, ACE_HOME: dir + "/home", PATH: dir + ":" + process.env.PATH, ACE_NO_DESKTOP_NOTIFY: "1", ACE_NO_VOICE_DISCOVERY: "1" },
    stdio: "ignore",
  });
  for (let i = 0; i < 100; i++) {
    assert.equal(host.exitCode, null);
    const res = await fetch(origin + "/api/metrics").catch(() => null);
    if (res?.ok) return;
    await pause(50);
  }
  throw Error("Startup timeout");
}

async function stop() {
  if (host?.exitCode === null) {
    host.kill();
    await new Promise((resolve) => host.once("exit", resolve));
  }
}

async function run() {
  mkdirSync(dir + "/home");
  writeFileSync(dir + "/home/providers.json", "{}");
  await start();
  browser = await chromium.launch({ executablePath: process.env.CHROMIUM || "/usr/bin/chromium", args: ["--no-sandbox"] });
  const errors = [];
  const mount = "#termStage .term-mount:not([hidden])";
  async function open(options) {
    const page = await browser.newPage(options);
    page.setDefaultTimeout(10000);
    page.on("pageerror", (e) => errors.push(e.message));
    await page.goto(origin);
    await page.waitForSelector('#connection[data-state="live"]');
    if (options.isMobile) await page.click("#historyButton");
    await page.click("#terminalButton");
    await page.waitForSelector(mount + " .xterm-rows");
    const id = await page.getAttribute(mount, "data-terminal-id");
    async function input(data) {
      const res = await fetch(origin + "/api/terminals/" + id + "/input", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ data: data + "\n" }),
      });
      assert.ok(res.ok, "PTY input failed");
    }
    const inspect = () => page.locator(mount).evaluate((root) => {
      const rows = root.querySelector(".xterm-rows");
      const scrollbar = root.querySelector(".scrollbar.vertical");
      const rect = (el) => el.getBoundingClientRect().toJSON();
      return {
        first: rows.firstElementChild.innerText.trim(),
        rowHeight: rect(rows.firstElementChild).height,
        tracking: parseFloat(getComputedStyle(rows).letterSpacing),
        left: rect(rows).left - rect(root.parentElement).left,
        right: rect(root.parentElement).right - rect(rows).right,
        top: root.scrollTop,
        range: root.scrollHeight - root.clientHeight,
        thumb: rect(scrollbar.querySelector(".slider")),
        track: rect(scrollbar),
        opacity: Number(getComputedStyle(scrollbar).opacity),
        stage: rect(root.parentElement),
        focused: document.activeElement?.classList.contains("xterm-helper-textarea"),
        pageScrollY: window.scrollY,
      };
    });
    const waitLine = (line) => page.waitForFunction(({ mount, line }) =>
      [...document.querySelector(mount + " .xterm-rows").children].some((row) => row.innerText.trim() === line),
      { mount, line });
    await page.waitForSelector(mount + " .xterm-helper-textarea:focus", { state: "attached" });
    const empty = await inspect();
    assert.equal(empty.range, 0);
    assert.equal(empty.opacity, 0);
    assert.ok(empty.left <= 8 && empty.right <= 26, "compact gutters including scrollbar");
    assert.ok(empty.tracking < 0, "tightened monospace tracking");
    // More than the old 1,200-line history. Clear the initial shell prompt.
    await input("printf '\\033[3J\\033[2J\\033[H'; seq 1 1800");
    await waitLine("1800");
    await page.waitForFunction((selector) => {
      const root = document.querySelector(selector);
      return root.scrollTop > 0 && Math.abs(root.scrollHeight - root.clientHeight - root.scrollTop) < 1;
    }, mount);
    return { page, input, inspect, waitLine };
  }

  const { page, input, inspect, waitLine } = await open({ viewport: { width: 1360, height: 840 } });
  const tail = await inspect();
  assert.ok(tail.thumb.height > 0 && tail.thumb.height < tail.track.height);
  await page.mouse.move(tail.stage.x + 120, tail.stage.y + 100);
  await page.mouse.wheel(0, -300);
  await page.waitForSelector("#termBottomBtn");
  const up = await inspect();
  assert.ok(Math.abs(tail.top - up.top - 300) <= 1, "wheel scrolls the native container by its pixel delta");
  assert.ok(Math.abs(Number(tail.first) - Number(up.first) - 300 / up.rowHeight) < 1);
  await page.mouse.wheel(0, 100);
  await page.waitForFunction(({ mount, top }) => document.querySelector(mount).scrollTop > top, { mount, top: up.top });
  const down = await inspect();
  assert.ok(Math.abs(down.top - up.top - 100) <= 1);
  // The scrollbar must remain usable when xterm's hover timeout expires.
  await page.mouse.move(0, 0);
  await pause(900);
  const { thumb, track, opacity } = await inspect();
  assert.ok(opacity >= 0.4, "persistent scrollbar");
  await page.mouse.move(thumb.x + thumb.width / 2, thumb.y + thumb.height / 2);
  await page.mouse.down();
  await page.mouse.move(track.x + track.width / 2, track.y + 2, { steps: 12 });
  await page.mouse.up();
  await waitLine("1");
  assert.equal((await inspect()).top, 0, "drag reaches first line");

  await page.click("#termNewBtn");
  await page.waitForSelector("#termBottomBtn", { state: "hidden" });
  assert.equal((await inspect()).range, 0, "a new terminal has its own scroll position");
  await page.click("#termCloseBtn");
  await page.waitForSelector("#termBottomBtn");
  assert.equal((await inspect()).first, "1", "switching terminals preserves the reader's place");

  await input("seq 1801 1840");
  await page.waitForFunction(({ mount, range }) => document.querySelector(mount).scrollHeight >
    document.querySelector(mount).clientHeight + range, { mount, range: tail.range });
  assert.equal((await inspect()).first, "1", "incoming output keeps the reader's place");
  await page.click("#termBottomBtn");
  await waitLine("1840");
  await page.waitForSelector("#termBottomBtn", { state: "hidden" });
  await input("seq 1841 1850");
  await waitLine("1850");
  await page.click("#termStage");
  await page.keyboard.press("Shift+PageUp");
  await page.waitForSelector("#termBottomBtn");
  const paged = await inspect();
  assert.ok(paged.range - paged.top > paged.stage.height * 0.8, "keyboard paging syncs scrollback");
  await page.keyboard.press("Shift+PageDown");
  await waitLine("1850");
  // Full-screen programs own the wheel when they request mouse reports.
  await input("printf '\\033[?1049h\\033[?1000h\\033[?1006h\\033[HAPP\\r\\n'; read -r reply; printf '\\033[?1006l\\033[?1000l\\033[?1049l'");
  await waitLine("APP");
  assert.equal((await inspect()).range, 0, "no shell scrollback on the alternate screen");
  const wheelReport = page.waitForRequest((req) =>
    req.url().endsWith("/input") && req.postDataJSON().data.startsWith("\x1b[<64;"));
  await page.mouse.wheel(0, -120);
  await wheelReport;
  await input("");
  await waitLine("1850");
  assert.ok((await inspect()).range > 0, "shell scrollback returns");
  await page.click("#termCloseBtn");
  await page.close();

  const phone = await open({
    viewport: { width: 390, height: 810 }, deviceScaleFactor: 2.5,
    hasTouch: true, isMobile: true, colorScheme: "dark",
  });
  await phone.page.evaluate(() => document.activeElement?.blur());
  const initial = await phone.inspect();
  const client = await phone.page.context().newCDPSession(phone.page);
  const touch = (type, y, x = 180) => client.send("Input.dispatchTouchEvent", {
    type, touchPoints: y ? [{ x, y: initial.stage.y + y }] : [],
  });
  await touch("touchStart", 90);
  for (let i = 1; i <= 12; i++) {
    await touch("touchMove", 90 + i * 25);
    await pause(16);
  }
  await touch("touchEnd");
  const released = await phone.inspect();
  await pause(750);
  const scrolled = await phone.inspect();
  assert.ok(initial.top - released.top > 200, "finger drag scrolls the container");
  assert.ok(released.top > scrolled.top + 10, "native momentum continues after release");
  assert.ok(Number(initial.first) - Number(scrolled.first) > 12);
  assert.equal(scrolled.focused, false, "swiping doesn't summon the keyboard");
  assert.equal(scrolled.pageScrollY, 0, "terminal scrolling doesn't move the page");
  const x = scrolled.thumb.x + scrolled.thumb.width / 2;
  const y = scrolled.thumb.y + scrolled.thumb.height / 2 - initial.stage.y;
  await touch("touchStart", y, x);
  for (let step = 1; step <= 8; step++) await touch("touchMove", y - (y - 10) * step / 8, x);
  await touch("touchEnd");
  await phone.waitLine("1");
  await phone.page.tap("#termBottomBtn");
  await phone.waitLine("1800");
  assert.equal((await phone.inspect()).focused, false, "jumping to the end keeps the keyboard closed");
  await phone.page.tap("#termStage");
  assert.equal((await phone.inspect()).focused, true, "tapping still focuses the terminal");
  await phone.page.setViewportSize({ width: 390, height: 340 });
  await phone.page.waitForFunction((selector) =>
    document.querySelector("#termTouchBar").getBoundingClientRect().bottom <= innerHeight &&
    document.querySelector(selector + " .xterm-screen").clientHeight <= document.querySelector(selector).clientHeight,
    mount);
  await phone.waitLine("1800");
  await phone.page.keyboard.type("echo input-still-works");
  await phone.page.keyboard.press("Enter");
  await phone.waitLine("input-still-works");
  assert.deepEqual(errors, []);
  console.log("PASS terminal scrollback, wheel, drag, keyboard paging, live output, mobile momentum, focus and spacing");
}

run()
  .catch((e) => {
    console.error(e);
    process.exitCode = 1;
  })
  .finally(async () => {
    await browser?.close();
    await stop();
    rmSync(dir, { recursive: true, force: true });
  });
