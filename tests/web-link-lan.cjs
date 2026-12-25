// Simulate a phone that is off LAN, joins for setup, then leaves again.
// Only the test namespaces have these routes. Never use a real browser profile.
const assert = require("node:assert/strict");
const { execFileSync, spawn } = require("node:child_process");
const { once } = require("node:events");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium, devices } = require("playwright");
const { HOME, HOST_NS, PHONE_NS, PATH, ACE_TEST_BIN, ACE_TEST_WEB, ACE_TEST_HOST, ACE_TEST_CERT, ACE_TEST_KEY } = process.env;
const admin = "http://127.0.0.1:7049";
const origin = "https://" + ACE_TEST_HOST + ":8383";
const ns = pid => ["-t", pid, "-n", "--"];
const api = (path, ...args) => JSON.parse(execFileSync("nsenter", [...ns(HOST_NS), "curl", "-fsS",
  ...args, admin + "/api/" + path], { stdio: ["ignore", "pipe", "ignore"] }));
let service, host, phone;

async function stop(proc) {
  if (proc?.exitCode === null && proc.signalCode === null) {
    proc.kill();
    await once(proc, "exit");
  }
}
async function launch() {
  phone = await chromium.launchPersistentContext(HOME + "/test-phone", {
    ...devices["Pixel 7"], executablePath: HOME + "/mobile",
    args: ["--no-sandbox", "--no-proxy-server", "--host-resolver-rules=MAP " + ACE_TEST_HOST + " 10.21.53.1"],
  });
  const page = await phone.newPage();
  await page.addInitScript(() => {
    const create = RTCPeerConnection.prototype.createDataChannel;
    window.calls = [];
    RTCPeerConnection.prototype.createDataChannel = function (...args) {
      window.pc = this;
      const dc = create.apply(this, args);
      const send = dc.send.bind(dc);
      dc.send = data => { window.calls.push(JSON.parse(new TextDecoder().decode(data)).path); send(data); };
      return dc;
    };
  });
  return page;
}

async function openInvite(page, pair) {
  // The test namespace is brand new. Chromium can report a network change
  // during initial navigation. Never retry a submission or log the private URL.
  for (let attempt = 0; ; attempt++) {
    try {
      await page.goto(pair.pair_url, { waitUntil: "commit" });
      return;
    } catch (error) {
      if (attempt > 0 || !error.message.includes("net::ERR_NETWORK_CHANGED")) throw error;
      await pause(500);
    }
  }
}

const candidates = page => page.evaluate(() => (window.pc.remoteDescription?.sdp || "")
  .split(/\r?\n/).filter(line => line.startsWith("a=candidate:"))
  .map(line => line.split(" ").slice(4,6)));

async function connected(page, remote, downloads = remote === "192.168.7.2" ? 1 : 0) {
  await page.waitForSelector('#connection[data-state="live"]', { timeout: 32000 });
  const stats = await page.evaluate(async () => {
    const all = await window.pc.getStats();
    const pair = [...all.values()].find(item => item.type === "candidate-pair" && item.nominated);
    const server = all.get(pair.remoteCandidateId);
    const status = (await (await import("/peer.js")).peerCall("chats", undefined, "GET")).status;
    return { ip: server.address, state: pair.state, protocol: server.protocol, status,
      downloads: window.calls.filter(path => path === "web-ui").length };
  });
  assert.deepEqual(stats, { ip: remote, state: "succeeded", protocol: "udp", status: 200,
    downloads });
  assert.equal(api("devices").length, 1);
  console.log("PASS", JSON.stringify(stats));
}

async function startService() {
  service = spawn(ACE_TEST_WEB, [], { env: {
    HOME, ACE_WEB_HOST: ACE_TEST_HOST, ACE_WEB_BIND: "10.21.53.1:8383",
    ACE_WEB_CERT: ACE_TEST_CERT, ACE_WEB_KEY: ACE_TEST_KEY,
    ...(process.argv.includes("--ports") ? { ACE_WEB_STUN_PORT: "25001" } : {}),
  } });
  for (let n = 0; n < 120; n++) {
    if ((await fetch(origin).catch(() => null))?.ok) return;
    await pause(100);
  }
  throw Error("Lab service did not start");
}
async function registered() {
  for (let n = 0; n < 220; n++) {
    try { if (api("pwa/link").online) return; } catch {}
    await pause(100);
  }
  throw Error("Test host did not register");
}

