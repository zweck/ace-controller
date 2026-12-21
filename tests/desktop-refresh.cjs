// Isolated host + Chromium, with a real service worker. Optionally supply an
// earlier refresh-capable build via ACE_TEST_BEFORE_BIN for a two-build test.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { randomUUID } = require("node:crypto");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, rmSync, writeFileSync } = require("node:fs");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");
const dir = mkdtempSync("/tmp/ace-refresh-");
const port = process.env.ACE_TEST_PORT || "17879";
const origin = "http://127.0.0.1:" + port;
const bin = process.env.ACE_TEST_BIN || "./target/debug/ace";
const before = process.env.ACE_TEST_BEFORE_BIN;
let host, browser;

async function api(path, data) {
  const response = await fetch(origin + "/api/" + path, {
    method: data ? "POST" : "GET",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(data),
  });
  assert.ok(response.ok, path + " " + response.status);
  return response.json();
}

async function start(binary) {
  host = spawn(binary, ["daemon", "--host", "127.0.0.1", "--port", port, "--workspace", dir, "--no-qr"], {
    env: {
      ...process.env, HOME: dir, ACE_HOME: dir + "/home", PATH: dir + ":" + process.env.PATH,
      ACE_NO_DESKTOP_NOTIFY: "1", ACE_NO_VOICE_DISCOVERY: "1",
    },
    stdio: "ignore",
  });
  for (let i = 0; i < 100; i++) {
    assert.equal(host.exitCode, null);
    const res = await fetch(origin + "/api/metrics").catch(() => null);
    if (res?.ok) {
      const revision = res.headers.get("x-ace-ui");
      assert.match(revision, /^[0-9a-f]{64}$/);
      return revision;
    }
    await pause(50);
  }
  throw Error("Startup timeout");
}
async function stop() {
  if (host?.exitCode === null) {
    host.kill();
    await once(host, "exit");
  }
}

