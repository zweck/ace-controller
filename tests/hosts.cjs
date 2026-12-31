// Two temporary controllers. No provider is invoked or existing pairing used.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { mkdtempSync, rmSync } = require("node:fs");
const { once } = require("node:events");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const daemons = [];
const peer = process.env.ACE_TEST_PEER === "1";
let browser;
async function start(port) {
  const dir = mkdtempSync("/tmp/ace-host-test-");
  const url = "http://127.0.0.1:" + port;
  const env = { ...process.env, ACE_HOME: dir + "/home", ACE_NO_DESKTOP_NOTIFY: "1", ACE_NO_VOICE_DISCOVERY: "1" };
  for (const key of ["ACE_MESH_IP", "ACE_INTERNET", "ACE_INTERNET_BIND"]) delete env[key];
  const child = spawn(process.env.ACE_TEST_BIN || "./target/release-min/ace",
    ["daemon", "--host", "127.0.0.1", "--workspace", dir, "--no-qr", "--port", String(port)], {
      env,
      stdio: ["ignore", "ignore", "inherit"],
    });
  daemons.push({ dir, child });
  for (let retry = 0; retry < 60; retry++) {
    await pause(100);
    if (child.exitCode !== null) break;
    if ((await fetch(url + "/api/health").catch(() => null))?.ok) return url;
  }
  throw Error("Test controller failed to start");
}
async function resources(page, shot, requests) {
  const toggle = "#hostResources summary";
  const card = page.locator("#hostResources");
  await page.emulateMedia({ colorScheme: "dark" });
  assert.equal(requests.length, 0, "Opening settings must not sample the host");
  await page.click(toggle);
  await page.waitForFunction(() => document.querySelector("#resourceCpu strong").textContent.endsWith("%"));
  assert.match(await page.innerText("#resourceRam small"), /available/);
  assert.match(await page.innerText("#resourceDisk small"), /available/);
  await page.waitForSelector("#resourceDaemon");
  assert.match(await page.innerText("#resourceDaemon"), /iB/);
  if (peer) assert.equal(requests.length, 0, "Peer requests must stay on the data channel");
  else assert.equal(requests.length, 2, "One baseline and one CPU reading");
  await shot("resources-phone");
  for (const width of [320, 1280]) {
    await page.setViewportSize({ width, height: 822 });
    await page.waitForTimeout(380);
    assert(await card.evaluate(el => [el, ...el.querySelectorAll(".resource-row")].every(row =>
      row.scrollWidth <= row.clientWidth)));
  }
  await page.emulateMedia({ colorScheme: "light" });
  await page.waitForTimeout(320);
  await shot("resources-desktop");
  await page.emulateMedia({ colorScheme: "dark" });
  await page.setViewportSize({ width: 384, height: 822 });
  if (!peer) {
    await page.waitForResponse("**/api/host/resources", { timeout: 8000 });
    assert.equal(requests.length, 3);
    assert(requests[2] - requests[1] >= 4900, "Refresh rate is at most once per five seconds");
    await page.evaluate(() => {
      Object.defineProperty(document, "hidden", { configurable: true, value: true });
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await pause(5250);
    assert.equal(requests.length, 3, "Background tabs stop sampling");
    await page.evaluate(() => {
      delete document.hidden;
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await page.waitForFunction(() => document.querySelector("#resourceMeta").textContent.startsWith("Live"));
    assert.equal(requests.length, 4);
    await page.click(toggle);
    await pause(5250);
    assert.equal(requests.length, 4, "Closed monitors stop sampling");
    await page.route("**/api/host/resources", route => route.fulfill({ status: 404 }), { times: 1 });
    await page.click(toggle);
    await page.waitForSelector("#resourceRetry");
    assert(await page.isHidden("#resourceMetrics"));
    await page.click("#resourceRetry");
    await page.waitForSelector("#resourceMetrics");
  }
  await page.click('[data-view="loops"]');
  assert.equal(await card.evaluate(el => el.open), false);
  await page.click('[data-view="host"]');
  await page.click("#hostList [aria-current]");
  await page.click("#hostSettings " + toggle);
  await page.waitForSelector("#resourceMetrics");
  if (!peer) {
    const count = requests.length;
    await page.evaluate(() => { document.querySelector("#panelBody").scrollTop = 10000; });
    await page.waitForFunction(() => document.querySelector("#resourceMeta").textContent === "Paused");
    await pause(5250);
    assert.equal(requests.length, count, "Offscreen cards stop sampling");
    await page.evaluate(() => { document.querySelector("#panelBody").scrollTop = 0; });
    await page.waitForFunction(() => document.querySelector("#resourceMeta").textContent.startsWith("Live"));
    assert.equal(requests.length, count + 1);
    await page.click(toggle);
    // Simulate a slow fetch and check that dismissing the panel cancels it.
    await page.evaluate(() => {
      const fetch = window.fetch;
      window.fetch = (url, init) => {
        if (url !== "/api/host/resources") return fetch(url, init);
        window.fetch = fetch;
        window.sampleSignal = init.signal;
        return new Promise((_, reject) => init.signal.addEventListener("abort", () => reject(init.signal.reason)));
      };
    });
    await page.click(toggle);
    await page.waitForFunction(() => window.sampleSignal);
  }
  await page.click("#closePanel");
  if (!peer) await page.waitForFunction(() => window.sampleSignal.aborted);
  assert.equal(await card.evaluate(el => el.open), false);
  await page.click("#historyButton");
  await page.click("#panelButton");
  assert(await page.isHidden("#resourceMetrics"));
  if (peer) assert.equal(requests.length, 0);
}
async function test() {
  const first = await start(18671), second = await start(18672);
  browser = await chromium.launch({ executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
    args: ["--no-sandbox", "--disable-dev-shm-usage"] });
  const context = await browser.newContext({ viewport: { width: 384, height: 822 }, serviceWorkers: "block" });
  const page = await context.newPage();
  page.setDefaultTimeout(6000);
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));
  const requests = [];
  page.on("request", r => { if (r.url().endsWith("/api/host/resources")) requests.push(Date.now()); });
  await page.addInitScript(usePeer => {
    localStorage.setItem("ace.uiScale", "125");
    if (usePeer) localStorage.setItem("ace.transport", "peer");
  }, peer);
  const live = (pg) => pg.waitForFunction(label => document.querySelector("#connLabel")?.textContent === label,
    peer && pg === page ? "P2P" : "Live");
  const click = (sel) => page.click(sel);
  const current = "#hostList [aria-current]", other = "#hostList button:not([aria-current])";
  const shot = async (name) => {
    if (process.env.ACE_HOST_SHOTS)
      await page.screenshot({ path: process.env.ACE_HOST_SHOTS + "/" + name + ".png" });
  };
  await page.goto(first);
  await live(page);
  await page.fill("#draft", "Computer A draft");
  await click("#historyButton");
  await click("#panelButton");
  assert(await page.isHidden("#hostSettings"));
  await resources(page, shot, requests);
  await click(current);
  await page.waitForSelector("#internetCard");
  await click("#hostRename");
  await page.fill("#hostName", "Office");
  await click("#hostSave");
  assert.match(await page.innerText(current), /Office/);
  await click("#addHost");
  for (const invalid of ["ace://direct?endpoint=bad", "http://user:pass@host.test", "javascript:alert(1)", first + "/"]) {
    await page.fill("#hostAddress", invalid);
    await click("#hostSave");
    assert(await page.isVisible("#hostError"));
  }
  await page.fill("#hostName", "Studio");
  await page.fill("#hostAddress", second);
  await click("#hostSave");
  await page.reload();
  await live(page);
  await click("#historyButton");
  await click("#panelButton");
  assert.equal(await page.locator("#hostList button").count(), 2);
  assert.match(await page.innerText(other), /Studio/);
  assert.match(await page.innerText(current), /Office/);
  for (const width of [320, 384, 802, 1280]) {
    await page.setViewportSize({ width, height: 822 });
    await page.waitForTimeout(375);
    assert(await page.evaluate(() => {
      const box = document.getElementById("panelBody");
      return box.scrollWidth <= box.clientWidth;
    }));
    if (width === 384) await shot("hosts");
  }
  await page.setViewportSize({ width: 320, height: 822 });
  await page.waitForFunction(() => document.querySelector("#controlPanel").getBoundingClientRect().left >= 0);
  await click(other);
  await page.waitForTimeout(350);
  assert(await page.evaluate(() => {
    const box = document.querySelector("#hostEditor").getBoundingClientRect();
    return box.left >= 0 && box.right <= innerWidth;
  }));
  await shot("host-editor");
  assert(await page.isHidden("#hostSettings"));
  const next = context.waitForEvent("page", { timeout: 6000 });
  await click("#hostOpen");
  const tab = await next;
  await live(tab);
  assert.equal(new URL(tab.url()).origin, second);
  assert.equal(await tab.evaluate(() => window.opener), null);
  assert.equal(await tab.inputValue("#draft"), "");
  await tab.fill("#draft", "Computer B draft");
  await tab.click("#historyButton");
  await tab.click("#panelButton");
  assert.equal(await tab.locator("#hostList button").count(), 1);
  assert.equal(await tab.evaluate(() => localStorage.getItem("ace.hosts.v1")), null);
  await tab.close();
  await page.fill("#hostName", "<b>Studio</b>");
  await click("#hostSave");
  assert.match(await page.innerText(other), /<b>Studio<\/b>/);
  await click(other);
  await click("#hostRemove");
  await click("#hostKeep");
  await click("#hostRemove");
  await click("#hostRemoveConfirm");
  assert.equal(await page.locator("#hostList button").count(), 1);
  await click("#addHost");
  const token = "d".repeat(48);
  await page.fill("#hostAddress", second + "/#pair=" + token);
  await page.evaluate(() => { window.open = (url) => window.requested = url; });
  await click("#hostSave");
  assert.equal(await page.evaluate(() => window.requested), second + "/#pair=" + token);
  assert(!(await page.evaluate(() => JSON.stringify(localStorage))).includes(token));
  assert.equal(await page.inputValue("#hostAddress"), "");
  await click(current);
  await page.keyboard.press("Escape");
  assert(await page.isVisible("#hostMenu"));
  await click("#closePanel");
  assert.equal(await page.inputValue("#draft"), "Computer A draft");
  assert.deepEqual(errors, []);
  console.log("PASS host resources, two hosts, nested settings, duplicate and invalid links, rename, removal, draft and pairing isolation");
}
test().catch((error) => { console.error(error); process.exitCode = 1; }).finally(async () => {
  await browser?.close();
  for (const { child, dir } of daemons) {
    if (child.exitCode === null && child.kill()) await once(child, "exit");
    rmSync(dir, { recursive: true, force: true });
  }
});
