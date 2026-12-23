// Real local ACE host and a fixture provider. No outside sites or devices.
const { chromium } = require("playwright");
const { strict: assert } = require("node:assert");
const { spawn } = require("node:child_process");
const { randomUUID, randomBytes, createHash } = require("node:crypto");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, truncateSync, writeFileSync } = require("node:fs");
const { setTimeout: pause } = require("node:timers/promises");
const dir = mkdtempSync("/tmp/ace-markdown-");
const port = process.env.ACE_TEST_PORT || "17864";
const host = "http://127.0.0.1:" + port;
const request = (path, body) => fetch(host + "/api/" + path, body && {
  method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body),
});
const url = "https://example.invalid/help?q=1&theme=night#start";
const report = "# Update complete\n\n<script>throw Error()</script>\n\n[No nested links](https://example.invalid)";
const archive = Buffer.alloc(800001, 71);
const large = randomBytes(32 * 1024 * 1024 + 1);
const reply = [
  "[**Guide**](" + url + ") · ![Remote](https://example.invalid/pixel.png)",
  "[Report](<update status.md>) · [Package](target/release.tar.gz) · [APK](file://" + dir + "/ace.apk)",
  "[Large](export.zip) · [Oversize](huge.zip) · [Empty](empty.txt)",
  "[Recording](recording.mp4)",
  "[Missing](absent.txt) · [Hidden](.secret.md) · [Blocked](escape.txt)",
  "[Unsafe](javascript:alert) [Custom](intent://test) [Credentials](https://admin@example.invalid/) [Remote](//example.invalid)",
  "| Task | Status | Details | Time |\n| --- | --- | --- | ---: |\n" +
    "| Messages | Ready | Display a pending message immediately and check delivery after a reconnect. | 1 min |",
  "| Device | Build |\n| --- | --- |\n| Fold | Stable |",
].join("\n\n");
let server, browser;

