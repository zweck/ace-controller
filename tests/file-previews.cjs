// Comprehensive E2E verification of rich local file previews on a real ACE daemon + Chromium.
const { chromium } = require("playwright");
const { strict: assert } = require("node:assert");
const { spawn } = require("node:child_process");
const { randomUUID } = require("node:crypto");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, rmSync, writeFileSync } = require("node:fs");
const { setTimeout: pause } = require("node:timers/promises");
const { deflateRawSync, gzipSync } = require("node:zlib");

const dir = mkdtempSync("/tmp/ace-previews-");
const port = process.env.ACE_TEST_PORT || "17869";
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

// Minimal deterministic ZIP builder (stored or raw-deflated) for DOCX/XLSX/PPTX/ODF/EPUB/ZIP tests
function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c ^= buf[i];
    for (let k = 0; k < 8; k++) c = (c >>> 1) ^ (c & 1 ? 0xedb88320 : 0);
  }
  return (c ^ 0xffffffff) >>> 0;
}

function makeZip(entries, { compress = true } = {}) {
  const locals = [];
  const centrals = [];
  let offset = 0;
  for (const [name, raw] of entries) {
    const nameBuf = Buffer.from(name, "utf8");
    const data = Buffer.isBuffer(raw) ? raw : Buffer.from(raw, "utf8");
    const method = compress && data.length > 0 ? 8 : 0;
    const payload = method === 8 ? deflateRawSync(data) : data;
    const crc = crc32(data);
    const local = Buffer.alloc(30 + nameBuf.length);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(20, 4);
    local.writeUInt16LE(0x800, 6);
    local.writeUInt16LE(method, 8);
    local.writeUInt32LE(crc, 14);
    local.writeUInt32LE(payload.length, 18);
    local.writeUInt32LE(data.length, 22);
    local.writeUInt16LE(nameBuf.length, 26);
    nameBuf.copy(local, 30);
    locals.push(local, payload);

    const central = Buffer.alloc(46 + nameBuf.length);
    central.writeUInt32LE(0x02014b50, 0);
    central.writeUInt16LE(20, 4);
    central.writeUInt16LE(20, 6);
    central.writeUInt16LE(0x800, 8);
    central.writeUInt16LE(method, 10);
    central.writeUInt32LE(crc, 16);
    central.writeUInt32LE(payload.length, 20);
    central.writeUInt32LE(data.length, 24);
    central.writeUInt16LE(nameBuf.length, 28);
    central.writeUInt32LE(offset, 42);
    nameBuf.copy(central, 46);
    centrals.push(central);
    offset += local.length + payload.length;
  }
  const cdBuf = Buffer.concat(centrals);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(entries.length, 8);
  eocd.writeUInt16LE(entries.length, 10);
  eocd.writeUInt32LE(cdBuf.length, 12);
  eocd.writeUInt32LE(offset, 16);
  return Buffer.concat([...locals, cdBuf, eocd]);
}

function makeTar(entries) {
  const parts = [];
  for (const [name, raw] of entries) {
    const data = Buffer.isBuffer(raw) ? raw : Buffer.from(raw, "utf8");
    const hdr = Buffer.alloc(512);
    hdr.write(name, 0, Math.min(name.length, 100), "utf8");
    hdr.write("0000644\0", 100);
    hdr.write("0000000\0", 108);
    hdr.write("0000000\0", 116);
    hdr.write(data.length.toString(8).padStart(11, "0") + "\0", 124);
    hdr.write(Math.floor(Date.now() / 1000).toString(8).padStart(11, "0") + "\0", 136);
    hdr.fill(0x20, 148, 156);
    hdr[156] = "0".charCodeAt(0);
    hdr.write("ustar\0", 257);
    hdr.write("00", 263);
    let sum = 0;
    for (let i = 0; i < 512; i++) sum += hdr[i];
    hdr.write(sum.toString(8).padStart(6, "0") + "\0 ", 148);
    parts.push(hdr, data);
    const rem = data.length % 512;
    if (rem) parts.push(Buffer.alloc(512 - rem));
  }
  parts.push(Buffer.alloc(1024));
  return Buffer.concat(parts);
}

