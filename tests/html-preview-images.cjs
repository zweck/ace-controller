// End-to-end verification of images inside HTML previews:
// - relative, parent-dir, site-root, public-fallback, file://, srcset, <picture>, SVG <image>,
//   CSS <style> url(), inline style url(), fenced ```html snippets, .xhtml files,
// - interactive ("Run scripts") mode + script-created blob: images,
// - Android AceNative.showHtmlPreview payload + oversized fallback,
// - Source / Copy HTML / Save file remain unmodified,
// - External https:// images stay blocked with zero outside requests,
// - Uploaded HTML (upload_only) cannot read workspace or $HOME images.
const { chromium } = require("playwright");
const { strict: assert } = require("node:assert");
const { spawn } = require("node:child_process");
const { randomUUID } = require("node:crypto");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } = require("node:fs");
const { setTimeout: pause } = require("node:timers/promises");
const { deflateSync } = require("node:zlib");

const dir = mkdtempSync("/tmp/ace-html-images-");
const port = process.env.ACE_TEST_PORT || "17873";
const host = "http://127.0.0.1:" + port;
const request = (path, body) =>
  fetch(
    host + "/api/" + path,
    body && {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    },
  );

function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c ^= buf[i];
    for (let k = 0; k < 8; k++) c = (c >>> 1) ^ (c & 1 ? 0xedb88320 : 0);
  }
  return (c ^ 0xffffffff) >>> 0;
}

function pngChunk(type, data) {
  const t = Buffer.from(type, "ascii");
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length, 0);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(Buffer.concat([t, data])), 0);
  return Buffer.concat([len, t, data, crc]);
}

function makePng(w, h) {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0);
  ihdr.writeUInt32BE(h, 4);
  ihdr[8] = 8; // 8-bit depth
  ihdr[9] = 2; // RGB
  const raw = Buffer.alloc((w * 3 + 1) * h);
  for (let y = 0; y < h; y++) {
    const row = y * (w * 3 + 1);
    raw[row] = 0;
    for (let x = 0; x < w; x++) {
      raw[row + 1 + x * 3] = 24;
      raw[row + 2 + x * 3] = 160;
      raw[row + 3 + x * 3] = 110;
    }
  }
  return Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    pngChunk("IHDR", ihdr),
    pngChunk("IDAT", deflateSync(raw)),
    pngChunk("IEND", Buffer.alloc(0)),
  ]);
}

// Real 4x4 PNG (so even 2x srcset has naturalWidth >= 2) and 1x1 GIF.
const PNG_4X4 = makePng(4, 4);
const GIF_1X1 = Buffer.from(
  "R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==",
  "base64",
);
const SVG_BADGE =
  '<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><rect width="24" height="24" fill="#0f766e"/></svg>';

let server, browser;