async function test() {
  mkdirSync(dir + "/home");
  mkdirSync(dir + "/target");
  writeFileSync(dir + "/update status.md", report);
  writeFileSync(dir + "/target/release.tar.gz", archive);
  writeFileSync(dir + "/ace.apk", archive);
  writeFileSync(dir + "/export.zip", large);
  writeFileSync(dir + "/empty.txt", "");
  writeFileSync(dir + "/huge.zip", "");
  truncateSync(dir + "/huge.zip", 2 ** 31 + 1);
  writeFileSync(dir + "/recording.mp4", "1234ftypisom");
  truncateSync(dir + "/recording.mp4", 70 * 1024 * 1024);
  writeFileSync(dir + "/.secret.md", "private");
  symlinkSync("update status.md", dir + "/escape.txt");
  writeFileSync(dir + "/fixture", "#!/usr/bin/env node\nconsole.log(" + JSON.stringify(reply) + ")", { mode: 0o700 });
  writeFileSync(dir + "/home/providers.json", JSON.stringify({
    links: { provider: "custom", label: "Links", command: ["fixture"] },
  }));
  server = spawn(process.env.ACE_TEST_BIN || "./target/debug/ace",
    ["daemon", "--host", "127.0.0.1", "--port", port, "--workspace", dir, "--no-qr"], {
      env: { ...process.env, HOME: dir, ACE_HOME: dir + "/home", PATH: dir + ":" + process.env.PATH,
        ACE_NO_DESKTOP_NOTIFY: "1", ACE_NO_VOICE_DISCOVERY: "1" }, stdio: ["ignore", "ignore", "inherit"],
    });
  for (let i = 0; i < 100; i++) {
    await pause(50);
    assert.equal(server.exitCode, null);
    if ((await request("health").catch(() => null))?.ok) break;
  }
  const target = { provider: "custom", launcher: "links" };
  const chat = await (await request("chats", { ...target, completion_check: false })).json();
  assert.equal(chat.workspace_path, dir, JSON.stringify(chat));
  const path = "chats/" + chat.id;
  assert((await request(path + "/messages", { ...target, request_id: randomUUID(), text: "Show the links" })).ok);
  browser = await chromium.launch({ executablePath: process.env.CHROMIUM || "/usr/bin/chromium", args: ["--no-sandbox"] });
  const pg = await browser.newPage({ viewport: { width: 384, height: 822 }, hasTouch: true, serviceWorkers: "block" });
  pg.setDefaultTimeout(8000);
  const errors = [], outside = [], reads = [];
  pg.on("pageerror", e => errors.push(e.message));
  pg.on("request", r => { if (r.url().endsWith("/linked-file")) reads.push(r.postDataJSON()); });
  await pg.context().route("https://example.invalid/**", route => {
    outside.push(route.request().url());
    return route.fulfill({ contentType: "text/html", body: "Example" });
  });
  await pg.addInitScript(({ id, peer }) => {
    localStorage.setItem("ace.active", id);
    if (peer) localStorage.setItem("ace.transport", "peer");
  }, { id: chat.id, peer: !!process.env.ACE_TEST_PEER });
  await pg.goto(host);
  const guide = pg.getByRole("link", { name: "Guide" });
  await guide.waitFor();
  const [wide, compact] = await pg.locator(".message-body table").evaluateAll(tables => tables.map(table => ({
    widths: Array.from(table.rows[0].cells, cell => cell.offsetWidth),
    overflow: table.scrollWidth - table.clientWidth,
  })));
  assert(wide.widths.every(width => width >= 90), JSON.stringify(wide));
  assert(wide.overflow > 0, "Wide tables should scroll horizontally on a phone");
  assert.equal(compact.overflow, 0);
  assert(await pg.locator("#scrollback").evaluate(el => el.scrollWidth === el.clientWidth));
  console.log("PASS Markdown column widths and table-only overflow");
  assert.equal(await pg.locator(".message-body a").count(), 2);
  assert.deepEqual(outside, []);
  assert.deepEqual(reads, []);
  assert.equal(await guide.getAttribute("rel"), "noopener noreferrer");
  const popup = pg.context().waitForEvent("page");
  await guide.locator("strong").tap();
  const tab = await popup;
  await tab.waitForLoadState();
  assert.equal(tab.url(), url);
  assert.equal(await tab.evaluate(() => window.opener), null);
  await tab.close();
  assert.equal(pg.url(), host + "/");
  const click = name => pg.getByRole("button", { name, exact: true }).tap();
  const close = () => click("Close file");
  await click("Report");
  await pg.waitForSelector("#linkedFile pre:visible");
  assert.equal(await pg.textContent("#linkedFile pre"), report);
  assert.equal(await pg.locator("#linkedFile pre *").count(), 0);
  if (process.env.ACE_LINK_SHOT) await pg.screenshot({ path: process.env.ACE_LINK_SHOT, animations: "disabled" });
  await close();
  await click("Package");
  const download = pg.waitForEvent("download");
  await click("Save file");
  const saved = await download;
  assert.equal(saved.suggestedFilename(), "release.tar.gz");
  assert.deepEqual(readFileSync(await saved.path()), archive);
  await close();
  await click("Empty");
  const empty = pg.waitForEvent("download");
  await click("Save file");
  assert.equal(readFileSync(await (await empty).path()).length, 0);
  await close();
  for (const name of ["Missing", "Hidden", "Blocked", "Oversize"]) {
    await click(name);
    await pg.waitForFunction(() => !document.querySelector("#linkedFile [role=status]").textContent.startsWith("Opening"));
    assert(await pg.isHidden("#linkedFile pre"));
    assert(await pg.isHidden("#linkedFile .primary"));
    await close();
  }
  const message_id = (await (await request(path + "/messages")).json()).at(-1).id;
  assert.equal((await request(path + "/linked-file", { message_id, href: "unlinked.txt" })).status, 403);
  assert.equal((await request(path + "/linked-file", { message_id: -1, href: "ace.apk" })).status, 403);
  const info = await (await request(path + "/linked-file", { message_id, href: "export.zip", inspect: true })).json();
  assert.equal(info.data, "");
  assert.equal(info.size, large.length);
  await pg.locator(".md-media-error").waitFor();
  await click("Save Recording");
  await pg.locator("#linkedFile [role=status]", { hasText: "70.0 MiB" }).waitFor();
  await close();
  // Substitute a real Chromium private file handle for the interactive OS picker.
  await pg.evaluate(() => {
    window.showSaveFilePicker = async ({ suggestedName }) => {
      if (!navigator.userActivation.isActive || suggestedName !== "export.zip") throw Error("Wrong picker request");
      const root = await navigator.storage.getDirectory();
      return window.handle = await root.getFileHandle(suggestedName, { create: true });
    };
  });
  await click("Large");
  const status = pg.locator("#linkedFile [role=status]");
  await status.filter({ hasText: "32.0 MiB" }).waitFor();
  if (!process.env.ACE_TEST_PEER) assert.deepEqual(reads.filter(r => r.href === "export.zip").map(r => r.inspect), [true]);
  await click("Save file");
  await pg.waitForFunction(() => document.querySelector("#linkedFile progress").value > 0);
  if (process.env.ACE_DOWNLOAD_SHOT) await pg.screenshot({path: process.env.ACE_DOWNLOAD_SHOT, animations: "disabled"});
  await status.filter({hasText: "File saved"}).waitFor({timeout: 60000});
  const digest = await pg.evaluate(async () => {
    const file = await window.handle.getFile();
    return Array.from(new Uint8Array(await crypto.subtle.digest("SHA-256", await file.arrayBuffer())));
  });
  assert.deepEqual(Buffer.from(digest), createHash("sha256").update(large).digest());
  await close();
  console.log("PASS streamed 32 MiB + 1 byte into a browser file and verified its checksum");
  // Pause the first write. Closing the dialog must abort, never commit
  // the file or fetch the rest. Then replace the source during a second save.
  await pg.evaluate(() => {
    window.showSaveFilePicker = async () => ({
      createWritable() {
        window.writes = 0;
        window.aborted = window.committed = false;
        return {
          write() {
            if (++window.writes === 1) return new Promise(resolve => window.resume = resolve);
          },
          close() { window.committed = true; },
          abort() { window.aborted = true; window.resume(); },
        };
      },
    });
  });
  for (const cancel of [true, false]) {
    await pg.evaluate(() => window.resume = null);
    await click("Large");
    await click("Save file");
    await pg.waitForFunction(() => !!window.resume);
    if (cancel) {
      await click("Cancel download");
    } else {
      writeFileSync(dir + "/export.zip", Buffer.alloc(large.length, 95));
      await pg.evaluate(() => window.resume());
      await status.filter({hasText: "file changed"}).waitFor();
      await close();
    }
    await pg.waitForFunction(() => window.aborted);
    assert.deepEqual(await pg.evaluate(() => [window.writes, window.committed]), [1, false]);
  }
  if (process.env.ACE_TEST_PEER) assert.deepEqual(reads, []);
  else {
    await pg.evaluate(() => window.showSaveFilePicker = undefined);
    await click("Large");
    const fallback = pg.waitForEvent("download", {timeout: 30000});
    await click("Save file");
    assert(readFileSync(await (await fallback).path()).equals(Buffer.alloc(large.length, 95)));
    await close();
  }
  console.log("PASS preview limits, empty file, cancellation and file change during download");
  await pg.evaluate(() => {
    window.AceNative = { saveFile: (name, data) => { window.saved = { name, data }; } };
    window.AceDirect = { openWebLink: url => { window.opened = url; } };
  });
  await pg.fill("#draft", "Keep this draft");
  await guide.evaluate(a => a.click());
  assert.equal(await pg.evaluate(() => window.opened), undefined);
  await guide.tap();
  assert.equal(await pg.evaluate(() => window.opened), url);
  assert.equal(await pg.inputValue("#draft"), "Keep this draft");
  await click("Large");
  await status.filter({hasText: "Update the ACE Android app"}).waitFor();
  assert(await pg.isHidden("#linkedFile .primary"));
  await close();
  await click("APK");
  await click("Save file");
  await pg.waitForFunction(() => !!window.saved);
  const apk = await pg.evaluate(() => window.saved);
  assert.equal(apk.name, "ace.apk");
  assert.deepEqual(Buffer.from(apk.data, "base64"), archive);
  await close();
  // Async Promise-returning native file-save bridge (iOS WKScriptMessageHandlerWithReply path).
  await pg.evaluate(() => {
    const files = new Map();
    window.asyncSaved = null;
    window.AceNative = {
      async beginFileSave(name, size) {
        const id = "ios-" + Math.random().toString(16).slice(2);
        files.set(id, { name, size, offset: 0, chunks: [] });
        return id;
      },
      async appendFileChunk(id, offset, data) {
        const st = files.get(id);
        if (!st || st.offset !== offset) return false;
        const bin = atob(data);
        st.chunks.push(data);
        st.offset += bin.length;
        return true;
      },
      async finishFileSave(id) {
        const st = files.get(id);
        if (!st || st.offset !== st.size) return false;
        window.asyncSaved = { name: st.name, chunks: st.chunks };
        files.delete(id);
        return true;
      },
      cancelFileSave(id) { files.delete(id); },
    };
  });
  await click("APK");
  await click("Save file");
  await pg.waitForFunction(() => !!window.asyncSaved);
  const asyncApk = await pg.evaluate(() => window.asyncSaved);
  assert.equal(asyncApk.name, "ace.apk");
  assert(asyncApk.chunks.length > 1, "expected multi-chunk streamed transfer");
  assert.deepEqual(Buffer.concat(asyncApk.chunks.map((c) => Buffer.from(c, "base64"))), archive);
  await close();
  assert.deepEqual(errors, []);
  console.log("PASS Markdown touch, external tab, blocked schemes, safe text preview, missing files, scoped downloads and native save");
}

test().catch(e => { console.error(e); process.exitCode = 1; }).finally(async () => {
  await browser?.close();
  if (server?.exitCode === null) { server.kill(); await once(server, "exit"); }
  rmSync(dir, { recursive: true, force: true });
});
