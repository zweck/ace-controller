// End-to-end verification for post-failure verification verdicts (false negative,
// bounded auto-retry, confirmed failure, retry exhaustion) and recovery actions in UI.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { randomUUID } = require("node:crypto");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, writeFileSync, rmSync } = require("node:fs");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const dir = mkdtempSync("/tmp/ace-failure-checks-");
const workspace = dir + "/Studio";
const port = process.env.ACE_TEST_PORT || "17937";
const origin = "http://127.0.0.1:" + port;
const bin = process.env.ACE_TEST_BIN || "./target/debug/ace";
let browser, host;
const errors = [];

const orchFixture = String.raw`#!/usr/bin/env node
const prompt = process.argv.at(-1);
if (prompt === "--version") process.exit(0);

if (prompt.includes("ACE failure check:")) {
  const cont = prompt.match(/\[\[ACE_ORCH_CONTINUE_[a-f0-9]+\]\]/)?.[0];
  const fn = prompt.match(/\[\[ACE_FAILURE_FALSE_NEGATIVE_[a-f0-9]+\]\]/)?.[0];
  const cf = prompt.match(/\[\[ACE_FAILURE_CONFIRMED_[a-f0-9]+\]\]/)?.[0];
  const latestReq = (prompt.split("Latest user request:\n")[1] || "").split(/\n\nFailed (?:subagent|agent) error:/)[0].trim();
  if (latestReq.includes("False negative 300s")) {
    console.log(fn + "\nVerified complete: API finished the build and wrote dist/app.js despite the 300s silence error.");
  } else if (latestReq.includes("Auto retry 300s")) {
    console.log(cont + "\nThe API is responsive now; finish the remaining file and verify.");
  } else if (latestReq.includes("Confirmed failure case")) {
    console.log(cf + "\nConfirmed legitimate failure: build failed with a missing config file.");
  } else if (latestReq.includes("Bounded stop case")) {
    console.log(cont + "\nRetry once cleanly.");
  } else if (latestReq.includes("Direct false negative case")) {
    console.log(fn + "\nVerified complete on main chat: work succeeded despite the 300s timeout.");
  } else {
    console.log(cf + "\nConfirmed failure.");
  }
} else if (prompt.includes("ACE completion check:")) {
  console.log("Verified complete — all checks passed.");
} else if (prompt.includes("main ACE chat")) {
  const current = prompt.split(/(?:Current user|User) message:\n/).at(-1).trim();
  const del = prompt.match(/\[\[ACE_DELEGATE_[a-f0-9]+\]\]/)?.[0];
  if (current.includes("Direct false negative case")) {
    console.error("Antigravity timed out after 300s of silence");
    process.exit(1);
  }
  if (del && /(False negative 300s|Auto retry 300s|Confirmed failure case|Bounded stop case)/.test(current)) {
    console.log(del + ' {"target":{"launcher":"worker"}}');
  } else {
    console.log("Direct answer: " + current);
  }
} else {
  console.log("Orchestrator fallback.");
}
`;

