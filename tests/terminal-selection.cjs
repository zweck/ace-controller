// Workspace terminal text selection works cleanly on desktop and mobile:
// Ctrl+Shift+C / Ctrl+C (when selected) / Ctrl+Shift+V / Ctrl+Shift+A,
// TUI-safe word boundaries, drag-over-URL guard, Select mode for mouse-tracking
// apps, exited-terminal copying, LAN HTTP execCommand fallback, and mobile
// long-press + draggable handles + edge auto-scroll without keyboard jumps.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { mkdtempSync, mkdirSync, writeFileSync, rmSync } = require("node:fs");
const { createServer } = require("node:net");
const { join } = require("node:path");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const dir = mkdtempSync("/tmp/ace-terminal-selection-");
const bin = process.env.ACE_TEST_BIN || "./target/debug/ace";
const mount = "#termStage .term-mount:not([hidden])";
let host, browser;

function freePort() {
  return new Promise((resolve, reject) => {
    const srv = createServer();
    srv.listen(0, "127.0.0.1", () => {
      const { port } = srv.address();
      srv.close(() => resolve(port));
    });
    srv.on("error", reject);
  });
}

async function start(port) {
  const origin = `http://127.0.0.1:${port}`;
  host = spawn(bin, ["daemon", "--host", "127.0.0.1", "--port", String(port), "--workspace", dir, "--no-qr"], {
    env: {
      ...process.env,
      SHELL: "/bin/sh",
      HOME: dir,
      ACE_HOME: join(dir, "home"),
      PATH: `${dir}:${process.env.PATH}`,
      ACE_NO_DESKTOP_NOTIFY: "1",
      ACE_NO_VOICE_DISCOVERY: "1",
    },
    stdio: "ignore",
  });
  for (let i = 0; i < 100; i++) {
    assert.equal(host.exitCode, null);
    if ((await fetch(`${origin}/api/metrics`).catch(() => null))?.ok) return origin;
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

async function sendInput(origin, id, data) {
  const res = await fetch(`${origin}/api/terminals/${id}/input`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ data }),
  });
  assert.ok(res.ok, "PTY input failed");
}

async function waitLine(page, needle) {
  await page.waitForFunction(
    ({ mount, needle }) =>
      [...document.querySelectorAll(mount + " .xterm-rows > div")].some((r) => r.innerText.includes(needle)),
    { mount, needle },
  );
}

async function scrollToTop(page) {
  await page.waitForFunction((selector) => {
    const root = document.querySelector(selector);
    return root && root.scrollTop > 0 && Math.abs(root.scrollHeight - root.clientHeight - root.scrollTop) < 2;
  }, mount);
  await page.locator(mount).evaluate((el) => {
    el.scrollTop = 0;
  });
  await page.waitForFunction((selector) => document.querySelector(selector)?.scrollTop === 0, mount);
}

async function rangeForSubstring(page, needle) {
  return page.locator(mount).evaluate((root, text) => {
    const rows = [...root.querySelectorAll(".xterm-rows > div")];
    for (const row of rows) {
      const nodes = [];
      let full = "";
      const walker = document.createTreeWalker(row, NodeFilter.SHOW_TEXT);
      let node;
      while ((node = walker.nextNode())) {
        const chunk = node.textContent.replace(/\u00a0/g, " ");
        nodes.push({ node, start: full.length, end: full.length + chunk.length });
        full += chunk;
      }
      const idx = full.indexOf(text);
      if (idx < 0) continue;
      const endIdx = idx + text.length;
      const startEntry = nodes.find((n) => idx >= n.start && idx < n.end);
      const endEntry = nodes.find((n) => endIdx > n.start && endIdx <= n.end);
      if (!startEntry || !endEntry) continue;
      const rg = document.createRange();
      rg.setStart(startEntry.node, idx - startEntry.start);
      rg.setEnd(endEntry.node, endIdx - endEntry.start);
      const rect = rg.getBoundingClientRect().toJSON();
      if (rect.width > 0 && rect.height > 0) return rect;
    }
    return null;
  }, needle);
}

