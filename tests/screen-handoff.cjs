// End-to-end verification for Built-in Native Screen Handoff across desktop
// localhost and paired mobile HTTPS clients (using the deterministic synthetic
// backend so CI and headless hosts can verify real JPEG frames, input,
// multi-display switching, host indicator/local cancel, single-device claim,
// Assumed Intent / approve rejection, zero-leak invariants, and pairing revocation).
const assert = require("node:assert/strict");
const { execFileSync, spawn } = require("node:child_process");
const { createHash, randomUUID, X509Certificate } = require("node:crypto");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } = require("node:fs");
const net = require("node:net");
const { tmpdir } = require("node:os");
const { join } = require("node:path");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const dir = mkdtempSync(join(tmpdir(), "ace-screen-handoff-"));
const bin = process.env.ACE_TEST_BIN || "./target/debug/ace";
const env = {
  ...process.env,
  HOME: dir,
  TMPDIR: dir,
  ACE_HOME: join(dir, "host"),
  PATH: dir + ":" + process.env.PATH,
  ACE_NO_DESKTOP_NOTIFY: "1",
  ACE_NO_VOICE_DISCOVERY: "1",
  ACE_HANDOFF_TEST_BACKEND: "synthetic",
};
delete env.ACE_SCREEN_HANDOFF;

const workerScript = String.raw`#!/usr/bin/env node
const { execFileSync } = require("node:child_process");
const prompt = process.argv.at(-1);
if (prompt === "--version") process.exit(0);
const current = prompt.split(/(?:Current user|User) message:\n/).at(-1).trim();

if (current.includes("Expect disabled")) {
  try {
    execFileSync(process.env.ACE_CLI, ["handoff", "screen", "--reason", "Unity sign in"], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
    });
    console.log("UNEXPECTED_SUCCESS");
  } catch (err) {
    const out = (err.stderr || err.message || "").toString();
    console.log("DISABLED_OK: " + out.trim().slice(0, 120));
  }
  process.exit(0);
}

const reason = current.includes("Local cancel")
  ? "Sign in for local cancel test"
  : current.includes("Revoke test")
    ? "Sign in for revoke test"
    : "Sign in to Unity Hub";

const raw = execFileSync(
  process.env.ACE_CLI,
  ["handoff", "screen", "--reason", reason, "--detail", "Complete interactive OAuth sign-in", "--timeout", "90"],
  { encoding: "utf8" },
);
const res = JSON.parse(raw);
if (raw.includes("TopSecretPass") || raw.includes("session_token") || raw.includes("/9j/")) {
  throw Error("Sensitive data leaked to agent: " + raw);
}
console.log("HANDOFF_RESULT:" + res.action + ":" + res.handoff_id);
`;

let host, browser, admin, origin, chat;
const errors = [];
let wsEvents = 0;

async function freePort() {
  const s = net.createServer().listen(0, "127.0.0.1");
  await once(s, "listening");
  const p = s.address().port;
  s.close();
  return p;
}

const api = (path, body, method) =>
  fetch(admin + "/api/" + path, {
    method: method || (body !== undefined ? "POST" : "GET"),
    headers: { "content-type": "application/json" },
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });

async function must(path, body, method) {
  const res = await api(path, body, method);
  if (!res.ok) throw Error(`${path} -> ${res.status}: ${await res.text()}`);
  return res.status === 204 ? null : res.json();
}

async function wait(check, label, maxMs = 12000) {
  const start = Date.now();
  while (Date.now() - start < maxMs) {
    const val = await check();
    if (val) return val;
    await pause(65);
  }
  throw Error("Timed out waiting for " + label);
}

function watchSocket(page) {
  page.on("pageerror", (e) => errors.push(e.message));
  page.on("websocket", (ws) => {
    if (!ws.url().endsWith("/ws")) return;
    ws.on("framereceived", ({ payload }) => {
      wsEvents++;
      if (
        Buffer.isBuffer(payload) ||
        /TopSecretPass|session_token|data:image\/jpeg|\/9j\/4AAQ/.test(payload)
      ) {
        errors.push("Sensitive handoff data leaked on /ws: " + String(payload).slice(0, 120));
      }
    });
  });
}