const workerFixture = String.raw`#!/usr/bin/env node
const prompt = process.argv.at(-1);
if (prompt === "--version") process.exit(0);
const current = prompt.split(/(?:Current user|User) message:\n/).at(-1).trim();

if (current.includes("Continue from the current workspace state")) {
  console.log("Recovered after clicking Continue: fixed config and passed checks.");
  process.exit(0);
}
if (current.includes("Failure-check instructions:") && current.includes("finish the remaining file")) {
  console.log("Completed cleanly on automatic retry.");
  process.exit(0);
}
if (current.includes("Failure-check instructions:") && current.includes("Retry once cleanly.")) {
  console.error("API timed out after 300 seconds with no answer");
  process.exit(1);
}
if (current.includes("False negative 300s")) {
  console.error("Antigravity timed out after 300s of silence");
  process.exit(1);
}
if (current.includes("Auto retry 300s")) {
  console.error("API timed out after 300 seconds with no answer");
  process.exit(1);
}
if (current.includes("Confirmed failure case")) {
  console.error("Antigravity timed out after 300s of silence");
  process.exit(1);
}
if (current.includes("Bounded stop case")) {
  if (prompt.includes("Automatic retry resend")) {
    console.log("Manual retry succeeded.");
    process.exit(0);
  }
  console.error("API timed out after 300 seconds with no answer");
  process.exit(1);
}
console.log("Worker finished: " + current);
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

async function waitIdle(chatId) {
  for (let i = 0; i < 200; i++) {
    const ch = await mustApi("chats/" + chatId);
    if (!ch.active_message && !ch.active_subagents) return ch;
    await pause(50);
  }
  throw Error("Timed out waiting for chat to become idle");
}

async function run() {
  mkdirSync(dir + "/home");
  mkdirSync(workspace);
  writeFileSync(dir + "/orch-cli", orchFixture, { mode: 0o700 });
  writeFileSync(dir + "/worker-cli", workerFixture, { mode: 0o700 });
  writeFileSync(
    dir + "/home/providers.json",
    JSON.stringify({
      orch: { provider: "custom", label: "Orchestrator", command: ["orch-cli"] },
      worker: { provider: "custom", label: "Worker", command: ["worker-cli"] },
    }),
  );
  await start();

  const chat = await mustApi("chats", {
    provider: "custom",
    launcher: "orch",
    subagent_target: { provider: "custom", launcher: "worker" },
    title: "Failure Triage",
    completion_check: false,
  });

  browser = await chromium.launch({
    executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
    args: ["--no-sandbox"],
  });
  const page = await browser.newPage({
    viewport: { width: 1280, height: 820 },
    serviceWorkers: "block",
    colorScheme: "dark",
  });
  page.setDefaultTimeout(10000);
  page.on("pageerror", (e) => errors.push(e.message));
  await page.addInitScript((id) => {
    localStorage.setItem("ace.active", id);
    window.notifications = [];
    window.AceNative = {
      haptic() {},
      notifyCompletion(heading, body, route, failed) {
        window.notifications.push({ heading, body, route, failed });
      },
      consumePendingChat() {
        return "";
      },
    };
  }, chat.id);
  await page.goto(origin);
  await page.waitForSelector("#attachBtn:enabled");

  const send = async (text) => {
    await mustApi("chats/" + chat.id + "/messages", {
      provider: "custom",
      launcher: "orch",
      request_id: randomUUID(),
      text,
    });
    return waitIdle(chat.id);
  };

  // 1. False negative: green verdict banner, softened earlier issue without retry buttons, non-error notification.
  const chFn = await send("False negative 300s");
  assert.notEqual(chFn.attention, "error");
  await page.locator('.failure-verdict.is-false-negative', { hasText: "False negative" }).waitFor();
  await page.locator('article.check[data-verdict="false_negative"]', { hasText: "Verified complete" }).waitFor();
  const resolvedIssue = page.locator("article.assistant .issue.is-resolved").first();
  await resolvedIssue.waitFor();
  assert.match(await resolvedIssue.innerText(), /Cleared false negative:.*300s of silence/);
  assert.equal(await resolvedIssue.locator("button").count(), 0, "Cleared false negative must not show stale retry buttons");
  assert(
    await page.evaluate(() =>
      window.notifications.some((n) => n.heading.includes("False negative cleared") && n.failed === false),
    ),
    "Expected non-failed False negative cleared notification",
  );
  console.log("PASS false negative verdict UI, softened error bar, and non-urgent notification");

  // 2. Bounded auto-retry: retrying verdict banner, continuation succeeds, earlier failed bar softened.
  await send("Auto retry 300s");
  await page.locator('.failure-verdict.is-retrying', { hasText: "Auto-retry" }).waitFor();
  await page.locator("article.assistant", { hasText: "Completed cleanly on automatic retry." }).waitFor();
  await page.locator("article.assistant .issue.is-resolved", { hasText: "Retried after:" }).waitFor();
  console.log("PASS bounded auto-retry verdict UI and clean continuation");

  // 3. Confirmed legitimate failure: confirmed failure banner, Error attention, Tasks panel shows Stopped or failed, Continue recovers.
  const chCf = await send("Confirmed failure case");
  assert.equal(chCf.attention, "error");
  const cfRow = page.locator('article.check[data-verdict="confirmed_failure"]');
  await cfRow.waitFor();
  await cfRow.locator(".failure-verdict.is-confirmed-failure", { hasText: "Confirmed failure" }).waitFor();
  assert.match(await cfRow.innerText(), /Confirmed legitimate failure/);
  assert.equal(await cfRow.locator(".failure-actions button", { hasText: "Continue" }).count(), 1);
  assert.equal(await cfRow.locator(".failure-actions button", { hasText: "Try again" }).count(), 1);
  assert.equal(await cfRow.locator(".failure-actions button", { hasText: "Edit & retry" }).count(), 1);
  assert(
    await page.evaluate(() =>
      window.notifications.some((n) => n.heading.includes("Failure confirmed") && n.failed === true),
    ),
    "Expected urgent Failure confirmed notification",
  );
  await page.click("#tasksButton");
  await page.locator("#taskList .task-item[data-status='failed']", { hasText: "Failure confirmed" }).waitFor();
  await page.click('#taskDialog [data-close]');

  // Click Continue on the confirmed failure check -> recovers cleanly and hides old action strip.
  await cfRow.locator(".failure-actions button", { hasText: "Continue" }).click();
  await page.locator("article.assistant", { hasText: "Recovered after clicking Continue" }).waitFor();
  await page.waitForFunction(() => !document.querySelector('article.check[data-verdict="confirmed_failure"] .failure-actions'));
  console.log("PASS confirmed failure UI, error attention, task status, and one-tap Continue recovery");

  // 4. Direct main-chat (non-delegated) failure check resolves a 300s false negative cleanly.
  const chDirect = await send("Direct false negative case");
  assert.notEqual(chDirect.attention, "error");
  await page.locator('article.check[data-verdict="false_negative"]', { hasText: "Verified complete on main chat" }).waitFor();
  console.log("PASS direct main-chat 300s timeout verified as false negative");

  // 5. Bounded repeated failure stops after 1 attempt without infinite looping and shows exhausted note + actions.
  const chStop = await send("Bounded stop case");
  assert.equal(chStop.attention, "error");
  const exhausted = page.locator("article.assistant .issue", { hasText: "Automatic retry stopped after 1 attempt." });
  await exhausted.waitFor();
  assert.equal(await exhausted.locator("button", { hasText: "Continue" }).count(), 1);
  assert.equal(await exhausted.locator("button", { hasText: "Try again" }).count(), 1);
  assert.equal(await exhausted.locator("button", { hasText: "Edit & retry" }).count(), 1);
  console.log("PASS bounded repeated failure stops cleanly with retry-exhausted UI and manual actions");

  assert.deepEqual(errors, []);
}

run()
  .catch((e) => {
    console.error(e);
    process.exitCode = 1;
  })
  .finally(async () => {
    await browser?.close();
    if (host?.exitCode === null) {
      host.kill();
      await once(host, "exit");
    }
    rmSync(dir, { recursive: true, force: true });
  });
