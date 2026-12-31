// Disposable host, two independent clients and a local fixture provider.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { randomUUID } = require("node:crypto");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, writeFileSync, rmSync } = require("node:fs");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const dir = mkdtempSync("/tmp/ace-sidebar-");
const workspace = dir + "/Studio";
const port = process.env.ACE_TEST_PORT || "17893";
const origin = "http://127.0.0.1:" + port;
const target = { provider: "custom", launcher: "fixture" };
const shot = process.env.ACE_SIDEBAR_SHOT;
let browser, host;
const errors = [];
const fixture = String.raw`#!/usr/bin/env node
const prompt = process.argv.at(-1);
if (prompt === "--version") process.exit(0);
const fence = String.fromCharCode(96).repeat(3);
if (prompt.endsWith("Await confirmation")) {
  console.log(fence+"ace-ui\n"+JSON.stringify({
    kind:"decision",title:"Apply changes?",requires_approval:true,options:[{name:"Keep draft"},{name:"Publish"}]
  })+"\n"+fence);
} else if (prompt.endsWith("Fail this test")) {
  console.error("Could not build"); process.exit(1);
} else if (prompt.endsWith("Hold this job")) {
  const timer = setInterval(() => {
    if (!require("node:fs").existsSync("release")) return;
    clearInterval(timer); console.log("Job finished");
  }, 100);
} else if (prompt.endsWith("Long reply")) {
  console.log("Long message\n\n".repeat(120));
} else console.log("Reply ready");
`;

