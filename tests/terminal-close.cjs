// Closing a workspace TTY permanently removes it on the host and across all
// connected clients, survives reloads, retries transient close failures on
// reconnect, and never pulls the user out of chat when closing from the sidebar.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { mkdtempSync, mkdirSync, writeFileSync, rmSync } = require("node:fs");
const { createServer } = require("node:net");
const { join } = require("node:path");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const dir = mkdtempSync("/tmp/ace-terminal-close-");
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

async function start(port) {
  const origin = "http://127.0.0.1:" + port;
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
    const res = await fetch(origin + "/api/metrics").catch(() => null);
    if (res?.ok) return origin;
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

async function waitLive(page) {
  await page.waitForSelector('#connection[data-state="live"]');
}

async function apiTerminals(origin) {
  const res = await fetch(origin + "/api/terminals");
  assert.ok(res.ok);
  return res.json();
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
  const mount = "#termStage .term-mount:not([hidden])";
  const ctxA = await browser.newContext({ viewport: { width: 1280, height: 820 }, serviceWorkers: "block" });
  const ctxB = await browser.newContext({ viewport: { width: 1280, height: 820 }, serviceWorkers: "block" });
  const pageA = await ctxA.newPage();
  const pageB = await ctxB.newPage();
  for (const [label, p] of [
    ["A", pageA],
    ["B", pageB],
  ]) {
    p.setDefaultTimeout(10000);
    p.on("pageerror", (e) => errors.push(`${label}: ${e.message}`));
  }

  await pageA.goto(origin);
  await pageB.goto(origin);
  await Promise.all([waitLive(pageA), waitLive(pageB)]);

  // 1. Closing a running TTY removes it on the host, syncs live to another client, and never comes back on reload.
  await pageA.click("#terminalButton");
  await pageA.waitForSelector(mount + " .xterm-rows");
  const id1 = await pageA.getAttribute(mount, "data-terminal-id");
  assert.ok(id1, "spawned running terminal");

  await pageB.waitForSelector(`.term-row[data-terminal-id="${id1}"]`);
  await pageB.click(`.term-row[data-terminal-id="${id1}"]`);
  await pageB.waitForSelector('#conversation[data-mode="terminal"]');

  const closeReq = pageA.waitForRequest((req) => req.url().endsWith(`/api/terminals/${id1}/close`));
  await pageA.click("#termCloseBtn");
  const sentBody = (await closeReq).postDataJSON();
  assert.equal(sentBody.remove, true, "client must send remove: true when closing a terminal");

  await pageA.waitForSelector('#conversation[data-mode="chat"]');
  await pageB.waitForSelector('#conversation[data-mode="chat"]');
  await pageB.waitForFunction((id) => !document.querySelector(`.term-row[data-terminal-id="${id}"]`), id1);
  assert.deepEqual(await apiTerminals(origin), [], "closed running terminal must be removed from daemon");

  await pageA.reload();
  await waitLive(pageA);
  await pause(250);
  assert.equal(await pageA.locator(".term-row").count(), 0, "closed running terminal must not return after reload");

  // 2. Closing a naturally-exited TTY removes it from host, syncs to other client, and never comes back on reload.
  await pageA.click("#terminalButton");
  await pageA.waitForSelector(mount + " .xterm-rows");
  const id2 = await pageA.getAttribute(mount, "data-terminal-id");
  await fetch(`${origin}/api/terminals/${id2}/input`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ data: "exit 0\n" }),
  });
  await pageA.waitForFunction(() => document.querySelector("#termCwd")?.textContent.includes("Exited (0)"));
  await pageB.waitForSelector(`.term-row[data-terminal-id="${id2}"]`);

  await pageA.click("#termBackBtn");
  await pageA.waitForSelector('#conversation[data-mode="chat"]');
  await pageA.locator(`.term-row[data-terminal-id="${id2}"] + .term-row-close`).click();
  await pageA.waitForFunction((id) => !document.querySelector(`.term-row[data-terminal-id="${id}"]`), id2);
  await pageB.waitForFunction((id) => !document.querySelector(`.term-row[data-terminal-id="${id}"]`), id2);
  assert.deepEqual(await apiTerminals(origin), [], "closed exited terminal must be removed from daemon");

  await pageA.reload();
  await waitLive(pageA);
  await pause(250);
  assert.equal(await pageA.locator(".term-row").count(), 0, "closed exited terminal must not return after reload");

  // 3. Legacy empty-body close ({}) also removes the terminal on the host and notifies clients.
  await pageA.click("#terminalButton");
  await pageA.waitForSelector(mount + " .xterm-rows");
  const id3 = await pageA.getAttribute(mount, "data-terminal-id");
  await pageB.waitForSelector(`.term-row[data-terminal-id="${id3}"]`);
  const legacyRes = await fetch(`${origin}/api/terminals/${id3}/close`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: "{}",
  });
  assert.ok(legacyRes.ok);
  await pageA.waitForSelector('#conversation[data-mode="chat"]');
  await pageA.waitForFunction((id) => !document.querySelector(`.term-row[data-terminal-id="${id}"]`), id3);
  await pageB.waitForFunction((id) => !document.querySelector(`.term-row[data-terminal-id="${id}"]`), id3);
  assert.deepEqual(await apiTerminals(origin), []);

  // 4. Transient close failure retries automatically and cleans up the daemon so reload never resurrects it.
  await pageA.click("#terminalButton");
  await pageA.waitForSelector(mount + " .xterm-rows");
  const id4 = await pageA.getAttribute(mount, "data-terminal-id");
  let failedOnce = false;
  await pageA.route(`**/api/terminals/${id4}/close`, async (route) => {
    if (!failedOnce) {
      failedOnce = true;
      await route.fulfill({ status: 503, contentType: "application/json", body: '{"error":"offline"}' });
      return;
    }
    await route.continue();
  });
  await pageA.click("#termCloseBtn");
  await pageA.waitForSelector('#conversation[data-mode="chat"]');
  assert.equal(failedOnce, true, "first close attempt hit simulated 503");

  // Backoff retry should succeed within a couple seconds and remove id4 from the daemon.
  for (let i = 0; i < 60; i++) {
    if ((await apiTerminals(origin)).length === 0) break;
    await pause(100);
  }
  assert.deepEqual(await apiTerminals(origin), [], "transient close failure must retry and remove terminal");
  await pageA.unroute(`**/api/terminals/${id4}/close`);
  await pageA.reload();
  await waitLive(pageA);
  await pause(250);
  assert.equal(await pageA.locator(".term-row").count(), 0, "retried close must stay gone after reload");

  // 5. Closing a previously-active terminal from the sidebar while in chat mode must keep chat visible.
  await pageA.click("#terminalButton");
  await pageA.waitForSelector(mount + " .xterm-rows");
  const id5a = await pageA.getAttribute(mount, "data-terminal-id");
  await pageA.click("#termNewBtn");
  await pageA.waitForFunction(
    (oldId) => {
      const el = document.querySelector("#termStage .term-mount:not([hidden])");
      return el && el.dataset.terminalId && el.dataset.terminalId !== oldId;
    },
    id5a,
  );
  const id5b = await pageA.getAttribute(mount, "data-terminal-id");
  await pageA.click("#termBackBtn");
  await pageA.waitForSelector('#conversation[data-mode="chat"]');

  // Close the previously active terminal (id5b) from the sidebar while in chat mode.
  await pageA.locator(`.term-row[data-terminal-id="${id5b}"] + .term-row-close`).click();
  await pageA.waitForFunction((id) => !document.querySelector(`.term-row[data-terminal-id="${id}"]`), id5b);
  assert.equal(
    await pageA.getAttribute("#conversation", "data-mode"),
    "chat",
    "closing a terminal from the sidebar while in chat must not pull user into another terminal",
  );
  // Clean up remaining terminal id5a.
  await pageA.locator(`.term-row[data-terminal-id="${id5a}"] + .term-row-close`).click();
  await pageA.waitForFunction(() => document.querySelectorAll(".term-row").length === 0);
  assert.deepEqual(await apiTerminals(origin), []);

  assert.deepEqual(errors, []);
  await ctxA.close();
  await ctxB.close();
  console.log("PASS terminal close permanently removes running/exited sessions, syncs across clients, retries failures, and stays in chat");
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
