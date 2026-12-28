// End-to-end verification that the transcript scrolls behind the floating
// frosted header across desktop, mobile, light/dark, and short viewports,
// while yielding cleanly whenever any banner (permissions, screen handoff,
// context loop, or future top banner) is visible between the header and
// transcript.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { randomUUID } = require("node:crypto");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, rmSync, writeFileSync } = require("node:fs");
const { tmpdir } = require("node:os");
const { join } = require("node:path");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const dir = mkdtempSync(join(tmpdir(), "ace-header-scroll-"));
const port = Number(process.env.ACE_TEST_PORT || 17961);
const origin = "http://127.0.0.1:" + port;
const bin = process.env.ACE_TEST_BIN || "./target/debug/ace";

const fixtureCli = `#!/usr/bin/env node
const lines = Array.from(
  { length: 40 },
  (_, i) => "Line " + (i + 1) + ": verification transcript content scrolling behind the frosted top bar.",
).join("\\n\\n");
console.log(lines);
`;

async function api(path, body, method = body === undefined ? "GET" : "POST") {
  const res = await fetch(origin + "/api/" + path, {
    method,
    headers: body === undefined ? {} : { "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!res.ok) throw Error(`${method} ${path} -> ${res.status}: ${await res.text()}`);
  return res.json();
}

async function run() {
  const aceHome = join(dir, ".ace");
  const wsDir = join(dir, "workspace");
  mkdirSync(aceHome, { recursive: true });
  mkdirSync(wsDir, { recursive: true });
  writeFileSync(join(dir, "echo-cli"), fixtureCli, { mode: 0o755 });
  writeFileSync(
    join(aceHome, "providers.json"),
    JSON.stringify({
      echo: { provider: "custom", label: "Echo", command: ["echo-cli"] },
    }),
  );

  let daemon, browser;
  const pageErrors = [];
  try {
    daemon = spawn(bin, ["daemon", "--host", "127.0.0.1", "--port", String(port), "--no-qr"], {
      env: {
        ...process.env,
        HOME: dir,
        TMPDIR: dir,
        ACE_HOME: aceHome,
        PATH: dir + ":" + process.env.PATH,
        ACE_NO_DESKTOP_NOTIFY: "1",
        ACE_NO_VOICE_DISCOVERY: "1",
      },
      stdio: ["ignore", "pipe", "pipe"],
    });
    let stderr = "";
    daemon.stderr.on("data", (d) => { stderr += d.toString(); });
    for (let i = 0; i < 80; i++) {
      try {
        const res = await fetch(origin + "/api/health");
        if (res.ok) break;
      } catch {}
      if (daemon.exitCode !== null) throw Error("daemon exited early: " + stderr);
      await pause(100);
    }

    const ws = await api("workspaces", { name: "HeaderScroll", path: wsDir });
    const chat = await api("chats", {
      workspace_id: ws.id,
      title: "Scroll Behind Header",
      provider: "custom",
      launcher: "echo",
      completion_check: false,
    });
    await api(`chats/${chat.id}/messages`, {
      text: "Generate a long reply to verify scroll behind header.",
      provider: "custom",
      launcher: "echo",
      request_id: randomUUID(),
    });
    let ready = false;
    for (let i = 0; i < 100; i++) {
      const data = await api(`chats/${chat.id}/messages`);
      const msgs = data.messages || data;
      const reply = msgs.find((m) => m.role === "assistant");
      if (reply && reply.status === "completed") {
        ready = true;
        break;
      }
      if (reply && reply.status === "failed") {
        throw Error("Fixture assistant failed: " + reply.error);
      }
      await pause(100);
    }
    assert.equal(ready, true, "Timed out waiting for fixture assistant reply");

    browser = await chromium.launch({
      executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
      args: ["--no-sandbox"],
    });

    const cases = [
      { label: "desktop-dark", viewport: { width: 1280, height: 820 }, colorScheme: "dark" },
      { label: "desktop-light", viewport: { width: 1280, height: 820 }, colorScheme: "light" },
      { label: "mobile-dark", viewport: { width: 390, height: 844 }, colorScheme: "dark" },
      { label: "short-viewport", viewport: { width: 360, height: 480 }, colorScheme: "dark" },
    ];

    for (const c of cases) {
      const ctx = await browser.newContext({ viewport: c.viewport, colorScheme: c.colorScheme });
      const page = await ctx.newPage();
      page.on("pageerror", (err) => pageErrors.push(`${c.label}: ${err.message}`));

      await page.goto(origin, { waitUntil: "domcontentloaded" });
      await page.waitForSelector(".top-bar");
      if (c.viewport.width < 1080) {
        await page.click("#historyButton");
      }
      await page.locator(".history-row", { hasText: "Scroll Behind Header" }).first().click();
      await page.waitForSelector("#view-prism.thread #messages article.assistant");
      await page.waitForFunction(() => {
        const view = document.querySelector("#view-prism");
        const bar = document.querySelector(".top-bar");
        const scroller = document.querySelector("#scrollback");
        return view && bar && scroller &&
          !view.classList.contains("entering-thread") &&
          !scroller.getAnimations().length &&
          scroller.style.getPropertyValue("--bar-height") === bar.offsetHeight + "px" &&
          scroller.scrollHeight > scroller.clientHeight + 160;
      });

      const res = await page.evaluate(() => {
        const bar = document.querySelector(".top-bar");
        const scroller = document.querySelector("#scrollback");
        const first = document.querySelector("#messages article");
        scroller.scrollTop = 0;

        const barRect = bar.getBoundingClientRect();
        const scrollerRect = scroller.getBoundingClientRect();
        const firstRect = first.getBoundingClientRect();
        const barCs = getComputedStyle(bar);
        const scrollCs = getComputedStyle(scroller);
        const blur = barCs.backdropFilter || barCs.webkitBackdropFilter || "";

        scroller.scrollTop = 180;
        const scrolledBarTop = bar.getBoundingClientRect().top;
        const scrolledFirstTop = first.getBoundingClientRect().top;
        const hitUnderBar = bar.contains(
          document.elementFromPoint(Math.round(barRect.left + 20), Math.round(barRect.top + barRect.height / 2)),
        );

        const bannerChecks = {};
        for (const id of ["permissionBanner", "handoffHostBanner", "contextLoopBanner"]) {
          const banner = document.getElementById(id);
          const wasHidden = banner.hidden;
          banner.hidden = false;
          const bRect = banner.getBoundingClientRect();
          const shownTop = scroller.getBoundingClientRect().top;
          const shownMargin = getComputedStyle(scroller).marginTop;
          banner.hidden = true;
          const restoredTop = scroller.getBoundingClientRect().top;
          bannerChecks[id] = {
            wasHidden,
            shownBelowBanner: shownTop >= bRect.bottom - 1,
            shownMarginZero: shownMargin === "0px",
            restoredBehindHeader: Math.abs(restoredTop - barRect.top) <= 1,
          };
        }

        // Verify resilience against a future banner inserted between .top-bar and .views.
        const extra = document.createElement("div");
        extra.id = "futureBannerTest";
        extra.hidden = true;
        extra.style.height = "36px";
        extra.style.flex = "none";
        document.querySelector(".views").before(extra);
        const hiddenExtraTop = scroller.getBoundingClientRect().top;
        extra.hidden = false;
        const shownExtraTop = scroller.getBoundingClientRect().top;
        const shownExtraBottom = extra.getBoundingClientRect().bottom;
        extra.remove();
        const afterRemoveTop = scroller.getBoundingClientRect().top;

        return {
          barInset: barRect.left >= 5 && barRect.top >= 5 && innerWidth - barRect.right >= 5,
          barRadius: parseFloat(barCs.borderRadius),
          hasBlur: blur.includes("blur("),
          scrollsBehindHeader: scrollerRect.top <= barRect.top + 1 && Math.abs(scrollerRect.top - barRect.top) <= 1,
          firstClearsHeaderAtTop: firstRect.top >= barRect.bottom - 1,
          barStaysFixedOnScroll: Math.abs(scrolledBarTop - barRect.top) < 1,
          firstMovesBehindHeader: scrolledFirstTop < barRect.bottom,
          hitUnderBar,
          negativeMarginTop: parseFloat(scrollCs.marginTop) < -40,
          paddingClearsHeader: parseFloat(scrollCs.paddingTop) >= bar.offsetHeight,
          topFadeStart: scrollCs.getPropertyValue("--top-fade-start").trim(),
          topFadeEnd: scrollCs.getPropertyValue("--top-fade-end").trim(),
          bannerChecks,
          futureBannerResilient:
            Math.abs(hiddenExtraTop - barRect.top) <= 1 &&
            shownExtraTop >= shownExtraBottom - 1 &&
            Math.abs(afterRemoveTop - barRect.top) <= 1,
        };
      });

      assert.equal(res.barInset, true, `${c.label}: top-bar should stay inset`);
      assert.ok(res.barRadius >= 18, `${c.label}: top-bar border-radius >= 18, got ${res.barRadius}`);
      assert.equal(res.hasBlur, true, `${c.label}: top-bar should have backdrop blur`);
      assert.equal(res.scrollsBehindHeader, true, `${c.label}: #scrollback should align to top-bar top edge`);
      assert.equal(res.firstClearsHeaderAtTop, true, `${c.label}: first message should start below top-bar`);
      assert.equal(res.barStaysFixedOnScroll, true, `${c.label}: top-bar should not move while scrolling`);
      assert.equal(res.firstMovesBehindHeader, true, `${c.label}: scrolled message should pass behind top-bar`);
      assert.equal(res.hitUnderBar, true, `${c.label}: top-bar should stay above scrolled messages`);
      assert.equal(res.negativeMarginTop, true, `${c.label}: #scrollback should pull up with negative margin-top`);
      assert.equal(res.paddingClearsHeader, true, `${c.label}: #scrollback padding-top should clear top-bar`);
      assert.equal(res.topFadeStart, "6px", `${c.label}: --top-fade-start should be 6px`);
      assert.equal(res.topFadeEnd, "28px", `${c.label}: --top-fade-end should be 28px`);
      for (const [id, chk] of Object.entries(res.bannerChecks)) {
        assert.deepEqual(
          chk,
          { wasHidden: true, shownBelowBanner: true, shownMarginZero: true, restoredBehindHeader: true },
          `${c.label}: banner ${id} toggle mismatch: ${JSON.stringify(chk)}`,
        );
      }
      assert.equal(res.futureBannerResilient, true, `${c.label}: future banner resilience failed`);
      await ctx.close();
    }

    assert.deepEqual(pageErrors, [], "Unexpected page errors: " + pageErrors.join("; "));
    console.log("PASS header-scroll E2E (desktop/mobile/light/short, blur, scroll-behind, banner yield & restore)");
  } finally {
    if (browser) await browser.close();
    if (daemon) {
      daemon.kill("SIGTERM");
      await Promise.race([once(daemon, "exit"), pause(2000)]);
    }
    rmSync(dir, { recursive: true, force: true });
  }
}

run().catch((err) => {
  console.error(err);
  process.exit(1);
});
