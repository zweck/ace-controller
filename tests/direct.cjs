// Launched only by direct.sh. Use a real daemon, the Android socket class,
// and the assets extracted from the signed APK. No model service is involved.
const { chromium } = require("playwright");
const { execFileSync, spawn, spawnSync } = require("node:child_process");
const { once } = require("node:events");
const { writeFileSync, existsSync, readFileSync, readlinkSync } = require("node:fs");
const { randomBytes, randomUUID } = require("node:crypto");
const { createInterface } = require("node:readline");
const { setTimeout: pause } = require("node:timers/promises");
const assert = require("node:assert/strict");
const [computer, phone, dir] = process.argv.slice(2);
assert(computer && phone && dir && existsSync(dir + "/lease"));
const namespace = (pid) => readlinkSync("/proc/" + pid + "/ns/net");
assert.equal(new Set([process.env.ACE_ORIGINAL_NET, ...["self", computer, phone].map(namespace)]).size, 4);
const address = "192.0.0.9:48443";
const local = "http://127.0.0.1:17898/api/";
const inNet = (pid, ...args) => ["-t", pid, "-n", ...args];
const java = inNet(phone, "java", "-cp", dir, "sh.ace.controller.DirectClient");
const device = randomBytes(32).toString("hex");
const controls = (path, body, method = body ? "POST" : "GET") =>
  JSON.parse(
    execFileSync(
      "nsenter",
      inNet(
        computer,
        "curl",
        "--noproxy",
        "*",
        "-fs",
        "--max-time",
        "3",
        "-X",
        method,
        local + path,
        ...(body ? ["-H", "Content-Type: application/json", "-d", JSON.stringify(body)] : []),
      ),
      { encoding: "utf8" },
    ) || "null",
  );