async function run() {
  mkdirSync(join(dir, "home"), { recursive: true });
  writeFileSync(join(dir, "home", "providers.json"), "{}");
  const port = Number(process.env.ACE_TEST_PORT || (await freePort()));
  const origin = await start(port);

  browser = await chromium.launch({
    executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
    env: { ...process.env, XDG_CONFIG_HOME: join(dir, "xdg-config") },
    args: ["--no-sandbox", "--no-proxy-server"],
  });

  const errors = [];

  // ── 1. Desktop selection, shortcuts, word boundaries, URL guard, Select mode, fallback copy ──
  {
    const ctx = await browser.newContext({
      viewport: { width: 1280, height: 820 },
      colorScheme: "dark",
      permissions: ["clipboard-read", "clipboard-write"],
      serviceWorkers: "block",
    });
    await ctx.route("https://example.invalid/**", (route) =>
      route.fulfill({ contentType: "text/html", body: "<h1>OK</h1>" }),
    );
    const page = await ctx.newPage();
    page.setDefaultTimeout(10000);
    page.on("pageerror", (e) => errors.push(`desktop: ${e.message}`));

    await page.goto(origin);
    await page.waitForSelector('#connection[data-state="live"]');
    await page.click("#terminalButton");
    await page.waitForSelector(mount + " .xterm-rows");
    const id = await page.getAttribute(mount, "data-terminal-id");

    await sendInput(
      origin,
      id,
      "printf '\\033[3J\\033[2J\\033[H'; " +
        "printf 'ALPHA BRAVO CHARLIE\\r\\n'; " +
        "printf '│hello_world│ --opt=value_42 /foo/bar/baz.txt 48b9e92c-d5a2-43b1-9c64-df528be682fd\\r\\n'; " +
        "printf 'link https://example.invalid/drag/test end\\r\\n'; " +
        "for i in $(seq 1 40); do printf 'SCROLL-%02d sample terminal output line\\r\\n' $i; done; printf '__RE''ADY__\\r\\n'\n",
    );
    await waitLine(page, "__READY__");
    // Wait for #termAuthBanner layout debounce (60ms) to settle before scrolling to top.
    await pause(160);
    await scrollToTop(page);
    await waitLine(page, "ALPHA BRAVO CHARLIE");
    await pause(120);

    // Drag-select "BRAVO CHARLIE" -> floating bar appears without layout shift, no touch handles on mouse drag.
    const stageBefore = await page.locator("#termStage").boundingBox();
    const bravoBox = await rangeForSubstring(page, "BRAVO CHARLIE");
    assert.ok(bravoBox, "located BRAVO CHARLIE");
    await page.mouse.move(bravoBox.x + 1, bravoBox.y + bravoBox.height / 2);
    await page.mouse.down();
    await page.mouse.move(bravoBox.x + bravoBox.width - 1, bravoBox.y + bravoBox.height / 2, { steps: 6 });
    await page.mouse.up();

    await page.waitForSelector("#termSelectBar:not([hidden])");
    await page.waitForSelector("#termSelectCopyBtn:not([hidden])");
    const stageAfter = await page.locator("#termStage").boundingBox();
    assert.equal(stageAfter.height, stageBefore.height, "floating selection bar must not shift terminal height");
    assert.equal(await page.locator("#termSelOverlay").isVisible(), false, "plain mouse drag keeps touch handles hidden");

    // Ctrl+Shift+C copies selection, keeps selection visible, and sends NO PTY input.
    const sentInputs = [];
    page.on("request", (req) => {
      if (req.url().endsWith(`/api/terminals/${id}/input`)) sentInputs.push(req.postDataJSON().data);
    });
    await page.evaluate(() => navigator.clipboard.writeText("STALE"));
    await page.keyboard.press("Control+Shift+C");
    await page.waitForFunction(() => document.querySelector("#termSelectMeta")?.textContent.includes("Copied"));
    assert.equal(await page.evaluate(() => navigator.clipboard.readText()), "BRAVO CHARLIE");
    assert.equal(sentInputs.length, 0, "Ctrl+Shift+C must not send PTY input");
    assert.ok((await page.locator(mount + " .xterm-selection div").count()) > 0, "Ctrl+Shift+C preserves visual selection");

    // Ctrl+C WITH active selection copies, clears selection, and sends ZERO \x03 to PTY.
    await page.evaluate(() => navigator.clipboard.writeText("STALE2"));
    await page.keyboard.press("Control+c");
    await page.waitForFunction(() => document.querySelectorAll("#termStage .term-mount:not([hidden]) .xterm-selection div").length === 0);
    assert.equal(await page.evaluate(() => navigator.clipboard.readText()), "BRAVO CHARLIE");
    assert.equal(sentInputs.length, 0, "Ctrl+C with active selection must copy instead of sending ^C");

    // Ctrl+C WITHOUT selection sends \x03 to PTY as normal (which scrolls to bottom on input).
    const sigintReq = page.waitForRequest(
      (req) => req.url().endsWith(`/api/terminals/${id}/input`) && req.postDataJSON().data === "\x03",
    );
    await page.keyboard.press("Control+c");
    await sigintReq;
    await pause(80);
    await scrollToTop(page);
    await waitLine(page, "hello_world");

    // Word boundaries: TUI box borders, =, paths, UUIDs.
    for (const [token, expected] of [
      ["hello_world", "hello_world"],
      ["value_42", "value_42"],
      ["/foo/bar/baz.txt", "/foo/bar/baz.txt"],
      ["48b9e92c-d5a2-43b1-9c64-df528be682fd", "48b9e92c-d5a2-43b1-9c64-df528be682fd"],
    ]) {
      const box = await rangeForSubstring(page, token);
      assert.ok(box, `located ${token}`);
      await page.mouse.dblclick(box.x + box.width / 2, box.y + box.height / 2);
      await page.waitForSelector("#termSelectCopyBtn:not([hidden])");
      await page.evaluate(() => navigator.clipboard.writeText(""));
      await page.click("#termSelectCopyBtn");
      await page.waitForFunction(async () => (await navigator.clipboard.readText()) !== "");
      assert.equal(await page.evaluate(() => navigator.clipboard.readText()), expected, `double-click ${token}`);
    }

    // Dragging across a URL selects text and must NOT open a popup; plain click still opens it.
    let popupCount = 0;
    ctx.on("page", () => popupCount++);
    const urlBox = await rangeForSubstring(page, "https://example.invalid/drag/test");
    assert.ok(urlBox, "located URL");
    await page.mouse.move(urlBox.x + 2, urlBox.y + urlBox.height / 2);
    await page.mouse.down();
    await page.mouse.move(urlBox.x + urlBox.width * 0.6, urlBox.y + urlBox.height / 2, { steps: 6 });
    await page.mouse.up();
    await pause(150);
    assert.equal(popupCount, 0, "dragging across a URL must not open the link");
    await page.click("#termSelectDoneBtn");
    const popupPromise = ctx.waitForEvent("page");
    await page.mouse.move(urlBox.x + urlBox.width / 2, urlBox.y + urlBox.height / 2);
    await page.mouse.click(urlBox.x + urlBox.width / 2, urlBox.y + urlBox.height / 2);
    const popup = await popupPromise;
    await popup.waitForLoadState();
    assert.equal(popup.url(), "https://example.invalid/drag/test");
    await popup.close();

    // Ctrl+Shift+A selects all scrollback; Ctrl+Shift+V pastes into PTY.
    await page.click("#termStage");
    await page.keyboard.press("Control+Shift+A");
    await page.waitForSelector("#termSelectCopyBtn:not([hidden])");
    await page.evaluate(() => navigator.clipboard.writeText(""));
    await page.keyboard.press("Control+Shift+C");
    await pause(80);
    const allText = await page.evaluate(() => navigator.clipboard.readText());
    assert.ok(allText.includes("ALPHA BRAVO CHARLIE") && allText.includes("SCROLL-40"), "Ctrl+Shift+A selects all");
    await page.click("#termSelectDoneBtn");

    await page.evaluate(() => navigator.clipboard.writeText("printf 'PASTED_VIA_SH''ORTCUT\\r\\n'"));
    await page.click("#termStage");
    await page.keyboard.press("Control+Shift+V");
    await waitLine(page, "PASTED_VIA_SH");
    await page.keyboard.press("Enter");
    await waitLine(page, "PASTED_VIA_SHORTCUT");

    // Non-HTTPS LAN fallback: when navigator.clipboard is unavailable, Copy still works via execCommand.
    await page.evaluate(() => {
      window.__execCopyCaptured = "";
      const orig = document.execCommand.bind(document);
      Object.defineProperty(navigator, "clipboard", { configurable: true, value: undefined });
      document.execCommand = (cmd) => {
        if (cmd === "copy") {
          window.__execCopyCaptured = document.activeElement?.value || window.getSelection()?.toString() || "";
          return true;
        }
        return orig(cmd);
      };
    });
    await scrollToTop(page);
    await waitLine(page, "ALPHA BRAVO CHARLIE");
    const alphaBox = await rangeForSubstring(page, "ALPHA");
    await page.mouse.dblclick(alphaBox.x + alphaBox.width / 2, alphaBox.y + alphaBox.height / 2);
    await page.click("#termSelectCopyBtn");
    assert.equal(await page.evaluate(() => window.__execCopyCaptured), "ALPHA", "execCommand copy fallback");

    // Mouse-tracking TUI app: Select mode allows plain drag without sending mouse reports, Escape exits without ESC to PTY.
    await sendInput(origin, id, "printf '\\033[?1000h\\033[?1006h'\n");
    await pause(120);
    const tuiInputs = [];
    const tuiListener = (req) => {
      if (req.url().endsWith(`/api/terminals/${id}/input`)) tuiInputs.push(req.postDataJSON().data);
    };
    page.on("request", tuiListener);

    await page.click("#termSelectBtn");
    assert.equal(await page.getAttribute("#termSelectBtn", "aria-pressed"), "true");
    await page.waitForSelector("#termSelectBar:not([hidden])");

    const dragBox = await rangeForSubstring(page, "ALPHA BRAVO");
    await page.mouse.move(dragBox.x + 1, dragBox.y + dragBox.height / 2);
    await page.mouse.down();
    await page.mouse.move(dragBox.x + dragBox.width - 1, dragBox.y + dragBox.height / 2, { steps: 6 });
    await page.mouse.up();
    await page.waitForSelector("#termSelStart:not([hidden])");
    await page.waitForSelector("#termSelEnd:not([hidden])");
    await page.click("#termSelectLineBtn");
    await page.click("#termSelectCopyBtn");
    assert.equal(await page.evaluate(() => window.__execCopyCaptured), "ALPHA BRAVO CHARLIE");
    assert.equal(await page.getAttribute("#termSelectBtn", "aria-pressed"), "false", "Copy exits Select mode");

    await page.click("#termSelectBtn");
    await page.keyboard.press("Escape");
    assert.equal(await page.getAttribute("#termSelectBtn", "aria-pressed"), "false", "Escape exits Select mode");
    assert.equal(tuiInputs.length, 0, "Select mode drag & Escape must not leak mouse/ESC sequences to TUI app");
    page.off("request", tuiListener);

    // Exited terminal keeps Select available so users can copy final output / errors.
    await sendInput(origin, id, "printf '\\033[?1006l\\033[?1000lFINAL_EX''IT_LINE\\r\\n'; exit 0\n");
    await page.waitForFunction(() => document.querySelector("#termCwd")?.textContent.includes("Exited (0)"));
    assert.equal(await page.locator("#termPasteBtn").isVisible(), false, "Paste hides on exited terminal");
    assert.equal(await page.locator("#termSelectBtn").isVisible(), true, "Select remains available on exited terminal");
    if (await page.locator("#termBottomBtn").isVisible()) await page.click("#termBottomBtn");
    await waitLine(page, "FINAL_EXIT_LINE");
    const exitBox = await rangeForSubstring(page, "FINAL_EXIT_LINE");
    assert.ok(exitBox, "located FINAL_EXIT_LINE");
    await page.mouse.dblclick(exitBox.x + exitBox.width / 2, exitBox.y + exitBox.height / 2);
    await page.click("#termSelectCopyBtn");
    assert.equal(await page.evaluate(() => window.__execCopyCaptured), "FINAL_EXIT_LINE");

    await page.click("#termCloseBtn");
    await ctx.close();
    console.log("PASS desktop selection, shortcuts, word bounds, URL drag guard, TUI Select mode, fallback copy, exited terminal");
  }

  // ── 2. Mobile / Touch: long-press word, handle dragging, crossover, edge auto-scroll, tap-dismiss, Select mode ──
  {
    const ctx = await browser.newContext({
      viewport: { width: 390, height: 810 },
      deviceScaleFactor: 2.5,
      hasTouch: true,
      isMobile: true,
      colorScheme: "dark",
      permissions: ["clipboard-read", "clipboard-write"],
      serviceWorkers: "block",
    });
    const page = await ctx.newPage();
    page.setDefaultTimeout(10000);
    page.on("pageerror", (e) => errors.push(`mobile: ${e.message}`));
    await page.addInitScript(() => {
      window.__haptics = [];
      window.AceNative = { haptic: (k) => window.__haptics.push(k) };
    });

    await page.goto(origin);
    await page.waitForSelector('#connection[data-state="live"]');
    await page.click("#historyButton");
    await page.click("#terminalButton");
    await page.waitForSelector(mount + " .xterm-rows");
    const id = await page.getAttribute(mount, "data-terminal-id");

    await sendInput(
      origin,
      id,
      "printf '\\033[3J\\033[2J\\033[H'; " +
        "for i in $(seq 1 55); do printf 'MOB-%02d token_%02d extra_word\\r\\n' $i $i; done; printf 'MOB_RE''ADY\\r\\n'\n",
    );
    await waitLine(page, "MOB_READY");
    await page.evaluate(() => document.activeElement?.blur());
    await pause(120);

    const cdp = await ctx.newCDPSession(page);
    const touch = (type, x, y) =>
      cdp.send("Input.dispatchTouchEvent", {
        type,
        touchPoints: type === "touchEnd" ? [] : [{ x: Math.round(x), y: Math.round(y), id: 1 }],
      });

    // Long-press on "token_50" selects the word, fires haptic, shows handles, keeps keyboard closed.
    const tok50 = await rangeForSubstring(page, "token_50");
    assert.ok(tok50, "located token_50");
    await touch("touchStart", tok50.x + tok50.width / 2, tok50.y + tok50.height / 2);
    await pause(460);
    await touch("touchEnd", 0, 0);

    await page.waitForSelector("#termSelStart:not([hidden])");
    await page.waitForSelector("#termSelEnd:not([hidden])");
    await page.waitForSelector("#termSelectCopyBtn:not([hidden])");
    const afterLp = await page.evaluate(() => ({
      focused: document.activeElement?.classList.contains("xterm-helper-textarea"),
      haptics: window.__haptics.length,
      meta: document.querySelector("#termSelectMeta")?.textContent,
    }));
    assert.equal(afterLp.focused, false, "long-press must not summon the mobile keyboard");
    assert.ok(afterLp.haptics >= 1, "long-press triggers haptic feedback");
    assert.equal(afterLp.meta, "8 chars", "long-press selected token_50 (8 chars)");

    // Drag end handle down to include MOB-52 extra_word -> multi-line selection expands cleanly!
    const endHandleBox = await page.locator("#termSelEnd").boundingBox();
    const extra52 = await rangeForSubstring(page, "MOB-52 token_52 extra_word");
    assert.ok(endHandleBox && extra52, "located end handle and MOB-52");
    const hx0 = endHandleBox.x + endHandleBox.width / 2;
    const hy0 = endHandleBox.y + endHandleBox.height / 2;
    const dy = (extra52.y + extra52.height / 2) - (tok50.y + tok50.height / 2);
    const dx = (extra52.x + extra52.width) - (tok50.x + tok50.width);
    await touch("touchStart", hx0, hy0);
    for (let s = 1; s <= 8; s++) {
      await touch("touchMove", hx0 + (dx * s) / 8, hy0 + (dy * s) / 8);
      await pause(16);
    }
    await touch("touchEnd", 0, 0);
    await pause(80);

    await page.evaluate(() => navigator.clipboard.writeText(""));
    await page.tap("#termSelectCopyBtn");
    await pause(80);
    const handleCopied = await page.evaluate(() => navigator.clipboard.readText());
    assert.ok(
      handleCopied.includes("token_50") && handleCopied.includes("MOB-51") && handleCopied.includes("MOB-52"),
      `dragging end handle should select across lines, got: ${JSON.stringify(handleCopied)}`,
    );
    assert.equal(await page.locator("#termSelOverlay").isVisible(), false, "Copy clears handles");

    // Long-press then short tap outside clears selection WITHOUT summoning the keyboard; second tap focuses!
    const tok48 = await rangeForSubstring(page, "token_48");
    await touch("touchStart", tok48.x + tok48.width / 2, tok48.y + tok48.height / 2);
    await pause(460);
    await touch("touchEnd", 0, 0);
    await page.waitForSelector("#termSelStart:not([hidden])");

    const tok45 = await rangeForSubstring(page, "token_45");
    await touch("touchStart", tok45.x + 10, tok45.y + tok45.height / 2);
    await pause(40);
    await touch("touchEnd", 0, 0);
    await page.waitForSelector("#termSelOverlay", { state: "hidden" });
    const focusedAfterDismiss = await page.evaluate(() =>
      document.activeElement?.classList.contains("xterm-helper-textarea"),
    );
    assert.equal(focusedAfterDismiss, false, "tap to dismiss handle selection must keep keyboard closed");

    await pause(480);
    await page.tap("#termStage");
    const focusedAfterSecondTap = await page.evaluate(() =>
      document.activeElement?.classList.contains("xterm-helper-textarea"),
    );
    assert.equal(focusedAfterSecondTap, true, "next tap focuses terminal normally");
    await page.evaluate(() => document.activeElement?.blur());

    // Long-press + immediate drag upward into edge auto-scroll reveals earlier scrollback and extends selection!
    const topBefore = await page.locator(mount).evaluate((el) => el.scrollTop);
    const stageRect = await page.locator("#termStage").boundingBox();
    const tok44 = await rangeForSubstring(page, "token_44");
    await touch("touchStart", tok44.x + tok44.width / 2, tok44.y + tok44.height / 2);
    await pause(450);
    for (let s = 1; s <= 6; s++) {
      await touch("touchMove", tok44.x + 10, tok44.y - ((tok44.y - (stageRect.y + 4)) * s) / 6);
      await pause(25);
    }
    await pause(320);
    await touch("touchEnd", 0, 0);
    const topAfter = await page.locator(mount).evaluate((el) => el.scrollTop);
    assert.ok(topAfter < topBefore, `long-press drag near top edge should auto-scroll (${topBefore} -> ${topAfter})`);
    await page.tap("#termSelectDoneBtn");

    // Select mode on mobile in a mouse-tracking TUI app: single-finger drag selects text directly.
    await sendInput(origin, id, "printf '\\033[?1000h\\033[?1006h'\n");
    await pause(120);
    const firstVis = await page.locator(mount + " .xterm-rows > div").nth(2).boundingBox();
    const firstVisText = (await page.locator(mount + " .xterm-rows > div").nth(2).innerText()).trim();
    assert.ok(firstVis && firstVisText.startsWith("MOB-"), "located visible MOB line");

    await page.tap("#termSelectBtn");
    assert.equal(await page.getAttribute("#termSelectBtn", "aria-pressed"), "true");
    await touch("touchStart", firstVis.x + 2, firstVis.y + firstVis.height / 2);
    for (let s = 1; s <= 6; s++) {
      await touch("touchMove", firstVis.x + 2 + s * 22, firstVis.y + firstVis.height / 2);
      await pause(16);
    }
    await touch("touchEnd", 0, 0);
    await page.waitForSelector("#termSelectCopyBtn:not([hidden])");
    await page.evaluate(() => navigator.clipboard.writeText(""));
    await page.tap("#termSelectCopyBtn");
    await pause(80);
    const modeCopied = await page.evaluate(() => navigator.clipboard.readText());
    assert.ok(modeCopied.startsWith("MOB-"), `Select mode touch drag copied text, got: ${JSON.stringify(modeCopied)}`);

    await sendInput(origin, id, "printf '\\033[?1006l\\033[?1000l'\n");
    await page.click("#termCloseBtn");
    await ctx.close();
    console.log("PASS mobile long-press, handles, cross-line drag, edge auto-scroll, tap-dismiss, and TUI Select mode");
  }

  assert.deepEqual(errors, []);
  console.log("PASS all workspace TTY text selection checks");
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