async function test() {
  const fakeHome = dir + "/fake-home";
  const ws = fakeHome + "/Development/site";
  const aceHome = fakeHome + "/.ace";
  const docs = ws + "/docs";
  const assets = ws + "/assets";
  const pub = ws + "/public";
  const pictures = fakeHome + "/Pictures";

  for (const d of [docs, assets, pub, pictures, aceHome]) {
    mkdirSync(d, { recursive: true });
  }

  writeFileSync(docs + "/chart.png", PNG_4X4);
  writeFileSync(assets + "/hero.gif", GIF_1X1);
  writeFileSync(assets + "/badge.svg", SVG_BADGE);
  writeFileSync(pub + "/public-only.png", PNG_4X4);
  writeFileSync(pictures + "/photo 1.png", PNG_4X4);

  const reportHtml = `<!doctype html>
<html>
<head>
  <style>
    .hero-bg { width: 40px; height: 20px; background-image: url("chart.png"); }
    .ignored-comment { /* background-image: url("commented.png"); */ }
    .literal::after { content: "url(chart.png)"; }
  </style>
</head>
<body>
  <h1>Gallery Report</h1>
  <img alt="Sibling PNG" src="chart.png">
  <img alt="Parent GIF" src="../assets/hero.gif?v=2#top">
  <img alt="Site Root SVG" src="/assets/badge.svg">
  <img alt="Public Fallback" src="/public-only.png">
  <img alt="Home File URL" src="file://${pictures}/photo%201.png">
  <img alt="Srcset Img" srcset="../assets/hero.gif 1x, chart.png 2x">
  <picture>
    <source srcset="missing.webp" type="image/webp">
    <img alt="Picture Fallback" src="chart.png">
  </picture>
  <svg width="24" height="24">
    <image id="svgImg" xlink:href="chart.png" width="24" height="24"/>
  </svg>
  <div id="cssBg" class="hero-bg"></div>
  <div id="inlineBg" style="width:20px;height:20px;background-image:url('../assets/hero.gif')"></div>
  <img alt="External Blocked" src="https://example.invalid/pixel.png">
  <img id="blobImg" alt="Script Blob">
  <script>
    const svg = '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><circle cx="8" cy="8" r="7" fill="#2563eb"/></svg>';
    const blobUrl = URL.createObjectURL(new Blob([svg], { type: "image/svg+xml" }));
    document.getElementById("blobImg").src = blobUrl;
    document.body.dataset.scriptRan = "yes";
  </script>
</body>
</html>`;

  const xhtmlDoc = `<!doctype html><html><body><h1>XHTML Page</h1><img alt="XHTML Pic" src="chart.png"></body></html>`;
  const snippetHtml = `<p>Snippet Preview</p><img alt="Snippet SVG" src="assets/badge.svg"><img alt="Snippet Root" src="/assets/hero.gif">`;
  const uploadHtml = `<!doctype html><html><body><h1>Uploaded</h1><img alt="Blocked Workspace" src="file://${assets}/hero.gif"></body></html>`;

  writeFileSync(docs + "/report.html", reportHtml);
  writeFileSync(docs + "/page.xhtml", xhtmlDoc);

  const reply = [
    "[Gallery](docs/report.html) · [XHTML](docs/page.xhtml)",
    "```html\n" + snippetHtml + "\n```",
  ].join("\n\n");

  writeFileSync(dir + "/fixture", "#!/usr/bin/env node\nconsole.log(" + JSON.stringify(reply) + ")", { mode: 0o700 });
  writeFileSync(aceHome + "/providers.json", JSON.stringify({
    htmlimg: { provider: "custom", label: "HtmlImg", command: ["fixture"] },
  }));

  server = spawn(
    process.env.ACE_TEST_BIN || "./target/debug/ace",
    ["daemon", "--host", "127.0.0.1", "--port", port, "--workspace", ws, "--no-qr"],
    {
      env: {
        ...process.env,
        HOME: fakeHome,
        ACE_HOME: aceHome,
        PATH: dir + ":" + process.env.PATH,
        ACE_NO_DESKTOP_NOTIFY: "1",
        ACE_NO_VOICE_DISCOVERY: "1",
      },
      stdio: ["ignore", "ignore", "inherit"],
    },
  );
  for (let i = 0; i < 100; i++) {
    await pause(50);
    assert.equal(server.exitCode, null);
    if ((await request("health").catch(() => null))?.ok) break;
  }

  const target = { provider: "custom", launcher: "htmlimg" };
  const chat = await (await request("chats", { ...target, completion_check: false })).json();
  const upload = await (await request("uploads", {
    upload_id: randomUUID(),
    name: "uploaded.html",
    final: true,
    data_base64: Buffer.from(uploadHtml).toString("base64"),
  })).json();
  assert(upload.path);

  assert((await request("chats/" + chat.id + "/messages", {
    ...target,
    request_id: randomUUID(),
    text: "Inspect previews\n\n[uploaded.html](file://" + upload.path + ")",
  })).ok);

  browser = await chromium.launch({ executablePath: process.env.CHROMIUM || "/usr/bin/chromium", args: ["--no-sandbox"] });
  const pg = await browser.newPage({ viewport: { width: 384, height: 822 }, hasTouch: true, serviceWorkers: "block" });
  pg.setDefaultTimeout(10000);
  const errors = [];
  const outside = [];
  pg.on("pageerror", e => errors.push(e.message));
  await pg.context().route("https://example.invalid/**", route => {
    outside.push(route.request().url());
    return route.abort();
  });
  await pg.addInitScript(({ id, peer }) => {
    if (window !== window.top) return;
    localStorage.setItem("ace.active", id);
    if (peer) localStorage.setItem("ace.transport", "peer");
  }, { id: chat.id, peer: !!process.env.ACE_TEST_PEER });
  await pg.goto(host);

  const dialog = pg.locator("#linkedFile");
  const frame = dialog.frameLocator("iframe");
  const runner = dialog.locator('iframe[sandbox="allow-scripts"]');
  const live = runner.contentFrame().frameLocator("iframe");
  const tap = name => pg.getByRole("button", { name, exact: true }).tap();
  const close = async (name = "Close file") => {
    await tap(name);
    await dialog.waitFor({ state: "detached" });
  };

  // 1. Linked HTML file with all local image forms + blocked external image
  await pg.getByRole("button", { name: "Gallery", exact: true }).waitFor();
  await tap("Gallery");
  await frame.getByText("Gallery Report").waitFor();

  const expectedAlts = [
    "Sibling PNG",
    "Parent GIF",
    "Site Root SVG",
    "Public Fallback",
    "Home File URL",
    "Srcset Img",
    "Picture Fallback",
  ];

  // Wait for local images to be inlined and decoded in static preview.
  await pg.waitForFunction(alts => {
    const iframe = document.querySelector("#linkedFile iframe");
    if (!iframe) return false;
    const srcdoc = iframe.getAttribute("srcdoc") || "";
    return srcdoc.includes("data:image/png;base64,") && srcdoc.includes("data:image/svg+xml;base64,");
  }, expectedAlts);

  const waitImageLoaded = async (locator, label) => {
    await locator.waitFor();
    for (let i = 0; i < 60; i++) {
      const state = await locator.evaluate(el => ({
        complete: el.complete,
        w: el.naturalWidth,
        src: (el.currentSrc || el.getAttribute("src") || "").slice(0, 60),
      }));
      if (state.complete && state.w > 0) return;
      await pause(50);
    }
    const finalState = await locator.evaluate(el => ({
      complete: el.complete,
      w: el.naturalWidth,
      src: (el.currentSrc || el.getAttribute("src") || "").slice(0, 80),
    }));
    assert.fail(`Image failed to load (${label}): ${JSON.stringify(finalState)}`);
  };

  for (const alt of expectedAlts) {
    await waitImageLoaded(frame.getByAltText(alt), `static ${alt}`);
  }

  // SVG <image xlink:href>, CSS <style> url(), and inline style url()
  const svgHref = await frame.locator("#svgImg").evaluate(el =>
    el.getAttributeNS("http://www.w3.org/1999/xlink", "href") || el.getAttribute("href") || "",
  );
  assert(svgHref.startsWith("data:image/png;base64,"), `Expected SVG image data URI, got ${svgHref.slice(0, 40)}`);
  const cssBg = await frame.locator("#cssBg").evaluate(el => getComputedStyle(el).backgroundImage);
  assert(cssBg.includes("data:image/png;base64,"), `Expected CSS style background data URI, got ${cssBg.slice(0, 60)}`);
  const inlineBg = await frame.locator("#inlineBg").evaluate(el => getComputedStyle(el).backgroundImage);
  assert(inlineBg.includes("data:image/gif;base64,"), `Expected inline style background data URI, got ${inlineBg.slice(0, 60)}`);

  // External image remains blocked and caption surfaces it.
  const extWidth = await frame.getByAltText("External Blocked").evaluate(el => el.naturalWidth);
  assert.equal(extWidth, 0);
  await dialog.locator(".html-meta small", { hasText: /External images blocked/ }).waitFor();

  // Source, Copy HTML, and Save file must keep the original unmodified HTML.
  await tap("Source");
  assert.equal(await dialog.locator("pre").textContent(), reportHtml);
  await pg.context().grantPermissions(["clipboard-write", "clipboard-read"], { origin: host });
  await tap("Copy HTML");
  assert.equal(await pg.evaluate(() => navigator.clipboard.readText()), reportHtml);
  const saved = pg.waitForEvent("download");
  await tap("Save file");
  assert.equal(readFileSync(await (await saved).path(), "utf8"), reportHtml);

  // Interactive ("Run scripts") mode also renders local images AND script-created blob: images.
  await tap("Run scripts");
  await live.locator('body[data-script-ran="yes"]').waitFor();
  for (const alt of [...expectedAlts, "Script Blob"]) {
    await waitImageLoaded(live.getByAltText(alt), `interactive ${alt}`);
  }
  const liveExtWidth = await live.getByAltText("External Blocked").evaluate(el => el.naturalWidth);
  assert.equal(liveExtWidth, 0);
  await tap("Stop scripts");
  await close();
  console.log("PASS linked HTML local images (static + scripted + blob + CSS + SVG + srcset + picture) & unmodified source/copy/save");

  // 2. Android native showHtmlPreview receives inlined images and falls back cleanly on false.
  await pg.evaluate(() => {
    window.nativeCalls = [];
    window.AceNative = {
      showHtmlPreview(src) {
        window.nativeCalls.push(src);
        return window.nativeCalls.length > 1; // simulate first call rejected, fallback accepted
      },
    };
  });
  await tap("Gallery");
  await pg.waitForFunction(() => (document.querySelector("#linkedFile iframe")?.getAttribute("srcdoc") || "").includes("data:image/png;base64,"));
  await tap("Run scripts");
  const nativeCalls = await pg.evaluate(() => window.nativeCalls);
  assert.equal(nativeCalls.length, 2);
  assert(nativeCalls[0].includes("data:image/png;base64,"), "native preview should receive inlined images");
  assert.equal(nativeCalls[1], reportHtml, "fallback should pass original source when oversized");
  await pg.evaluate(() => { delete window.AceNative; delete window.nativeCalls; });
  await close();
  console.log("PASS Android showHtmlPreview receives inlined images with safe fallback");

  // 3. .xhtml linked file opens as HTML preview and resolves local images.
  await tap("XHTML");
  await frame.getByText("XHTML Page").waitFor();
  await pg.waitForFunction(() => (document.querySelector("#linkedFile iframe")?.getAttribute("srcdoc") || "").includes("data:image/png;base64,"));
  await waitImageLoaded(frame.getByAltText("XHTML Pic"), "xhtml pic");
  await close();
  console.log("PASS .xhtml preview loads local images");

  // 4. Fenced ```html code snippet resolves workspace images via /api/media.
  await pg.locator(".preview-code").tap();
  await frame.getByText("Snippet Preview").waitFor();
  await pg.waitForFunction(() => {
    const s = document.querySelector("#linkedFile iframe")?.getAttribute("srcdoc") || "";
    return s.includes("data:image/svg+xml;base64,") && s.includes("data:image/gif;base64,");
  });
  await waitImageLoaded(frame.getByAltText("Snippet SVG"), "snippet svg");
  await waitImageLoaded(frame.getByAltText("Snippet Root"), "snippet root");
  await close("Close preview");
  console.log("PASS fenced HTML code block preview resolves local workspace images");

  // 5. Uploaded HTML file (upload_only) MUST NOT load workspace images.
  await tap("uploaded.html");
  await frame.getByText("Uploaded").waitFor();
  await pause(400);
  assert.equal(await frame.getByAltText("Blocked Workspace").evaluate(el => el.naturalWidth), 0);
  await close();
  console.log("PASS uploaded HTML cannot load workspace images");

  assert.deepEqual(outside, []);
  assert.deepEqual(errors, []);
  console.log("PASS all HTML preview image checks (zero outside requests, zero page errors)");
}

test()
  .catch(e => {
    console.error(e);
    process.exitCode = 1;
  })
  .finally(async () => {
    await browser?.close();
    if (server?.exitCode === null) {
      server.kill();
      await once(server, "exit");
    }
    rmSync(dir, { recursive: true, force: true });
  });
