// Disposable loopback host and real Chromium touch input, no device or provider required.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, rmSync } = require("node:fs");
const { createServer } = require("node:net");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const dir = mkdtempSync("/tmp/ace-workspace-order-");
let browser, host, origin;
const errors = [];

async function api(path, body, method = body ? "POST" : "GET") {
  const response = await fetch(origin + "/api/" + path, {
    method, body: JSON.stringify(body), headers: { "content-type": "application/json" },
  });
  assert(response.ok, path + " " + response.status);
  return response.json();
}

async function start() {
  const socket = createServer().listen(0, "127.0.0.1");
  await once(socket, "listening");
  const port = String(socket.address().port);
  socket.close();
  origin = "http://127.0.0.1:" + port;
  mkdirSync(dir + "/Studio");
  host = spawn(process.env.ACE_TEST_BIN || "./target/debug/ace",
    ["daemon", "--host", "127.0.0.1", "--port", port, "--no-qr", "--workspace", dir + "/Studio"], {
      env: { HOME: dir, ACE_HOME: dir + "/home", PATH: process.env.PATH,
        ACE_NO_DESKTOP_NOTIFY: "1", ACE_NO_VOICE_DISCOVERY: "1" },
      stdio: ["ignore", "ignore", "inherit"],
    });
  for (let i = 0; i < 100; i++) {
    assert.equal(host.exitCode, null);
    if (await api("health").catch(() => null)) return;
    await pause(60);
  }
  throw Error("Host startup timeout");
}

async function add(name, pinned = false) {
  const workspace_path = dir + "/" + name;
  mkdirSync(workspace_path);
  const w = await api("workspaces", { workspace_path, name });
  if (pinned) await api("workspaces/" + w.id, { pinned }, "PATCH");
}

async function client(phone) {
  const page = await browser.newPage({
    viewport: { width: phone ? 384 : 1280, height: 822 }, hasTouch: phone, isMobile: phone,
    colorScheme: phone ? "dark" : "light", serviceWorkers: "block",
  });
  page.setDefaultTimeout(6000);
  page.on("pageerror", (err) => errors.push(err.message));
  if (phone) await page.addInitScript(() => { window.AceNative = { haptic() {} }; });
  await page.goto(origin);
  await page.waitForSelector("#spaces .space-row.selected", { state: "attached" });
  return page;
}

const names = (page) => page.locator("#spaces .space-link span").evaluateAll(
  (nodes) => nodes.map((node) => node.textContent.replace(/^★ /, "")));
const link = (page, name) => page.locator("#spaces .space-link", { hasText: name });
async function center(element) {
  const { x, y, width, height } = await element.boundingBox();
  return { x: Math.round(x + width / 2), y: Math.round(y + height / 2) };
}