async function openPairedMobile() {
  const context = await browser.newContext({
    viewport: { width: 390, height: 844 },
    hasTouch: true,
    isMobile: true,
  });
  const page = await context.newPage();
  page.setDefaultTimeout(15000);
  watchSocket(page);
  const pair = await must("pwa/pair");
  await page.goto(pair.pair_url);
  await page.waitForSelector('#connection[data-state="live"]');
  if (await page.isVisible("#installDialog")) await page.click("#installDialog button");
  if (await page.locator("#history").evaluate((el) => el.inert)) await page.click("#historyButton");
  await page.locator(`#spaces .history-row[data-chat-id="${chat.id}"]`).click();
  return { context, page };
}

async function openDesktopAdmin() {
  const context = await browser.newContext({ viewport: { width: 1280, height: 840 } });
  const page = await context.newPage();
  page.setDefaultTimeout(15000);
  watchSocket(page);
  await page.goto(admin + "/");
  await page.waitForSelector('#connection[data-state="live"]');
  if (await page.locator("#history").evaluate((el) => el.inert)) await page.click("#historyButton");
  await page.locator(`#spaces .history-row[data-chat-id="${chat.id}"]`).click();
  return { context, page };
}

async function sendTask(text) {
  return must(`chats/${chat.id}/messages`, {
    provider: "custom",
    launcher: "worker",
    new_task: true,
    request_id: randomUUID(),
    text,
  });
}

async function waitPendingHandoff(task) {
  return wait(async () => {
    const c = await must(`chats/${chat.id}`);
    return c.subagent_approvals?.find((a) => a.task_id === task.task_id && a.handoff_kind === "screen");
  }, "pending screen handoff");
}

async function waitTaskReply(task) {
  return wait(async () => {
    const msgs = await must(`chats/${chat.id}/messages?task_id=${task.task_id}`);
    const m = msgs.find((x) => x.id === task.message_id);
    return m && m.status !== "running" ? m : null;
  }, "completed task reply");
}