async function api(path, body, method = body ? "POST" : "GET") {
  const res = await fetch(origin + "/api/" + path, {
    method, headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  assert(res.ok, path + " " + res.status);
  if (res.status !== 204) return res.json();
}
async function start() {
  host = spawn(process.env.ACE_TEST_BIN || "./target/debug/ace",
    ["daemon", "--host", "127.0.0.1", "--port", port, "--workspace", workspace, "--no-qr"], {
      env: { ...process.env, HOME: dir, ACE_HOME: dir + "/home", PATH: dir + ":" + process.env.PATH,
        ACE_NO_DESKTOP_NOTIFY: "1", ACE_NO_VOICE_DISCOVERY: "1" },
      stdio: "ignore",
    });
  for (let i = 0; i < 100; i++) {
    assert.equal(host.exitCode, null);
    if (await api("health").catch(() => null)) return;
    await pause(60);
  }
  throw Error("Host startup timeout");
}
async function stop() {
  if (host?.exitCode === null) {
    host.kill();
    await once(host, "exit");
  }
}
async function client(phone) {
  const page = await browser.newPage({
    viewport: { width: phone ? 384 : 1280, height: 820 }, hasTouch: phone, serviceWorkers: "block",
    colorScheme: phone ? "dark" : "light",
  });
  page.setDefaultTimeout(10000);
  page.on("pageerror", (e) => errors.push(e.message));
  await page.addInitScript(({ phone, peer }) => {
    if (phone) window.AceNative = { haptic() {} };
    if (peer) localStorage.setItem("ace.transport", "peer");
  }, { phone, peer: !!process.env.ACE_TEST_PEER });
  await page.goto(origin);
  await page.waitForSelector("#attachBtn:enabled");
  if (phone) await page.click("#historyButton");
  return page;
}
const row = (page, id) => page.locator('#spaces .history-row[data-chat-id="' + id + '"]');
async function details(page, id, label) {
  await page.locator('#spaces .history-row[data-chat-id="' + id + '"] + .icon-button').click();
  assert.equal(await page.textContent("#contextId"), id);
  await page.getByRole("button", { name: label, exact: true }).waitFor();
  assert(await page.locator("#contextDialog").evaluate((d) => d.scrollWidth <= d.clientWidth));
}
async function mark(page, id, label) {
  await details(page, id, label);
  await page.getByRole("button", { name: label, exact: true }).click();
  await page.waitForSelector("#contextDialog", { state: "hidden" });
}
async function status(page, id, value) {
  await page.waitForFunction(([id, value]) => {
    const button = document.querySelector('#spaces .history-row[data-chat-id="' + id + '"]');
    return button && (button.dataset.status || "") === value;
  }, [id, value]);
  assert.equal(await row(page, id).locator(".chat-status").count(), value ? 1 : 0);
}

async function workspaceBadge(page, count, selector = "#spaces .space-row.selected .space-link") {
  await page.waitForFunction(([selector, count]) => {
    const button = document.querySelector(selector);
    const badge = button?.querySelector(".space-icon .space-unread");
    return button && (count ? badge?.textContent === String(count) : !badge);
  }, [selector, count]);
  assert.equal(await page.getAttribute(selector, "aria-description"),
    count ? count + (count === 1 ? " unread chat" : " unread chats") : null);
}

async function run() {
  mkdirSync(dir + "/home");
  mkdirSync(workspace);
  writeFileSync(dir + "/fixture", fixture, { mode: 0o700 });
  writeFileSync(dir + "/home/providers.json", JSON.stringify({
    fixture: { provider: "custom", label: "Assistant", command: ["fixture"] },
  }));
  await start();
  const create = async (title) => (await api("chats", { ...target, title, completion_check: false })).id;
  const send = (id, text) => api("chats/" + id + "/messages", { ...target, text, request_id: randomUUID() });
  const idle = await create("Project notes");
  const running = await create("Run tests");
  const failed = await create("Build Android app");
  const unread = await create("Review changes");
  const question = await create("Release checklist");
  mkdirSync(dir + "/Other");
  const other = await api("workspaces", { workspace_path: dir + "/Other" });
  const otherLink = `#spaces [data-space-id="${other.id}"] .space-link`;
  const otherChats = [];
  for (let i = 0; i < 10; i++) {
    const chat = await api("chats", { ...target, workspace_id: other.id, title: "Other " + i, completion_check: false });
    await api("chats/" + chat.id + "/read", { unread: true }, "PATCH");
    otherChats.push(chat.id);
  }
  browser = await chromium.launch({ executablePath: process.env.CHROMIUM || "/usr/bin/chromium", args: ["--no-sandbox"] });
  const desktop = await client(false);
  await workspaceBadge(desktop, 0);
  await send(running, "Hold this job");
  await send(failed, "Fail this test");
  await send(unread, "Review");
  const answer = await send(question, "Await confirmation");
  const phone = await client(true);
  for (const page of [desktop, phone]) {
    for (const [id, expected] of [[question,"needs_input"], [unread,"unread"], [failed,"error"], [running,"working"], [idle,""]])
      await status(page, id, expected);
    assert(await row(page, question).getByText("Needs input", { exact: true }).isVisible());
    assert(await row(page, failed).getByText("Failed", { exact: true }).isVisible());
    await workspaceBadge(page, 2);
    await workspaceBadge(page, 2, "#workspace");
    await workspaceBadge(page, 10, otherLink);
    assert.equal(await page.textContent("#spaces .space-row.selected .space-link small"), "5");
    assert.equal(await page.getAttribute(otherLink, "aria-expanded"), "false");
    assert.equal(await page.locator("#contexts-" + other.id + " .history-row").count(), 0);
    assert(await page.locator(otherLink).evaluate((link) => {
      const badge = link.querySelector(".space-unread").getBoundingClientRect();
      const label = link.querySelector("span").getBoundingClientRect();
      const active = document.querySelector("#spaces .space-row.selected .space-link span").getBoundingClientRect();
      return badge.width > 0 && badge.right < label.left && badge.top >= link.getBoundingClientRect().top &&
        Math.abs(active.left - label.left) < 1;
    }));
    assert(await page.locator("#history").evaluate((e) => e.scrollWidth <= e.clientWidth));
    if (shot) {
      await pause(500);
      await page.locator("#history").screenshot({ path: shot + (page === desktop ? "-desktop" : "-phone") + ".png", animations: "disabled" });
    }
  }
  console.log("PASS desktop and phone status icons on live events and initial load");
  const otherChat = "chats/" + otherChats[0];
  await api(otherChat + "/read", { unread: false }, "PATCH");
  await workspaceBadge(desktop, 9, otherLink);
  await workspaceBadge(phone, 9, otherLink);
  // A new reply must reach the folder even when neither client has loaded its chats.
  const reply = await send(otherChats[0], "Reply in a collapsed workspace");
  for (const page of [desktop, phone]) {
    await workspaceBadge(page, 10, otherLink);
    assert.equal(await page.getAttribute(otherLink, "aria-expanded"), "false");
    assert.equal(await page.locator("#contexts-" + other.id + " .history-row").count(), 0);
    await workspaceBadge(page, 2, "#workspace");
  }
  await api(otherChat + "/read", [reply.message_id]);
  await workspaceBadge(desktop, 9, otherLink);
  await workspaceBadge(phone, 9, otherLink);
  await api("chats/" + otherChats[1] + "/archive", { archived: true }, "PATCH");
  await workspaceBadge(desktop, 8, otherLink);
  await workspaceBadge(phone, 8, otherLink);
  await workspaceBadge(desktop, 2);
  assert.equal(await desktop.locator("#contexts-" + other.id + " .history-row").count(), 0);
  console.log("PASS collapsed workspace badges update without loading chats or changing the selected workspace");
  await desktop.fill("#draft", "Keep my draft");
  const order = () => desktop.locator("#spaces .history-row").evaluateAll(rows => rows.map(r => r.dataset.chatId));
  const before = await order();
  await details(phone, unread, "Mark as read");
  if (shot) await phone.screenshot({ path: shot + "-mark-read.png", animations: "disabled" });
  await details(desktop, unread, "Mark as read");
  if (shot) await desktop.locator("#contextDialog").screenshot({ path: shot + "-light.png", animations: "disabled" });
  await desktop.fill("#contextName", "Unsaved rename");
  await desktop.click("#contextRead");
  await status(phone, unread, "");
  await workspaceBadge(phone, 1);
  await workspaceBadge(desktop, 1, "#workspace");
  await desktop.getByRole("button", { name: "Mark as unread", exact: true }).waitFor();
  assert.equal(await desktop.inputValue("#contextName"), "Unsaved rename");
  await desktop.keyboard.press("Escape");
  assert(!(await api("chats/" + unread + "/messages")).some(m => m.unread));
  const markUnread = phone.getByRole("button", { name: "Mark as unread", exact: true });
  await markUnread.waitFor();
  if (shot) await phone.screenshot({ path: shot + "-mark-unread.png", animations: "disabled" });
  await markUnread.tap();
  await status(desktop, unread, "unread");
  assert.deepEqual(await order(), before);
  assert.equal(await desktop.inputValue("#draft"), "Keep my draft");
  assert.equal(await desktop.locator("#spaces .history-row.selected").count(), 0);
  assert.equal(await phone.locator("#spaces .history-row.selected").count(), 0);
  console.log("PASS mark read and unread sync in an open menu without navigating, reordering or losing a draft");
  await mark(phone, question, "Mark as unread");
  await desktop.waitForSelector('#spaces [data-status="needs_input"][data-unread]');
  await workspaceBadge(desktop, 3);
  if (shot) await desktop.locator("#history").screenshot({ path: shot + "-pending.png", animations: "disabled" });
  await mark(desktop, question, "Mark as read");
  await status(phone, question, "needs_input");
  assert((await api("chats/" + question + "/messages")).some(m => m.needs_input));
  await mark(phone, running, "Mark as unread");
  await desktop.waitForSelector('#spaces [data-status="working"][data-unread]');
  await mark(desktop, running, "Mark as read");
  await status(phone, running, "working");
  console.log("PASS reminders coexist with outstanding decisions and active tasks");
  await row(phone, question).click();
  await phone.waitForSelector(".genui-decision");
  await api("chats/" + question + "/read", [answer.message_id]);
  await pause(500);
  await status(desktop, question, "needs_input");
  await phone.getByRole("button", { name: "Choose Keep draft" }).click();
  await phone.getByText("Reply ready", { exact: true }).first().waitFor();
  await status(desktop, question, "");
  await phone.click("#historyButton");
  await send(question, "Behind drawer");
  await status(desktop, question, "unread");
  await pause(700);
  await status(phone, question, "unread");
  await row(phone, question).click();
  await status(desktop, question, "");
  await row(desktop, failed).click();
  await status(phone, failed, "");
  console.log("PASS viewing never answers a decision, genuine reply resolves it, drawer protects unread, reads sync");
  writeFileSync(workspace + "/release", "");
  await status(phone, running, "unread");
  await row(desktop, running).click();
  await status(phone, running, "");
  await send(running, "Long reply");
  await status(phone, running, "unread");
  await status(phone, running, "");
  await desktop.evaluate(() => { document.querySelector("#scrollback").scrollTop = 0; });
  await send(running, "Not visible");
  await status(phone, running, "unread");
  await pause(650);
  await status(phone, running, "unread");
  await desktop.evaluate(() => { const s = document.querySelector("#scrollback"); s.scrollTop = s.scrollHeight; });
  await status(phone, running, "");
  await desktop.click("#terminalButton");
  await desktop.waitForSelector("#workspaceTerminal");
  await send(running, "Behind terminal");
  await status(phone, running, "unread");
  await pause(650);
  await status(phone, running, "unread");
  await desktop.click("#termBackBtn");
  await status(phone, running, "");
  console.log("PASS off-screen messages and terminal sessions keep results unread");
  await phone.click("#historyButton");
  await row(phone, running).click();
  await row(phone, running).and(phone.locator(".selected")).waitFor({ state: "attached" });
  await desktop.fill("#draft", "Unsent message");
  await mark(desktop, running, "Mark as unread");
  await status(phone, running, "unread");
  await phone.focus("#draft");
  await desktop.focus("#draft");
  await pause(700);
  await status(desktop, running, "unread");
  await desktop.reload();
  await desktop.waitForSelector("#attachBtn:enabled");
  await desktop.waitForSelector("#spaces .history-row.selected");
  await pause(700);
  await status(phone, running, "unread");
  await row(desktop, running).click();
  await status(phone, running, "");
  assert.equal(await desktop.inputValue("#draft"), "Unsent message");
  await mark(desktop, idle, "Mark as unread");
  await status(phone, idle, "unread");
  console.log("PASS already-open context stays unread through focus and reload until deliberately selected");
  await phone.close();
  await desktop.close();
  await stop();
  await start();
  const restored = await client(false);
  await status(restored, idle, "unread");
  await workspaceBadge(restored, 2);
  await row(restored, idle).click();
  await status(restored, idle, "");
  await status(restored, unread, "unread");
  await mark(restored, unread, "Mark as read");
  await status(restored, unread, "");
  await status(restored, failed, "");
  await status(restored, running, "");
  await status(restored, question, "");
  await workspaceBadge(restored, 0);
  assert.deepEqual(errors, []);
  console.log("PASS read state survives restart without browser storage");
}

run().catch((e) => { console.error(e, errors); process.exitCode = 1; }).finally(async () => {
  await browser?.close();
  await stop();
  rmSync(dir, { recursive: true, force: true });
});
