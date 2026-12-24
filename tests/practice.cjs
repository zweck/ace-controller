// Linux practice archive regression. The wrapper adds test-only browser automation
// flags and records the launch arguments. Keep the browser sandbox enabled.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { spawn } = require("node:child_process");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");
const bin = path.resolve(process.env.ACE_PRACTICE_BIN || "target/release-min/ace-practice");
const chrome = fs.realpathSync(process.env.CHROMIUM || "/usr/bin/chromium");
const dir = fs.mkdtempSync("/tmp/ace-launcher-test-");
const read = file => fs.readFileSync(file, "utf8").trim();
const mode = file => fs.statSync(file).mode & 0o777;
const script = (name, code) => fs.writeFileSync(dir + "/" + name, "#!/bin/sh\n" + code, { mode: 0o700 });

async function until(check, reason) {
  for (let i = 0; i < 200; i++) {
    if (await check()) return;
    await pause(50);
  }
  assert.fail(reason);
}

async function exercise(action) {
  const record = dir + "/" + action;
  script("chromium", `
    printf '%s\\n' "$HOME" "$@" > ${record}
    test -z "$ACE_HOME$ACE_WORKSPACE$OPENAI_API_KEY" || exit 4
    ${action === "failure" ? "exit 3" : 'exec ' + dir + '/browser --headless --disable-gpu --remote-debugging-port=0 "$@"'}
  `);
  const host = spawn(bin, [], {
    cwd: dir,
    env: { PATH: dir, HOME: dir, ACE_HOME: dir + "/.ace", ACE_WORKSPACE: dir,
      ACE_HOST: "0.0.0.0", ACE_PORT: "17070", ACE_INTERNET: "auto", ACE_MESH_IP: "192.0.2.1",
      OPENAI_API_KEY: "fixture" },
    stdio: ["ignore", "ignore", "pipe"],
  });
  let log = "";
  host.stderr.on("data", data => { log += data; });
  const exited = () => host.exitCode !== null || host.signalCode !== null;
  try {
    await until(() => fs.existsSync(record) && read(record), "Browser not invoked");
    const [home, ...args] = read(record).split("\n");
    const root = path.dirname(home);
    assert.match(root, /^\/tmp\/ace-practice-[\da-f-]+$/);
    assert.ok(args.includes("--user-data-dir=" + home + "/profile"));
    assert.ok(!args.includes("--no-sandbox"));
    const url = new URL(args.find(arg => arg.startsWith("--app=")).slice(6));
    assert.equal(url.hostname, "127.0.0.1");
    assert.equal(url.protocol, "http:");
    if (action !== "failure") {
      for (const folder of [root, home, root + "/data", root + "/project"]) assert.equal(mode(folder), 0o700);
      for (const suffix of ["", "-wal", "-shm"]) assert.equal(mode(root + "/data/ace.db" + suffix), 0o600);
      const debug = home + "/profile/DevToolsActivePort";
      await until(() => fs.existsSync(debug) && read(debug), "No browser debugging socket");
      const browser = await chromium.connectOverCDP("http://127.0.0.1:" + read(debug).split("\n")[0]);
      const context = browser.contexts()[0];
      await until(() => context.pages().length, "No practice window");
      const page = context.pages()[0];
      page.setDefaultTimeout(7500);
      const errors = [];
      page.on("pageerror", e => errors.push(e.message));
      page.on("response", r => { if (r.status() >= 400) errors.push([r.status(), new URL(r.url()).pathname]); });
      const live = () => page.waitForSelector('#connection[data-state="live"]');
      await live();
      await page.waitForFunction(() => document.getElementById("chatAgent").value === "@practice");
      assert.equal(page.url(), url.origin + "/");
      assert.equal(await page.title(), "ACE Practice");
      const api = async route => (await context.request.get(url.origin + "/api/" + route)).json();
      assert.deepEqual((await api("catalog")).agents.filter(a => a.enabled && a.installed).map(a => a.label), ["Practice"]);
      assert.equal((await api("workspaces")).default, root + "/project");
      assert.deepEqual(await api("chats"), []);
      assert.equal((await fetch(url.origin + "/api/chats")).status, 403);
      assert.equal((await fetch(url, { redirect: "manual" })).status, 410);
      const post = (route, data = {}, origin = url.origin) => context.request.post(url.origin + route, {
        headers: { Origin: origin }, data,
      });
      assert.equal((await post("/finish", {}, "https://example.invalid")).status(), 403);
      for (const route of ["terminals", "terminals/run", "loops", "schedules", "workspaces", "catalog", "voice/command"]) {
        assert.equal((await post("/api/" + route)).status(), 403, route);
      }
      assert.equal((await post("/api/chats", { provider: "codex", workspace_id: 1 })).status(), 403);
      for (const route of ["folders", "pair", "devices", "internet", "pwa"]) {
        assert.ok(!(await context.request.get(url.origin + "/api/" + route)).ok(), route);
      }
      if (action === "finish") {
        assert.equal(await page.evaluate(() => document.activeElement.id), "draft");
        assert.equal(await page.evaluate(() => "Notification" in window && Notification.permission === "default"), false);
        await page.keyboard.type("Hello ACE");
        await page.click("#send");
        const reply = page.getByText("ACE practice is ready.", { exact: true }).first();
        await reply.waitFor();
        await page.getByRole("button", { name: "Refresh chat" }).click();
        await page.getByText(/Chat restored/).waitFor();
        await live();
        await reply.waitFor();
        const [chat] = await api("chats");
        assert.equal(chat.launcher, "practice");
        assert.deepEqual((await api("chats/" + chat.id + "/messages")).map(m => m.text.trimEnd()), ["Hello ACE", "ACE practice is ready."]);
        if (process.env.ACE_CONTROL_SHOTS) await page.screenshot({ path: process.env.ACE_CONTROL_SHOTS + "/restored.png" });
        await page.getByRole("button", { name: "End practice" }).click({ noWaitAfter: true });
      } else if (action === "close") {
        await page.close();
      } else {
        host.kill(action);
      }
      assert.deepEqual(errors, []);
    }
    await until(exited, "Launcher still running");
    assert.equal(host.exitCode, action === "failure" ? 1 : 0, log.slice(-400));
    assert.equal(fs.existsSync(root), false, "Session folder remains");
    await assert.rejects(fetch(url.origin + "/api/session", { signal: AbortSignal.timeout(1500) }));
    assert.equal(read(dir + "/.ace/ace.db"), "existing");
    assert.deepEqual(fs.readdirSync(dir + "/.ace"), ["ace.db"]);
    assert.equal(fs.existsSync(dir + "/invoked"), false);
    console.log("PASS", action, "closed listener, deleted temporary profile and chat, preserved existing ACE");
  } finally {
    if (!exited()) {
      host.kill();
      await until(exited, "Failed to stop test launcher");
    }
  }
}

(async () => {
  fs.mkdirSync(dir + "/.ace");
  fs.writeFileSync(dir + "/.ace/ace.db", "existing");
  fs.symlinkSync(chrome, dir + "/browser");
  script("codex", "/usr/bin/touch " + dir + "/invoked\nexit 1\n");
  for (const action of ["finish", "close", "SIGINT", "SIGTERM", "SIGHUP", "failure"]) await exercise(action);
})().catch(error => { console.error(error); process.exitCode = 1; })
  .finally(() => fs.rmSync(dir, { recursive: true, force: true }));