async function startHost(settings = {}) {
  host = spawn("nsenter", [...ns(HOST_NS), ACE_TEST_BIN, "daemon", "--host", "127.0.0.1",
    "--no-qr", "--port", "7049", "--workspace", HOME], { env: {
    HOME, PATH, ACE_HOME: HOME + "/test-host", ACE_WEB_ORIGIN: origin, ...settings,
    ACE_NO_VOICE_DISCOVERY: "1", ACE_NO_DESKTOP_NOTIFY: "1",
  } });
  await registered();
}

function joinWifi() {
  for (const pid of [HOST_NS, PHONE_NS])
    execFileSync("nsenter", [...ns(pid), "ip", "link", "set", "wlan0", "up"]);
}

async function run() {
  await startService();
  if (process.argv.includes("--ports")) return ports();
  await startHost();
  assert.equal(api("pwa/link").preferred_lan, "192.168.1.2");
  const pair = api("pwa/link", "-H", "Origin: " + admin, "-X", "POST");
  const page = await launch();
  await openInvite(page, pair);
  await page.waitForSelector("#androidHint:visible");
  assert.match(await page.innerText("#androidHint"), /whole browser/);
  await page.click("#pasteInvite .primary");
  await page.waitForSelector("#peerDialog[open]", { timeout: 28000 });
  assert.match(await page.textContent("#peerError"), /Wi-Fi|UDP/);
  const hints = await page.innerText("#androidHelp");
  assert.match(hints, /Local network access/);
  assert.match(hints, /Nearby devices/);
  assert.ok(await page.isVisible("#retryPeer"));
  if (process.env.ACE_SHOTS) await page.screenshot({ path: process.env.ACE_SHOTS + "/retry.png", scale: "css" });
  const offered = await candidates(page);
  assert.equal(offered.length, 12);
  assert.ok(offered.some(([ip]) => ip === "192.168.1.2"));
  console.log("PASS default interface still advertised with 16 bridges, Android site and browser permission help on UDP failure");
  assert.deepEqual(api("devices"), []);
  assert.equal(api("pwa/link").pending_code, pair.code);
  assert.equal(await page.evaluate(() => window.calls.length), 0);
  console.log("PASS routable peer on another subnet could not redeem QR, start RPC or obtain the interface");

  joinWifi();
  await page.click("#retryPeer");
  await connected(page, "192.168.7.2");
  assert.equal((await candidates(page)).length, 12);
  console.log("PASS non-default Wi-Fi selected despite 16 bridges and a 12-candidate limit");
  console.log("PASS same QR accepted on shared subnet, one WebRTC UI download and direct chat API");
  await phone.close();
  execFileSync("nsenter", [...ns(HOST_NS), "ip", "link", "del", "wlan0"]);
  await stop(service);
  const cold = await launch();
  await cold.goto(origin, { waitUntil: "domcontentloaded" });
  await cold.waitForSelector("#webOffline:visible");
  assert.equal(await cold.locator("dialog[open]").count(), 0);
  await cold.fill("#draft", "Check the new route");
  assert.ok(await cold.isDisabled("#send"));
  assert.equal(await cold.evaluate(() => navigator.serviceWorker.controller?.state), "activated");
  console.log("PASS full browser restart with launcher and signalling stopped, usable offline composer from storage");
  await startService();
  await registered();
  await connected(cold, "192.168.1.2");
  await cold.waitForSelector("#attachBtn:enabled");
  assert.equal(await cold.inputValue("#draft"), "Check the new route");
  assert.ok(await cold.isHidden("#webOffline"));
  console.log("PASS automatic reconnection on another subnet, draft intact without another QR or UI download");

  // Simulate corruption on disk, then restart the whole browser and worker.
  await cold.evaluate(async () => {
    const store = (await caches.keys()).find(k => k.startsWith("ace-ui-"));
    const cache = await caches.open(store);
    const [key] = await cache.keys();
    const text = await (await cache.match(key)).text();
    await cache.put(key, new Response(text.replace("app.js", "bad.js")));
  });
  await phone.close();
  const repaired = await launch();
  await repaired.goto(origin, { waitUntil: "domcontentloaded" });
  await repaired.waitForSelector('#connection[data-state="live"]');
  assert.equal(await repaired.evaluate(() => window.calls.filter(p => p === "web-ui").length), 1);
  assert.equal(api("devices").length, 1);
  console.log("PASS corrupt cache on cold start discarded and repaired over authenticated WebRTC with the same device");
}
// A separate process in the host namespace reserves each test UDP port.
// Keeping one occupied proves that the host tries only the configured range.
async function occupy(port) {
  const proc = spawn("nsenter", [...ns(HOST_NS), process.execPath, "-e", `
    const socket = require("node:dgram").createSocket("udp4");
    socket.bind(${port}, "192.168.7.2", () => process.stdout.write("ready"));
    process.stdin.on("end", () => socket.close()).resume();
  `]);
  const ready = await Promise.race([once(proc.stdout, "data"), once(proc, "exit")]);
  assert.equal(ready[0].toString(), "ready");
  return proc;
}

