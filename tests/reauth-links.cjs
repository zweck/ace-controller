// Real local ACE daemon and fixture provider CLI. No outside sites or devices.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, rmSync, writeFileSync } = require("node:fs");
const { createServer } = require("node:net");
const { join } = require("node:path");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const dir = mkdtempSync("/tmp/ace-reauth-links-");
const bin = process.env.ACE_TEST_BIN || "./target/debug/ace";
const authUrl = "https://example.invalid/console/device?user_code=NJWF-FVWR&client_id=testclient12";
const osc8Url = "https://example.invalid/oauth/osc8";
const boxUrl = "https://example.invalid/login/box";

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

async function openProviderReauth(page, label) {
  if (await page.locator("#history").evaluate((el) => el.inert)) {
    await page.click("#historyButton");
  }
  await page.click("#panelButton");
  await page.waitForFunction(() => document.querySelector("#panelRoot").classList.contains("open"));
  await page.click('#panelTabs [data-view="host"]');
  await page.waitForFunction(() => document.querySelector("#view-host").classList.contains("active"));
  await page.click("#hostList [aria-current]");
  const btn = page.locator(`#providersList button.reauth-btn[aria-label="Re-authenticate ${label}"]`);
  await btn.waitFor({ state: "visible" });
  await btn.click();
  await page.waitForSelector('#conversation[data-mode="terminal"]');
}

