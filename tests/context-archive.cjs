// End-to-end verification of context archiving & restoring across desktop,
// Fold unfolded (802px) and Fold cover (384px) in dark and light modes.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { randomUUID } = require("node:crypto");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, writeFileSync, rmSync } = require("node:fs");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const dir = mkdtempSync("/tmp/ace-ctx-archive-");
const workspace = dir + "/Studio";
const port = process.env.ACE_TEST_PORT || "17896";
const origin = "http://127.0.0.1:" + port;
const target = { provider: "custom", launcher: "fixture" };
const shotDir = process.env.ACE_ARCHIVE_SHOTS || "";
let browser, host;
const errors = [];

const fixture = String.raw`#!/usr/bin/env node
const prompt = process.argv.at(-1);
if (prompt === "--version") process.exit(0);
if (prompt.includes("Hold this job")) {
  const timer = setInterval(() => {
    if (!require("node:fs").existsSync("release")) return;
    clearInterval(timer);
    console.log("Job finished");
  }, 100);
} else {
  console.log("Archived history preserved: " + prompt.split("\n").pop());
}
`;

async function api(path, body, method) {
  const res = await fetch(origin + "/api/" + path, {
    method: method || (body ? "POST" : "GET"),
    headers: body ? { "Content-Type": "application/json" } : {},
    body: body ? JSON.stringify(body) : undefined,
  });
  const text = await res.text();
  if (!res.ok) throw Error(`${path} ${res.status}: ${text}`);
  return text ? JSON.parse(text) : null;
}