function makeTwoPagePdf() {
  const objs = [
    "1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n",
    "2 0 obj << /Type /Pages /Kids [3 0 R 6 0 R] /Count 2 >> endobj\n",
    "3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 320 160] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >> endobj\n",
    "4 0 obj << /Length 48 >> stream\nBT /F1 18 Tf 24 80 Td (ACE PDF Page One) Tj ET\nendstream endobj\n",
    "5 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n",
    "6 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 320 160] /Contents 7 0 R /Resources << /Font << /F1 5 0 R >> >> >> endobj\n",
    "7 0 obj << /Length 48 >> stream\nBT /F1 18 Tf 24 80 Td (ACE PDF Page Two) Tj ET\nendstream endobj\n",
  ];
  let pdf = "%PDF-1.4\n";
  const offsets = [0];
  for (const o of objs) {
    offsets.push(Buffer.byteLength(pdf));
    pdf += o;
  }
  const xrefPos = Buffer.byteLength(pdf);
  pdf += `xref\n0 ${objs.length + 1}\n0000000000 65535 f \n`;
  for (let i = 1; i < offsets.length; i++) {
    pdf += String(offsets[i]).padStart(10, "0") + " 00000 n \n";
  }
  pdf += `trailer << /Size ${objs.length + 1} /Root 1 0 R >>\nstartxref\n${xrefPos}\n%%EOF\n`;
  return Buffer.from(pdf, "ascii");
}

let server, browser;

