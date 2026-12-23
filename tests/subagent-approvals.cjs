// End-to-end verification for live mid-run subagent approvals (orchestrator escalation
// to user -> Approve/Deny from Main Chat and from Tasks panel -> subagent resumes in place),
// direct approval of paused subagent decision cards inside Tasks, and Stop revocation.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { randomUUID } = require("node:crypto");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, writeFileSync, rmSync } = require("node:fs");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const dir = mkdtempSync("/tmp/ace-subagent-approvals-");
const workspace = dir + "/Studio";
const port = process.env.ACE_TEST_PORT || "17937";
const origin = "http://127.0.0.1:" + port;
const bin = process.env.ACE_TEST_BIN || "./target/debug/ace";
const shot = process.env.ACE_SUBAGENT_APPROVAL_SHOT || "";
let browser, host;
const errors = [];

const orchFixture = String.raw`#!/usr/bin/env node
const prompt = process.argv.at(-1);
if (prompt === "--version") process.exit(0);
if (prompt.includes("answering a live read-only question")) {
  const esc = prompt.match(/\[\[ACE_ORCH_ESCALATE_[a-f0-9]+\]\]/);
  if (prompt.includes("drop compatibility with v1")) {
    console.log((esc ? esc[0] + " " : "") + "User never stated whether v1 config compatibility can be dropped.");
  } else {
    console.log("Use compact layout tokens.");
  }
} else if (prompt.includes("main ACE chat")) {
  const del = prompt.match(/\[\[ACE_DELEGATE_[a-f0-9]+\]\]/);
  console.log(del ? del[0] : "Orchestrator handled.");
} else {
  console.log("Orchestrator ok.");
}
`;

const workerFixture = String.raw`#!/usr/bin/env node
const { execFileSync } = require("node:child_process");
const prompt = process.argv.at(-1);
if (prompt === "--version") process.exit(0);
const fence = String.fromCharCode(96).repeat(3);
const current = prompt.split(/(?:Current user|User) message:\n/).at(-1).trim();

if (current.includes("Live escalate v1 config")) {
  console.log("Checking legacy config parser...");
  const raw = execFileSync(
    process.env.ACE_CLI,
    [
      "orchestrator",
      "ask",
      "Should I drop compatibility with v1 config files?",
      "--title",
      "Drop v1 config compatibility?",
      "--detail",
      "Removes legacy parser in config.rs",
    ],
    { encoding: "utf8" },
  );
  const res = JSON.parse(raw);
  if (res.action !== "approved" || res.approved !== true) {
    throw Error("Expected approved live response, got: " + raw);
  }
  console.log("Approved live: " + res.answer);
} else if (current.includes("Live deny backups")) {
  console.log("Inspecting backup directory...");
  const raw = execFileSync(
    process.env.ACE_CLI,
    [
      "orchestrator",
      "ask",
      "Can I delete the old backup directory?",
      "--approval",
      "--title",
      "Delete old backups?",
      "--detail",
      "rm -rf ./backups-2025",
    ],
    { encoding: "utf8" },
  );
  const res = JSON.parse(raw);
  if (res.action !== "denied" || res.approved !== false) {
    throw Error("Expected denied live response, got: " + raw);
  }
  console.log("Denied live: " + res.answer);
} else if (current.includes("Live stop test")) {
  console.log("Preparing release tag...");
  execFileSync(
    process.env.ACE_CLI,
    [
      "orchestrator",
      "ask",
      "Can I push release tag v9.0?",
      "--approval",
      "--title",
      "Push tag v9.0?",
    ],
    { encoding: "utf8" },
  );
  console.log("Should not complete after stop.");
} else if (current.includes("Paused deploy decision")) {
  console.log(
    "Release build passed.\n\n" +
      fence +
      "ace-ui\n" +
      JSON.stringify({
        kind: "decision",
        requires_approval: true,
        title: "Deploy release to staging?",
        summary: "Deploys verified artifact to staging only.",
        options: [
          { name: "Deploy now", requires_approval: true, recommended: true },
          { name: "Skip" },
        ],
      }) +
      "\n" +
      fence,
  );
} else if (current.includes("Go with Deploy now.")) {
  console.log("Deployed release to staging and verified health.");
} else {
  console.log("Worker done.");
}
`;