async function run() {
  mkdirSync(dir + "/home");
  writeFileSync(dir + "/fixture", '#!/bin/sh\n[ "$1" = --version ] && exit 0\nwhile [ ! -f release ]; do sleep 0.1; done\necho finished\n', { mode: 0o700 });
  writeFileSync(dir + "/home/providers.json", JSON.stringify({
    fixture: { provider: "custom", label: "Test", command: ["fixture"] },
  }));
  const original = await start(before || bin);
  const target = { provider: "custom", launcher: "fixture" };
  const chat = await api("chats", { ...target, title: "Keep this context", completion_check: false });
  const other = await api("chats", { ...target, title: "Background task", completion_check: false });
  let draft = "Keep this line\nUnsent edit ✨";
  const key = "ace.draft." + chat.id;
  browser = await chromium.launch({ executablePath: process.env.CHROMIUM || "/usr/bin/chromium", args: ["--no-sandbox"] });
  const page = await browser.newPage({ viewport: { width: 1360, height: 840 } });
  page.setDefaultTimeout(25000);
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));
  let loads = 0;
  page.on("framenavigated", (frame) => { if (frame === page.mainFrame()) loads++; });
  await page.addInitScript(({ id, key, draft, simulate }) => {
    if (sessionStorage.seeded) return;
    sessionStorage.seeded = "1";
    localStorage.setItem("ace.active", id);
    localStorage.setItem(key, draft);
    localStorage.setItem(key + ".dictated", "1");
    localStorage.setItem(key + ".task", JSON.stringify({ task: "new" }));
    // When only one build is available, simulate an older cached navigation
    // by changing the stamp once before the deferred module starts.
    if (simulate) document.addEventListener("readystatechange", () => {
      document.querySelector('meta[name="ace-ui"]').content = "a".repeat(64);
    }, { once: true });
  }, { id: chat.id, key, draft, simulate: !before });
  const ready = () => page.waitForFunction(() =>
    document.querySelector("#connection").dataset.state === "live" && !document.querySelector("#attachBtn").disabled);
  const version = () => page.locator('meta[name="ace-ui"]').getAttribute("content");
  const check = () => page.waitForResponse(origin + "/api/metrics");
  await page.goto(origin);
  await ready();
  await page.waitForFunction(() => !!navigator.serviceWorker.controller);
  const loaded = await version();
  if (before) assert.equal(loaded, original);
  else assert.notEqual(loaded, original);
  const space = await page.evaluate(() => localStorage.getItem("ace.workspace"));
  assert.equal(await page.inputValue("#draft"), draft);
  await page.setInputFiles("#fileUploadInput", { name: "keep.txt", mimeType: "text/plain", buffer: Buffer.from("Keep") });
  await page.waitForSelector(".att-chip.is-ready");
  await stop();
  await page.waitForSelector('#connection[data-state="offline"]');
  const updated = await start(bin);
  assert.notEqual(loaded, updated);
  await ready();
  assert.equal(await page.inputValue("#draft"), draft);
  await pause(15000);
  assert.equal(loads, 1);
  assert.equal(await page.locator(".att-chip.is-ready").count(), 1);
  console.log("PASS changed UI, offline reconnect, unsent attachment and draft");

  await page.click(".att-remove");
  await api("chats/" + other.id + "/messages", { ...target, text: "wait", request_id: randomUUID() });
  await pause(15000);
  assert.equal((await api("metrics")).active_agents, 1);
  assert.equal(loads, 1);
  writeFileSync(dir + "/release", "");
  await page.click("#terminalButton");
  await page.waitForSelector("#workspaceTerminal");
  await page.click("#termBackBtn");
  await pause(15000);
  assert.equal((await api("metrics")).active_agents, 0);
  assert.equal((await api("chats/" + other.id + "/messages")).at(-1).status, "completed");
  assert.equal((await api("terminals")).at(-1).status, "running");
  assert.equal(loads, 1);
  console.log("PASS background task finished and running terminal remained open");

  await page.click("#terminalButton");
  await page.click("#termCloseBtn");
  // Delay the final check while the user types. The old result must not
  // authorize navigation until the editor has gone idle again.
  await page.route(origin + "/api/metrics", async (route) => {
    const response = await route.fetch();
    await page.focus("#draft");
    await page.keyboard.press("Control+End");
    await page.keyboard.type(" saved");
    await route.fulfill({ response });
  }, { times: 1 });
  await check();
  draft += " saved";
  await pause(1000);
  assert.equal(loads, 1);
  assert.equal(await page.inputValue("#draft"), draft);
  await page.locator("#draft").evaluate((el) => el.setSelectionRange(5, 9));
  await page.waitForFunction((expected) => document.querySelector('meta[name="ace-ui"]').content === expected, updated);
  await ready();
  await page.waitForFunction(() => document.activeElement.id === "draft");
  assert.deepEqual(await page.locator("#draft").evaluate((el) => [
    el.value, el.selectionStart, el.selectionEnd, localStorage.getItem("ace.active"), localStorage.getItem("ace.workspace"),
    localStorage.getItem("ace.draft." + localStorage.getItem("ace.active") + ".dictated"),
  ]), [draft, 5, 9, chat.id, space, "1"]);
  assert.match(await page.innerText("#taskRecipient"), /Separate task/);
  assert.equal((await api("chats/" + chat.id + "/messages")).length, 0);
  await page.waitForFunction(async (revision) => {
    const cached = await caches.match("/");
    return cached && (await cached.text()).includes(revision);
  }, updated);
  assert.equal(loads, 2);
  console.log("PASS edit during update check, updated offline cache");
  console.log("PASS refreshed once, restored context, draft, speech flag, task recipient, focus and selection");
  await stop();
  await page.waitForSelector('#connection[data-state="offline"]');
  assert.equal(await start(bin), updated);
  await ready();
  await check();
  await pause(500);
  assert.equal(loads, 2);
  assert.deepEqual(errors, []);
  console.log("PASS same UI reconnect did not refresh");
}

run().catch((e) => {
  console.error(e);
  process.exitCode = 1;
}).finally(async () => {
  await browser?.close();
  await stop();
  rmSync(dir, { recursive: true, force: true });
});