async function test() {
  mkdirSync(join(dir, "home"), { recursive: true });
  writeFileSync(join(dir, "home", "providers.json"), "{}");

  // Fake opencode binary: responds to --version and emits OpenCode-style auth prompt
  // followed by periodic spinner frames while waiting for stdin/exit.
  writeFileSync(
    join(dir, "opencode"),
    `#!/usr/bin/env node
if (process.argv.includes("--version")) {
  console.log("opencode 1.0.0-test");
  process.exit(0);
}
if (process.argv[2] === "auth" && process.argv[3] === "login") {
  process.stdout.write("\\x1b[32m◇\\x1b[39m  Authorization started\\r\\n");
  process.stdout.write("\\x1b[34m●\\x1b[39m  Enter code: NJWF-FVWR\\r\\n");
  process.stdout.write("\\x1b[34m●\\x1b[39m  ${authUrl}\\r\\n");
  process.stdout.write("\\x1b[32m◇\\x1b[39m  Waiting for authorization...\\r\\n");
  let ticks = 0;
  const frames = ["◒", "◐", "◓", "◑"];
  const timer = setInterval(() => {
    ticks++;
    process.stdout.write("\\r\\x1b[35m" + frames[ticks % frames.length] + "\\x1b[39m  Waiting (" + ticks + ")");
    if (ticks >= 40) {
      clearInterval(timer);
      process.exit(0);
    }
  }, 60);
  process.stdin.on("data", () => {
    clearInterval(timer);
    process.stdout.write("\\r\\n\\x1b[32m◆\\x1b[39m  Connected\\r\\n");
    process.exit(0);
  });
  return;
}
process.exit(0);
`,
    { mode: 0o700 },
  );

  const port = Number(process.env.ACE_TEST_PORT || (await freePort()));
  const origin = `http://127.0.0.1:${port}`;
  host = spawn(
    bin,
    ["daemon", "--host", "127.0.0.1", "--port", String(port), "--workspace", dir, "--no-qr"],
    {
      env: {
        ...process.env,
        SHELL: "/bin/sh",
        HOME: dir,
        ACE_HOME: join(dir, "home"),
        PATH: `${dir}:${process.env.PATH}`,
        ACE_NO_DESKTOP_NOTIFY: "1",
        ACE_NO_VOICE_DISCOVERY: "1",
      },
      stdio: ["ignore", "ignore", "inherit"],
    },
  );
  for (let i = 0; i < 100; i++) {
    assert.equal(host.exitCode, null);
    if ((await fetch(`${origin}/api/health`).catch(() => null))?.ok) break;
    await pause(50);
  }
  assert.ok((await fetch(`${origin}/api/health`)).ok, "daemon healthy");

  browser = await chromium.launch({
    executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
    env: { ...process.env, XDG_CONFIG_HOME: join(dir, "xdg-config") },
    args: ["--no-sandbox", "--no-proxy-server"],
  });

  const errors = [];

  // 1. Desktop browser: Open sign-in opens a new tab with noopener and survives streaming output.
  {
    const ctx = await browser.newContext({ viewport: { width: 1280, height: 820 }, serviceWorkers: "block" });
    await ctx.route("https://example.invalid/**", (route) =>
      route.fulfill({ contentType: "text/html", body: "<h1>Device Auth</h1>" }),
    );
    const page = await ctx.newPage();
    page.setDefaultTimeout(10000);
    page.on("pageerror", (e) => errors.push(`desktop: ${e.message}`));

    await page.goto(origin);
    await page.waitForSelector('#connection[data-state="live"]');
    await openProviderReauth(page, "OpenCode");

    const openBtn = page.locator("#termAuthBanner a", { hasText: "Open sign-in" });
    await openBtn.waitFor({ state: "visible" });
    assert.equal(await openBtn.getAttribute("href"), authUrl);
    assert.equal(await openBtn.getAttribute("target"), "_blank");
    assert.equal(await openBtn.getAttribute("rel"), "noopener noreferrer");
    assert.ok(await page.locator("#termAuthBanner button", { hasText: "Copy NJWF-FVWR" }).isVisible());

    // Confirm streaming spinner ticks do NOT destroy and replace the Open sign-in anchor.
    await page.evaluate(() => {
      window.__savedAuthLink = document.querySelector("#termAuthBanner a");
    });
    await page.waitForFunction(() => {
      const rows = document.querySelector("#termStage .term-mount:not([hidden]) .xterm-rows");
      return rows && /Waiting \(\d+\)/.test(rows.innerText);
    });
    const sameNode = await page.evaluate(
      () => document.querySelector("#termAuthBanner a") === window.__savedAuthLink,
    );
    assert.equal(sameNode, true, "auth banner link must remain stable across PTY output ticks");

    const popupPromise = ctx.waitForEvent("page");
    await openBtn.click();
    const popup = await popupPromise;
    await popup.waitForLoadState();
    assert.equal(popup.url(), authUrl);
    assert.equal(await popup.evaluate(() => window.opener), null);
    await popup.close();
    assert.equal(page.url(), `${origin}/`);

    await page.click("#termCloseBtn");
    await ctx.close();
    console.log("PASS desktop browser re-auth link, noopener tab, and DOM stability");
  }

  // 2. Android Direct & Standard WebView: Open sign-in routes through AceDirect.openWebLink
  //    (trusted tap only) and sets target="_self" when AceNative is present.
  {
    const ctx = await browser.newContext({
      viewport: { width: 384, height: 822 },
      hasTouch: true,
      isMobile: true,
      serviceWorkers: "block",
    });
    const page = await ctx.newPage();
    page.setDefaultTimeout(10000);
    page.on("pageerror", (e) => errors.push(`mobile: ${e.message}`));
    await page.addInitScript(() => {
      window.AceNative = { haptic() {} };
    });

    await page.goto(origin);
    await page.waitForSelector('#connection[data-state="live"]');
    await openProviderReauth(page, "OpenCode");

    const openBtn = page.locator("#termAuthBanner a", { hasText: "Open sign-in" });
    await openBtn.waitFor({ state: "visible" });
    assert.equal(await openBtn.getAttribute("href"), authUrl);
    assert.equal(await openBtn.getAttribute("target"), "_self");
    assert.equal(await openBtn.getAttribute("rel"), "noopener noreferrer");

    // Simulate Android Direct's offline bridge (blocks WebView loads, exposes AceDirect.openWebLink).
    await page.evaluate(() => {
      window.__openedLinks = [];
      window.AceDirect = { openWebLink: (u) => window.__openedLinks.push(u) };
    });

    // Untrusted synthetic click must be ignored for security parity with chat links.
    await openBtn.evaluate((a) => a.click());
    assert.deepEqual(await page.evaluate(() => window.__openedLinks), []);

    // Trusted user tap on the button label must hand the URL to AceDirect.openWebLink without navigating.
    await openBtn.locator("span").tap();
    assert.deepEqual(await page.evaluate(() => window.__openedLinks), [authUrl]);
    assert.equal(page.url(), `${origin}/`);

    // Clicking an inline URL rendered inside xterm (WebLinksAddon) must also route via AceDirect.openWebLink.
    const inlineLinkPos = await page.evaluate(() => {
      const rows = [...document.querySelectorAll("#termStage .term-mount:not([hidden]) .xterm-rows > div")];
      const row = rows.find((el) => el.textContent.includes("https://example.invalid/"));
      if (!row) return null;
      const r = row.getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
    });
    assert.ok(inlineLinkPos, "inline auth URL rendered in xterm");
    await page.mouse.move(inlineLinkPos.x, inlineLinkPos.y);
    await page.mouse.click(inlineLinkPos.x, inlineLinkPos.y);
    assert.deepEqual(await page.evaluate(() => window.__openedLinks), [authUrl, authUrl]);
    assert.equal(page.url(), `${origin}/`);

    // 3. URL extraction hardening (unsafe credentials, box borders, OSC-8) in a fresh workspace terminal.
    const prevTermId = await page.getAttribute("#termStage .term-mount:not([hidden])", "data-terminal-id");
    await page.click("#termNewBtn");
    await page.waitForFunction(
      (oldId) => {
        const el = document.querySelector("#termStage .term-mount:not([hidden])");
        return el && el.dataset.terminalId && el.dataset.terminalId !== oldId && el.querySelector(".xterm-rows");
      },
      prevTermId,
    );
    const termId = await page.getAttribute("#termStage .term-mount:not([hidden])", "data-terminal-id");
    assert.ok(termId && termId !== prevTermId, "workspace terminal created");
    const sendTerm = async (cmd) => {
      const res = await fetch(`${origin}/api/terminals/${termId}/input`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ data: `${cmd}\n` }),
      });
      assert.ok(res.ok, "terminal input ok");
    };

    // Unsafe credentialed URL must NOT produce an Open sign-in button.
    await sendTerm("printf 'cred: https://admin:secret@evil.invalid/login\\r\\n'");
    await page.waitForFunction(() =>
      document.querySelector("#termStage .term-mount:not([hidden]) .xterm-rows")?.innerText.includes("evil.invalid"),
    );
    assert.equal(await page.locator("#termAuthBanner a").count(), 0);

    // Box-drawing border immediately after URL must be excluded.
    await sendTerm(`printf '│ ${boxUrl}│\\r\\n'`);
    await page.waitForFunction((u) => document.querySelector("#termAuthBanner a")?.href === u, boxUrl);
    await page.locator("#termAuthBanner a").tap();
    assert.equal((await page.evaluate(() => window.__openedLinks)).at(-1), boxUrl);

    // OSC-8 hyperlink target must be extracted even when display text is not a URL.
    await sendTerm(`printf '\\033]8;;${osc8Url}\\007Sign in here\\033]8;;\\007\\r\\n'`);
    await page.waitForFunction((u) => document.querySelector("#termAuthBanner a")?.href === u, osc8Url);
    await page.locator("#termAuthBanner a").tap();
    assert.equal((await page.evaluate(() => window.__openedLinks)).at(-1), osc8Url);

    await page.click("#termCloseBtn");
    await ctx.close();
    console.log("PASS Android Direct openWebLink, Android/iOS _self target, and URL hardening");
  }

  assert.deepEqual(errors, []);
  console.log("PASS all re-auth link checks");
}

test()
  .catch((e) => {
    console.error(e);
    process.exitCode = 1;
  })
  .finally(async () => {
    await browser?.close();
    if (host?.exitCode === null) {
      host.kill();
      await once(host, "exit");
    }
    rmSync(dir, { recursive: true, force: true });
  });
