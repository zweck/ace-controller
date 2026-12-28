// Real local ACE daemon check for the new-chat Chorus hexagon icon canvas in dark, light, and active states.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, rmSync } = require("node:fs");
const { createServer } = require("node:net");
const { join } = require("node:path");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const dir = mkdtempSync("/tmp/ace-prism-icon-");
const bin = process.env.ACE_TEST_BIN || "./target/debug/ace";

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

async function test() {
  mkdirSync(join(dir, "home"), { recursive: true });
  mkdirSync(join(dir, "work"), { recursive: true });
  const port = Number(process.env.ACE_TEST_PORT || (await freePort()));
  const origin = `http://127.0.0.1:${port}`;
  host = spawn(
    bin,
    ["daemon", "--host", "127.0.0.1", "--port", String(port), "--workspace", join(dir, "work"), "--no-qr"],
    {
      env: {
        ...process.env,
        HOME: dir,
        ACE_HOME: join(dir, "home"),
        ACE_NO_DESKTOP_NOTIFY: "1",
        ACE_NO_VOICE_DISCOVERY: "1",
      },
      stdio: ["ignore", "ignore", "inherit"],
    },
  );
  for (let i = 0; i < 100; i++) {
    assert.equal(host.exitCode, null, "daemon exited early");
    if ((await fetch(`${origin}/api/health`).catch(() => null))?.ok) break;
    await pause(50);
  }
  assert.ok((await fetch(`${origin}/api/health`)).ok, "daemon healthy");

  browser = await chromium.launch({
    headless: true,
    executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
    env: { ...process.env, XDG_CONFIG_HOME: join(dir, "xdg-config") },
    args: ["--no-sandbox", "--no-proxy-server"],
  });

  const errors = [];
  const ctx = await browser.newContext({
    viewport: { width: 1280, height: 860 },
    colorScheme: "dark",
    reducedMotion: "reduce",
    serviceWorkers: "block",
  });
  const page = await ctx.newPage();
  page.setDefaultTimeout(10000);
  page.on("pageerror", (e) => errors.push(`pageerror: ${e.message}`));
  page.on("console", (m) => {
    if (m.type() === "error") errors.push(`console: ${m.text()}`);
  });

  await page.goto(origin, { waitUntil: "domcontentloaded" });
  await page.waitForSelector('#connection[data-state="live"]');
  await page.waitForSelector("#prismCanvas");
  await page.waitForTimeout(150);

  const sampleMark = () =>
    page.evaluate(() => {
      const canvas = document.getElementById("prismCanvas");
      const c = canvas.getContext("2d");
      const w = canvas.width;
      const h = canvas.height;
      const unit = Math.min(w, h) / 420;
      const cx = w * 0.5;
      const cy = h * 0.5;
      const px = (dx, dy) => {
        const x = Math.max(0, Math.min(w - 1, Math.round(cx + dx * unit)));
        const y = Math.max(0, Math.min(h - 1, Math.round(cy + dy * unit)));
        return Array.from(c.getImageData(x, y, 1, 1).data);
      };
      return {
        core: px(0, 10),
        topBlue: px(0, -105),
        leftViolet: px(-100, 80),
        rightCoral: px(100, 80),
        corner: Array.from(c.getImageData(2, 2, 1, 1).data),
        filter: getComputedStyle(canvas).filter,
      };
    });

  // 1. Dark mode renders the 3 overlapping Chorus hexagons (blue top, violet left, coral right, white core).
  const dark = await sampleMark();
  assert.ok(dark.core[0] > 235 && dark.core[1] > 235 && dark.core[2] > 235, `dark core ${dark.core}`);
  assert.ok(dark.topBlue[2] > dark.topBlue[0] + 50, `dark top lobe should be blue: ${dark.topBlue}`);
  assert.ok(dark.leftViolet[2] > dark.leftViolet[1] + 40 && dark.leftViolet[0] > 110, `dark left lobe should be violet: ${dark.leftViolet}`);
  assert.ok(dark.rightCoral[0] > dark.rightCoral[2] + 60, `dark right lobe should be coral: ${dark.rightCoral}`);
  assert.equal(dark.corner[3], 0, `outer corner should be transparent: ${dark.corner}`);

  // 2. Switching to light mode immediately updates to the native light Chorus palette (no legacy CSS filter).
  await page.emulateMedia({ colorScheme: "light" });
  await page.waitForTimeout(150);
  const light = await sampleMark();
  assert.equal(light.filter, "none", "light mode canvas should render natively without CSS filter");
  assert.ok(light.core[0] > 235 && light.core[1] > 235 && light.core[2] > 235, `light core ${light.core}`);
  assert.ok(light.topBlue[2] > light.topBlue[0] + 60, `light top lobe should be blue: ${light.topBlue}`);
  assert.ok(light.leftViolet[2] > light.leftViolet[1] + 50, `light left lobe should be violet: ${light.leftViolet}`);
  assert.ok(light.rightCoral[0] > light.rightCoral[2] + 80, `light right lobe should be coral: ${light.rightCoral}`);
  assert.notDeepEqual(light.topBlue, dark.topBlue, "light palette must differ from dark palette");

  // 3. Exercise every PrismRenderer state, spectrum input, tap ripple, and compact size with zero errors.
  await page.emulateMedia({ colorScheme: "dark", reducedMotion: "no-preference" });
  const stateResult = await page.evaluate(async () => {
    const { PrismRenderer } = await import("/prism.js");
    const canvas = document.createElement("canvas");
    canvas.style.width = "320px";
    canvas.style.height = "320px";
    document.body.appendChild(canvas);
    const r = new PrismRenderer(canvas);
    const bands = new Float32Array(16).fill(0.75);
    for (const st of ["idle", "listening", "thinking", "speaking", "looping", "error", "needs_approval"]) {
      r.setState(st);
      r.setWorking(st === "thinking");
      r.setSwarm(st === "looping");
      r.pushSpectrum(bands, 0.65);
      r.triggerSpeakingBurst(st === "speaking");
      r.triggerTap(0.25);
      r.stepPhysics(0.032);
      r.draw(false);
    }
    // Compact size settles cleanly without throwing
    canvas.style.width = "48px";
    canvas.style.height = "48px";
    r.resize();
    r.setState("idle");
    r.setWorking(false);
    r.setSwarm(false);
    r.triggerSpeakingBurst(false);
    r.renderStaticFrame();
    const ok = canvas.width > 0 && canvas.height > 0 && r.isCompact();
    r.cancelLoop();
    canvas.remove();
    return ok;
  });
  assert.equal(stateResult, true, "PrismRenderer states and compact mode should render cleanly");

  assert.deepEqual(errors, [], `unexpected browser errors: ${errors.join("; ")}`);
  console.log("PASS prism-icon dark/light/states");
}

test()
  .catch((err) => {
    console.error(err);
    process.exitCode = 1;
  })
  .finally(async () => {
    await browser?.close().catch(() => {});
    if (host && host.exitCode === null) {
      host.kill("SIGTERM");
      await once(host, "exit").catch(() => {});
    }
    rmSync(dir, { recursive: true, force: true });
  });