let daemon, browser, client;
async function start() {
  daemon = spawn(
    "nsenter",
    inNet(
      computer,
      process.env.ACE_TEST_BIN || "./target/debug/ace",
      "daemon",
      "--workspace",
      dir,
      "--no-qr",
      "--port",
      "17898",
    ),
    {
      env: {
        ...process.env,
        ACE_HOME: dir + "/home",
        ACE_NO_DESKTOP_NOTIFY: "1",
        ACE_ASSUMED_INTENT_UNIT_SECS: "1",
        ACE_NO_VOICE_DISCOVERY: "1",
        PATH: dir + ":" + process.env.PATH,
        TOKIO_WORKER_THREADS: "2",
      },
      stdio: ["ignore", "ignore", "inherit"],
    },
  );
  for (let i = 0; i < 60; i++) {
    await pause(100);
    if (daemon.exitCode !== null) throw Error("Daemon exited");
    try {
      return controls("internet");
    } catch {}
  }
  throw Error("Daemon failed to listen");
}
async function stop() {
  if (daemon?.exitCode === null && !daemon.killed) {
    daemon.kill();
    await once(daemon, "exit");
  }
}
async function test() {
  writeFileSync(dir + "/agy", readFileSync("tests/agy.cjs"), { mode: 0o755 });
  const choice = JSON.stringify({
    type: "item.completed",
    item: {
      type: "agent_message",
      text: '```ace-ui\n{"kind":"decision","title":"Network test","options":[{"name":"Continue test"},{"name":"Pause test"}]}\n```',
    },
  });
  writeFileSync(
    dir + "/codex",
    `#!/bin/sh
if [ "$1" = --version ]; then echo test; exit; fi
case "$*" in
  *"ACE completion check:"*) echo '{"type":"item.completed","item":{"type":"agent_message","text":"Checked the work. Verification passed."}}'; exit 0;;
  *"Ask for a network choice") printf '%s\\n' '${choice}'; exit 0;;
  *"Hold the history read") exec sleep 15;;
esac
sleep 0.6
echo '{"type":"item.completed","item":{"type":"reasoning","id":"r","summary":["Checking the connection."],"text":"private"}}'
echo '{"type":"item.completed","item":{"type":"command_execution","id":"c","command":"private","aggregated_output":"Connection OK","exit_code":0}}'
printf '%s\\n' '{"type":"item.completed","item":{"type":"agent_message","text":"Across two networks ✓\\n\\n[Large archive](large.zip) · [HTML report](report.html)"}}'
`,
    { mode: 0o755 },
  );
  assert.equal((await start()).enabled, false);
  for (const host of ["192.0.0.9:17898", "10.12.1.2:7443", "10.12.1.2:17898"]) {
    const check = spawnSync(
      "nsenter",
      inNet(phone, "curl", "--noproxy", "*", "--max-time", "1", "-s", "http://" + host + "/api/health"),
    );
    assert([7, 28].includes(check.status));
  }
  execFileSync("nsenter", inNet(computer, process.execPath, "tests/direct-host.cjs"), {
    stdio: "inherit",
    timeout: 35000,
  });
  writeFileSync(dir + "/lease", "");
  const enable = controls("internet", { endpoint: "auto" });
  assert(enable.enabled);
  let status;
  for (let i = 0; i < 80; i++) {
    status = controls("internet");
    if (status.endpoint) break;
    await pause(200);
  }
  assert.equal(status.endpoint, address, status.message);
  console.log("PASS automatic public port on the simulated NAT-PMP router, no route to HTTP or LAN");
  const leases = () =>
    readFileSync(dir + "/lease", "utf8")
      .trim()
      .split("\n");
  await pause(2300);
  assert.deepEqual(leases().slice(0, 2), ["add", "add"], "Lease refreshed halfway through its lifetime");
  execFileSync(
    "nsenter",
    inNet(
      computer,
      process.env.ACE_TEST_BIN || "./target/debug/ace",
      "--url",
      local.slice(0, -5),
      "pair",
      "--internet",
    ),
    { stdio: "ignore" },
  );
  const url = new URL(controls("internet/pair").pair_url);
  const pin = url.searchParams.get("pin");
  let token = url.hash.split("=")[1];
  assert.equal(url.searchParams.get("endpoint"), address);
  assert.equal(url.searchParams.get("local"), "10.12.1.2:7443");
  function auth(fingerprint, pw, invitation, endpoint = address) {
    return [endpoint, fingerprint, pw, invitation, ""].join("\n");
  }
  const login = (...args) =>
    execFileSync("nsenter", java, { input: auth(...args), encoding: "utf8", timeout: 10000 }).split(
      "\n",
    )[0];
  assert.equal(login("0".repeat(64), device, token), "identity");
  browser = await chromium.launch({
    executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
    args: ["--no-sandbox", "--disable-dev-shm-usage"],
  });
  await require("./phone-setup.cjs")(browser, dir);
  const page = await browser.newPage({ viewport: { width: 390, height: 837 }, isMobile: true });
  page.setDefaultTimeout(12000);
  const failures = [];
  page.on("pageerror", (e) => failures.push(e.message));
  page.on("websocket", () => failures.push("Unexpected WebSocket"));
  await page.route("**/*", (route) => {
    const url = new URL(route.request().url());
    const path = dir + "/assets/ui" + (url.pathname === "/" ? "/index.html" : url.pathname);
    if (url.origin === "https://client.ace.invalid" && existsSync(path)) return route.fulfill({ path });
    failures.push("Unexpected request " + url.pathname);
    return route.abort();
  });
  let sessions = 0,
    attempts = 0;
  await page.exposeFunction("connectJava", () => {
    attempts++;
    client = spawn("nsenter", java, { stdio: ["pipe", "pipe", "inherit"] });
    client.stdin.write(auth(pin, device, token));
    const reader = createInterface({ input: client.stdout });
    reader.on("line", (line) => {
      if (!line) return;
      if (line === "ready") {
        sessions++;
        token = "";
      }
      page.evaluate((raw) => window.__aceDirect(raw), line).catch((e) => failures.push(e.message));
    });
  });
  await page.exposeFunction("sendJava", (line) => {
    client.stdin.write(line + "\n");
  });
  await page.exposeFunction("disconnectJava", () => {
    client.stdin.end();
  });
  await page.addInitScript(() => {
    window.checks = 0;
    window.AceDirect = {
      connect() {
        window.connectJava();
      },
      host() {
        return "192.0.0.9:48443";
      },
      disconnect() {
        window.disconnectJava();
      },
      send(raw) {
        if (JSON.parse(raw).path === "metrics") {
          window.checks++;
          if (window.stale) return true;
        }
        window.sendJava(raw);
        return true;
      },
    };
    const hosts = [
      { id: "two", name: "Studio", address: "studio.test:7443", direct: true },
      { id: "one", current: true, name: "Office", address: window.AceDirect.host(), direct: true },
    ];
    window.AceHosts = {
      list: () => JSON.stringify(hosts),
      open: (id) => { window.chosenHost = id; },
      rename: (id, name) => { hosts.find((host) => host.id === id).name = name; return true; },
    };
    window.AceNative = { switchHost() { window.chosenHost = "setup"; }, haptic() {} };
  });
  await page.goto("https://client.ace.invalid/");
  try {
    await page.waitForFunction(() => !!document.querySelector("#chatAgent option[value='codex']"));
    assert.equal(login(pin, randomBytes(32).toString("hex"), url.hash.split("=")[1]), "denied");
    for (const admin of ["internet/pair", "devices", "pair"]) {
      const code = await page.evaluate(
        async (route) => (await (await import("/internet.js")).request("/api/" + route)).status,
        admin,
      );
      assert.equal(code, 404);
    }
    console.log("PASS certificate mismatch, invitation replay and remote admin requests rejected");
    if (await page.locator("#history").evaluate((el) => el.inert)) await page.click("#historyButton");
    await page.click("#panelButton");
    assert.match(await page.innerText("#hostList button:first-child"), /Office/);
    await page.click("#hostList [aria-current]");
    assert(await page.isVisible("#directCard"));
    await page.click("#hostRename");
    await page.fill("#hostName", "Main computer");
    await page.click("#hostSave");
    assert.match(await page.innerText("#hostList [aria-current]"), /Main computer/);
    await page.click("#hostList button:not([aria-current])");
    assert(await page.isHidden("#directCard"));
    await page.click("#hostOpen");
    assert.equal(await page.evaluate(() => window.chosenHost), "two");
    await page.click("#backToHosts");
    await page.click("#addHost");
    assert.equal(await page.evaluate(() => window.chosenHost), "setup");
    await page.click("#closePanel");
    console.log("PASS packaged host directory, active settings, rename, switch and add");
    await require("./loop-configs.cjs")(page);
    await page.click("#composerOptionsBtn");
    await page.waitForFunction(() => document.querySelector("#composerSheet").dataset.open === "true");
    await page.click("#chatModelTrigger");
    await page.waitForFunction(() => document.querySelector("#modelPickerPanel").dataset.open === "true");
    await page.click('#providerChipStrip [data-target-value="codex"]');
    await page.waitForFunction(() => document.querySelector("#chatAgent").value === "codex");
    // This shell fixture implements Codex exec, not the live app-server protocol.
    await page.click("#turnOptions .permission-advanced");
    await page.selectOption("#chatMode", "read-only");
    await page.click("#closeComposerSheet");
    await page.fill("#draft", "New task: Test the connection from another network 🌍");
    await page.click("#send");
    await page.waitForSelector('.top-bar #tasksButton[data-running="1"]');
    await page.waitForSelector("#messages .delegation-link");
    const badge = page.locator("#spaces .history-row.selected .chat-status-label:text-is('Working')");
    assert.equal(await badge.textContent(), "Working");
    assert.ok(await page.isHidden(".thread-header"));
    assert.ok(await page.isEditable("#draft"));
    assert.equal(await page.locator('#messages [data-status="running"]').count(), 0);
    await page.getByText("Across two networks ✓", { exact: true }).first().waitFor();
    await page.locator("article.check.is-green .check-preview", { hasText: "Checked the work" }).waitFor();
    await page.waitForFunction(()=>document.querySelector("#tasksButton").dataset.running === "0");
    await badge.waitFor({state: "detached"});
    const progress = page.locator("#messages .delegation");
    await progress.locator(".delegation-link").click();
    await progress.locator(".progress-thinking summary").click();
    await progress.locator(".progress-summary", {hasText:"Checking the connection."}).waitFor();
    await progress.locator(".progress-tools summary").click();
    await progress.locator(".progress-result", {hasText:"Connection OK"}).waitFor();
    assert.doesNotMatch(await progress.innerText(), /private/);
    await progress.locator(".delegation-link").click();
    console.log("PASS Direct public summary and on-demand tool result");
    const chatId = await page.evaluate(() => localStorage.getItem("ace.active"));
    const workspace = controls("chats/" + chatId).workspace_path;
    assert(workspace === dir || workspace.startsWith(dir + "/"));
    const report = `<h1>Direct report</h1><button onclick="this.textContent='Done'">Try</button>
      <script>document.querySelector("h1").textContent = "Interactive ✓"</script>`;
    writeFileSync(workspace + "/report.html", report);
    const openReport = page.getByRole("button", { name: "HTML report" }).first();
    await openReport.click();
    await page.frameLocator("#linkedFile iframe").getByText("Direct report").waitFor();
    await page.getByText("Update the ACE app to run scripts.").waitFor();
    assert.equal(await page.getByRole("button", { name: "Run scripts" }).count(), 0);
    await page.getByRole("button", { name: "Close file" }).click();
    await page.evaluate(() => {
      window.AceNative.showHtmlPreview = source => { window.previewSource = source; return true; };
    });
    await openReport.click();
    await page.getByRole("button", { name: "Run scripts" }).click();
    assert.equal(await page.locator("#linkedFile iframe").getAttribute("sandbox"), "");
    const sent = await page.evaluate(() => window.previewSource);
    assert.equal(sent, report);
    // Model Android's separate WebView and postWebMessage with a clean page.
    // The Direct page above has native objects injected in ALL frames.
    const isolated = await browser.newPage({ viewport: { width: 390, height: 780 }, isMobile: true });
    const shell = "https://preview.ace.invalid/preview-runner.html";
    await isolated.route("**/*", route => {
      if (route.request().url() === shell)
        return route.fulfill({ path: dir + "/assets/ui/preview-runner.html" });
      failures.push("Unexpected preview request");
      return route.abort();
    });
    await isolated.goto(shell);
    await isolated.evaluate(data => dispatchEvent(new MessageEvent("message", { data })), sent);
    const content = isolated.frameLocator("iframe");
    await content.getByText("Interactive ✓").waitFor();
    assert(await content.locator("body").evaluate(() =>
      origin === "null" && !window.AceNative && !window.AceHosts && !window.AceDirect));
    await content.getByText("Try").click();
    await content.getByText("Done").waitFor();
    await isolated.close();
    await page.getByRole("button", { name: "Source", exact: true }).click();
    assert.equal(await page.locator("#linkedFile pre").textContent(), report);
    assert(await page.evaluate(() => window.__aceTaskBack()));
    await page.locator("#linkedFile").waitFor({ state: "detached" });
    console.log("PASS packaged HTML, older bridge, isolated scripts, source and Android Back over Direct TLS");
    // Exercise the signed WebView code and real Direct TLS socket. Stand in
    // only for the Android picker bridge and verify every chunk in order.
    const size = 26 * 1024 * 1024 + 1;
    const archive = Buffer.alloc(size);
    for (let i = 0; i < size; i++) archive[i] = i % 251;
    writeFileSync(workspace + "/large.zip", archive);
    await page.evaluate(size => {
      let offset = 0;
      Object.assign(window.AceNative, {
        beginFileSave: (name, length) => name === "large.zip" && length === size ? "token" : null,
        appendFileChunk(id, at, data) {
          if (id !== "token" || at !== offset || data.length > 512 * 1024) return false;
          const bytes = atob(data);
          for (let i = 0; i < bytes.length; i++) if (bytes.charCodeAt(i) !== offset++ % 251) return false;
          return true;
        },
        finishFileSave: id => window.saved = id === "token" && offset === size,
        cancelFileSave: () => window.saved = false,
      });
    }, size);
    await page.getByRole("button", { name: "Large archive" }).first().click();
    await page.getByRole("button", { name: "Save file", exact: true }).click();
    await page.waitForFunction(() => window.saved !== undefined, null, {timeout: 45000});
    assert.equal(await page.evaluate(() => window.saved), true);
    await page.getByRole("button", { name: "Close file" }).click();
    console.log("PASS signed APK and Java Direct TLS download verified all 26 MiB + 1 byte");
    await page.click("#composerOptionsBtn");
    await page.click('#chatAssumedPresets [data-mins="15"]');
    await page.waitForFunction(() => document.querySelector("#chatAssumedSlider").value === "15");
    assert.equal(await page.locator('#chatAssumedOptions [role="switch"]').count(), 0);
    await page.click('#chatAssumedPresets [data-mins="0"]');
    await page.waitForFunction(() => document.querySelector("#chatAssumedValue").textContent === "Off");
    await page.click("#closeComposerSheet");
    console.log("PASS signed Android Direct assets and Assumed Intent timeout");
    await page.fill("#draft", "draft to keep");
    await page.click("#historyButton");
    await page.click("#spaces .space-row.selected [aria-haspopup=dialog]");
    await page.click("#hideSpace");
    assert.equal(await page.locator("#spaces .history-row.selected").count(), 0);
    assert.equal(await page.evaluate(() => localStorage.getItem("ace.active")), chatId);
    assert.equal(await page.inputValue("#draft"), "draft to keep");
    await page.click("#hiddenWorkspaces summary");
    await page.click("#hiddenSpaces .space-link");
    await page.waitForSelector("#spaces .history-row.selected");
    console.log("PASS signed Android Direct workspace hide, show and draft preservation");
    const contextMenu = page.locator("#spaces .history-row.selected + .icon-button");
    await contextMenu.click();
    // A reply may still be off screen. Clear it before testing the reminder.
    if (await page.getByRole("button", { name: "Mark as read", exact: true }).isVisible()) {
      await page.click("#contextRead");
      await contextMenu.click();
    }
    await page.getByRole("button", { name: "Mark as unread", exact: true }).click();
    await page.waitForSelector('#spaces .history-row.selected[data-status="unread"]');
    assert(controls("chats/" + chatId).unread_marker);
    await contextMenu.click();
    await page.getByRole("button", { name: "Mark as read", exact: true }).click();
    await page.waitForSelector("#spaces .history-row.selected:not([data-status])");
    assert.equal(controls("chats/" + chatId).unread, false);
    assert.equal(await page.inputValue("#draft"), "draft to keep");
    console.log("PASS Direct context read actions sync with the host and keep a draft");
    await page.click("#spaces .history-row.selected + .icon-button");
    assert.equal(await page.textContent("#contextId"), chatId);
    await page.fill("#contextName", "Network test");
    await page.click("#renameContext");
    await page.waitForSelector("#spaces .history-row.selected:has-text('Network test')");
    await page.click('#sidebarSwitcher [data-sidebar-tab="schedules"]');
    await page.click("#addSchedule");
    await page.selectOption("#scheduleDestination", "subagent");
    await page.fill("#scheduleName", "Direct test");
    await page.fill("#schedulePrompt", "Check later");
    await page.selectOption("#scheduleKind", "delay");
    await page.fill("#scheduleDelay", "15");
    await page.click("#scheduleSave");
    await page.waitForSelector(".schedule-row");
    const job = controls("schedules")[0];
    assert.equal(job.name, "Direct test");
    assert.equal(job.target.mode, "read-only");
    assert.equal(job.chat_id, await page.evaluate(() => localStorage.getItem("ace.active")));
    await page.click('#sidebarSwitcher [data-sidebar-tab="chats"]');
    assert.equal(await page.textContent("#spaces .history-row.selected .schedule-badge"), "1");
    await page.click('#sidebarSwitcher [data-sidebar-tab="schedules"]');
    assert.equal(await page.textContent(".schedule-row span"), "Direct test");
    await page.click(".schedule-row .icon-button");
    assert.equal(await page.inputValue("#scheduleName"), "Direct test");
    await page.click("#schedulePause");
    await page.waitForSelector("#scheduleList small:text('Paused')");
    assert.equal(controls("schedules")[0].paused, true);
    await page.click(".schedule-row .history-row");
    assert.equal(await page.inputValue("#draft"), "draft to keep");
    await page.click("#tasksButton");
    await page.waitForSelector("#taskList .schedule-link:has-text('Paused')");
    assert.equal(await page.locator('#taskList .task-turn[data-status="running"]').count(), 0);
    await page.click("#taskDialog [data-close]");
    console.log("PASS Direct scheduled task, parent context, pause and draft preservation");
    console.log("PASS signed APK assets, Java transport and fixture agent chat");
    const wake = () =>
      page.evaluate(() => {
        window.dispatchEvent(new Event("ace-resume"));
        document.dispatchEvent(new Event("visibilitychange"));
        window.dispatchEvent(new Event("online"));
      });
    const live = () =>
      page.waitForFunction(
        () =>
          document.querySelector("#connLabel").textContent === "P2P · TLS" &&
          !document.querySelector("#send").disabled,
      );
    const reconnecting = () =>
      page.waitForFunction(
        () =>
          document.querySelector("#connLabel").textContent === "Reconnecting" &&
          !document.querySelector("#peerDialog").open,
      );
    await wake();
    await page.waitForFunction(() => window.checks === 1);
    await pause(300);
    assert.equal(attempts, 1, "a healthy foreground session must survive");
    await page.evaluate(() => {
      window.stale = true;
    });
    await wake();
    for (let i = 0; i < 70 && sessions === 1; i++) await pause(100);
    assert.equal(sessions, 2, "replace an unresponsive open socket");
    await live();
    await page.evaluate(() => {
      window.stale = false;
      Object.defineProperty(document, "hidden", { configurable: true, value: true });
      document.dispatchEvent(new Event("visibilitychange"));
    });
    client.stdin.end();
    await reconnecting();
    await pause(1800);
    assert.equal(attempts, 2, "no new connection in the background");
    await page.evaluate(() => {
      delete document.hidden;
    });
    await wake();
    await live();
    assert.equal(sessions, 3);
    assert.equal(await page.inputValue("#draft"), "draft to keep");
    assert.equal(await page.locator("article.user").count(), 1);
    console.log("PASS healthy, stale and disconnected resume, one session, no draft replay");
    await stop();
    await reconnecting();
    await start();
    await live();
    assert.equal(sessions, 4);
    assert.equal(await page.inputValue("#draft"), "draft to keep");
    assert.equal(new URL(controls("internet/pair").pair_url).searchParams.get("pin"), pin);
    await page.click("#send");
    await page.waitForFunction(
      () => document.querySelector("#messages").innerText.split("Across two networks").length >= 3,
    );
    console.log("PASS automatic reconnect after daemon restart, saved pairing, draft and history");
    await require("./permissions.cjs")(page, controls, async () => { client.stdin.end(); await reconnecting(); await wake(); await live(); });
    // Android can reclaim a background WebView. Recreate it with the host
    // offline and edit the draft before the context list can be restored.
    await page.waitForSelector('#tasksButton[data-schedules]:not([data-schedules="0"])');
    await page.fill("#draft", "offline edit");
    await stop();
    await reconnecting();
    await page.reload();
    await reconnecting();
    assert.equal(await page.inputValue("#draft"), "offline edit");
    await page.fill("#draft", "still editing");
    await start();
    await wake();
    await live();
    await page.waitForFunction(() => document.querySelectorAll("article.user").length === 2);
    assert.equal(await page.inputValue("#draft"), "still editing");
    console.log("PASS offline restart, edit before reconnect and resume the same context");
    // An outstanding long poll must not hold a decision behind it on the
    // same authenticated socket. Stop the fixture only after acceptance.
    const path = "chats/" + chatId + "/messages";
    const { provider, model, mode, effort } = controls("chats/" + chatId);
    const startTask = (text, request_id = randomUUID()) =>
      controls(path, { provider, model, mode, effort, text, new_task: true, request_id });
    const offer = startTask("Ask for a network choice");
    const card = page.locator(`article[data-id="${offer.message_id}"] .genui-decision`);
    const choose = card.getByRole("button", { name: "Choose Continue test" });
    await choose.waitFor();
    const requestId = randomUUID();
    const held = startTask("Hold the history read", requestId);
    await page.evaluate(async (url) => {
      const { request } = await import("/internet.js");
      request(url).then((res) => { window.pollStatus = res.status; });
    }, "/api/" + path + "?wait_ms=8000&request_id=" + requestId);
    await choose.click();
    await card.getByText("Selected: Continue test", { exact: true }).waitFor();
    assert.equal(await page.evaluate(() => window.pollStatus), undefined, "decision waited for history");
    const answered = controls(path).filter((m) => m.role === "user" && m.text === "Go with Continue test.");
    assert.deepEqual(answered.map((m) => m.task_id), [offer.task_id]);
    assert.equal(await page.inputValue("#draft"), "still editing");
    controls("chats/" + chatId + "/stop", { message_id: held.message_id, active_only: true });
    await page.waitForFunction(() => window.pollStatus === 200);
    console.log("PASS Direct decision delivered once on the original task ahead of a pending history read");
    assert.deepEqual(controls("internet").connections, { private: 1, public: 0 });
    const devices = controls("devices");
    assert.equal(devices.length, 1);
    controls("devices/" + devices[0].id, null, "DELETE");
    await page.waitForFunction(() => document.querySelector("#peerError").textContent.includes("revoked"));
    const denied = attempts;
    await wake();
    await pause(1800);
    assert.equal(attempts, denied, "revoked pairing must not reconnect");
    assert(await page.isVisible("#peerDialog"));
    assert.deepEqual(controls("internet").connections, { private: 0, public: 0 });
    assert.equal(controls("internet", { endpoint: null }).enabled, false);
    for (let i = 0; i < 15 && leases().at(-1) !== "delete"; i++) await pause(100);
    assert.equal(leases().at(-1), "delete");
    assert(leases().filter((action) => action === "delete").length >= 2);
    assert.equal(login(pin, device, ""), "offline");
    console.log("PASS router lease renewal and TCP release on disable and shutdown");
    execFileSync("nft", ["add", "element", "ip", "fake_router", "mapped", "{ 192.0.0.9 }"]);
    assert.equal(controls("internet", { endpoint: address }).endpoint, address);
    assert.equal(login(pin, device, ""), "denied");
    controls("internet", { endpoint: null });
    await stop();
    assert.equal((await start()).enabled, false);
    writeFileSync(dir + "/carrier-nat", "1");
    controls("internet", { endpoint: "auto" });
    for (let i = 0; i < 30 && !controls("internet").message.includes("carrier NAT"); i++) await pause(150);
    assert(controls("internet").message.includes("carrier NAT"));
    assert.equal(controls("internet").endpoint, null);
    controls("internet", { endpoint: null });
    console.log("PASS carrier NAT is diagnosed without advertising a private WAN address");
    // The isolated namespaces now get separate routed IPv6 subnets.
    execFileSync("sysctl", ["-qw", "net.ipv6.conf.all.forwarding=1"]);
    for (const [pid, subnet, iface] of [
      [phone, "34", "cell"],
      [computer, "12", "lan"],
    ]) {
      const network = "2001:db8:" + subnet + "::";
      execFileSync("ip", ["-6", "addr", "add", network + "1/64", "dev", iface, "nodad"]);
      execFileSync(
        "nsenter",
        inNet(pid, "ip", "-6", "addr", "add", network + "2/64", "dev", "eth0", "nodad"),
      );
      execFileSync("nsenter", inNet(pid, "ip", "-6", "route", "add", "default", "via", network + "1"));
    }
    controls("internet", { endpoint: "auto" });
    for (let i = 0; i < 30 && !controls("internet").endpoint; i++) await pause(150);
    const ipv6 = "[2001:db8:12::2]:7443";
    assert.equal(controls("internet").endpoint, ipv6);
    const ipv6invitation = new URL(controls("internet/pair").pair_url);
    assert.equal(
      login(pin, randomBytes(32).toString("hex"), ipv6invitation.hash.split("=")[1], ipv6),
      "ready",
    );
    controls("internet", { endpoint: null });
    console.log("PASS direct IPv6 pairing across two networks with IPv4 behind carrier NAT");
    assert.deepEqual(failures, []);
    console.log("PASS revocation, manual public endpoint, shutdown, no relay or web fetches");
  } catch (e) {
    console.error(
      failures,
      await page
        .locator("body")
        .innerText()
        .then((t) => t.slice(0, 480)),
    );
    throw e;
  }
}
test()
  .catch((e) => {
    console.error(e);
    process.exitCode = 1;
  })
  .finally(async () => {
    client?.kill();
    await browser?.close();
    await stop();
  });