async function run() {
  mkdirSync(env.ACE_HOME, { recursive: true });
  const workspace = join(dir, "workspace");
  mkdirSync(workspace, { recursive: true });
  writeFileSync(join(dir, "worker"), workerScript, { mode: 0o700 });
  writeFileSync(
    join(env.ACE_HOME, "providers.json"),
    JSON.stringify({
      worker: { provider: "custom", label: "Worker", command: ["worker"] },
    }),
  );

  const adminPort = await freePort();
  let pwaPort;
  do {
    pwaPort = await freePort();
  } while (pwaPort === adminPort);
  admin = `http://127.0.0.1:${adminPort}`;
  origin = `https://localhost:${pwaPort}`;

  const cert = join(dir, "localhost.crt");
  const key = join(dir, "localhost.key");
  execFileSync(
    "openssl",
    [
      "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
      "-nodes", "-keyout", key, "-out", cert, "-days", "1", "-subj", "/CN=localhost",
      "-addext", "subjectAltName=DNS:localhost",
    ],
    { stdio: "ignore" },
  );
  const spki = new X509Certificate(readFileSync(cert)).publicKey.export({ type: "spki", format: "der" });
  const pin = createHash("sha256").update(spki).digest("base64");

  host = spawn(
    bin,
    [
      "daemon", "--host", "127.0.0.1", "--port", String(adminPort),
      "--workspace", workspace, "--no-qr",
      "--pwa-bind", `127.0.0.1:${pwaPort}`, "--pwa-host", "localhost",
      "--pwa-cert", cert, "--pwa-key", key,
    ],
    { env, stdio: ["ignore", "ignore", "inherit"] },
  );
  await wait(async () => (await api("health").catch(() => null))?.ok, "host health");

  chat = await must("chats", {
    provider: "custom",
    launcher: "worker",
    title: "Screen Handoff E2E",
    completion_check: false,
  });

  // 1. Default-OFF invariant: agent handoff fails until enabled locally.
  const cfg0 = await must("handoff/config");
  assert.equal(cfg0.enabled, false);
  assert.equal(cfg0.preflight.available, true);
  assert.equal(cfg0.preflight.displays.length, 2);

  const disabledTask = await sendTask("Expect disabled");
  const disabledReply = await waitTaskReply(disabledTask);
  assert.match(disabledReply.text, /DISABLED_OK:.*turned off/i);

  browser = await chromium.launch({
    executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
    env: { ...process.env, XDG_CONFIG_HOME: join(dir, "xdg-config") },
    args: ["--no-proxy-server", `--ignore-certificate-errors-spki-list=${pin}`],
  });
  const desktop = await openDesktopAdmin();
  const mobile = await openPairedMobile();

  // Remote paired device must NEVER be allowed to toggle host Screen Handoff config.
  const remoteToggleStatus = await mobile.page.evaluate(async () => {
    const r = await fetch("/api/handoff/config", {
      method: "PUT",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ enabled: true }),
    });
    return r.status;
  });
  assert.equal(remoteToggleStatus, 403);

  // 2. Enable Screen Handoff via localhost Host Settings UI and confirm persistence (0600).
  if (await desktop.page.locator("#history").evaluate((el) => el.inert)) {
    await desktop.page.click("#historyButton");
  }
  await desktop.page.click("#panelButton");
  await desktop.page.waitForFunction(() => document.querySelector("#panelRoot").classList.contains("open"));
  await desktop.page.click('#panelTabs [data-view="host"]');
  await desktop.page.waitForFunction(() => document.querySelector("#view-host").classList.contains("active"));
  await desktop.page.click("#hostList [aria-current]");
  await desktop.page.locator("#handoffCard summary").click();
  desktop.page.once("dialog", (d) => d.accept());
  await desktop.page.click("#handoffToggleBtn");
  await wait(async () => (await must("handoff/config")).enabled === true, "handoff enabled");
  const mode = statSync(join(env.ACE_HOME, "handoff.json")).mode & 0o777;
  assert.equal(mode, 0o600);
  await desktop.page.click("#closePanel");

  // 3. Full mobile handoff: claim -> live JPEG -> single-claim 409 -> input + display switch -> return.
  const t1 = await sendTask("Run Unity sign-in handoff");
  const h1 = await waitPendingHandoff(t1);

  // Generic approval / Assumed Intent must NEVER approve a screen handoff.
  const approveRes = await api(`chats/${chat.id}/subagent-approvals/${h1.id}`, { decision: "approve" });
  assert.equal(approveRes.status, 409);

  const mobileCard = mobile.page.locator(`#subagentApprovalStack .subagent-approval-card[data-approval-id="${h1.id}"]`);
  await mobileCard.waitFor({ state: "visible" });
  await mobileCard.getByRole("button", { name: "Take control" }).click();

  const viewer = mobile.page.locator("#screenHandoffViewer");
  await viewer.waitFor({ state: "visible" });
  await wait(async () => !(await viewer.locator(".sh-return").isDisabled()), "first JPEG frame rendered");

  // Desktop host must show the visible active-handoff banner.
  await desktop.page.locator("#handoffHostBanner").waitFor({ state: "visible" });
  const bannerText = await desktop.page.locator("#handoffHostBannerText").textContent();
  assert.match(bannerText, /Screen handoff active/);

  // Atomic single-device claim: desktop trying to claim the same handoff gets 409.
  const secondClaim = await api(`chats/${chat.id}/handoff/${h1.id}/claim`, {});
  assert.equal(secondClaim.status, 409);

  // Snapshot canvas pixel checksum before input.
  const sampleCanvas = () =>
    mobile.page.evaluate(() => {
      const c = document.querySelector("#screenHandoffViewer canvas");
      const d = c.getContext("2d").getImageData(0, 0, c.width, c.height).data;
      let sum = 0;
      for (let i = 0; i < d.length; i += 47) sum = (sum + d[i]) % 1000000007;
      return { w: c.width, h: c.height, sum };
    });
  const before = await sampleCanvas();
  assert(before.w > 0 && before.h > 0 && before.sum > 0);

  // Click canvas, open keyboard, type sensitive text (must clear immediately), press Enter, switch display.
  const box = await viewer.locator("canvas").boundingBox();
  await mobile.page.mouse.click(box.x + box.width * 0.25, box.y + box.height * 0.3);
  await viewer.locator('[data-tool="keyboard"]').click();
  await mobile.page.keyboard.type("TopSecretPass!99");
  assert.equal(await viewer.locator(".sh-keys").inputValue(), "");
  await viewer.locator('[data-key="Enter"]').click();
  await viewer.locator('[data-tool="zoom"]').click();
  assert.equal(await viewer.locator(".sh-stage").getAttribute("data-zoom"), "2x");
  await viewer.locator(".sh-display").selectOption("display-2");

  const after = await wait(async () => {
    const next = await sampleCanvas();
    return next.sum !== before.sum ? next : null;
  }, "canvas pixel update after input & display switch");
  assert.notEqual(after.sum, before.sum);

  // Explicit Return to agent.
  await viewer.locator(".sh-return").click();
  await viewer.waitFor({ state: "detached" });
  await desktop.page.locator("#handoffHostBanner").waitFor({ state: "hidden" });

  const r1 = await waitTaskReply(t1);
  assert.equal(r1.text.trim(), `HANDOFF_RESULT:returned:${h1.id}`);

  // 4. Local host cancel immediately terminates mobile viewer and wakes agent with cancelled.
  const t2 = await sendTask("Local cancel scenario");
  const h2 = await waitPendingHandoff(t2);
  await mobile.page
    .locator(`#subagentApprovalStack .subagent-approval-card[data-approval-id="${h2.id}"]`)
    .getByRole("button", { name: "Take control" })
    .click();
  await viewer.waitFor({ state: "visible" });
  await desktop.page.locator("#handoffHostBanner").waitFor({ state: "visible" });
  await desktop.page.click("#handoffHostCancelBtn");
  await viewer.waitFor({ state: "detached" });
  await desktop.page.locator("#handoffHostBanner").waitFor({ state: "hidden" });
  const r2 = await waitTaskReply(t2);
  assert.equal(r2.text.trim(), `HANDOFF_RESULT:cancelled:${h2.id}`);

  // 5. Pairing revocation tears down active screen handoff immediately.
  const t3 = await sendTask("Revoke test scenario");
  const h3 = await waitPendingHandoff(t3);
  await mobile.page
    .locator(`#subagentApprovalStack .subagent-approval-card[data-approval-id="${h3.id}"]`)
    .getByRole("button", { name: "Take control" })
    .click();
  await viewer.waitFor({ state: "visible" });
  await wait(async () => !(await viewer.locator(".sh-return").isDisabled()), "claimed before revoke");
  const devices = await must("devices");
  assert.equal(devices.length, 1);
  await must(`devices/${devices[0].id}`, undefined, "DELETE");
  const r3 = await waitTaskReply(t3);
  assert.equal(r3.text.trim(), `HANDOFF_RESULT:revoked:${h3.id}`);

  assert.equal(errors.length, 0, "Unexpected page/WS errors: " + errors.join("; "));
  assert(wsEvents > 0, "Expected live /ws traffic during test");
  console.log("screen-handoff E2E passed (default-off, remote-toggle-403, claim/frames/input/display/return, local-cancel, revocation, zero-leak)");
}

run()
  .catch((err) => {
    console.error(err);
    process.exitCode = 1;
  })
  .finally(async () => {
    await browser?.close().catch(() => {});
    if (host?.exitCode === null) {
      host.kill();
      await once(host, "exit").catch(() => {});
    }
    rmSync(dir, { recursive: true, force: true });
  });
