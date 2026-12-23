// Run with a local debug build, OpenSSL, Bubblewrap, Brave + Chromium and Playwright.
// All listeners use loopback. The workspace, provider, TLS key and pairings are disposable.
const assert = require("node:assert/strict");
const { execFileSync, spawn, spawnSync } = require("node:child_process");
const { createHash, randomUUID, X509Certificate } = require("node:crypto");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } = require("node:fs");
const { tmpdir } = require("node:os");
const { join } = require("node:path");
const { setTimeout: pause } = require("node:timers/promises");
const net = require("node:net");
const { chromium } = require("playwright");

const dir = mkdtempSync(join(tmpdir(), "ace-practice-"));
const bin = process.env.ACE_TEST_BIN || "./target/debug/ace";
const demo = process.argv.includes("--demo");
const env = {
  HOME: dir, TMPDIR: dir, ACE_HOME: dir + "/host", PATH: dir + ":" + process.env.PATH,
  ACE_NO_DESKTOP_NOTIFY: "1", ACE_NO_VOICE_DISCOVERY: "1", ACE_BROWSER_HANDOFF: "1",
};
const worker = `#!/usr/bin/node
const assert = require("node:assert/strict");
const fs = require("node:fs");
assert.equal(process.env.HOME, "/tmp/home");
assert.equal(process.cwd(), "/tmp/home");
assert.equal(process.env.ACE_URL, undefined);
assert.equal(process.env.ACE_HOME, undefined);
assert.equal(process.env.ACE_BROWSER_CHANNEL, "stdin");
assert.equal(fs.existsSync(${JSON.stringify(dir + "/host/ace.db")}), false);
assert.equal(fs.existsSync(${JSON.stringify(dir + "/studio/private")}), false);
assert.equal(fs.existsSync("/tmp/home/data"), false);
assert.equal(fs.existsSync("/home"), false);
assert.deepEqual(fs.readdirSync("/run").sort(), ["ace", "worker"]);
assert(!fs.readFileSync("/proc/net/dev", "utf8").match(/(eth|wlan|enp|veth)/));
assert(!fs.readdirSync("/proc").filter(s => /^[0-9]+$/.test(s)).some(pid =>
  /^(brave|chromium|ace)$/.test(fs.readFileSync("/proc/" + pid + "/comm", "utf8").trim())));
const { execFileSync } = require("node:child_process");
const prompt = process.argv.at(-1);
if (prompt === "--version") process.exit(0);
function call(...args) {
  return JSON.parse(execFileSync(process.env.ACE_CLI, ["browser", ...args], {encoding: "utf8", stdio: ["inherit", "pipe", "pipe"]}));
}
const browser = prompt.includes("Use Brave") ? "brave" : "chromium";
const result = call("handoff", "--reason", "Sign in to the practice account", "--browser", browser);
if (result.action === "returned") {
  assert.deepEqual(result, {action:"returned", simulated_sign_in:true});
  if (prompt.includes("Delay finish")) {
    console.log("Waiting before follow-up.");
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 1800);
    assert.throws(() => call("finish-demo"));
    console.log("Follow-up blocked.");
    process.exit(0);
  }
  if (!call("finish-demo").completed) throw Error("Failed to continue");
  assert.throws(() => call("finish-demo"));
  console.log("Continued in the same " + browser + " tab.");
} else console.log("Handoff ended " + result.action + ".");
`;
let host, browser, admin, origin, chat, page, args;
const errors = [];
let chatEvents = 0;
// Inspect only children of the disposable daemon. A waiting task gets one
// worker sandbox. Claiming starts a second sandbox for the browser.
function sandboxes() {
  if (host.exitCode !== null || host.signalCode) return [];
  const root = "/proc/" + host.pid + "/task";
  const children = readdirSync(root).flatMap(tid => {
    try { return readFileSync(root + "/" + tid + "/children", "utf8").trim().split(" "); }
    catch (e) { if (e.code !== "ENOENT") throw e; return []; }
  });
  return children.filter(pid => {
    if (!pid) return false;
    try { return readFileSync("/proc/" + pid + "/comm", "utf8").trim() === "bwrap"; }
    catch (e) { if (e.code !== "ENOENT") throw e; return false; }
  });
}
async function cleaned() {
  await wait(() => !sandboxes().length, "worker and browser sandboxes to exit");
  assert(!readdirSync(dir).some(name => name.startsWith("ace-handoff-")));
}
const api = (path, body, method) => fetch(admin + "/api/" + path, {
  method: method || (body ? "POST" : "GET"),
  headers: { "content-type": "application/json" },
  body: body && JSON.stringify(body),
});
async function get(path, body) {
  const res = await api(path, body);
  if (!res.ok) throw Error(path + " " + res.status + " " + await res.text());
  return res.status === 204 ? null : res.json();
}
async function wait(check, label) {
  for (let i = 0; i < 160; i++) {
    const result = await check();
    if (result) return result;
    await pause(65);
  }
  throw Error("Timeout waiting for " + label);
}
async function port() {
  const socket = net.createServer().listen(0, "127.0.0.1");
  await once(socket, "listening");
  const value = socket.address().port;
  socket.close();
  return value;
}
async function start(overrides = {}) {
  host = spawn(bin, args, { env: { ...env, ...overrides }, stdio: ["ignore", "ignore", "inherit"] });
  await wait(async () => {
    assert.equal(host.exitCode, null);
    return (await api("health").catch(() => null))?.ok;
  }, "host");
}
async function stop() {
  if (host?.exitCode === null) {
    host.kill();
    await once(host, "exit");
  }
}
async function client() {
  const context = await browser.newContext({ viewport: { width: 375, height: 780 }, hasTouch: true, isMobile: true });
  const p = await context.newPage();
  p.setDefaultTimeout(9000);
  p.on("pageerror", e => errors.push(e.message));
  p.on("websocket", ws => {
    if (!ws.url().endsWith("/ws")) return;
    ws.on("framereceived", ({ payload }) => {
      chatEvents++;
      if (Buffer.isBuffer(payload) || /data:image\/jpeg|"type":"digits"|\/9j\/4AAQ/.test(payload))
        errors.push("Viewer payload on chat socket");
    });
  });
  await p.goto((await get("pwa/pair")).pair_url);
  await p.waitForSelector('#connection[data-state="live"]');
  if (await p.isVisible("#installDialog")) await p.click("#installDialog button");
  await p.click("#historyButton");
  await p.locator(`#spaces .history-row[data-chat-id="${chat.id}"]`).click();
  return p;
}
const card = "#subagentApprovalStack .subagent-approval-card";
const view = "#browserViewer";
const history = t => get(`chats/${chat.id}/messages?task_id=${t.task_id}`);
const send = name => get(`chats/${chat.id}/messages`, {
  provider: "custom", launcher: "worker", new_task: true, request_id: randomUUID(), text: "Use " + name,
});
async function pending(name) {
  const task = await send(name);
  const a = await wait(async () => {
    const item = (await get("chats/" + chat.id)).subagent_approvals?.find(a => a.task_id === task.task_id);
    if (!item) {
      const m = (await history(task)).find(m => m.id === task.message_id);
      if (m && m.status !== "running") throw Error(JSON.stringify(m));
    }
    return item;
  }, "request");
  assert.equal(a.browser_handoff, true);
  await page.locator(card).waitFor();
  assert.equal(sandboxes().length, 1, "browser must not start before a claim");
  return { ...task, path: `/api/chats/${chat.id}/browser-handoff/${a.id}`, id: a.id };
}
async function completed(t, match) {
  const reply = await wait(async () => (await history(t)).find(m => m.id === t.message_id && m.status !== "running"), "completion");
  assert.match(reply.text || reply.error || "", match);
  await page.locator(card).waitFor({ state: "hidden" });
  await cleaned();
}
async function claim() {
  await page.locator(card).getByText("Take control").tap();
  await page.waitForFunction(() => document.querySelector("#browserViewer p")?.textContent.includes("Tap"));
  assert.equal(sandboxes().length, 2, "worker and browser need independent sandboxes");
}
async function canConnect(p, path) {
  return p.evaluate(path => new Promise(resolve => {
    const ws = new WebSocket(new URL(path, location.href.replace(/^http/, "ws")));
    ws.onopen = () => { ws.close(); resolve(true); };
    ws.onerror = () => resolve(false);
  }), path);
}
async function run() {
  mkdirSync(env.ACE_HOME);
  mkdirSync(dir + "/studio");
  writeFileSync(dir + "/studio/private", "isolated fixture");
  writeFileSync(dir + "/worker", worker, { mode: 0o700 });
  writeFileSync(env.ACE_HOME + "/providers.json", JSON.stringify({
    worker: { provider: "custom", label: "Practice", command: [dir + "/worker"], browser_sandbox: true },
  }));
  const http = await port();
  let https;
  do { https = await port(); } while (http === https);
  admin = "http://127.0.0.1:" + http;
  origin = "https://localhost:" + https;
  const cert = dir + "/cert.pem", key = dir + "/key.pem";
  execFileSync("openssl", ["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
    "-nodes", "-keyout", key, "-out", cert, "-days", "1", "-subj", "/CN=localhost",
    "-addext", "subjectAltName=DNS:localhost"], { stdio: "ignore" });
  const pin = createHash("sha256").update(new X509Certificate(readFileSync(cert)).publicKey.export({
    type: "spki", format: "der",
  })).digest("base64");
  args = ["daemon", "--host", "127.0.0.1", "--port", String(http), "--workspace", dir + "/studio",
    "--no-qr", "--pwa-bind", "127.0.0.1:" + https, "--pwa-host", "localhost", "--pwa-cert", cert, "--pwa-key", key];
  await start({ ACE_BROWSER_HANDOFF: "0" });
  if (!demo) {
    assert.equal((await api("chats/" + randomUUID() + "/browser-handoff", {})).status, 404);
  }
  chat = await get("chats", {
    provider: "custom", launcher: "worker", title: "Browser practice", completion_check: false,
    assumed_intent: { enabled: true, timeout_minutes: 15 },
  });
  browser = await chromium.launch({ headless: !demo, executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
    chromiumSandbox: true, args: ["--no-proxy-server", "--ignore-certificate-errors-spki-list=" + pin] });
  page = await client();
  const devices = await get("devices");
  assert.equal(devices.length, 1);
  const [authorized] = devices;
  await stop();
  if (!demo) {
    for (const viewer of ["", randomUUID()]) {
      const invalid = spawnSync(bin, args, {
        env: { ...env, ACE_BROWSER_VIEWER: viewer }, timeout: 5000, encoding: "utf8",
      });
      assert.ifError(invalid.error);
      assert.notEqual(invalid.status, 0);
      assert.match(invalid.stderr, /ACE_BROWSER_VIEWER|valid HTTPS pairing/);
    }
    const external = spawnSync(bin, ["browser", "handoff"], {
      env: { ...env, ACE_URL: admin, ACE_CONTEXT_ID: chat.id, ACE_TASK_ID: randomUUID() },
      encoding: "utf8", timeout: 5000,
    });
    assert.notEqual(external.status, 0);
    assert.match(external.stderr, /sandboxed practice task/);
    console.log("PASS missing and unknown viewer fail closed, unsandboxed CLI denied");
  }
  await start({ ACE_BROWSER_VIEWER: authorized.id });
  await page.waitForSelector('#connection[data-state="live"]');
  if (demo) {
    await pending(process.argv.includes("--chromium") ? "Chromium" : "Brave");
    console.log("Choose Take control, enter 2468 in the practice tab, sign in and return to agent. Close the window to end the demo.");
    await page.waitForEvent("close", { timeout: 0 });
    return;
  }
  const unpaired = await browser.newPage();
  await unpaired.goto(origin);
  const other = await client();
  const [second] = await get("devices");
  assert.notEqual(second.id, authorized.id);
  console.log("PASS viewer pinned to the original pairing across daemon startup");
  const images = [], replies = [];
  let pulls = 0, previousProof;
  page.on("websocket", ws => {
    if (!ws.url().includes("/browser-handoff/")) return;
    ws.on("framesent", ({ payload }) => {
      if (JSON.parse(payload).type === "frame") pulls++;
    });
    ws.on("framereceived", ({ payload }) => {
      if (Buffer.isBuffer(payload)) images.push(payload.length);
      else replies.push(payload);
    });
  });
  await page.fill("#draft", "Keep this draft");
  for (const name of ["Chromium", "Brave"]) {
    const t = await pending(name);
    const path = `chats/${chat.id}/browser-handoff`;
    assert.equal(await canConnect(unpaired, t.path), false);
    assert.equal(await canConnect(other, t.path), false);
    assert.equal(await canConnect(other, t.path.replace(chat.id, randomUUID())), false);
    assert.equal((await api(`chats/${chat.id}/subagent-approvals/${t.id}`, { decision: "approve" })).status, 409);
    assert.equal((await api(path + "/" + t.task_id + "/finish", null, "POST")).status, 404);
    assert.equal((await api(path, { task_id: t.task_id, reason: "duplicate", browser: "brave" })).status, 404);
    assert.equal((await api(path, { task_id: t.task_id, reason: "test", browser: "brave", url: "file:///" })).status, 404);
    await claim();
    assert.equal(await canConnect(page, t.path), false);
    assert.equal(await canConnect(other, t.path), false);
    const back = page.getByRole("button", { name: "Return to agent" });
    assert(await back.isDisabled());
    assert(await page.locator(view).evaluate(d => d.scrollWidth <= d.clientWidth));
    const canvas = page.locator(view + " canvas");
    if (process.env.ACE_BROWSER_SHOT) await page.screenshot({ path: process.env.ACE_BROWSER_SHOT, animations: "disabled" });
    await page.locator(view + " label").tap();
    await wait(() => replies.includes("same"), "duplicate suppression");
    // Simulate a phone app entering the background without suspending the test runner.
    await page.evaluate(() => {
      Object.defineProperty(document, "hidden", { value: true, configurable: true });
      document.dispatchEvent(new Event("visibilitychange"));
    });
    const paused = pulls;
    await pause(1250);
    assert.equal(pulls, paused);
    const drawn = () => canvas.evaluate(el => el.getContext("2d").getImageData(0, 0, 1, 1).data[3] > 0);
    assert.equal(await drawn(), false, "hidden viewer must erase even an in-flight frame");
    await page.evaluate(() => {
      delete document.hidden;
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await wait(async () => pulls > paused && await drawn(), "redraw when visible");
    const rect = await canvas.boundingBox();
    const tap = async y => page.touchscreen.tap(rect.x + rect.width / 2, rect.y + rect.height * y / 440);
    await tap(266);
    assert(await page.locator(".handoff-keys").evaluate(el => el === document.activeElement), "keyboard focus");
    await page.keyboard.type("2469");
    await page.keyboard.press("Backspace");
    await page.keyboard.type("8");
    if (name === "Brave") await page.keyboard.press("Enter");
    else await tap(330);
    await page.waitForSelector(view + " button.genui-primary:enabled");
    assert.equal((await history(t)).find(m => m.id === t.message_id).status, "running");
    await back.evaluate(el => el.click());
    await pause(150);
    assert.equal((await history(t)).find(m => m.id === t.message_id).status, "running");
    assert(await back.isEnabled(), "only a trusted handback click can release the task");
    await back.tap();
    await completed(t, new RegExp("Continued in the same " + name.toLowerCase() + " tab"));
    assert.equal(await canConnect(other, t.path), false);
    assert.equal((await api(path + "/" + t.task_id + "/finish", null, "POST")).status, 404);
    assert.equal(await page.inputValue("#draft"), "Keep this draft");
    assert(!(await history(t)).some(m => m.text.includes("2469")));
    assert(!JSON.stringify(await get("logs")).includes('"type":"digits"'));
    assert(chatEvents > 0);
    assert(images.length >= 2 && images.every(n => n <= 128 * 1024));
    assert(replies.includes("returned"));
    const proof = replies.find(r => r.startsWith("ready:"))?.slice(6);
    assert(proof);
    previousProof = proof;
    assert(!JSON.stringify(await history(t)).includes(proof));
    assert(!JSON.stringify(await get("logs")).includes(proof));
    console.log("PASS", name, "paired exclusive control, scaled touch, keys, task pause, explicit return, same-tab continuation, cleanup. JPEG bytes", images);
    images.length = replies.length = 0;
  }
  const replay = await pending("Chromium");
  const stale = await page.evaluate(({ path, previousProof }) => new Promise(resolve => {
    const socket = new WebSocket("wss://" + location.host + path);
    const send = obj => socket.send(JSON.stringify(obj));
    let ready = false;
    socket.onopen = () => {
      send({type:"tap", x:180, y:248});
      send({type:"digits", text:"2468"});
      send({type:"enter"});
      send({type:"frame", low_data:true});
    };
    socket.onmessage = ({data}) => {
      if (typeof data === "string" && data.startsWith("ready:")) {
        ready = true;
        send({type:"handback", confirmation:previousProof});
      }
    };
    socket.onclose = () => resolve(ready);
  }), { path:replay.path, previousProof });
  assert(stale, "test reached the signed-in state");
  await completed(replay, /ended failed/);
  console.log("PASS previous session handback confirmation rejected after sign-in");
  const denied = await pending("Brave");
  await page.locator(card).getByText("Cancel handoff").tap();
  await completed(denied, /ended cancelled/);
  const cancel = await pending("Chromium");
  await claim();
  await page.locator(view).getByRole("button", { name: "Cancel", exact: true }).tap();
  await completed(cancel, /ended cancelled/);
  const invalid = await pending("Chromium");
  const frames = await page.evaluate(path => new Promise(resolve => {
    const socket = new WebSocket("wss://" + location.host + path);
    const seen = [];
    socket.onopen = () => socket.send(JSON.stringify({ type: "handback" }));
    socket.onmessage = ({ data }) => {
      seen.push(typeof data === "string" ? data : "unsolicited image");
      socket.send(JSON.stringify({ type: "Runtime.evaluate", expression: "false" }));
    };
    socket.onclose = () => resolve(seen);
  }), invalid.path);
  assert.deepEqual(frames, ["incomplete"]);
  await completed(invalid, /ended failed/);
  console.log("PASS no unsolicited frames, no early handback and no raw CDP passthrough");
  const stopped = await pending("Brave");
  await claim();
  await get("chats/" + chat.id + "/stop", { message_id: stopped.message_id });
  await page.locator(view).waitFor({ state: "hidden" });
  await cleaned();
  assert.equal(await canConnect(other, stopped.path), false);
  console.log("PASS cancellation and task stop revoke access");
  const lost = await pending("Chromium");
  await claim();
  const replacement = await page.context().newPage();
  await replacement.goto(origin);
  await replacement.waitForSelector('#connection[data-state="live"]');
  await replacement.click("#historyButton");
  await replacement.locator(`#spaces .history-row[data-chat-id="${chat.id}"]`).click();
  await page.close();
  page = replacement;
  await completed(lost, /ended (cancelled|disconnected)/);
  const revoked = await pending("Chromium");
  await claim();
  for (const d of await get("devices")) await api("devices/" + d.id, null, "DELETE");
  await page.locator(view).waitFor({ state: "hidden" });
  await wait(async () => (await history(revoked)).some(m => m.text.includes("ended revoked")), "revocation");
  await cleaned();
  console.log("PASS viewer loss and pairing revocation fail closed");
  page = await client();
  const [delayed] = await get("devices");
  await stop();
  await start({ ACE_BROWSER_VIEWER: delayed.id });
  await page.waitForSelector('#connection[data-state="live"]');
  const held = await pending("Chromium Delay finish");
  await claim();
  const canvas = await page.locator(view + " canvas").boundingBox();
  await page.touchscreen.tap(canvas.x + canvas.width / 2, canvas.y + canvas.height * 266 / 440);
  await page.keyboard.type("2468");
  await page.keyboard.press("Enter");
  await page.locator(view + " button.genui-primary:enabled").tap();
  await wait(async () => (await history(held)).some(m => m.text.includes("Waiting before follow-up")), "return");
  assert.equal((await api("devices/" + delayed.id, null, "DELETE")).status, 204);
  await wait(async () => (await history(held)).some(m => m.text.includes("Follow-up blocked")), "post-return revocation");
  await cleaned();
  console.log("PASS revocation after return blocks pending browser action");
  await client();
  const [fresh] = await get("devices");
  await browser.close();
  await stop();
  await start({ ACE_SUBAGENT_APPROVAL_TIMEOUT_SECS: "2", ACE_BROWSER_VIEWER: fresh.id });
  const expired = await send("Chromium");
  await wait(async () => (await history(expired)).some(m => /ended (expired|cancelled)/.test(m.text)), "expiry");
  await cleaned();
  assert.deepEqual(errors, []);
  console.log("PASS timeout without automatic return");
  await stop();
  await start({ ACE_BROWSER_VIEWER: fresh.id });
  const waiting = await send("Brave");
  await wait(async () => (await get("chats/" + chat.id)).subagent_approvals?.some(a => a.task_id === waiting.task_id),
    "pending request before shutdown");
  const pendingChildren = sandboxes();
  assert.equal(pendingChildren.length, 1);
  const before = Date.now();
  await stop();
  await wait(() => pendingChildren.every(pid => {
    try { return readFileSync("/proc/" + pid + "/stat", "utf8").includes(") Z "); }
    catch (e) { return e.code === "ENOENT"; }
  }), "pending worker exit on shutdown");
  assert(Date.now() - before < 5000);
  await cleaned();
  console.log("PASS host shutdown releases pending handoff");
}
run().catch(async e => {
  if (process.env.ACE_BROWSER_SHOT && page && !page.isClosed()) await page.screenshot({path: process.env.ACE_BROWSER_SHOT + ".failure.png"});
  console.error(e, errors, await page?.locator("body").innerText({timeout: 800}).catch(() => ""));
  process.exitCode = 1;
}).finally(async () => {
  await browser?.close();
  await stop();
  rmSync(dir, { recursive: true, force: true });
});