async function ports() {
  const settings = { ACE_WEB_LAN_UDP: "192.168.7.2:25110-25111", ACE_WEB_LAN_PEER: "192.168.7.3" };
  await startHost(settings);
  const status = api("pwa/link");
  assert.equal(status.preferred_lan, null);
  assert.equal(status.lan_udp, "192.168.7.2:25110-25111 · Only 192.168.7.3");
  const pair = api("pwa/link", "-H", "Origin: " + admin, "-X", "POST");
  const page = await launch();
  const problem = async (message, showHelp = false) => {
    await page.waitForSelector("#peerDialog[open]", { timeout: showHelp ? 28000 : 8000 });
    assert.match(await page.textContent("#peerError"), message);
    assert.equal(await page.isVisible("#androidHelp"), showHelp);
    assert.ok(await page.isVisible("#retryPeer"));
    assert.deepEqual(api("devices"), []);
    assert.equal(api("pwa/link").pending_code, pair.code);
    assert.equal(await page.evaluate(() => window.calls.length), 0);
  };
  await openInvite(page, pair);
  await page.click("#pasteInvite .primary");
  await problem(/local address is unavailable/);
  console.log("PASS down interface returned a specific error without falling back to the default route");
  joinWifi();
  assert.equal(api("pwa/link").preferred_lan, "192.168.7.2");
  let first, second;
  try {
    first = await occupy(25110);
    second = await occupy(25111);
    await page.click("#retryPeer");
    await problem(/UDP ports are busy/);
    if (process.env.ACE_SHOTS) await page.screenshot({ path: process.env.ACE_SHOTS + "/busy.png", scale: "css" });
    console.log("PASS all selected UDP ports busy, no fallback, no Android blame and QR still valid");
    await stop(second);
    // The same Wi-Fi segment with a different source address is not enough.
    const ip = (...args) => execFileSync("nsenter", [...ns(PHONE_NS), "ip", ...args]);
    function changePhone(from, to) {
      ip("addr", "del", "192.168.7." + from + "/24", "dev", "wlan0");
      ip("addr", "add", "192.168.7." + to + "/24", "dev", "wlan0");
    }
    changePhone(3, 4);
    await page.click("#retryPeer");
    await problem(/Wi-Fi/, true);
    assert.deepEqual(await candidates(page), [["192.168.7.2", "25111"]]);
    console.log("PASS device outside the optional peer restriction refused on the same subnet");
    changePhone(4, 3);
    // Wait for the failed ICE attempt to release the selected socket.
    for (let n = 0; n < 90; n++) {
      const busy = execFileSync("nsenter", [...ns(HOST_NS), "ss", "-Huan", "sport = :25111"]);
      if (!busy.length) break;
      await pause(200);
    }
    await page.click("#retryPeer");
    await connected(page, "192.168.7.2");
    assert.deepEqual(await candidates(page), [["192.168.7.2", "25111"]]);
    console.log("PASS retry of original QR on the only free configured port, one UI download");
    await phone.close();
    await stop(host);
    await startHost({ ...settings, ACE_WEB_LAN_UDP: "192.168.7.2:25110" });
    const cold = await launch();
    await cold.goto(origin, { waitUntil: "domcontentloaded" });
    await cold.waitForSelector("#webOffline:visible");
    assert.equal(await cold.locator("dialog[open]").count(), 0);
    await cold.fill("#draft", "Wait for the selected port");
    await cold.click("#offlineDetails");
    assert.match(await cold.innerText("#peerError"), /UDP ports are busy/);
    await cold.click("#closePeerDetails");
    await stop(first);
    await connected(cold, "192.168.7.2", 0);
    await cold.waitForSelector("#attachBtn:enabled");
    assert.equal(await cold.inputValue("#draft"), "Wait for the selected port");
    console.log("PASS saved device can draft through port contention and recovers automatically on release");
    assert.deepEqual(await candidates(cold), [["192.168.7.2", "25110"]]);
    assert.equal(await cold.evaluate(() => window.pc.getConfiguration().iceServers.length), 0);
    console.log("PASS LAN-only browser received no STUN server even with one configured on the launcher");
    console.log("PASS saved pairing used the exact single LAN port after restart, without another UI download");
  } finally {
    await stop(first);
    await stop(second);
  }
}

run().catch(e => {
  console.error(String(e.stack).replace(/#ace-v1=[a-f0-9.]+/ig, "#[private]"));
  process.exitCode = 1;
}).finally(async () => { await phone?.close(); await stop(host); await stop(service); });