async function test() {
  const fakeHome = dir + "/fake-home";
  const ws = fakeHome + "/Development/project";
  const aceHome = fakeHome + "/.ace";
  const activateDir = fakeHome + "/.local/share/ace-controller/activate-demo";
  const brainStepsDir = fakeHome + "/.gemini/antigravity-cli/brain/demo/.system_generated/steps/23";
  const brainScratchDir = fakeHome + "/.gemini/antigravity-cli/brain/demo/scratch/verify";
  const docsDir = fakeHome + "/Documents";
  const sshDir = fakeHome + "/.ssh";
  const tmpExtra = dir + "/tmp-extra";
  for (const d of [ws, aceHome, activateDir, brainStepsDir, brainScratchDir, docsDir, sshDir, tmpExtra]) {
    mkdirSync(d, { recursive: true });
  }

  // Out-of-workspace files that agents commonly link (host status, brain logs, Documents, /tmp)
  const computerMd = activateDir + "/computer.md";
  writeFileSync(computerMd, "# ACE Linux host update\n\n**Waiting for idle window.**\n");
  const brainOut = brainStepsDir + "/output.txt";
  writeFileSync(brainOut, "225 passed; 0 failed\n");
  const brainLog = brainScratchDir + "/storage.log";
  writeFileSync(brainLog, "2026-12-26 INFO PASS storage suite\n");
  const docsMd = docsDir + "/handoff.md";
  writeFileSync(docsMd, "# Handoff Notes\n\nReady for review.\n");
  const tmpCsv = tmpExtra + "/export.csv";
  writeFileSync(tmpCsv, "Metric,Value\nLatency,11\n");

  // Secrets & locks outside workspace that MUST stay blocked
  const keystorePath = fakeHome + "/.local/share/ace-controller/ace-debug.keystore";
  writeFileSync(keystorePath, "keystore-bytes");
  const lockPath = fakeHome + "/.local/share/ace-controller/scheduled-update.lock";
  writeFileSync(lockPath, "");
  const oauthPath = fakeHome + "/.gemini/oauth_creds.json";
  writeFileSync(oauthPath, '{"token":"secret"}');
  const aceIdentityPath = aceHome + "/internet-identity.json";
  writeFileSync(aceIdentityPath, '{"private":"secret"}');
  const sshKeyPath = sshDir + "/id_rsa.txt";
  writeFileSync(sshKeyPath, "private-key");

  // 1. Markdown
  writeFileSync(ws + "/notes.md", "# Release Notes\n\n- Fast previews\n- Safe `<script>alert(1)</script>`\n\n[External](https://example.invalid/leak)\n");
  // 2. CSV
  writeFileSync(ws + "/metrics.csv", "Name,Score,Latency\nAlpha,92,14\nBeta,78,32\nGamma,99,9\n");
  // 3. JSON & GeoJSON
  writeFileSync(ws + "/config.json", JSON.stringify({ app: "ACE", features: ["pdf", "docx", "stl"], count: 42 }, null, 2));
  writeFileSync(ws + "/map.geojson", JSON.stringify({
    type: "FeatureCollection",
    features: [
      { type: "Feature", geometry: { type: "Polygon", coordinates: [[[0, 0], [10, 0], [10, 10], [0, 10], [0, 0]]] } },
      { type: "Feature", geometry: { type: "Point", coordinates: [5, 5] } },
    ],
  }));
  // 4. JSONL
  writeFileSync(ws + "/events.jsonl", '{"step":1,"status":"ok"}\n{"step":2,"status":"done"}\n');
  // 5. XML & GPX
  writeFileSync(ws + "/route.gpx", `<?xml version="1.0"?><gpx><trk><trkseg><trkpt lat="47.37" lon="8.54"/><trkpt lat="47.38" lon="8.55"/></trkseg></trk><wpt lat="47.375" lon="8.545"/></gpx>`);
  // 6. Diff
  writeFileSync(ws + "/change.diff", "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,3 @@\n fn main() {\n-    println!(\"old\");\n+    println!(\"new\");\n }\n");
  // 7. Jupyter Notebook
  writeFileSync(ws + "/analysis.ipynb", JSON.stringify({
    nbformat: 4,
    metadata: { kernelspec: { language: "python" } },
    cells: [
      { cell_type: "markdown", source: ["## Experiment Summary\n", "All checks passed."] },
      {
        cell_type: "code",
        execution_count: 1,
        source: ["print('accuracy = 0.98')\n"],
        outputs: [{ output_type: "stream", name: "stdout", text: ["accuracy = 0.98\n"] }],
      },
    ],
  }));
  // 8. SVG (with an embedded script that MUST stay inert in <img>)
  writeFileSync(ws + "/logo.svg", '<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80"><script>window.__svgXss=1</script><rect width="120" height="80" fill="#2563eb"/><circle cx="60" cy="40" r="24" fill="#fff"/></svg>');
  // 9. PDF (2 pages)
  writeFileSync(ws + "/deck.pdf", makeTwoPagePdf());
  // 10. DOCX
  writeFileSync(ws + "/spec.docx", makeZip([
    ["word/document.xml", `<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Architecture Spec</w:t></w:r></w:p><w:p><w:r><w:t>Offline previews work on every client.</w:t></w:r></w:p></w:body></w:document>`],
  ]));
  // 11. XLSX
  writeFileSync(ws + "/budget.xlsx", makeZip([
    ["xl/sharedStrings.xml", `<?xml version="1.0"?><sst><si><t>Item</t></si><si><t>Cost</t></si><si><t>GPU</t></si></sst>`],
    ["xl/workbook.xml", `<?xml version="1.0"?><workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Q4" r:id="rId1"/></sheets></workbook>`],
    ["xl/_rels/workbook.xml.rels", `<?xml version="1.0"?><Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>`],
    ["xl/worksheets/sheet1.xml", `<?xml version="1.0"?><worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row><row r="2"><c r="A2" t="s"><v>2</v></c><c r="B2"><v>1999</v></c></row></sheetData></worksheet>`],
  ]));
  // 12. PPTX
  writeFileSync(ws + "/pitch.pptx", makeZip([
    ["ppt/presentation.xml", `<?xml version="1.0"?><p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId1"/><p:sldId id="257" r:id="rId2"/></p:sldIdLst></p:presentation>`],
    ["ppt/_rels/presentation.xml.rels", `<?xml version="1.0"?><Relationships><Relationship Id="rId1" Target="slides/slide1.xml"/><Relationship Id="rId2" Target="slides/slide2.xml"/></Relationships>`],
    ["ppt/slides/slide1.xml", `<?xml version="1.0"?><p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Intro Slide</a:t></a:r></a:p><a:p><a:r><a:t>Zero external deps</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>`],
    ["ppt/slides/slide2.xml", `<?xml version="1.0"?><p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Second Slide</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>`],
  ]));
  // 13. ODT
  writeFileSync(ws + "/memo.odt", makeZip([
    ["content.xml", `<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:h text:outline-level="1">Memo Title</text:h><text:p>OpenDocument body text.</text:p></office:text></office:body></office:document-content>`],
  ]));
  // 14. EPUB
  writeFileSync(ws + "/guide.epub", makeZip([
    ["META-INF/container.xml", `<?xml version="1.0"?><container><rootfiles><rootfile full-path="OEBPS/content.opf"/></rootfiles></container>`],
    ["OEBPS/content.opf", `<?xml version="1.0"?><package xmlns:dc="http://purl.org/dc/elements/1.1/"><metadata><dc:title>ACE Field Manual</dc:title><dc:creator>ACE</dc:creator></metadata><manifest><item id="c1" href="ch1.xhtml"/></manifest><spine><itemref idref="c1"/></spine></package>`],
    ["OEBPS/ch1.xhtml", `<html><body><h1>Chapter One</h1><p>Welcome to the field manual.</p><script>window.__epubXss=1</script></body></html>`],
  ]));
  // 15. RTF
  writeFileSync(ws + "/letter.rtf", "{\\rtf1\\ansi Hello \\b ACE\\b0\\par Second paragraph.}");
  // 16. Small ZIP & Large ZIP (for tail-read EOCD without full download)
  writeFileSync(ws + "/bundle.zip", makeZip([["README.txt", "Inside the zip bundle!"], ["src/app.js", "console.log(1);"]]));
  writeFileSync(ws + "/big-archive.zip", makeZip([
    ["payload.bin", Buffer.alloc(300 * 1024, 65)],
    ["manifest.json", '{"version":1}'],
  ], { compress: false }));
  // 17. TAR.GZ
  writeFileSync(ws + "/pkg.tar.gz", gzipSync(makeTar([["pkg/hello.txt", "Inside tar.gz!"]])));
  // 18. Rust code with line anchor + Extensionless Makefile
  writeFileSync(ws + "/main.rs", "fn a() {}\nfn b() {}\nfn target_line() {\n    let x = 42;\n}\n");
  writeFileSync(ws + "/Makefile", "all:\n\techo building\n");
  // 19. Log
  writeFileSync(ws + "/server.log", "2026-12-26 INFO starting\n2026-12-26 WARN slow query\n2026-12-26 ERROR connection refused\n");
  // 20. Subtitle, Calendar, vCard
  writeFileSync(ws + "/clip.srt", "1\n00:00:01,000 --> 00:00:03,000\nHello captions!\n");
  writeFileSync(ws + "/sync.ics", "BEGIN:VCALENDAR\nBEGIN:VEVENT\nSUMMARY:Design Review\nDTSTART:20261227T100000Z\nLOCATION:Studio\nEND:VEVENT\nEND:VCALENDAR\n");
  writeFileSync(ws + "/team.vcf", "BEGIN:VCARD\nFN:Ada Lovelace\nORG:Analytical Engine\nEMAIL:ada@example.invalid\nEND:VCARD\n");
  // 21. 3D STL, OBJ & Mermaid diagram
  writeFileSync(ws + "/tri.stl", "solid t\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid t\n");
  writeFileSync(ws + "/cube.obj", "v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nf 1 2 3 4\n");
  writeFileSync(ws + "/flow.mmd", "graph LR\n  A[Client] --> B[Daemon]\n  B --> C[Preview]\n");

  const reply = [
    "[MD](notes.md) · [CSV](metrics.csv) · [JSON](config.json) · [GeoJSON](map.geojson) · [JSONL](events.jsonl)",
    "[GPX](route.gpx) · [Diff](change.diff) · [Notebook](analysis.ipynb) · [PDF](deck.pdf)",
    "[DOCX](spec.docx) · [XLSX](budget.xlsx) · [PPTX](pitch.pptx) · [ODT](memo.odt) · [EPUB](guide.epub) · [RTF](letter.rtf)",
    "[ZIP](bundle.zip) · [BigZIP](big-archive.zip) · [TGZ](pkg.tar.gz)",
    "[Rust](main.rs#L3-L4) · [Make](Makefile) · [Log](server.log) · [SRT](clip.srt) · [ICS](sync.ics) · [VCF](team.vcf)",
    "[STL](tri.stl) · [OBJ](cube.obj) · [Mermaid](flow.mmd)",
    `[computer.md](file://${computerMd}) · [BrainOut](file://${brainOut}) · [BrainLog](file://${brainLog}) · [DocNote](file://${docsMd}) · [TmpCSV](file://${tmpCsv})`,
    `[Keystore](file://${keystorePath}) · [LockFile](file://${lockPath}) · [OAuth](file://${oauthPath}) · [Identity](file://${aceIdentityPath}) · [SSHKey](file://${sshKeyPath})`,
    "```svg\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"80\" height=\"40\"><rect width=\"80\" height=\"40\" fill=\"teal\"/></svg>\n```",
  ].join("\n\n");

  writeFileSync(dir + "/fixture", "#!/usr/bin/env node\nconsole.log(" + JSON.stringify(reply) + ")", { mode: 0o700 });
  writeFileSync(aceHome + "/providers.json", JSON.stringify({
    previews: { provider: "custom", label: "Previews", command: ["fixture"] },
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

  const target = { provider: "custom", launcher: "previews" };
  const chat = await (await request("chats", { ...target, completion_check: false })).json();
  assert((await request("chats/" + chat.id + "/messages", { ...target, request_id: randomUUID(), text: "Show files" })).ok);

  browser = await chromium.launch({ executablePath: process.env.CHROMIUM || "/usr/bin/chromium", args: ["--no-sandbox"] });
  const pg = await browser.newPage({ viewport: { width: 384, height: 822 }, hasTouch: true, serviceWorkers: "block" });
  pg.setDefaultTimeout(10000);
  const errors = [], outside = [];
  pg.on("pageerror", (e) => errors.push(e.message));
  await pg.context().route("https://example.invalid/**", (route) => {
    outside.push(route.request().url());
    return route.abort();
  });
  await pg.addInitScript((id) => {
    if (window === window.top) localStorage.setItem("ace.active", id);
  }, chat.id);
  await pg.goto(host);

  const dialog = pg.locator("#linkedFile");
  const tap = (name) => pg.getByRole("button", { name, exact: true }).tap();
  const close = async (label = "Close file") => {
    await tap(label);
    await dialog.waitFor({ state: "detached" });
  };
  const checkFits = async () => {
    assert(await dialog.evaluate((el) => el.scrollWidth <= el.clientWidth + 1), "dialog horizontal overflow");
  };

  await pg.getByRole("button", { name: "MD", exact: true }).waitFor();

  // Markdown
  await tap("MD");
  await dialog.locator(".fp-md h1", { hasText: "Release Notes" }).waitFor();
  assert.equal(await dialog.locator(".fp-md a, .fp-md script").count(), 0);
  await checkFits();
  await tap("Source");
  assert.match(await dialog.locator("pre").textContent(), /# Release Notes/);
  await close();

  // CSV (sortable & filterable)
  await tap("CSV");
  await dialog.locator(".fp-grid td", { hasText: "Gamma" }).waitFor();
  await dialog.locator(".fp-sort-btn", { hasText: "Score" }).tap();
  assert.equal(await dialog.locator(".fp-grid tbody tr").first().locator("td").first().textContent(), "Beta");
  await dialog.locator(".fp-search").fill("Alpha");
  assert.equal(await dialog.locator(".fp-grid tbody tr").count(), 1);
  await close();

  // JSON & GeoJSON
  await tap("JSON");
  await dialog.locator(".fp-json-tree").getByText('"ACE"').waitFor();
  await close();

  await tap("GeoJSON");
  await dialog.locator(".fp-map-svg polygon").waitFor();
  await dialog.locator(".fp-map-svg circle").waitFor();
  await tap("Tree");
  await dialog.locator(".fp-json-tree").getByText('"FeatureCollection"').waitFor();
  await close();

  // JSONL
  await tap("JSONL");
  await dialog.locator(".fp-grid td", { hasText: "done" }).waitFor();
  await close();

  // GPX (map + XML tree)
  await tap("GPX");
  await dialog.locator(".fp-map-svg polyline").waitFor();
  await tap("Tree");
  await dialog.locator(".fp-json-tree").getByText("<gpx").waitFor();
  await close();

  // Diff
  await tap("Diff");
  await dialog.locator(".fp-diff-add", { hasText: "+1" }).waitFor();
  await dialog.locator(".fp-diff-row.is-add").getByText('println!("new");').waitFor();
  await close();

  // Jupyter Notebook
  await tap("Notebook");
  await dialog.locator(".fp-nb-cell.is-markdown h2", { hasText: "Experiment Summary" }).waitFor();
  await dialog.locator(".fp-nb-stream", { hasText: "accuracy = 0.98" }).waitFor();
  await close();

  // PDF (2 pages + page navigation + text mode)
  await tap("PDF");
  await dialog.locator(".fp-pdf-img").waitFor();
  await dialog.locator(".fp-stat", { hasText: "/ 2" }).waitFor();
  await tap("Next →");
  assert.equal(await dialog.locator(".fp-page-input").inputValue(), "2");
  await tap("Text");
  await dialog.locator(".fp-pdf-text", { hasText: "ACE PDF Page Two" }).waitFor();
  await close();

  // DOCX
  await tap("DOCX");
  await dialog.locator(".fp-doc h1", { hasText: "Architecture Spec" }).waitFor();
  await dialog.locator(".fp-doc p", { hasText: "Offline previews work on every client." }).waitFor();
  await close();

  // XLSX
  await tap("XLSX");
  await dialog.locator(".fp-grid td", { hasText: "1999" }).waitFor();
  await close();

  // PPTX
  await tap("PPTX");
  await dialog.locator(".fp-slide-title", { hasText: "Intro Slide" }).waitFor();
  await tap("Next →");
  await dialog.locator(".fp-slide-title", { hasText: "Second Slide" }).waitFor();
  await close();

  // ODT, EPUB, RTF
  await tap("ODT");
  await dialog.locator(".fp-doc h1", { hasText: "Memo Title" }).waitFor();
  await close();

  await tap("EPUB");
  await dialog.locator(".fp-doc h1", { hasText: "Chapter One" }).waitFor();
  assert.equal(await pg.evaluate(() => window.__epubXss), undefined);
  await close();

  await tap("RTF");
  await dialog.locator(".fp-doc p", { hasText: "Hello ACE" }).waitFor();
  await close();

  // ZIP (full + click-to-inspect inner file) & Large ZIP (tail EOCD without downloading full archive)
  await tap("ZIP");
  await dialog.locator(".fp-arch-row", { hasText: "README.txt" }).tap();
  await dialog.locator(".fp-arch-pre", { hasText: "Inside the zip bundle!" }).waitFor();
  await close();

  await tap("BigZIP");
  await tap("Preview contents");
  await dialog.locator(".fp-arch-row", { hasText: "manifest.json" }).waitFor();
  await close();

  // TAR.GZ
  await tap("TGZ");
  await dialog.locator(".fp-arch-row", { hasText: "pkg/hello.txt" }).tap();
  await dialog.locator(".fp-arch-pre", { hasText: "Inside tar.gz!" }).waitFor();
  await close();

  // Rust code with #L3-L4 line highlighting & Extensionless Makefile
  await tap("Rust");
  await dialog.locator(".fp-line.is-highlighted").first().waitFor();
  assert.equal(await dialog.locator(".fp-line.is-highlighted").count(), 2);
  await checkFits();
  await close();

  await tap("Make");
  await dialog.locator(".fp-code-lines").getByText("echo building").waitFor();
  await close();

  // Log level filter
  await tap("Log");
  await dialog.locator(".fp-chip-btn", { hasText: "Errors" }).tap();
  assert.equal(await dialog.locator(".fp-line:visible").count(), 1);
  assert.match(await dialog.locator(".fp-line:visible").textContent(), /connection refused/);
  await close();

  // Subtitles, ICS, VCF
  await tap("SRT");
  await dialog.locator(".fp-cue-text", { hasText: "Hello captions!" }).waitFor();
  await close();

  await tap("ICS");
  await dialog.locator(".fp-card h3", { hasText: "Design Review" }).waitFor();
  await close();

  await tap("VCF");
  await dialog.locator(".fp-card h3", { hasText: "Ada Lovelace" }).waitFor();
  await close();

  // 3D STL, OBJ & Mermaid Diagram & Fenced SVG code preview
  await tap("STL");
  await dialog.locator(".fp-3d-canvas").waitFor();
  await dialog.locator(".fp-stat", { hasText: "1 tris" }).waitFor();
  await close();

  await tap("OBJ");
  await dialog.locator(".fp-3d-canvas").waitFor();
  await dialog.locator(".fp-stat", { hasText: "2 tris" }).waitFor();
  await close();

  await tap("Mermaid");
  await dialog.locator(".fp-diagram-svg rect").first().waitFor();
  await close();

  // Out-of-workspace safe local links: ACE host status, Antigravity brain logs, Documents, /tmp
  await tap("computer.md");
  await dialog.locator(".fp-md h1", { hasText: "ACE Linux host update" }).waitFor();
  await checkFits();
  await close();

  await tap("BrainOut");
  await dialog.locator(".fp-code-lines").getByText("225 passed").waitFor();
  await close();

  await tap("BrainLog");
  await dialog.locator(".fp-code-lines").getByText("PASS storage suite").waitFor();
  await close();

  await tap("DocNote");
  await dialog.locator(".fp-md h1", { hasText: "Handoff Notes" }).waitFor();
  await close();

  await tap("TmpCSV");
  await dialog.locator(".fp-grid td", { hasText: "Latency" }).waitFor();
  await close();

  // Out-of-workspace secrets & locks MUST remain blocked
  const msgId = (await (await request("chats/" + chat.id + "/messages")).json()).at(-1).id;
  for (const blocked of [
    `file://${keystorePath}`,
    `file://${lockPath}`,
    `file://${oauthPath}`,
    `file://${aceIdentityPath}`,
    `file://${sshKeyPath}`,
  ]) {
    const res = await request("chats/" + chat.id + "/linked-file", { message_id: msgId, href: blocked, inspect: true });
    assert(res.status === 403 || res.status === 415, `expected ${blocked} to be rejected, got ${res.status}`);
  }

  // Fenced SVG code block preview
  await pg.locator(".preview-code").tap();
  await dialog.locator(".fp-svg-img").waitFor();
  await pg.setViewportSize({ width: 1366, height: 820 });
  await checkFits();
  await close("Close preview");

  assert.deepEqual(outside, []);
  assert.deepEqual(errors, []);
  console.log("PASS 25+ local file preview types and out-of-workspace safe links verified (mobile + desktop, zero XSS, zero outside requests)");
}

test()
  .catch((e) => {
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