async function start() {
  host = spawn(
    process.env.ACE_TEST_BIN || "./target/debug/ace",
    ["daemon", "--host", "127.0.0.1", "--port", port, "--workspace", workspace, "--no-qr"],
    {
      env: {
        ...process.env,
        HOME: dir,
        ACE_HOME: dir + "/home",
        PATH: dir + ":" + process.env.PATH,
        ACE_NO_DESKTOP_NOTIFY: "1",
        ACE_NO_VOICE_DISCOVERY: "1",
      },
      stdio: "ignore",
    },
  );
  for (let i = 0; i < 120; i++) {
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

async function openClient({ width, height, colorScheme, phone = false }) {
  const page = await browser.newPage({
    viewport: { width, height },
    hasTouch: phone,
    serviceWorkers: "block",
    colorScheme,
  });
  page.setDefaultTimeout(12000);
  page.on("pageerror", (e) => errors.push(`${width}/${colorScheme}: ${e.message}`));
  if (phone) {
    await page.addInitScript(() => {
      window.AceNative = { haptic() {} };
    });
  }
  await page.goto(origin);
  await page.waitForSelector("#attachBtn:enabled");
  return page;
}

async function run() {
  mkdirSync(dir + "/home");
  mkdirSync(workspace);
  if (shotDir) mkdirSync(shotDir, { recursive: true });
  writeFileSync(dir + "/fixture", fixture, { mode: 0o700 });
  writeFileSync(
    dir + "/home/providers.json",
    JSON.stringify({
      fixture: { provider: "custom", label: "Assistant", command: ["fixture"] },
    }),
  );
  await start();

  const spaces = await api("workspaces");
  const studio = spaces.items.find((w) => w.path === workspace);
  assert.ok(studio);

  const c1 = await api("chats", {
    ...target,
    workspace_id: studio.id,
    title: "Release notes",
    completion_check: false,
  });
  const c2 = await api("chats", {
    ...target,
    workspace_id: studio.id,
    title: "Long running task",
    completion_check: false,
  });

  // Populate c1 with a completed exchange and attach a schedule.
  await api(`chats/${c1.id}/messages`, {
    ...target,
    workspace_id: studio.id,
    text: "Summarize v2 notes",
    request_id: randomUUID(),
  });
  for (let i = 0; i < 80; i++) {
    const msgs = await api(`chats/${c1.id}/messages`);
    if (msgs.length >= 2 && msgs[1].status === "completed") break;
    await pause(50);
  }
  const job = await api("schedules", {
    chat_id: c1.id,
    workspace_id: studio.id,
    target,
    name: "Daily notes check",
    prompt: "Check release notes",
    cron: "0 9 * * *",
    timezone: "UTC",
  });

  // Start a held turn on c2 to test conflict error on running context.
  await api(`chats/${c2.id}/messages`, {
    ...target,
    workspace_id: studio.id,
    text: "Hold this job",
    request_id: randomUUID(),
  });

  browser = await chromium.launch({
    executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
    args: ["--no-sandbox"],
  });

  // 1. Desktop dark + Desktop light cross-client sync & full flow
  const desktop = await openClient({ width: 1280, height: 860, colorScheme: "dark" });
  const peer = await openClient({ width: 1280, height: 860, colorScheme: "light" });

  // Initially Archived contexts disclosure is hidden.
  assert.ok(await desktop.isHidden("#archivedContexts"));
  assert.ok(await peer.isHidden("#archivedContexts"));

  // Attempting to archive running context c2 surfaces the conflict error cleanly.
  await desktop.click(`#spaces .history-row[data-chat-id="${c2.id}"] + .icon-button`);
  await desktop.waitForSelector("#contextDialog[open]");
  assert.equal(await desktop.textContent("#archiveContext"), "Archive context");
  assert.ok(await desktop.locator("#contextDialog").evaluate((d) => d.scrollWidth <= d.clientWidth));
  await desktop.click("#archiveContext");
  await desktop.waitForSelector("#contextError:has-text('running tasks')");
  await desktop.click("#contextDialog [data-close]");

  // Open c1 on BOTH desktop and peer so we verify active-view archiving AND remote-device read-only sync.
  await desktop.click(`#spaces .history-row[data-chat-id="${c1.id}"]`);
  await desktop.waitForSelector("article.assistant:has-text('Archived history preserved')");
  await peer.click(`#spaces .history-row[data-chat-id="${c1.id}"]`);
  await peer.waitForSelector("article.assistant:has-text('Archived history preserved')");

  // Open Context details via the top header crumb on desktop and archive c1.
  await desktop.click("#contextHeader");
  await desktop.waitForSelector("#contextDialog[open]");
  if (shotDir) {
    await desktop.locator("#contextDialog").screenshot({
      path: shotDir + "/desktop-dark-context-dialog.png",
      animations: "disabled",
    });
  }
  await desktop.click("#archiveContext");
  await desktop.waitForSelector("#contextDialog", { state: "hidden" });

  // Desktop navigates to the clean welcome state, shows Archived contexts (1), and offers Undo.
  await desktop.waitForSelector("#archivedContexts:not([hidden])");
  assert.equal(await desktop.textContent("#archivedContextCount"), "(1)");
  await desktop.waitForSelector(`#spaces [data-chat-id="${c1.id}"]`, { state: "detached" });
  await desktop.waitForSelector("#notice[data-open='true']:has-text('Context archived.')");

  // Meanwhile, peer (which had c1 open) stays on c1 in read-only mode with the Archived banner!
  await peer.waitForSelector("#archivedContextBanner:not([hidden])");
  await peer.waitForSelector("#archivedContexts:not([hidden])");
  assert.ok(await peer.isDisabled("#send"));
  assert.ok(await peer.isDisabled("#attachBtn"));
  assert.ok(await peer.isDisabled("#composerOptionsBtn"));
  assert.equal(await peer.getAttribute("#draft", "placeholder"), "Restore this context to send messages");
  if (shotDir) {
    await peer.screenshot({
      path: shotDir + "/desktop-light-archived-banner.png",
      animations: "disabled",
    });
  }

  // Attached schedule was automatically paused and labeled Archived in the Schedules tab.
  const pausedJob = await api(`schedules/${job.id}`);
  assert.equal(pausedJob.paused, true);
  await desktop.click('#sidebarSwitcher [data-sidebar-tab="schedules"]');
  await desktop.waitForSelector(`.schedule-row[data-schedule-id="${job.id}"]:has-text('Paused')`);
  await desktop.waitForSelector(`.schedule-row[data-schedule-id="${job.id}"]:has-text('Archived')`);
  await desktop.click('#sidebarSwitcher [data-sidebar-tab="chats"]');

  // Click Undo in the notice on desktop -> restores AND reopens c1!
  await desktop.click("#notice button:has-text('Undo')");
  await desktop.waitForSelector("#archivedContexts", { state: "hidden" });
  await desktop.waitForSelector(`#spaces .history-row[data-chat-id="${c1.id}"]`);
  await desktop.waitForSelector("article.assistant:has-text('Archived history preserved')");
  await peer.waitForSelector("#archivedContextBanner", { state: "hidden" });
  assert.ok(await peer.isEnabled("#attachBtn"));

  // Archive c1 again, then inspect it from the Archived contexts disclosure on desktop.
  await desktop.click("#contextHeader");
  await desktop.click("#archiveContext");
  await desktop.waitForSelector("#archivedContexts:not([hidden])");
  await desktop.click("#archivedContexts summary");
  await desktop.waitForSelector(`#archivedContextList .history-row[data-chat-id="${c1.id}"]`);
  assert.match(
    await desktop.textContent(`#archivedContextList .history-row[data-chat-id="${c1.id}"]`),
    /Release notes.*Studio/,
  );
  await desktop.click(`#archivedContextList .history-row[data-chat-id="${c1.id}"]`);
  await desktop.waitForSelector("#archivedContextBanner:not([hidden])");
  await desktop.waitForSelector("article.assistant:has-text('Archived history preserved')");
  if (shotDir) {
    await desktop.waitForFunction(() => !document.querySelector("#view-prism.entering-thread"));
    await desktop.screenshot({
      path: shotDir + "/desktop-dark-archived-view.png",
      animations: "disabled",
    });
  }

  // Reload while viewing archived context -> preserves read-only archived view!
  await desktop.reload();
  await desktop.waitForSelector("#archivedContextBanner:not([hidden])");
  await desktop.waitForSelector("article.assistant:has-text('Archived history preserved')");
  assert.ok(await desktop.isDisabled("#send"));

  // 2. Fold unfolded (802px) dark + Fold cover (384px) dark & light
  const foldUnfolded = await openClient({ width: 802, height: 920, colorScheme: "dark", phone: false });
  await foldUnfolded.click("#historyButton");
  await foldUnfolded.waitForSelector("#archivedContexts:not([hidden])");
  await foldUnfolded.click("#archivedContexts summary");
  await foldUnfolded.click(`#archivedContextList .history-row[data-chat-id="${c1.id}"]`);
  await foldUnfolded.waitForSelector("#archivedContextBanner:not([hidden])");
  await foldUnfolded.waitForFunction(() => !document.querySelector("#view-prism.drawer"));
  assert.ok(
    await foldUnfolded.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth),
  );
  if (shotDir) {
    await foldUnfolded.waitForFunction(() => !document.querySelector("#view-prism.entering-thread"));
    await foldUnfolded.screenshot({
      path: shotDir + "/fold-unfolded-802-dark.png",
      animations: "disabled",
    });
  }

  const foldCover = await openClient({ width: 384, height: 822, colorScheme: "dark", phone: true });
  await foldCover.click("#historyButton");
  await foldCover.waitForSelector("#archivedContexts:not([hidden])");
  await foldCover.click("#archivedContexts summary");
  await foldCover.waitForSelector(`#archivedContextList .history-row[data-chat-id="${c1.id}"]`);
  if (shotDir) {
    await foldCover.waitForFunction(() => !document.querySelector("#view-prism.settling"));
    await foldCover.screenshot({
      path: shotDir + "/fold-cover-384-dark-drawer.png",
      animations: "disabled",
    });
  }

  // Open Context details on Fold cover -> zero horizontal overflow!
  await foldCover.click(`#archivedContextList .history-row[data-chat-id="${c1.id}"] + .icon-button`);
  await foldCover.waitForSelector("#contextDialog[open]");
  assert.equal(await foldCover.textContent("#archiveContext"), "Restore context");
  assert.ok(await foldCover.locator("#contextDialog").evaluate((d) => d.scrollWidth <= d.clientWidth));
  if (shotDir) {
    await foldCover.locator("#contextDialog").screenshot({
      path: shotDir + "/fold-cover-384-dark-dialog.png",
      animations: "disabled",
    });
  }
  await foldCover.click("#contextDialog [data-close]");

  // Tap the archived context row on Fold cover -> drawer closes, read-only banner visible with zero overflow!
  await foldCover.click(`#archivedContextList .history-row[data-chat-id="${c1.id}"]`);
  await foldCover.waitForSelector("#archivedContextBanner:not([hidden])");
  assert.ok(
    await foldCover.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth),
  );
  if (shotDir) {
    await foldCover.waitForFunction(
      () => !document.querySelector("#view-prism.settling, #view-prism.entering-thread"),
    );
    await foldCover.screenshot({
      path: shotDir + "/fold-cover-384-dark-banner.png",
      animations: "disabled",
    });
  }

  // Restore from the in-chat Restore button on Fold cover -> unlocks composer across all clients!
  await foldCover.click("#restoreContextBtn");
  await foldCover.waitForSelector("#archivedContextBanner", { state: "hidden" });
  await desktop.waitForSelector("#archivedContextBanner", { state: "hidden" });
  await desktop.waitForSelector("#archivedContexts", { state: "hidden" });
  await desktop.waitForSelector(`#spaces .history-row[data-chat-id="${c1.id}"]`);

  // Sending a follow-up message now succeeds after restoring!
  await foldCover.fill("#draft", "Follow-up after restore");
  await foldCover.click("#send");
  await foldCover.waitForSelector("article.assistant:has-text('Follow-up after restore')");

  // Release c2 so teardown is clean.
  writeFileSync(workspace + "/release", "ok");
  for (let i = 0; i < 60; i++) {
    const ch = await api(`chats/${c2.id}`);
    if (!ch.active_message) break;
    await pause(50);
  }

  assert.deepEqual(errors, [], `Page errors: ${errors.join("; ")}`);
  console.log(
    "PASS: context archive/restore across desktop, Fold unfolded, Fold cover, dark/light, Undo, read-only guards, running-task rejection, schedule pause and cross-client sync",
  );
}

run()
  .catch((e) => {
    console.error(e);
    process.exitCode = 1;
  })
  .finally(async () => {
    if (browser) await browser.close();
    await stop();
    rmSync(dir, { recursive: true, force: true });
  });