async function run() {
  await start();
  await add("Atlas", true);
  await add("Beacon", true);
  await add("Garden");
  await add("Workshop");
  const chat = await api("chats", { provider: "codex", title: "Project notes" });
  const before = await api("workspaces");
  const initial = ["Scratch", "Atlas", "Beacon", "Garden", "Studio", "Workshop"];
  browser = await chromium.launch({ executablePath: process.env.CHROMIUM || "/usr/bin/chromium", args: ["--no-sandbox"] });
  const phone = await client(true);
  const session = await phone.context().newCDPSession(phone);
  const touch = (type, point) => session.send("Input.dispatchTouchEvent", {
    type, touchPoints: point ? [{ ...point, id: 1 }] : [],
  });
  const open = async () => {
    await phone.tap("#historyButton");
    await phone.waitForSelector("#view-prism.drawer:not(.settling):not(.drawer-stagger)");
  };
  const hold = async (name) => {
    await touch("touchStart", await center(link(phone, name)));
    await phone.waitForSelector("#spaces .space-lifted");
  };
  await phone.fill("#draft", "Keep my draft");
  await open();
  assert.deepEqual(await names(phone), initial);
  const scratch = await center(link(phone, "Scratch"));
  const bottom = await center(link(phone, "Workshop"));
  await hold("Workshop");
  await touch("touchMove", scratch);
  await touch("touchCancel");
  assert.deepEqual(await names(phone), initial);
  await hold("Workshop");
  await touch("touchMove", scratch);
  await phone.keyboard.press("Escape");
  await touch("touchEnd");
  assert.deepEqual(await names(phone), initial);
  assert.equal(await phone.getAttribute("#historyButton", "aria-expanded"), "true");
  await hold("Workshop");
  await touch("touchMove", scratch);
  await touch("touchEnd");
  const moved = ["Scratch", "Atlas", "Beacon", "Workshop", "Garden", "Studio"];
  assert.deepEqual(await names(phone), moved);
  await hold("Atlas");
  await touch("touchMove", bottom);
  await touch("touchEnd");
  const sorted = ["Scratch", "Beacon", "Atlas", "Workshop", "Garden", "Studio"];
  assert.deepEqual(await names(phone), sorted);
  assert.equal(await link(phone, "Atlas").getAttribute("aria-expanded"), "false");
  assert.equal(await phone.inputValue("#draft"), "Keep my draft");
  assert.deepEqual(await api("workspaces"), before);
  console.log("PASS touch cancel, pin boundaries in both directions, Scratch, draft and unchanged host");
  await phone.reload();
  await phone.waitForSelector("#spaces .space-row.selected", { state: "attached" });
  await open();
  assert.deepEqual(await names(phone), sorted);
  await hold("Studio");
  await touch("touchEnd");
  assert.equal(await link(phone, "Studio").getAttribute("aria-expanded"), "true");
  await link(phone, "Garden").tap();
  assert.equal(await link(phone, "Garden").getAttribute("aria-expanded"), "true");
  await phone.tap('[aria-label="Manage Workshop"]');
  await phone.tap("#hideSpace");
  await phone.tap("#hiddenWorkspaces summary");
  await phone.tap('[aria-label="Show Workshop in sidebar"]');
  assert.deepEqual(await names(phone), sorted);
  const garden = await center(link(phone, "Garden"));
  await touch("touchStart", { x: 208, y: garden.y });
  await touch("touchMove", { x: 44, y: garden.y });
  await touch("touchEnd");
  await phone.waitForSelector("#view-prism:not(.settling) #history[inert]", { state: "attached" });
  await open();
  assert.deepEqual(await names(phone), sorted);
  console.log("PASS reload, hold without moving, tap and hide/show");

  const desktop = await client(false);
  assert.deepEqual(await names(desktop), initial);
  const selected = desktop.locator('#spaces .space-row.selected + .context-group [data-chat-id="' + chat.id + '"]');
  await selected.click();
  await desktop.fill("#draft", "Notes in Studio");
  const startPoint = await center(link(desktop, "Studio"));
  await desktop.mouse.move(startPoint.x, startPoint.y);
  await desktop.mouse.down();
  await desktop.mouse.move(startPoint.x, scratch.y - 50, { steps: 8 });
  await desktop.mouse.up();
  assert.deepEqual(await names(desktop), ["Scratch", "Atlas", "Beacon", "Studio", "Garden", "Workshop"]);
  assert(await selected.isVisible());
  assert.equal(await desktop.evaluate(() => localStorage.getItem("ace.active")), chat.id);
  assert.equal(await desktop.inputValue("#draft"), "Notes in Studio");
  await link(desktop, "Studio").press("Alt+ArrowUp");
  await link(desktop, "Beacon").press("Alt+ArrowUp");
  assert.deepEqual(await names(desktop), ["Scratch", "Beacon", "Atlas", "Studio", "Garden", "Workshop"]);
  await desktop.keyboard.press("Alt+ArrowDown");
  await link(desktop, "Studio").press("Alt+ArrowDown");
  assert.deepEqual(await names(desktop), initial);
  assert.deepEqual(await names(phone), sorted);
  console.log("PASS mouse, keyboard, expanded workspace and separate devices");
  for (const name of ["Garden", "Studio", "Workshop"]) {
    const id = before.items.find((w) => w.name === name).id;
    await api("workspaces/" + id, { pinned: true }, "PATCH");
  }
  await phone.waitForSelector("#spaces .space-link span:text-is('★ Workshop')");
  assert.deepEqual(await names(phone), ["Scratch", "Beacon", "Atlas", "Garden", "Studio", "Workshop"]);
  for (let i = 0; i < 20; i++) await add("Project " + String(i).padStart(2, "0"));
  await phone.waitForSelector('#spaces .space-link span:text-is("Project 19")');
  const area = await phone.locator(".sidebar-scroll").boundingBox();
  const edge = { x: 124, y: Math.round(area.y + area.height - 8) };
  const scrollTop = () => phone.locator(".sidebar-scroll").evaluate((el) => el.scrollTop);
  const nearEdge = await phone.evaluate(() => {
    const bottom = document.querySelector(".sidebar-scroll").getBoundingClientRect().bottom;
    return [...document.querySelectorAll("#spaces .space-link")].find((el) => {
      const rect = el.getBoundingClientRect();
      const gap = bottom - rect.y - rect.height / 2;
      return gap > 0 && gap < 48;
    }).querySelector("span").textContent;
  });
  const beforeHold = await names(phone);
  await hold(nearEdge);
  await pause(380);
  await touch("touchEnd");
  assert.deepEqual(await names(phone), beforeHold);
  await hold("Project 00");
  await touch("touchMove", edge);
  await phone.waitForFunction(() => document.querySelector(".sidebar-scroll").scrollTop > 300);
  await touch("touchEnd");
  assert((await names(phone)).indexOf("Project 00") > 12);
  const afterScroll = await names(phone);
  const offset = await scrollTop();
  await touch("touchStart", await center(link(phone, "Project 00")));
  await touch("touchMove", { x: edge.x, y: edge.y + 55 });
  await touch("touchEnd");
  assert((await scrollTop()) < offset);
  assert.deepEqual(await names(phone), afterScroll);
  assert.deepEqual(errors, []);
  console.log("PASS live pin changes, edge scrolling and native swipe without a hold");
}

run().catch((err) => {
  console.error(err);
  process.exitCode = 1;
}).finally(async () => {
  await browser?.close();
  if (host?.exitCode === null && host.kill()) await once(host, "exit");
  rmSync(dir, { recursive: true, force: true });
});