async function api(path, body, method = body !== undefined ? "POST" : "GET") {
  const res = await fetch(origin + "/api/" + path, {
    method,
    headers: { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  return { ok: res.ok, status: res.status, data: res.status === 204 ? null : await res.json().catch(() => null) };
}

async function mustApi(path, body, method) {
  const r = await api(path, body, method);
  assert(r.ok, `${path} failed (${r.status}): ${JSON.stringify(r.data)}`);
  return r.data;
}

async function start() {
  host = spawn(bin, ["daemon", "--host", "127.0.0.1", "--port", port, "--workspace", workspace, "--no-qr"], {
    env: {
      ...process.env,
      HOME: dir,
      ACE_HOME: dir + "/home",
      PATH: dir + ":" + process.env.PATH,
      ACE_NO_DESKTOP_NOTIFY: "1",
      ACE_NO_VOICE_DISCOVERY: "1",
    },
    stdio: "ignore",
  });
  for (let i = 0; i < 100; i++) {
    assert.equal(host.exitCode, null);
    if ((await api("health").catch(() => null))?.ok) return;
    await pause(60);
  }
  throw Error("Host startup timeout");
}

async function stopHost() {
  if (host?.exitCode === null) {
    host.kill();
    await once(host, "exit");
  }
}

async function wait(check) {
  for (let i = 0; i < 200; i++) {
    const val = await check();
    if (val) return val;
    await pause(50);
  }
  throw Error("Timed out waiting for condition");
}

async function openClient(viewport, colorScheme, hasTouch = false) {
  const page = await browser.newPage({
    viewport,
    hasTouch,
    serviceWorkers: "block",
    colorScheme,
  });
  page.setDefaultTimeout(10000);
  page.on("pageerror", (e) => errors.push(e.message));
  await page.addInitScript(() => {
    window.notifications = [];
    window.AceNative = {
      haptic() {},
      notifyCompletion(heading, body, route) {
        window.notifications.push({ heading, body, route });
      },
    };
  });
  await page.goto(origin);
  await page.waitForSelector("#attachBtn:enabled");
  return page;
}

async function run() {
  mkdirSync(dir + "/home");
  mkdirSync(workspace);
  writeFileSync(dir + "/orch-cli", orchFixture, { mode: 0o700 });
  writeFileSync(dir + "/worker-cli", workerFixture, { mode: 0o700 });
  writeFileSync(
    dir + "/home/providers.json",
    JSON.stringify({
      orch: { provider: "custom", label: "Main Agent", command: ["orch-cli"] },
      worker: { provider: "custom", label: "Subagent", command: ["worker-cli"] },
    }),
  );
  await start();

  const chat = await mustApi("chats", {
    provider: "custom",
    launcher: "orch",
    subagent_target: { provider: "custom", launcher: "worker" },
    title: "Subagent Approvals",
    completion_check: false,
    assumed_intent: { enabled: false, timeout_minutes: 15 },
  });
  const sendTask = (text) =>
    mustApi("chats/" + chat.id + "/messages", {
      provider: "custom",
      launcher: "orch",
      new_task: true,
      request_id: randomUUID(),
      text,
    });

  browser = await chromium.launch({
    executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
    args: ["--no-sandbox"],
  });
  const desktopDark = await openClient({ width: 1280, height: 820 }, "dark", false);
  const foldCoverLight = await openClient({ width: 384, height: 822 }, "light", true);

  await desktopDark.locator(`#spaces .history-row[data-chat-id="${chat.id}"]`).click();
  await foldCoverLight.click("#historyButton");
  await foldCoverLight.locator(`#spaces .history-row[data-chat-id="${chat.id}"]`).click();

  // 1. Live mid-run escalation when main agent isn't sure -> approved from Main Chat with guidance note!
  await desktopDark.fill("#draft", "Unsent main draft");
  const t1 = await sendTask("Live escalate v1 config");
  const mainCard = desktopDark.locator("#subagentApprovalStack .subagent-approval-card");
  await mainCard.waitFor();
  await foldCoverLight.locator("#subagentApprovalStack .subagent-approval-card").waitFor();

  assert.match(await mainCard.innerText(), /Drop v1 config compatibility\?/);
  assert.match(await mainCard.innerText(), /Removes legacy parser in config\.rs/);
  assert.match(await mainCard.innerText(), /Main agent:.*never stated/);
  assert.equal(
    await desktopDark.locator(`#spaces .history-row[data-chat-id="${chat.id}"]`).getAttribute("data-status"),
    "needs_input",
  );
  assert(await desktopDark.locator("#tasksButton").evaluate((el) => el.classList.contains("attention")));
  assert(
    await foldCoverLight
      .locator("#subagentApprovalStack")
      .evaluate((el) => el.scrollWidth <= el.clientWidth + 1),
    "Mobile live approval card overflowed horizontally",
  );
  // Notification fired for chat#task
  await desktopDark.waitForFunction(
    (route) => window.notifications.some((n) => n.route === route && /Approval needed/.test(n.heading)),
    `${chat.id}#${t1.task_id}`,
  );
  if (shot) {
    await pause(150);
    await desktopDark.screenshot({ path: shot + "-main-desktop-dark.png", animations: "disabled" });
    await foldCoverLight.screenshot({ path: shot + "-main-fold-cover-light.png", animations: "disabled" });
  }

  await mainCard.locator(".subagent-approval-note").fill("Keep a deprecation warning");
  await mainCard.getByRole("button", { name: /^Approve/ }).click();
  await desktopDark.waitForSelector("#subagentApprovalStack", { state: "hidden" });
  await foldCoverLight.waitForSelector("#subagentApprovalStack", { state: "hidden" });

  await wait(async () => {
    const msgs = await mustApi("chats/" + chat.id + "/messages?task_id=" + t1.task_id);
    return msgs.find(
      (m) =>
        m.id === t1.message_id &&
        m.status === "completed" &&
        m.text.includes("Approved live: Approved by user: Keep a deprecation warning"),
    );
  });
  assert.equal(await desktopDark.inputValue("#draft"), "Unsent main draft");
  console.log("PASS Flow 1: live orchestrator escalation approved in main chat, subagent resumed in place");

  // 2. Live mid-run explicit approval -> opened inside Tasks panel & denied with reason!
  const t2 = await sendTask("Live deny backups");
  await desktopDark.locator("#subagentApprovalStack .subagent-approval-card").waitFor();
  await foldCoverLight.locator("#subagentApprovalStack .subagent-approval-card").waitFor();

  // Open task panel on desktop & unfolded Fold viewport, verify Needs your input grouping + Task detail card.
  await desktopDark.click("#tasksButton");
  const row2 = desktopDark.locator(`#taskList [data-task="${t2.task_id}"]`);
  await row2.waitFor();
  assert.equal(
    (await desktopDark.locator("#taskList h3").first().innerText()).toLowerCase(),
    "needs your input",
  );
  assert.match(await row2.innerText(), /Approval needed/);
  assert.match(await row2.innerText(), /Delete old backups\?/);
  await row2.click();

  const taskCard = desktopDark.locator("#taskApproval .subagent-approval-card");
  await taskCard.waitFor();
  assert.equal(await desktopDark.textContent("#taskStatus"), "Approval needed");
  assert.match(await desktopDark.textContent("#taskActivity"), /Waiting for approval/);
  assert.match(await taskCard.innerText(), /rm -rf \.\/backups-2025/);

  // Also check Fold unfolded (802px) inside #taskDetail with zero overflow!
  await foldCoverLight.setViewportSize({ width: 802, height: 822 });
  await foldCoverLight.locator("#subagentApprovalStack .subagent-approval-open").click();
  await foldCoverLight.locator("#taskApproval .subagent-approval-card").waitFor();
  assert(
    await foldCoverLight
      .locator("#taskDialog")
      .evaluate((el) => el.scrollWidth <= el.clientWidth + 1),
    "Unfolded Fold task dialog overflowed horizontally with approval card",
  );
  if (shot) {
    await pause(150);
    await desktopDark.screenshot({ path: shot + "-task-desktop-dark.png", animations: "disabled" });
    await foldCoverLight.screenshot({ path: shot + "-task-fold-unfolded-light.png", animations: "disabled" });
  }

  await taskCard.locator(".subagent-approval-note").fill("Keep backups until Friday");
  await taskCard.getByRole("button", { name: /^Deny/ }).click();
  await desktopDark.waitForSelector("#taskApproval", { state: "hidden" });
  await foldCoverLight.waitForSelector("#taskApproval", { state: "hidden" });

  await wait(async () => {
    const msgs = await mustApi("chats/" + chat.id + "/messages?task_id=" + t2.task_id);
    return msgs.find(
      (m) =>
        m.id === t2.message_id &&
        m.status === "completed" &&
        m.text.includes("Denied live: Denied by user: Keep backups until Friday"),
    );
  });
  console.log("PASS Flow 2: live subagent approval denied inside Tasks panel, subagent resumed in place");

  // 3. Paused subagent ace-ui approval card approved directly inside #taskDetail!
  const t3 = await sendTask("Paused deploy decision");
  await wait(async () => {
    const ch = await mustApi("chats/" + chat.id);
    return ch.pending_inputs?.some((p) => p.message_id === t3.message_id && p.requires_approval);
  });
  await desktopDark.click("#taskBack");
  const row3 = desktopDark.locator(`#taskList [data-task="${t3.task_id}"]`);
  await row3.waitFor();
  await row3.click();

  const pausedTaskCard = desktopDark.locator("#taskApproval .subagent-approval-card");
  await pausedTaskCard.waitFor();
  assert.match(await pausedTaskCard.innerText(), /Deploy release to staging\?/);
  await pausedTaskCard.getByRole("button", { name: "Choose Deploy now", exact: true }).click();
  await desktopDark.waitForSelector("#taskApproval", { state: "hidden" });
  await wait(async () => {
    const msgs = await mustApi("chats/" + chat.id + "/messages?task_id=" + t3.task_id);
    return msgs.some(
      (m) => m.role === "assistant" && m.status === "completed" && m.text.includes("Deployed release to staging"),
    );
  });
  assert.equal((await mustApi("chats/" + chat.id)).pending_inputs, undefined);
  console.log("PASS Flow 3: paused subagent decision card approved directly inside Tasks detail");

  // 4. Stopping a running subagent revokes its live approval across both devices immediately!
  const t4 = await sendTask("Live stop test");
  const stopCard = desktopDark.locator("#subagentApprovalStack .subagent-approval-card");
  await stopCard.waitFor();
  const approvalId = await stopCard.getAttribute("data-approval-id");
  await foldCoverLight.locator("#subagentApprovalStack .subagent-approval-card").waitFor();

  await desktopDark.click("#taskBack");
  const row4 = desktopDark.locator(`#taskList [data-task="${t4.task_id}"]`);
  await row4.waitFor();
  await row4.click();
  await desktopDark.locator("#taskActions .task-stop").click();

  await desktopDark.waitForSelector("#subagentApprovalStack", { state: "hidden" });
  await desktopDark.waitForSelector("#taskApproval", { state: "hidden" });
  await foldCoverLight.waitForSelector("#subagentApprovalStack", { state: "hidden" });
  const late = await api("chats/" + chat.id + "/subagent-approvals/" + approvalId, { decision: "approve" });
  assert.equal(late.status, 409, "Late decision after Stop must return 409 Conflict");
  console.log("PASS Flow 4: stopping subagent immediately revokes live approval across devices");

  assert.deepEqual(errors, []);
  await desktopDark.close();
  await foldCoverLight.close();
}

run()
  .catch((e) => {
    console.error(e);
    process.exitCode = 1;
  })
  .finally(async () => {
    await browser?.close();
    await stopHost();
    rmSync(dir, { recursive: true, force: true });
  });
