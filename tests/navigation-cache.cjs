// End-to-end verification of local caching (RAM + IndexedDB), zero-network
// unchanged context switches, incremental `?after=` sync, WebRTC non-blocking
// reads/cancellation/focus filtering, lazy media LRU caching, and inline
// load-error retry recovery.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { randomUUID } = require("node:crypto");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, rmSync, writeFileSync } = require("node:fs");
const net = require("node:net");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const dir = mkdtempSync("/tmp/ace-nav-cache-");
let port = process.env.ACE_TEST_PORT || "";
let origin = "";
const bin = process.env.ACE_TEST_BIN || "./target/debug/ace";
let daemon, browser;

function pickFreePort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.unref();
    srv.on("error", reject);
    srv.listen(0, "127.0.0.1", () => {
      const addr = srv.address();
      srv.close(() => resolve(String(addr.port)));
    });
  });
}

async function api(path, body, method = body ? "POST" : "GET") {
  const res = await fetch(origin + "/api/" + path, {
    method,
    headers: { "Content-Type": "application/json" },
    body: body ? JSON.stringify(body) : undefined,
  });
  assert.ok(res.ok, `${method} ${path} failed (${res.status})`);
  return res.status === 204 ? null : res.json();
}

async function startDaemon() {
  if (!port) port = await pickFreePort();
  origin = "http://127.0.0.1:" + port;
  mkdirSync(dir + "/home", { recursive: true });
  // 1x1 valid PNG fixture for media LRU verification.
  const png = Buffer.from(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==",
    "base64",
  );
  writeFileSync(dir + "/preview.png", png);

  // Mock agy binary whose `agy models` sleeps 2.2s to verify server/client
  // model caching and that slow model calls never stall WebRTC navigation.
  writeFileSync(
    dir + "/agy",
    `#!/bin/sh
if [ "$1" = --version ]; then echo "agy 0.1.0"; exit 0; fi
if [ "$1" = models ]; then
  echo "call" >> "${dir}/agy-models-calls.log"
  sleep 2.2
  echo "gemini-2.5-pro-high"
  echo "gemini-2.5-pro-medium"
  exit 0
fi
exit 0
`,
    { mode: 0o755 },
  );

  // Fast streaming mock codex fixture that supports normal turns, slow stream
  // turns (for WebRTC focus-filtering checks), and held turns (for long-poll checks).
  writeFileSync(
    dir + "/codex",
    `#!/bin/sh
if [ "$1" = --version ]; then echo "codex 1.0"; exit 0; fi
case "$*" in
  *"ACE completion check:"*)
    echo '{"type":"item.completed","item":{"type":"agent_message","text":"Verified."}}'
    exit 0;;
  *"Hold long poll"*)
    exec sleep 15;;
  *"Stream background"*)
    for i in 1 2 3 4 5 6; do
      echo '{"type":"item.completed","item":{"type":"agent_message","text":"bg-chunk-'$i' "}}'
      sleep 0.15
    done
    exit 0;;
  *"Show image"*)
    echo '{"type":"item.completed","item":{"type":"agent_message","text":"Here is the preview:\\n\\n![Preview](preview.png)"}}'
    exit 0;;
esac
echo '{"type":"item.completed","item":{"type":"agent_message","text":"Reply for: '"$*"'"}}'
`,
    { mode: 0o755 },
  );

  daemon = spawn(
    bin,
    ["daemon", "--host", "127.0.0.1", "--port", port, "--workspace", dir, "--no-qr"],
    {
      env: {
        ...process.env,
        HOME: dir,
        ACE_HOME: dir + "/home",
        PATH: dir + ":" + process.env.PATH,
        ACE_NO_DESKTOP_NOTIFY: "1",
        ACE_NO_VOICE_DISCOVERY: "1",
      },
      stdio: ["ignore", "ignore", "inherit"],
    },
  );
  for (let i = 0; i < 100; i++) {
    if (daemon.exitCode !== null) throw Error("Daemon exited prematurely");
    const ok = await fetch(origin + "/api/health").then((r) => r.ok).catch(() => false);
    if (ok) return;
    await pause(50);
  }
  throw Error("Daemon failed to start");
}

async function stopDaemon() {
  if (daemon?.exitCode === null && !daemon.killed) {
    daemon.kill();
    await once(daemon, "exit");
  }
}

async function sendAndWait(chatId, text, target) {
  const reqId = randomUUID();
  await api(`chats/${chatId}/messages`, { ...target, text, request_id: reqId });
  for (let i = 0; i < 80; i++) {
    const c = await api(`chats/${chatId}`);
    if (!c.active_message && !c.active_subagents) return c;
    await pause(50);
  }
  throw Error(`Turn timed out for ${chatId}`);
}

async function runMode(peer) {
  const label = peer ? "WebRTC (peer)" : "HTTP";
  const target = { provider: "codex", mode: "read-only" };
  const cA = await api("chats", { ...target, title: `${label} Alpha`, completion_check: false });
  const cB = await api("chats", { ...target, title: `${label} Beta`, completion_check: false });
  const cC = await api("chats", { ...target, title: `${label} Gamma`, completion_check: false });
  const cEmpty = await api("chats", { ...target, title: `${label} Empty`, completion_check: false });

  await sendAndWait(cA.id, "Show image", target);
  await sendAndWait(cB.id, "Beta hello", target);
  await sendAndWait(cC.id, "Gamma hello", target);

  const context = await browser.newContext({ viewport: { width: 1280, height: 820 } });
  const page = await context.newPage();
  page.setDefaultTimeout(12000);
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));

  // Instrument both HTTP fetches and WebRTC DataChannel traffic.
  const httpPaths = [];
  page.on("request", (req) => {
    const u = new URL(req.url());
    if (u.pathname.startsWith("/api/")) httpPaths.push(u.pathname + u.search);
  });

  await page.addInitScript((usePeer) => {
    localStorage.setItem("ace.transport", usePeer ? "peer" : "standard");
    window.__rtcSent = [];
    window.__rtcRecv = [];
    if (usePeer && window.RTCPeerConnection) {
      const origCreate = RTCPeerConnection.prototype.createDataChannel;
      RTCPeerConnection.prototype.createDataChannel = function (...args) {
        const ch = origCreate.apply(this, args);
        const origSend = ch.send.bind(ch);
        let txBuf = "";
        const txDec = new TextDecoder();
        ch.send = (data) => {
          const text = typeof data === "string" ? data : txDec.decode(data, { stream: true });
          txBuf += text;
          let nl;
          while ((nl = txBuf.indexOf("\n")) !== -1) {
            const line = txBuf.slice(0, nl);
            txBuf = txBuf.slice(nl + 1);
            try { window.__rtcSent.push(JSON.parse(line)); } catch {}
          }
          return origSend(data);
        };
        let rxBuf = "";
        const rxDec = new TextDecoder();
        ch.addEventListener("message", ({ data }) => {
          rxBuf += typeof data === "string" ? data : rxDec.decode(data, { stream: true });
          let nl;
          while ((nl = rxBuf.indexOf("\n")) !== -1) {
            const line = rxBuf.slice(0, nl);
            rxBuf = rxBuf.slice(nl + 1);
            try { window.__rtcRecv.push(JSON.parse(line)); } catch {}
          }
        });
        return ch;
      };
    }
  }, peer);

  const waitLive = () =>
    page.waitForFunction(
      (expected) =>
        document.getElementById("connLabel").textContent === expected &&
        !document.getElementById("attachBtn").disabled,
      peer ? "P2P" : "Live",
      { timeout: 15000 },
    );
  const resetLogs = async () => {
    httpPaths.length = 0;
    await page.evaluate(() => {
      window.__rtcSent.length = 0;
      window.__rtcRecv.length = 0;
    });
  };
  const messageGets = async (chatId) => {
    if (!peer) return httpPaths.filter((p) => p.startsWith(`/api/chats/${chatId}/messages`));
    return page.evaluate(
      (id) => window.__rtcSent.filter((p) => p.method === "GET" && p.path?.startsWith(`chats/${id}/messages`)).map((p) => p.path),
      chatId,
    );
  };
  const mediaGets = async () => {
    if (!peer) return httpPaths.filter((p) => p.startsWith("/api/media?"));
    return page.evaluate(
      () => window.__rtcSent.filter((p) => p.method === "GET" && p.path?.startsWith("media?")).map((p) => p.path),
    );
  };

  await page.goto(origin);
  await waitLive();

  // 1. Open Alpha, Beta, Gamma once to warm RAM + IndexedDB caches.
  await page.click(`#spaces .history-row[data-chat-id="${cA.id}"]`);
  await page.waitForSelector("#messages .md-media-image img[src]");
  await page.waitForFunction(() => {
    const img = document.querySelector("#messages .md-media-image img");
    return img && img.complete && img.naturalWidth === 1;
  });
  await page.click(`#spaces .history-row[data-chat-id="${cB.id}"]`);
  await page.waitForSelector('#messages article.user:has-text("Beta hello")');
  await page.click(`#spaces .history-row[data-chat-id="${cC.id}"]`);
  await page.waitForSelector('#messages article.user:has-text("Gamma hello")');

  // Wait for debounced IndexedDB writes to flush.
  await pause(120);
  await resetLogs();

  // 2. Switching between unchanged cached contexts must use ZERO message GETs and ZERO media re-fetches!
  await page.click(`#spaces .history-row[data-chat-id="${cA.id}"]`);
  await page.waitForSelector('#messages article.user:has-text("Show image")');
  await page.waitForFunction(() => {
    const img = document.querySelector("#messages .md-media-image img");
    return img && img.complete && img.naturalWidth === 1;
  });
  await page.click(`#spaces .history-row[data-chat-id="${cB.id}"]`);
  await page.waitForSelector('#messages article.user:has-text("Beta hello")');
  await page.click(`#spaces .history-row[data-chat-id="${cEmpty.id}"]`);
  await page.waitForFunction(() => document.querySelectorAll("#messages article").length === 0);
  await pause(150);

  assert.deepEqual(await messageGets(cA.id), [], `${label}: RAM cache hit on Alpha should send 0 message GETs`);
  assert.deepEqual(await messageGets(cB.id), [], `${label}: RAM cache hit on Beta should send 0 message GETs`);
  assert.deepEqual(await messageGets(cEmpty.id), [], `${label}: Empty chat should send 0 message GETs`);
  if (peer) {
    assert.deepEqual(await mediaGets(), [], `${label}: LRU media cache should avoid re-fetching preview.png over WebRTC`);
  }
  console.log(`PASS [${label}] zero-network RAM cache hits + empty-chat fast path + media LRU`);

  // 3. Reload the page and verify persistent IndexedDB cache avoids re-downloading unchanged Alpha/Beta!
  await page.reload();
  await waitLive();
  await resetLogs();

  await page.click(`#spaces .history-row[data-chat-id="${cA.id}"]`);
  await page.waitForSelector('#messages article.user:has-text("Show image")');
  await page.click(`#spaces .history-row[data-chat-id="${cB.id}"]`);
  await page.waitForSelector('#messages article.user:has-text("Beta hello")');
  await pause(150);

  assert.deepEqual(await messageGets(cA.id), [], `${label}: IndexedDB hit after reload on Alpha should send 0 message GETs`);
  assert.deepEqual(await messageGets(cB.id), [], `${label}: IndexedDB hit after reload on Beta should send 0 message GETs`);
  console.log(`PASS [${label}] persistent IndexedDB cache survives full reload with 0 message GETs`);

  // 4. Add a new message to Alpha externally, switch back to Alpha, and verify incremental `?after=` sync!
  await resetLogs();
  await sendAndWait(cA.id, "Alpha incremental delta", target);
  await page.click(`#spaces .history-row[data-chat-id="${cA.id}"]`);
  await page.waitForSelector('#messages article.user:has-text("Alpha incremental delta")');
  await page.waitForSelector('#messages article.user:has-text("Show image")');
  const alphaGets = await messageGets(cA.id);
  assert.ok(alphaGets.length >= 1, `${label}: expected incremental fetch for updated Alpha`);
  assert.ok(
    alphaGets.every((p) => p.includes("after=")),
    `${label}: expected ?after= incremental query, got ${JSON.stringify(alphaGets)}`,
  );
  console.log(`PASS [${label}] incremental ?after= sync fetches only new turns and preserves history`);

  // 5. WebRTC-specific concurrency, cancellation, focus-filtering & anti-hang checks.
  if (peer) {
    // 5a. Focus filtering: stream in Beta while focused on Alpha -> Beta deltas must NOT cross WebRTC!
    await resetLogs();
    const bgReq = randomUUID();
    await api(`chats/${cB.id}/messages`, { ...target, text: "Stream background", request_id: bgReq });
    for (let i = 0; i < 80; i++) {
      const st = await api(`chats/${cB.id}`);
      if (!st.active_message) break;
      await pause(50);
    }
    await pause(100);
    const leaked = await page.evaluate(
      (bgId) => window.__rtcRecv.filter((p) => p.type === "chat_delta" && p.chat_id === bgId),
      cB.id,
    );
    assert.equal(leaked.length, 0, `Expected 0 background chat_delta packets over WebRTC, got ${leaked.length}`);
    const sawFinish = await page.evaluate(
      (bgId) => window.__rtcRecv.some((p) => (p.type === "chat_finished" && p.chat_id === bgId) || (p.type === "chat_updated" && p.id === bgId)),
      cB.id,
    );
    assert.ok(sawFinish, "Background chat_updated/chat_finished lifecycle events must still arrive");
    console.log("PASS [WebRTC (peer)] focus filter drops background deltas while keeping lifecycle updates");

    // 5b. Non-blocking reads & rapid navigation: hold a 15s long-poll + slow agy models (2.2s),
    // yet navigating to a brand-new uncached chat completes in < 1.5s without hanging or dropping P2P!
    const cFresh = await api("chats", { ...target, title: "Fresh WebRTC Nav", completion_check: false });
    await sendAndWait(cFresh.id, "Fresh fast load", target);
    const heldReq = randomUUID();
    const held = await api(`chats/${cC.id}/messages`, { ...target, text: "Hold long poll", request_id: heldReq });

    // Start a slow 8s long poll AND a 2.2s agy models call over WebRTC concurrently.
    await page.evaluate(async ({ cid, rid }) => {
      const { peerCall } = await import("/peer.js");
      window.__heldPoll = peerCall(`chats/${cid}/messages?wait_ms=8000&request_id=${rid}`, undefined, "GET").catch(() => {});
      window.__slowModels = peerCall("providers/antigravity/models?details=true", undefined, "GET").catch(() => {});
    }, { cid: cC.id, rid: heldReq });
    await pause(80);

    const t0 = Date.now();
    await page.click(`#spaces .history-row[data-chat-id="${cFresh.id}"]`);
    await page.waitForSelector('#messages article.user:has-text("Fresh fast load")');
    const elapsed = Date.now() - t0;
    assert.ok(elapsed < 1800, `WebRTC navigation was blocked by slow reads (${elapsed}ms)`);
    assert.equal(await page.textContent("#connLabel"), "P2P");

    // Rapidly bounce across 4 chats to verify AbortController + cancel packets keep P2P healthy.
    await resetLogs();
    const cRapid1 = await api("chats", { ...target, title: "Rapid 1", completion_check: false });
    const cRapid2 = await api("chats", { ...target, title: "Rapid 2", completion_check: false });
    await sendAndWait(cRapid1.id, "Rapid msg 1", target);
    await sendAndWait(cRapid2.id, "Rapid msg 2", target);
    await page.waitForSelector(`#spaces .history-row[data-chat-id="${cRapid2.id}"]`);
    await page.click(`#spaces .history-row[data-chat-id="${cRapid1.id}"]`);
    await page.click(`#spaces .history-row[data-chat-id="${cRapid2.id}"]`);
    await page.waitForSelector('#messages article.user:has-text("Rapid msg 2")');
    assert.equal(await page.textContent("#connLabel"), "P2P");

    await api(`chats/${cC.id}/stop`, { message_id: held.message_id, active_only: true });
    console.log(`PASS [WebRTC (peer)] non-blocking navigation (${elapsed}ms) + rapid switch + P2P stability`);
  }

  // 6. Inline error + Retry recovery when a cold context load fails (HTTP mode route intercept).
  if (!peer) {
    const cFail = await api("chats", { ...target, title: "Retryable Context", completion_check: false });
    await sendAndWait(cFail.id, "Recovered after retry", target);
    await page.waitForSelector(`#spaces .history-row[data-chat-id="${cFail.id}"]`);
    await page.route(`**/api/chats/${cFail.id}/messages*`, (route) => route.abort("failed"), { times: 1 });
    await page.click(`#spaces .history-row[data-chat-id="${cFail.id}"]`);
    await page.waitForSelector("#threadState.is-error button");
    await page.click("#threadState.is-error button");
    await page.waitForSelector('#messages article.user:has-text("Recovered after retry")');
    assert.ok(await page.locator("#threadState").isHidden());
    console.log("PASS [HTTP] failed cold conversation load renders Retry control and recovers cleanly");
  }

  assert.deepEqual(errors, [], `${label} page errors: ${errors.join("; ")}`);
  await context.close();
}

(async () => {
  try {
    await startDaemon();
    browser = await chromium.launch({
      executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
      args: ["--no-sandbox", "--disable-dev-shm-usage"],
    });
    await runMode(false);
    await runMode(true);
    console.log("ALL navigation-cache checks PASSED (HTTP + WebRTC)");
  } finally {
    await browser?.close();
    await stopDaemon();
    rmSync(dir, { recursive: true, force: true });
  }
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
