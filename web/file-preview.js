// Modular, zero-dependency, XSS-safe local file preview renderers for ACE.
// All previews run completely offline (HTTP, HTTPS PWA, WebRTC P2P, Direct TLS).
import markdownIt from "./vendor/markdown-it.min.js";
import { decodeBase64Bytes, fileSize } from "./downloads.js";
import { htmlFrame } from "./html-preview.js";
import { icon } from "./icons.js";

const MiB = 1024 * 1024;
const AUTO_LIMIT = 256 * 1024;
const MAX_ZIP_ENTRY_BYTES = 8 * MiB;
const MAX_ZIP_TOTAL_BYTES = 24 * MiB;
const MAX_ARCHIVE_ENTRIES = 2500;
const MAX_TABLE_ROWS = 500;
const MAX_TEXT_HIGHLIGHT_CHARS = 350_000;

const previewMd = markdownIt({ html: false, breaks: true, linkify: false });
previewMd.validateLink = () => false;

const EXT_KIND = new Map([
  // HTML (delegated to existing html-preview.js)
  ...["html", "htm", "xhtml"].map((e) => [e, "html"]),
  // Markdown
  ...["md", "markdown", "mdown", "mdx"].map((e) => [e, "markdown"]),
  // Vector graphics
  ["svg", "svg"],
  // PDF
  ["pdf", "pdf"],
  // Tabular data
  ...["csv", "tsv", "psv"].map((e) => [e, "csv"]),
  // JSON / GeoJSON / JSONL
  ...["json", "jsonc", "geojson"].map((e) => [e, "json"]),
  ...["jsonl", "ndjson"].map((e) => [e, "jsonl"]),
  // XML / Feeds / Routes
  ...["xml", "xsl", "xsd", "rss", "atom", "plist", "kml", "gpx", "mml", "mathml"].map((e) => [e, "xml"]),
  // Diffs
  ...["diff", "patch"].map((e) => [e, "diff"]),
  // Notebooks
  ["ipynb", "ipynb"],
  // Office & E-books
  ["docx", "docx"],
  ["xlsx", "xlsx"],
  ["pptx", "pptx"],
  ["odt", "odt"],
  ["ods", "ods"],
  ["odp", "odp"],
  ["epub", "epub"],
  ["rtf", "rtf"],
  // Archives & Packages
  ...["zip", "jar", "war", "whl", "xpi", "crx", "apk", "aab", "ipa"].map((e) => [e, "zip"]),
  ...["tar", "tgz", "gz", "gzip"].map((e) => [e, "tar"]),
  // Logs
  ...["log", "out", "err"].map((e) => [e, "log"]),
  // Subtitles / Captions
  ...["srt", "vtt", "lrc"].map((e) => [e, "subtitle"]),
  // Calendar & Contacts
  ["ics", "calendar"],
  ["vcf", "vcard"],
  // Fonts
  ...["ttf", "otf", "woff", "woff2"].map((e) => [e, "font"]),
  // 3D models
  ...["stl", "obj", "ply"].map((e) => [e, "model3d"]),
  // Diagrams
  ...["mmd", "mermaid", "dot", "gv"].map((e) => [e, "diagram"]),
  // Media (when opened directly in file dialog)
  ...["png", "jpg", "jpeg", "webp", "gif", "avif", "bmp", "ico"].map((e) => [e, "image"]),
  ...["mp4", "m4v", "webm", "mov", "ogv"].map((e) => [e, "video"]),
  ...["mp3", "wav", "ogg", "opus", "m4a", "m4b", "flac", "aac", "weba"].map((e) => [e, "audio"]),
]);

const CODE_EXTS = new Set([
  "txt", "text", "rst", "adoc", "org", "tex", "bib",
  "yaml", "yml", "toml", "ini", "cfg", "conf",
  "css", "scss", "sass", "less",
  "rs", "py", "pyi", "js", "mjs", "cjs", "ts", "mts", "cts", "tsx", "jsx",
  "java", "kt", "kts", "scala", "groovy", "gradle", "swift", "m", "mm",
  "c", "h", "cc", "cpp", "cxx", "hpp", "hh", "cs", "fs", "go", "rb", "php",
  "pl", "pm", "lua", "r", "jl", "zig", "nim", "dart", "ex", "exs", "erl",
  "hs", "ml", "mli", "clj", "cljs", "lisp", "scm", "elm", "v", "sv", "vhd",
  "asm", "s", "wat", "vue", "svelte", "astro", "sql", "graphql", "gql",
  "proto", "thrift", "avsc", "sh", "bash", "zsh", "fish", "ps1", "bat", "cmd",
  "awk", "sed", "nix", "tf", "hcl", "cmake", "mk", "dockerfile", "makefile",
  "sha256", "sha512", "md5", "sum", "lock",
]);

const NAMED_CODE_FILES = new Set([
  "readme", "license", "copying", "changelog", "changes", "history", "authors",
  "contributors", "notice", "version", "makefile", "gnumakefile", "dockerfile",
  "containerfile", "justfile", "procfile", "vagrantfile", "gemfile", "rakefile",
  "brewfile", "podfile", "cartfile", "fastfile", "appfile", "codeowners", "owners",
]);

const MEDIA_MIMES = {
  png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", webp: "image/webp",
  gif: "image/gif", avif: "image/avif", bmp: "image/bmp", ico: "image/x-icon",
  svg: "image/svg+xml",
  mp4: "video/mp4", m4v: "video/mp4", webm: "video/webm", mov: "video/quicktime", ogv: "video/ogg",
  mp3: "audio/mpeg", wav: "audio/wav", ogg: "audio/ogg", opus: "audio/ogg",
  m4a: "audio/mp4", m4b: "audio/mp4", flac: "audio/flac", aac: "audio/aac", weba: "audio/webm",
};

const LANG_LABELS = {
  rs: "Rust", py: "Python", pyi: "Python", js: "JavaScript", mjs: "JavaScript", cjs: "JavaScript",
  ts: "TypeScript", mts: "TypeScript", cts: "TypeScript", tsx: "TSX", jsx: "JSX",
  java: "Java", kt: "Kotlin", kts: "Kotlin", scala: "Scala", swift: "Swift",
  c: "C", h: "C/C++", cc: "C++", cpp: "C++", cxx: "C++", hpp: "C++", cs: "C#", go: "Go",
  rb: "Ruby", php: "PHP", lua: "Lua", zig: "Zig", dart: "Dart", ex: "Elixir", hs: "Haskell",
  sh: "Shell", bash: "Bash", zsh: "Zsh", fish: "Fish", ps1: "PowerShell",
  sql: "SQL", graphql: "GraphQL", proto: "Protobuf", css: "CSS", scss: "SCSS",
  yaml: "YAML", yml: "YAML", toml: "TOML", ini: "INI", cfg: "Config", conf: "Config",
  tf: "Terraform", hcl: "HCL", nix: "Nix", cmake: "CMake", dockerfile: "Dockerfile",
  makefile: "Makefile", tex: "LaTeX", rst: "reStructuredText", txt: "Text", lock: "Lockfile",
};

const TEXT_KINDS = new Set([
  "markdown", "svg", "csv", "json", "jsonl", "xml", "diff", "ipynb", "rtf",
  "log", "subtitle", "calendar", "vcard", "diagram", "code",
]);

function el(tag, className = "", textContent = "") {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (textContent) node.textContent = textContent;
  return node;
}

export function fileExtension(name) {
  const base = String(name || "").split("/").pop() || "";
  const lower = base.toLowerCase();
  if (lower.endsWith(".tar.gz")) return "tgz";
  const idx = lower.lastIndexOf(".");
  return idx > 0 ? lower.slice(idx + 1) : "";
}

export function parseLineFragment(href) {
  const hash = String(href || "").split("#")[1] || "";
  const m = hash.match(/^L(\d+)(?:C\d+)?(?:-L?(\d+)(?:C\d+)?)?$/i);
  if (!m) return null;
  const start = Math.max(1, Number(m[1]));
  const end = m[2] ? Math.max(start, Number(m[2])) : start;
  return { start, end };
}

export function describePreview(name, size) {
  const ext = fileExtension(name);
  const base = (String(name || "").split("/").pop() || "").toLowerCase();
  let kind = EXT_KIND.get(ext) || null;
  if (!kind && (CODE_EXTS.has(ext) || (!ext && NAMED_CODE_FILES.has(base)))) kind = "code";
  if (!kind || !size) return { kind: null, auto: false, maxBytes: 0, mode: "none" };
  if (kind === "html") {
    return { kind, auto: size <= AUTO_LIMIT, maxBytes: 8 * MiB, mode: "html", label: "Preview" };
  }
  if (kind === "pdf") {
    return { kind, auto: size <= 64 * MiB, maxBytes: 64 * MiB, mode: "pdf", label: "Preview PDF" };
  }
  if (kind === "zip") {
    return {
      kind,
      auto: size <= AUTO_LIMIT,
      maxBytes: 2048 * MiB,
      mode: size <= AUTO_LIMIT ? "full" : "zip-tail",
      label: "Preview contents",
    };
  }
  const maxByKind = {
    docx: 12 * MiB, xlsx: 12 * MiB, pptx: 12 * MiB,
    odt: 12 * MiB, ods: 12 * MiB, odp: 12 * MiB,
    epub: 16 * MiB, ipynb: 8 * MiB, tar: 12 * MiB,
    font: 8 * MiB, model3d: 12 * MiB,
    image: 16 * MiB, video: 16 * MiB, audio: 16 * MiB,
  };
  const maxBytes = maxByKind[kind] || 4 * MiB;
  if (size <= AUTO_LIMIT) {
    return { kind, auto: true, maxBytes, mode: "full", label: "Preview" };
  }
  if (size <= maxBytes) {
    return {
      kind,
      auto: false,
      maxBytes,
      mode: "full",
      label: kind === "tar" ? "Preview contents" : "Preview",
    };
  }
  if (TEXT_KINDS.has(kind)) {
    return { kind, auto: false, maxBytes: AUTO_LIMIT, mode: "head", label: "Preview first 256 KiB" };
  }
  return { kind, auto: false, maxBytes, mode: "too-large", label: "" };
}

function decodeUtf8(bytes) {
  return new TextDecoder("utf-8", { fatal: false }).decode(bytes);
}

function makeBlobUrl(bytes, mime, signal) {
  const url = URL.createObjectURL(new Blob([bytes], { type: mime }));
  signal?.addEventListener("abort", () => URL.revokeObjectURL(url), { once: true });
  return url;
}

function parseXml(input) {
  const text = typeof input === "string" ? input : decodeUtf8(input);
  const doc = new DOMParser().parseFromString(text, "application/xml");
  if (doc.querySelector("parsererror")) return null;
  return doc;
}

function byLocal(root, name) {
  const out = [];
  const all = root.getElementsByTagName("*");
  for (let i = 0; i < all.length; i++) {
    if (all[i].localName === name) out.push(all[i]);
  }
  return out;
}

function directLocal(parent, name) {
  const out = [];
  for (const child of parent.children) {
    if (child.localName === name) out.push(child);
  }
  return out;
}

function attrLocal(node, name) {
  for (const attr of node.attributes) {
    if (attr.localName === name) return attr.value;
  }
  return "";
}

function safeCopyButton(value, label, selectable) {
  const btn = el("button", "copy");
  btn.type = "button";
  const render = (copied, text) => {
    btn.classList.toggle("copied", copied);
    btn.innerHTML = icon(copied ? "check" : "copy") + "<span>" + text + "</span>";
  };
  render(false, label);
  let timer;
  btn.onclick = async () => {
    clearTimeout(timer);
    try {
      if (navigator.clipboard?.writeText) await navigator.clipboard.writeText(value);
      else {
        const ta = document.createElement("textarea");
        ta.value = value;
        ta.style = "position:fixed;top:0;opacity:0";
        (btn.closest("dialog") || document.body).append(ta);
        try {
          ta.select();
          if (!document.execCommand("copy")) throw Error();
        } finally {
          ta.remove();
        }
      }
      render(true, "Copied");
      window.AceNative?.haptic?.("tap");
    } catch {
      if (selectable) window.getSelection()?.selectAllChildren(selectable);
      render(false, "Select to copy");
    }
    timer = setTimeout(() => render(false, label), 1600);
  };
  return btn;
}

// Render Markdown safely without any active links, images, or raw HTML.
function renderSafeMarkdown(source, imageResolver = null) {
  const wrap = el("div", "fp-md");
  const tpl = document.createElement("template");
  tpl.innerHTML = previewMd.render(source || "");
  const frag = tpl.content;
  frag.querySelectorAll("script, iframe, object, embed, style, form, link, meta, base").forEach((n) => n.remove());
  frag.querySelectorAll("a").forEach((a) => {
    const span = el("span", "fp-md-link", a.textContent || "");
    const href = a.getAttribute("href");
    if (href) span.title = href;
    a.replaceWith(span);
  });
  frag.querySelectorAll("img").forEach((img) => {
    const src = img.getAttribute("src") || "";
    const alt = img.getAttribute("alt") || src || "Image";
    const resolved = imageResolver ? imageResolver(src) : null;
    if (resolved) {
      const safeImg = document.createElement("img");
      safeImg.src = resolved;
      safeImg.alt = alt;
      safeImg.className = "fp-inline-img";
      img.replaceWith(safeImg);
    } else {
      img.replaceWith(el("span", "fp-md-img-badge", "[Image: " + alt + "]"));
    }
  });
  // Wrap wide tables so they scroll horizontally without breaking mobile layout.
  frag.querySelectorAll("table").forEach((table) => {
    const box = el("div", "fp-table-scroll");
    table.replaceWith(box);
    box.append(table);
  });
  wrap.append(frag);
  return wrap;
}

// ── Syntax Highlighter (lightweight, token-based, XSS-safe DOM nodes) ──────
const KEYWORDS_COMMON = new Set([
  "async", "await", "break", "case", "catch", "class", "const", "continue", "crate",
  "default", "def", "defer", "del", "do", "elif", "else", "enum", "export", "extends",
  "extern", "false", "finally", "fn", "for", "from", "func", "function", "go", "if",
  "impl", "import", "in", "interface", "is", "lambda", "let", "loop", "match", "mod",
  "move", "mut", "new", "nil", "none", "null", "package", "pass", "private", "protected",
  "pub", "public", "raise", "ref", "return", "self", "Self", "select", "static", "struct",
  "super", "switch", "then", "this", "throw", "trait", "true", "try", "type", "typeof",
  "undefined", "unsafe", "use", "var", "void", "where", "while", "with", "yield",
  "SELECT", "FROM", "WHERE", "JOIN", "LEFT", "RIGHT", "INNER", "OUTER", "GROUP", "BY",
  "ORDER", "LIMIT", "INSERT", "INTO", "VALUES", "UPDATE", "SET", "DELETE", "CREATE",
  "TABLE", "INDEX", "ALTER", "DROP", "AS", "ON", "AND", "OR", "NOT", "NULL", "PRIMARY", "KEY",
]);

function highlightLine(line, ext, target) {
  if (!line) {
    target.textContent = "\n";
    return;
  }
  const hashComment = new Set(["py", "pyi", "sh", "bash", "zsh", "fish", "yaml", "yml", "toml", "ini", "cfg", "conf", "rb", "pl", "r", "nix", "tf", "hcl", "cmake", "mk", "dockerfile", "makefile"]).has(ext);
  const dashComment = ext === "sql" || ext === "lua" || ext === "hs";
  const tokenRe = /("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`|\/\/.*$|\/\*[\s\S]*?\*\/|#.*$|--.*$|\b0[xXbBoO][\da-fA-F_]+\b|\b\d+(?:\.\d+)?(?:[eE][+-]?\d+)?\b|\b[A-Za-z_][A-Za-z0-9_]*\b)/g;
  let last = 0;
  let m;
  while ((m = tokenRe.exec(line)) !== null) {
    const tok = m[0];
    const start = m.index;
    if (tok.startsWith("#") && !hashComment) continue;
    if (tok.startsWith("--") && !dashComment) continue;
    if (start > last) target.append(document.createTextNode(line.slice(last, start)));
    let cls = "";
    if (tok.startsWith("//") || tok.startsWith("/*") || (tok.startsWith("#") && hashComment) || (tok.startsWith("--") && dashComment)) {
      cls = "tok-com";
    } else if (tok.startsWith('"') || tok.startsWith("'") || tok.startsWith("`")) {
      cls = "tok-str";
    } else if (/^\d/.test(tok)) {
      cls = "tok-num";
    } else if (KEYWORDS_COMMON.has(tok) || (ext === "sql" && KEYWORDS_COMMON.has(tok.toUpperCase()))) {
      cls = "tok-kw";
    } else if (/^[A-Z][A-Za-z0-9_]*$/.test(tok)) {
      cls = "tok-type";
    }
    if (cls) target.append(el("span", cls, tok));
    else target.append(document.createTextNode(tok));
    last = start + tok.length;
  }
  if (last < line.length) target.append(document.createTextNode(line.slice(last)));
}

function buildCodeView(source, ext, lineRange, { isLog = false } = {}) {
  const container = el("div", "fp-code-wrap");
  const bar = el("div", "fp-toolbar");
  const search = document.createElement("input");
  search.type = "search";
  search.className = "fp-search";
  search.placeholder = isLog ? "Filter log lines…" : "Find in file…";
  search.setAttribute("aria-label", search.placeholder);
  const matchInfo = el("span", "fp-stat");
  const wrapBtn = el("button", "fp-chip-btn", "Wrap");
  wrapBtn.type = "button";
  wrapBtn.setAttribute("aria-pressed", "false");
  bar.append(search, matchInfo);

  let levelFilter = "all";
  const levelBtns = [];
  if (isLog) {
    for (const [key, label] of [["all", "All"], ["error", "Errors"], ["warn", "Warnings"]]) {
      const b = el("button", "fp-chip-btn", label);
      b.type = "button";
      b.setAttribute("aria-pressed", String(key === "all"));
      b.onclick = () => {
        levelFilter = key;
        levelBtns.forEach((x) => x.btn.setAttribute("aria-pressed", String(x.key === key)));
        applyFilter();
      };
      levelBtns.push({ key, btn: b });
      bar.append(b);
    }
  }
  bar.append(wrapBtn);

  const scroller = el("div", "fp-code-scroll");
  const table = el("div", "fp-code-lines");
  scroller.append(table);
  container.append(bar, scroller);

  const lines = source.replace(/\r\n/g, "\n").split("\n");
  const doHighlight = !isLog && source.length <= MAX_TEXT_HIGHLIGHT_CHARS;
  const rows = [];
  const cap = 4000;
  const renderCount = Math.min(lines.length, cap);
  const frag = document.createDocumentFragment();
  for (let i = 0; i < renderCount; i++) {
    const lineNo = i + 1;
    const text = lines[i];
    const row = el("div", "fp-line");
    if (lineRange && lineNo >= lineRange.start && lineNo <= lineRange.end) {
      row.classList.add("is-highlighted");
    }
    let level = "info";
    if (isLog) {
      if (/\b(?:ERROR|FATAL|PANIC|CRITICAL|EXCEPTION|FAIL(?:ED)?)\b/i.test(text)) {
        level = "error";
        row.classList.add("is-log-error");
      } else if (/\b(?:WARN(?:ING)?|CAUTION)\b/i.test(text)) {
        level = "warn";
        row.classList.add("is-log-warn");
      } else if (/\b(?:DEBUG|TRACE)\b/i.test(text)) {
        level = "debug";
        row.classList.add("is-log-debug");
      }
    }
    const gutter = el("span", "fp-ln", String(lineNo));
    const code = el("span", "fp-lc");
    if (doHighlight) highlightLine(text, ext, code);
    else code.textContent = text || " ";
    row.append(gutter, code);
    frag.append(row);
    rows.push({ row, lower: text.toLowerCase(), level, lineNo });
  }
  if (lines.length > cap) {
    frag.append(el("div", "fp-note", `Showing first ${cap.toLocaleString()} of ${lines.length.toLocaleString()} lines. Switch to Source or save the file for all lines.`));
  }
  table.append(frag);

  const applyFilter = () => {
    const q = search.value.trim().toLowerCase();
    let shown = 0;
    for (const r of rows) {
      const levelOk = !isLog || levelFilter === "all" ||
        (levelFilter === "error" && r.level === "error") ||
        (levelFilter === "warn" && (r.level === "warn" || r.level === "error"));
      const textOk = !q || r.lower.includes(q);
      const visible = isLog ? (levelOk && textOk) : true;
      r.row.hidden = !visible;
      r.row.classList.toggle("is-match", !!q && textOk && visible);
      if (visible && (!q || textOk)) shown++;
    }
    if (q || (isLog && levelFilter !== "all")) {
      matchInfo.textContent = `${shown.toLocaleString()} match${shown === 1 ? "" : "es"}`;
      const firstMatch = rows.find((r) => !r.row.hidden && (!q || r.lower.includes(q)));
      if (firstMatch && !isLog) firstMatch.row.scrollIntoView({ block: "center" });
    } else {
      matchInfo.textContent = `${lines.length.toLocaleString()} line${lines.length === 1 ? "" : "s"}`;
    }
  };
  search.oninput = applyFilter;
  wrapBtn.onclick = () => {
    const wrapped = container.classList.toggle("is-wrapped");
    wrapBtn.setAttribute("aria-pressed", String(wrapped));
  };
  applyFilter();

  if (lineRange) {
    requestAnimationFrame(() => {
      const target = rows.find((r) => r.lineNo === lineRange.start);
      target?.row.scrollIntoView({ block: "center" });
    });
  }
  return { node: container, stats: `${lines.length.toLocaleString()} lines` };
}

// ── CSV / TSV / PSV Table Viewer ───────────────────────────────────────────
function detectDelimiter(text, ext) {
  if (ext === "tsv") return "\t";
  if (ext === "psv") return "|";
  const sample = text.split(/\r?\n/).slice(0, 8).filter(Boolean);
  const candidates = [",", "\t", ";", "|"];
  let best = ",", bestScore = -1;
  for (const d of candidates) {
    const counts = sample.map((line) => line.split(d).length - 1);
    const min = Math.min(...counts);
    const avg = counts.reduce((a, b) => a + b, 0) / (counts.length || 1);
    const score = min > 0 ? avg * 2 : avg;
    if (score > bestScore && avg > 0) {
      bestScore = score;
      best = d;
    }
  }
  return best;
}

function parseDelimited(text, delimiter) {
  const rows = [];
  let row = [], field = "", inQuotes = false;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (inQuotes) {
      if (ch === '"') {
        if (text[i + 1] === '"') {
          field += '"';
          i++;
        } else {
          inQuotes = false;
        }
      } else {
        field += ch;
      }
    } else if (ch === '"') {
      inQuotes = true;
    } else if (ch === delimiter) {
      row.push(field);
      field = "";
    } else if (ch === "\r" || ch === "\n") {
      if (ch === "\r" && text[i + 1] === "\n") i++;
      row.push(field);
      rows.push(row);
      row = [];
      field = "";
    } else {
      field += ch;
    }
  }
  if (field !== "" || row.length) {
    row.push(field);
    rows.push(row);
  }
  while (rows.length && rows[rows.length - 1].every((c) => c === "")) rows.pop();
  return rows;
}

function buildGridView(headers, dataRows, { searchable = true, sortable = true } = {}) {
  const wrap = el("div", "fp-grid-wrap");
  const bar = el("div", "fp-toolbar");
  const search = document.createElement("input");
  search.type = "search";
  search.className = "fp-search";
  search.placeholder = "Filter rows…";
  search.setAttribute("aria-label", "Filter table rows");
  const stat = el("span", "fp-stat");
  if (searchable) bar.append(search);
  bar.append(stat);
  wrap.append(bar);

  const scroller = el("div", "fp-table-scroll fp-grid-scroll");
  const table = el("table", "fp-grid");
  const thead = document.createElement("thead");
  const headRow = document.createElement("tr");
  const tbody = document.createElement("tbody");
  table.append(thead, tbody);
  scroller.append(table);
  wrap.append(scroller);

  const colCount = Math.max(headers.length, ...dataRows.slice(0, 50).map((r) => r.length), 1);
  const cols = Array.from({ length: colCount }, (_, i) => headers[i] || `Col ${i + 1}`);
  const numericCol = cols.map((_, c) => {
    let seen = 0, num = 0;
    for (let i = 0; i < Math.min(dataRows.length, 40); i++) {
      const v = String(dataRows[i][c] ?? "").trim();
      if (!v) continue;
      seen++;
      if (/^[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?%?$/.test(v.replace(/,/g, ""))) num++;
    }
    return seen > 0 && num / seen >= 0.75;
  });

  let sortCol = -1, sortDir = 1, limit = MAX_TABLE_ROWS;
  const headerBtns = [];
  cols.forEach((col, i) => {
    const th = document.createElement("th");
    if (numericCol[i]) th.classList.add("is-num");
    if (sortable) {
      const b = el("button", "fp-sort-btn", col);
      b.type = "button";
      b.onclick = () => {
        if (sortCol === i) sortDir *= -1;
        else { sortCol = i; sortDir = 1; }
        render();
      };
      th.append(b);
      headerBtns.push(b);
    } else {
      th.textContent = col;
    }
    headRow.append(th);
  });
  thead.append(headRow);

  const moreBtn = el("button", "btn fp-more-btn", "Show more rows");
  moreBtn.type = "button";
  moreBtn.hidden = true;
  moreBtn.onclick = () => {
    limit += MAX_TABLE_ROWS;
    render();
  };
  wrap.append(moreBtn);

  function render() {
    const q = search.value.trim().toLowerCase();
    let list = q
      ? dataRows.filter((r) => r.some((cell) => String(cell ?? "").toLowerCase().includes(q)))
      : dataRows.slice();
    if (sortCol >= 0) {
      const c = sortCol, isNum = numericCol[c], dir = sortDir;
      list.sort((a, b) => {
        const av = String(a[c] ?? "").trim(), bv = String(b[c] ?? "").trim();
        if (isNum) {
          const an = Number(av.replace(/[,%]/g, "")), bn = Number(bv.replace(/[,%]/g, ""));
          if (!Number.isNaN(an) && !Number.isNaN(bn)) return (an - bn) * dir;
        }
        return av.localeCompare(bv, undefined, { numeric: true, sensitivity: "base" }) * dir;
      });
    }
    headerBtns.forEach((b, i) => {
      b.dataset.sort = i === sortCol ? (sortDir > 0 ? "asc" : "desc") : "";
    });
    const slice = list.slice(0, limit);
    const frag = document.createDocumentFragment();
    for (const r of slice) {
      const tr = document.createElement("tr");
      for (let i = 0; i < colCount; i++) {
        const td = document.createElement("td", "");
        if (numericCol[i]) td.className = "is-num";
        td.textContent = r[i] == null ? "" : String(r[i]);
        tr.append(td);
      }
      frag.append(tr);
    }
    tbody.replaceChildren(frag);
    stat.textContent = q
      ? `${list.length.toLocaleString()} of ${dataRows.length.toLocaleString()} rows · ${colCount} cols`
      : `${dataRows.length.toLocaleString()} rows · ${colCount} cols`;
    moreBtn.hidden = list.length <= limit;
    if (!moreBtn.hidden) {
      moreBtn.textContent = `Show more (${slice.length.toLocaleString()} of ${list.length.toLocaleString()})`;
    }
  }
  search.oninput = () => { limit = MAX_TABLE_ROWS; render(); };
  render();
  return wrap;
}

function buildCsvView(source, ext) {
  const delimiter = detectDelimiter(source, ext);
  const rows = parseDelimited(source, delimiter);
  if (!rows.length) return { node: el("p", "fp-note", "Empty table."), stats: "0 rows" };
  const headers = rows[0];
  const body = rows.slice(1);
  return {
    node: buildGridView(headers, body),
    stats: `${body.length.toLocaleString()} rows · ${headers.length} cols`,
  };
}

// ── JSON / JSONC / GeoJSON Viewer ──────────────────────────────────────────
function stripJsonc(text) {
  let out = "", inStr = false, quote = "", esc = false;
  for (let i = 0; i < text.length; i++) {
    const c = text[i], n = text[i + 1];
    if (inStr) {
      out += c;
      if (esc) esc = false;
      else if (c === "\\") esc = true;
      else if (c === quote) inStr = false;
    } else if (c === '"') {
      inStr = true; quote = c; out += c;
    } else if (c === "/" && n === "/") {
      while (i < text.length && text[i] !== "\n") i++;
      if (i < text.length) out += "\n";
    } else if (c === "/" && n === "*") {
      i += 2;
      while (i < text.length && !(text[i] === "*" && text[i + 1] === "/")) i++;
      i++;
    } else {
      out += c;
    }
  }
  return out.replace(/,\s*([}\]])/g, "$1");
}

function renderJsonNode(key, value, depth, budget) {
  if (budget.count++ > 3500) {
    return el("div", "fp-note", "Tree truncated for performance. Switch to Source for full JSON.");
  }
  const isArr = Array.isArray(value);
  const isObj = value !== null && typeof value === "object";
  if (!isObj) {
    const row = el("div", "fp-json-leaf");
    if (key !== null) {
      row.append(el("span", "fp-jk", JSON.stringify(key)), el("span", "fp-jp", ": "));
    }
    const valSpan = el("span", "fp-jv");
    if (typeof value === "string") {
      valSpan.classList.add("is-str");
      valSpan.textContent = JSON.stringify(value.length > 400 ? value.slice(0, 400) + "…" : value);
    } else if (typeof value === "number") {
      valSpan.classList.add("is-num");
      valSpan.textContent = String(value);
    } else if (typeof value === "boolean") {
      valSpan.classList.add("is-bool");
      valSpan.textContent = String(value);
    } else {
      valSpan.classList.add("is-null");
      valSpan.textContent = "null";
    }
    row.append(valSpan);
    return row;
  }
  const entries = isArr ? value.map((v, i) => [i, v]) : Object.entries(value);
  const details = document.createElement("details");
  details.className = "fp-json-branch";
  details.open = depth < 2 && entries.length <= 40;
  const summary = document.createElement("summary");
  if (key !== null) {
    summary.append(el("span", "fp-jk", typeof key === "number" ? `[${key}]` : JSON.stringify(key)), el("span", "fp-jp", ": "));
  }
  summary.append(el("span", "fp-jb", isArr ? `[${entries.length} item${entries.length === 1 ? "" : "s"}]` : `{${entries.length} key${entries.length === 1 ? "" : "s"}}`));
  details.append(summary);
  const children = el("div", "fp-json-children");
  let loaded = false;
  const populate = () => {
    if (loaded) return;
    loaded = true;
    const cap = Math.min(entries.length, 250);
    for (let i = 0; i < cap; i++) {
      children.append(renderJsonNode(entries[i][0], entries[i][1], depth + 1, budget));
    }
    if (entries.length > cap) {
      children.append(el("div", "fp-note", `… and ${(entries.length - cap).toLocaleString()} more entries`));
    }
  };
  if (details.open) populate();
  details.addEventListener("toggle", () => { if (details.open) populate(); });
  details.append(children);
  return details;
}

function collectGeoCoordinates(obj, paths, points) {
  if (!obj || typeof obj !== "object") return;
  if (obj.type === "FeatureCollection" && Array.isArray(obj.features)) {
    obj.features.forEach((f) => collectGeoCoordinates(f, paths, points));
  } else if (obj.type === "Feature") {
    collectGeoCoordinates(obj.geometry, paths, points);
  } else if (obj.type === "GeometryCollection" && Array.isArray(obj.geometries)) {
    obj.geometries.forEach((g) => collectGeoCoordinates(g, paths, points));
  } else if (obj.type === "Point" && Array.isArray(obj.coordinates)) {
    points.push(obj.coordinates);
  } else if (obj.type === "MultiPoint" && Array.isArray(obj.coordinates)) {
    obj.coordinates.forEach((c) => points.push(c));
  } else if (obj.type === "LineString" && Array.isArray(obj.coordinates)) {
    paths.push({ coords: obj.coordinates, closed: false });
  } else if (obj.type === "MultiLineString" && Array.isArray(obj.coordinates)) {
    obj.coordinates.forEach((line) => paths.push({ coords: line, closed: false }));
  } else if (obj.type === "Polygon" && Array.isArray(obj.coordinates)) {
    obj.coordinates.forEach((ring) => paths.push({ coords: ring, closed: true }));
  } else if (obj.type === "MultiPolygon" && Array.isArray(obj.coordinates)) {
    obj.coordinates.forEach((poly) => poly.forEach((ring) => paths.push({ coords: ring, closed: true })));
  }
}

function renderVectorMapSvg(paths, points, label) {
  const all = [...points, ...paths.flatMap((p) => p.coords)].filter((c) => Array.isArray(c) && Number.isFinite(c[0]) && Number.isFinite(c[1]));
  if (!all.length) return null;
  let minX = Infinity, maxX = -Infinity, minY = Infinity, maxY = -Infinity;
  for (const [x, y] of all) {
    if (x < minX) minX = x;
    if (x > maxX) maxX = x;
    if (y < minY) minY = y;
    if (y > maxY) maxY = y;
  }
  const W = 760, H = 440, pad = 28;
  const spanX = Math.max(maxX - minX, 1e-6);
  const spanY = Math.max(maxY - minY, 1e-6);
  const scale = Math.min((W - pad * 2) / spanX, (H - pad * 2) / spanY);
  const ox = pad + ((W - pad * 2) - spanX * scale) / 2;
  const oy = pad + ((H - pad * 2) - spanY * scale) / 2;
  const proj = ([x, y]) => [ox + (x - minX) * scale, H - (oy + (y - minY) * scale)];

  const NS = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(NS, "svg");
  svg.setAttribute("viewBox", `0 0 ${W} ${H}`);
  svg.setAttribute("class", "fp-map-svg");
  svg.setAttribute("role", "img");
  svg.setAttribute("aria-label", label || "Vector map preview");

  for (const item of paths) {
    const pts = item.coords.filter((c) => Array.isArray(c) && Number.isFinite(c[0]) && Number.isFinite(c[1])).map(proj);
    if (pts.length < 2) continue;
    const node = document.createElementNS(NS, item.closed ? "polygon" : "polyline");
    node.setAttribute("points", pts.map(([x, y]) => `${x.toFixed(1)},${y.toFixed(1)}`).join(" "));
    node.setAttribute("class", item.closed ? "fp-map-poly" : "fp-map-line");
    svg.append(node);
  }
  for (const pt of points.slice(0, 1000)) {
    const [x, y] = proj(pt);
    const c = document.createElementNS(NS, "circle");
    c.setAttribute("cx", x.toFixed(1));
    c.setAttribute("cy", y.toFixed(1));
    c.setAttribute("r", "4.5");
    c.setAttribute("class", "fp-map-pt");
    svg.append(c);
  }
  const box = el("div", "fp-map-wrap");
  const meta = el("div", "fp-toolbar");
  meta.append(el("span", "fp-stat", `${paths.length} path${paths.length === 1 ? "" : "s"} · ${points.length} point${points.length === 1 ? "" : "s"} · Bounds [${minY.toFixed(4)}, ${minX.toFixed(4)}] → [${maxY.toFixed(4)}, ${maxX.toFixed(4)}]`));
  box.append(meta, svg);
  return box;
}

function buildJsonView(source, ext) {
  let parsed;
  try {
    parsed = JSON.parse(ext === "jsonc" ? stripJsonc(source) : source);
  } catch (e) {
    return {
      node: el("div", "fp-error-box", "Invalid JSON: " + e.message),
      stats: "Invalid JSON",
      pretty: source,
    };
  }
  const wrap = el("div", "fp-tree-wrap");
  const bar = el("div", "fp-toolbar");
  const expand = el("button", "fp-chip-btn", "Expand");
  const collapse = el("button", "fp-chip-btn", "Collapse");
  expand.type = collapse.type = "button";
  const stat = el("span", "fp-stat", Array.isArray(parsed) ? `Array (${parsed.length})` : (parsed && typeof parsed === "object" ? `Object (${Object.keys(parsed).length} keys)` : typeof parsed));
  bar.append(expand, collapse, stat);
  const tree = el("div", "fp-json-tree");
  tree.append(renderJsonNode(null, parsed, 0, { count: 0 }));
  expand.onclick = () => tree.querySelectorAll("details").forEach((d) => { d.open = true; });
  collapse.onclick = () => tree.querySelectorAll("details").forEach((d, i) => { d.open = i === 0; });
  wrap.append(bar, tree);

  const paths = [], points = [];
  if (ext === "geojson" || (parsed && typeof parsed === "object" && ["FeatureCollection", "Feature", "Polygon", "MultiPolygon", "LineString", "Point"].includes(parsed.type))) {
    collectGeoCoordinates(parsed, paths, points);
  }
  const mapNode = paths.length || points.length ? renderVectorMapSvg(paths, points, "GeoJSON preview") : null;
  let pretty = source;
  try { pretty = JSON.stringify(parsed, null, 2); } catch {}
  return { node: wrap, mapNode, stats: stat.textContent, pretty };
}

// ── JSONL / NDJSON Viewer ──────────────────────────────────────────────────
function buildJsonlView(source) {
  const lines = source.split(/\r?\n/).filter((l) => l.trim());
  const records = [];
  let bad = 0;
  for (const line of lines.slice(0, 2000)) {
    try { records.push(JSON.parse(line)); } catch { bad++; }
  }
  if (!records.length) return { node: el("p", "fp-note", "No valid JSON records found."), stats: "0 records" };
  const allObjects = records.every((r) => r && typeof r === "object" && !Array.isArray(r));
  if (allObjects) {
    const keySet = new Set();
    for (const r of records.slice(0, 50)) Object.keys(r).forEach((k) => keySet.add(k));
    const keys = Array.from(keySet).slice(0, 16);
    if (keys.length) {
      const rows = records.map((r) => keys.map((k) => {
        const v = r[k];
        if (v === null || v === undefined) return "";
        return typeof v === "object" ? JSON.stringify(v) : String(v);
      }));
      const node = buildGridView(keys, rows);
      return {
        node,
        stats: `${records.length.toLocaleString()} records` + (bad ? ` · ${bad} skipped` : ""),
      };
    }
  }
  const wrap = el("div", "fp-tree-wrap");
  const tree = el("div", "fp-json-tree");
  const budget = { count: 0 };
  records.slice(0, 200).forEach((rec, i) => tree.append(renderJsonNode(i, rec, 1, budget)));
  wrap.append(tree);
  return { node: wrap, stats: `${records.length.toLocaleString()} records` };
}

// ── XML / RSS / Atom / Plist / GPX / KML Viewer ────────────────────────────
function renderXmlNode(node, depth, budget) {
  if (budget.count++ > 3000) return el("div", "fp-note", "XML tree truncated.");
  if (node.nodeType === Node.TEXT_NODE || node.nodeType === Node.CDATA_SECTION_NODE) {
    const val = node.nodeValue.trim();
    return val ? el("div", "fp-xml-text", val) : null;
  }
  if (node.nodeType === Node.COMMENT_NODE) {
    return el("div", "fp-xml-comment", `<!-- ${node.nodeValue.trim()} -->`);
  }
  if (node.nodeType !== Node.ELEMENT_NODE) return null;
  const kids = Array.from(node.childNodes).filter((n) =>
    n.nodeType === Node.ELEMENT_NODE ||
    n.nodeType === Node.COMMENT_NODE ||
    ((n.nodeType === Node.TEXT_NODE || n.nodeType === Node.CDATA_SECTION_NODE) && n.nodeValue.trim())
  );
  const inlineText = kids.length === 1 && (kids[0].nodeType === Node.TEXT_NODE || kids[0].nodeType === Node.CDATA_SECTION_NODE);
  const makeTag = (elNode) => {
    const span = el("span", "fp-xml-tag");
    span.append(el("span", "fp-xt-name", `<${elNode.tagName}`));
    for (const a of elNode.attributes) {
      span.append(el("span", "fp-xt-attr", ` ${a.name}=`), el("span", "fp-xt-val", `"${a.value}"`));
    }
    span.append(el("span", "fp-xt-name", kids.length ? ">" : " />"));
    return span;
  };
  if (!kids.length || inlineText) {
    const row = el("div", "fp-json-leaf");
    row.append(makeTag(node));
    if (inlineText) {
      row.append(el("span", "fp-xml-inline", kids[0].nodeValue.trim()), el("span", "fp-xt-name", `</${node.tagName}>`));
    }
    return row;
  }
  const details = document.createElement("details");
  details.className = "fp-json-branch";
  details.open = depth < 2 && kids.length <= 30;
  const summary = document.createElement("summary");
  summary.append(makeTag(node), el("span", "fp-jb", ` (${kids.length})`));
  details.append(summary);
  const box = el("div", "fp-json-children");
  let loaded = false;
  const populate = () => {
    if (loaded) return;
    loaded = true;
    for (const child of kids.slice(0, 200)) {
      const rendered = renderXmlNode(child, depth + 1, budget);
      if (rendered) box.append(rendered);
    }
  };
  if (details.open) populate();
  details.addEventListener("toggle", () => { if (details.open) populate(); });
  details.append(box);
  return details;
}

function extractGpxKmlMap(doc, ext) {
  const paths = [], points = [];
  if (ext === "gpx") {
    for (const seg of byLocal(doc, "trkseg")) {
      const coords = byLocal(seg, "trkpt").map((p) => [Number(p.getAttribute("lon")), Number(p.getAttribute("lat"))]);
      if (coords.length > 1) paths.push({ coords, closed: false });
    }
    for (const rte of byLocal(doc, "rte")) {
      const coords = byLocal(rte, "rtept").map((p) => [Number(p.getAttribute("lon")), Number(p.getAttribute("lat"))]);
      if (coords.length > 1) paths.push({ coords, closed: false });
    }
    for (const wpt of byLocal(doc, "wpt")) {
      points.push([Number(wpt.getAttribute("lon")), Number(wpt.getAttribute("lat"))]);
    }
  } else if (ext === "kml") {
    for (const node of byLocal(doc, "coordinates")) {
      const coords = node.textContent.trim().split(/\s+/).map((tok) => {
        const [lon, lat] = tok.split(",").map(Number);
        return [lon, lat];
      }).filter(([x, y]) => Number.isFinite(x) && Number.isFinite(y));
      if (coords.length === 1) points.push(coords[0]);
      else if (coords.length > 1) paths.push({ coords, closed: node.parentElement?.localName === "LinearRing" });
    }
  }
  return paths.length || points.length ? renderVectorMapSvg(paths, points, ext.toUpperCase() + " route map") : null;
}

function buildXmlView(source, ext) {
  const doc = parseXml(source);
  if (!doc) return { node: el("div", "fp-error-box", "Could not parse XML document."), stats: "Invalid XML" };
  const wrap = el("div", "fp-tree-wrap");
  const bar = el("div", "fp-toolbar");
  const expand = el("button", "fp-chip-btn", "Expand");
  const collapse = el("button", "fp-chip-btn", "Collapse");
  expand.type = collapse.type = "button";
  bar.append(expand, collapse, el("span", "fp-stat", `<${doc.documentElement.tagName}>`));
  const tree = el("div", "fp-json-tree");
  tree.append(renderXmlNode(doc.documentElement, 0, { count: 0 }));
  expand.onclick = () => tree.querySelectorAll("details").forEach((d) => { d.open = true; });
  collapse.onclick = () => tree.querySelectorAll("details").forEach((d, i) => { d.open = i === 0; });
  wrap.append(bar, tree);
  const mapNode = (ext === "gpx" || ext === "kml") ? extractGpxKmlMap(doc, ext) : null;
  return { node: wrap, mapNode, stats: `<${doc.documentElement.tagName}>` };
}

// ── Unified Diff / Patch Viewer ────────────────────────────────────────────
function buildDiffView(source) {
  const lines = source.replace(/\r\n/g, "\n").split("\n");
  const files = [];
  let cur = null, oldLn = 0, newLn = 0;
  const ensureFile = (name) => {
    cur = { name, adds: 0, dels: 0, rows: [] };
    files.push(cur);
  };
  for (const line of lines) {
    if (line.startsWith("diff --git ")) {
      const m = line.match(/ b\/(.+)$/);
      ensureFile(m ? m[1] : line.slice(11));
      continue;
    }
    if (line.startsWith("--- ") && !cur) {
      ensureFile(line.slice(4).replace(/^a\//, ""));
      continue;
    }
    if (line.startsWith("+++ ")) {
      const name = line.slice(4).replace(/^b\//, "");
      if (!cur) ensureFile(name);
      else if (name && name !== "/dev/null") cur.name = name;
      continue;
    }
    if (line.startsWith("--- ") || line.startsWith("index ") || line.startsWith("new file") || line.startsWith("deleted file")) continue;
    if (!cur) ensureFile("Patch");
    const hunk = line.match(/^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@(.*)$/);
    if (hunk) {
      oldLn = Number(hunk[1]);
      newLn = Number(hunk[2]);
      cur.rows.push({ kind: "hunk", text: line });
    } else if (line.startsWith("+")) {
      cur.adds++;
      cur.rows.push({ kind: "add", oldN: "", newN: newLn++, text: line.slice(1) });
    } else if (line.startsWith("-")) {
      cur.dels++;
      cur.rows.push({ kind: "del", oldN: oldLn++, newN: "", text: line.slice(1) });
    } else {
      cur.rows.push({ kind: "ctx", oldN: oldLn++, newN: newLn++, text: line.startsWith(" ") ? line.slice(1) : line });
    }
  }
  const totalAdd = files.reduce((s, f) => s + f.adds, 0);
  const totalDel = files.reduce((s, f) => s + f.dels, 0);
  const wrap = el("div", "fp-diff-wrap");
  if (files.length > 1) {
    const jump = el("div", "fp-toolbar fp-diff-jump");
    files.forEach((f, idx) => {
      const chip = el("button", "fp-chip-btn", f.name.split("/").pop());
      chip.type = "button";
      chip.title = f.name;
      chip.onclick = () => wrap.querySelector(`[data-diff-file="${idx}"]`)?.scrollIntoView({ behavior: "smooth", block: "start" });
      jump.append(chip);
    });
    wrap.append(jump);
  }
  const list = el("div", "fp-diff-files");
  files.forEach((f, idx) => {
    const details = document.createElement("details");
    details.className = "fp-diff-file";
    details.dataset.diffFile = String(idx);
    details.open = true;
    const sum = document.createElement("summary");
    sum.append(el("span", "fp-diff-name", f.name), el("span", "fp-diff-add", `+${f.adds}`), el("span", "fp-diff-del", `-${f.dels}`));
    details.append(sum);
    const body = el("div", "fp-diff-body");
    for (const r of f.rows.slice(0, 2500)) {
      const row = el("div", "fp-diff-row is-" + r.kind);
      if (r.kind === "hunk") {
        row.append(el("span", "fp-diff-hunk", r.text));
      } else {
        row.append(
          el("span", "fp-ln", String(r.oldN)),
          el("span", "fp-ln", String(r.newN)),
          el("span", "fp-diff-sig", r.kind === "add" ? "+" : r.kind === "del" ? "-" : " "),
          el("span", "fp-lc", r.text || " "),
        );
      }
      body.append(row);
    }
    details.append(body);
    list.append(details);
  });
  wrap.append(list);
  return { node: wrap, stats: `${files.length} file${files.length === 1 ? "" : "s"} · +${totalAdd} -${totalDel}` };
}

// ── Jupyter Notebook (.ipynb) Viewer ───────────────────────────────────────
function stripAnsi(s) {
  return String(s || "").replace(/\x1b\[[0-9;]*[A-Za-z]/g, "");
}

function joinNotebookSource(src) {
  return Array.isArray(src) ? src.join("") : String(src || "");
}

function renderSafeHtmlTableOrFrame(html) {
  const doc = new DOMParser().parseFromString(html, "text/html");
  const tbl = doc.querySelector("table");
  if (tbl && !doc.querySelector("script, canvas, svg")) {
    const rows = Array.from(tbl.querySelectorAll("tr")).map((tr) =>
      Array.from(tr.querySelectorAll("th, td")).map((td) => td.textContent.trim())
    ).filter((r) => r.length);
    if (rows.length) {
      const headers = rows[0];
      const body = rows.slice(1);
      return buildGridView(headers, body, { searchable: false, sortable: false });
    }
  }
  const { frame } = htmlFrame(html);
  frame.className = "fp-nb-frame";
  return frame;
}

function buildNotebookView(source) {
  let nb;
  try { nb = JSON.parse(source); } catch (e) {
    return { node: el("div", "fp-error-box", "Invalid notebook JSON: " + e.message), stats: "Invalid notebook" };
  }
  const cells = Array.isArray(nb.cells) ? nb.cells : [];
  const lang = nb.metadata?.kernelspec?.language || nb.metadata?.language_info?.name || "py";
  const langExt = lang.toLowerCase().startsWith("python") ? "py" : lang.toLowerCase();
  const wrap = el("div", "fp-nb-wrap");
  if (!cells.length) {
    wrap.append(el("p", "fp-note", "This notebook has no cells."));
    return { node: wrap, stats: "0 cells" };
  }
  for (const cell of cells.slice(0, 400)) {
    const card = el("section", "fp-nb-cell is-" + (cell.cell_type || "raw"));
    const src = joinNotebookSource(cell.source);
    if (cell.cell_type === "markdown") {
      card.append(renderSafeMarkdown(src));
    } else if (cell.cell_type === "code") {
      const head = el("div", "fp-nb-head");
      const count = cell.execution_count != null ? `[${cell.execution_count}]` : "[ ]";
      head.append(el("span", "fp-nb-count", `In ${count}`), el("span", "fp-stat", lang));
      head.append(safeCopyButton(src, "Copy"));
      const pre = el("div", "fp-nb-code");
      src.replace(/\r\n/g, "\n").split("\n").forEach((line) => {
        const lineEl = el("div", "fp-nb-line");
        highlightLine(line, langExt, lineEl);
        pre.append(lineEl);
      });
      card.append(head, pre);
      const outputs = Array.isArray(cell.outputs) ? cell.outputs : [];
      if (outputs.length) {
        const outBox = el("div", "fp-nb-outputs");
        for (const out of outputs) {
          if (out.output_type === "stream") {
            outBox.append(el("pre", "fp-nb-stream is-" + (out.name || "stdout"), stripAnsi(joinNotebookSource(out.text))));
          } else if (out.output_type === "error") {
            const tb = Array.isArray(out.traceback) ? out.traceback.map(stripAnsi).join("\n") : `${out.ename || "Error"}: ${out.evalue || ""}`;
            outBox.append(el("pre", "fp-nb-stream is-stderr", tb));
          } else if (out.data) {
            const imgMime = ["image/png", "image/jpeg", "image/webp", "image/gif"].find((m) => out.data[m]);
            if (imgMime) {
              const b64 = joinNotebookSource(out.data[imgMime]).replace(/\s+/g, "");
              if (/^[A-Za-z0-9+/=]+$/.test(b64)) {
                const img = document.createElement("img");
                img.className = "fp-inline-img";
                img.alt = "Notebook output";
                img.src = `data:${imgMime};base64,${b64}`;
                outBox.append(img);
              }
            } else if (out.data["image/svg+xml"]) {
              const svgText = joinNotebookSource(out.data["image/svg+xml"]);
              const img = document.createElement("img");
              img.className = "fp-inline-img";
              img.alt = "SVG output";
              img.src = "data:image/svg+xml;charset=utf-8," + encodeURIComponent(svgText);
              outBox.append(img);
            } else if (out.data["text/html"]) {
              outBox.append(renderSafeHtmlTableOrFrame(joinNotebookSource(out.data["text/html"])));
            } else if (out.data["text/markdown"]) {
              outBox.append(renderSafeMarkdown(joinNotebookSource(out.data["text/markdown"])));
            } else if (out.data["text/plain"]) {
              outBox.append(el("pre", "fp-nb-stream", stripAnsi(joinNotebookSource(out.data["text/plain"]))));
            }
          }
        }
        card.append(outBox);
      }
    } else {
      card.append(el("pre", "fp-nb-stream", src));
    }
    wrap.append(card);
  }
  return { node: wrap, stats: `${cells.length} cell${cells.length === 1 ? "" : "s"} · ${lang}` };
}

// ── SVG Viewer (Inert Blob Image + Backdrop + Zoom) ────────────────────────
export function buildSvgView(source, signal) {
  const bytes = new TextEncoder().encode(source);
  const url = makeBlobUrl(bytes, "image/svg+xml", signal);
  const wrap = el("div", "fp-svg-wrap");
  const bar = el("div", "fp-toolbar");
  const bgGroup = el("div", "fp-seg");
  const stage = el("div", "fp-svg-stage is-checker");
  for (const [key, label] of [["checker", "Grid"], ["light", "Light"], ["dark", "Dark"]]) {
    const b = el("button", "fp-chip-btn", label);
    b.type = "button";
    b.setAttribute("aria-pressed", String(key === "checker"));
    b.onclick = () => {
      stage.className = "fp-svg-stage is-" + key;
      bgGroup.querySelectorAll("button").forEach((x) => x.setAttribute("aria-pressed", String(x === b)));
    };
    bgGroup.append(b);
  }
  let zoom = 1;
  const img = document.createElement("img");
  img.src = url;
  img.alt = "SVG preview";
  img.className = "fp-svg-img";
  const zoomLabel = el("span", "fp-stat", "100%");
  const setZoom = (next) => {
    zoom = Math.max(0.25, Math.min(4, next));
    img.style.transform = zoom === 1 ? "" : `scale(${zoom})`;
    zoomLabel.textContent = Math.round(zoom * 100) + "%";
  };
  const zOut = el("button", "fp-chip-btn", "−");
  const zFit = el("button", "fp-chip-btn", "Fit");
  const zIn = el("button", "fp-chip-btn", "+");
  zOut.type = zFit.type = zIn.type = "button";
  zOut.onclick = () => setZoom(zoom / 1.25);
  zFit.onclick = () => setZoom(1);
  zIn.onclick = () => setZoom(zoom * 1.25);
  const dims = el("span", "fp-stat");
  img.onload = () => {
    if (img.naturalWidth && img.naturalHeight) dims.textContent = `${img.naturalWidth} × ${img.naturalHeight}`;
  };
  bar.append(bgGroup, zOut, zFit, zIn, zoomLabel, dims);
  stage.append(img);
  wrap.append(bar, stage);
  return { node: wrap, stats: "Vector SVG" };
}

// ── Pure-JS ZIP & GZIP/TAR Engine (with Decompression-Bomb Protection) ─────
async function decompressBounded(bytes, format, maxBytes) {
  if (typeof DecompressionStream === "undefined") {
    throw Error("Browser does not support DecompressionStream");
  }
  const stream = new Blob([bytes]).stream().pipeThrough(new DecompressionStream(format));
  const reader = stream.getReader();
  const chunks = [];
  let total = 0;
  try {
    while (true) {
      const { value, done } = await reader.read();
      if (done) break;
      total += value.byteLength;
      if (total > maxBytes) {
        await reader.cancel();
        throw Error("Archive entry exceeds preview decompression limit");
      }
      chunks.push(value);
    }
  } finally {
    reader.releaseLock();
  }
  const out = new Uint8Array(total);
  let offset = 0;
  for (const c of chunks) {
    out.set(c, offset);
    offset += c.byteLength;
  }
  return out;
}

function dosDateTime(time, date) {
  if (!date) return "";
  const year = ((date >> 9) & 0x7f) + 1980;
  const month = String((date >> 5) & 0x0f).padStart(2, "0");
  const day = String(date & 0x1f).padStart(2, "0");
  const hour = String((time >> 11) & 0x1f).padStart(2, "0");
  const min = String((time >> 5) & 0x3f).padStart(2, "0");
  return `${year}-${month}-${day} ${hour}:${min}`;
}

function findZipEocd(tailBytes, tailBaseOffset) {
  const view = new DataView(tailBytes.buffer, tailBytes.byteOffset, tailBytes.byteLength);
  for (let i = tailBytes.byteLength - 22; i >= 0; i--) {
    if (view.getUint32(i, true) === 0x06054b50) {
      const commentLen = view.getUint16(i + 20, true);
      if (i + 22 + commentLen <= tailBytes.byteLength) {
        let totalEntries = view.getUint16(i + 10, true);
        let cdSize = view.getUint32(i + 12, true);
        let cdOffset = view.getUint32(i + 16, true);
        // Check ZIP64 EOCD locator right before EOCD
        if ((cdOffset === 0xffffffff || cdSize === 0xffffffff || totalEntries === 0xffff) && i >= 20 &&
            view.getUint32(i - 20, true) === 0x07064b50) {
          const z64Off = Number(view.getBigUint64(i - 12, true));
          const rel = z64Off - tailBaseOffset;
          if (rel >= 0 && rel + 56 <= tailBytes.byteLength && view.getUint32(rel, true) === 0x06064b50) {
            totalEntries = Number(view.getBigUint64(rel + 32, true));
            cdSize = Number(view.getBigUint64(rel + 40, true));
            cdOffset = Number(view.getBigUint64(rel + 48, true));
          }
        }
        return { totalEntries, cdSize, cdOffset };
      }
    }
  }
  return null;
}

function parseZipCentralDirectory(cdBytes, expectedEntries) {
  const view = new DataView(cdBytes.buffer, cdBytes.byteOffset, cdBytes.byteLength);
  const entries = [];
  let pos = 0;
  const max = Math.min(expectedEntries || MAX_ARCHIVE_ENTRIES, MAX_ARCHIVE_ENTRIES);
  while (pos + 46 <= cdBytes.byteLength && entries.length < max) {
    if (view.getUint32(pos, true) !== 0x02014b50) break;
    const flags = view.getUint16(pos + 8, true);
    const method = view.getUint16(pos + 10, true);
    const modTime = view.getUint16(pos + 12, true);
    const modDate = view.getUint16(pos + 14, true);
    let compSize = view.getUint32(pos + 20, true);
    let uncompSize = view.getUint32(pos + 24, true);
    const nameLen = view.getUint16(pos + 28, true);
    const extraLen = view.getUint16(pos + 30, true);
    const commentLen = view.getUint16(pos + 32, true);
    let localOffset = view.getUint32(pos + 42, true);
    if (pos + 46 + nameLen + extraLen + commentLen > cdBytes.byteLength) break;
    const nameBytes = cdBytes.subarray(pos + 46, pos + 46 + nameLen);
    const name = new TextDecoder((flags & 0x800) ? "utf-8" : "latin1").decode(nameBytes);
    // ZIP64 extra field
    if (uncompSize === 0xffffffff || compSize === 0xffffffff || localOffset === 0xffffffff) {
      let ep = pos + 46 + nameLen;
      const eEnd = ep + extraLen;
      while (ep + 4 <= eEnd) {
        const id = view.getUint16(ep, true);
        const sz = view.getUint16(ep + 2, true);
        if (id === 0x0001 && ep + 4 + sz <= eEnd) {
          let p = ep + 4;
          if (uncompSize === 0xffffffff && p + 8 <= ep + 4 + sz) { uncompSize = Number(view.getBigUint64(p, true)); p += 8; }
          if (compSize === 0xffffffff && p + 8 <= ep + 4 + sz) { compSize = Number(view.getBigUint64(p, true)); p += 8; }
          if (localOffset === 0xffffffff && p + 8 <= ep + 4 + sz) { localOffset = Number(view.getBigUint64(p, true)); }
          break;
        }
        ep += 4 + sz;
      }
    }
    entries.push({
      name,
      isDir: name.endsWith("/"),
      method,
      encrypted: Boolean(flags & 1),
      compSize,
      uncompSize,
      localOffset,
      modified: dosDateTime(modTime, modDate),
    });
    pos += 46 + nameLen + extraLen + commentLen;
  }
  return entries;
}

function parseZipBuffer(bytes) {
  const eocd = findZipEocd(bytes, 0);
  if (!eocd || eocd.cdOffset + eocd.cdSize > bytes.byteLength) return null;
  const entries = parseZipCentralDirectory(bytes.subarray(eocd.cdOffset, eocd.cdOffset + eocd.cdSize), eocd.totalEntries);
  const byName = new Map();
  for (const e of entries) byName.set(e.name, e);
  const totalBudget = { used: 0 };
  const extract = async (entryOrName) => {
    const entry = typeof entryOrName === "string" ? byName.get(entryOrName) : entryOrName;
    if (!entry || entry.isDir || entry.encrypted) return null;
    if (entry.uncompSize > MAX_ZIP_ENTRY_BYTES || totalBudget.used + entry.uncompSize > MAX_ZIP_TOTAL_BYTES) {
      throw Error("Archive entry exceeds preview size limit");
    }
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const off = entry.localOffset;
    if (off + 30 > bytes.byteLength || view.getUint32(off, true) !== 0x04034b50) {
      throw Error("Invalid ZIP local header");
    }
    const nameLen = view.getUint16(off + 26, true);
    const extraLen = view.getUint16(off + 28, true);
    const start = off + 30 + nameLen + extraLen;
    const end = start + entry.compSize;
    if (end > bytes.byteLength) throw Error("Truncated ZIP entry");
    const slice = bytes.subarray(start, end);
    let out;
    if (entry.method === 0) out = slice;
    else if (entry.method === 8) out = await decompressBounded(slice, "deflate-raw", MAX_ZIP_ENTRY_BYTES);
    else throw Error(`Unsupported ZIP compression method (${entry.method})`);
    totalBudget.used += out.byteLength;
    return out;
  };
  return { entries, byName, totalEntries: eocd.totalEntries, extract };
}

export async function inspectZipTail(info, read, signal) {
  const tailSize = Math.min(info.size, 65536);
  const tailOffset = info.size - tailSize;
  const fetchRange = async (start, length) => {
    const out = new Uint8Array(length);
    let written = 0;
    while (written < length) {
      signal?.throwIfAborted();
      const part = await read(start + written);
      signal?.throwIfAborted();
      if (part?.revision !== info.revision || typeof part.data !== "string") {
        throw Error("The file changed. Reopen the link.");
      }
      const chunk = decodeBase64Bytes(part.data);
      if (!chunk.byteLength) break;
      const take = Math.min(chunk.byteLength, length - written);
      out.set(chunk.subarray(0, take), written);
      written += take;
    }
    return out;
  };
  const tail = await fetchRange(tailOffset, tailSize);
  const eocd = findZipEocd(tail, tailOffset);
  if (!eocd) throw Error("Not a valid ZIP archive.");
  if (eocd.cdSize > 2 * MiB) throw Error("Archive index is too large to preview.");
  let cdBytes;
  if (eocd.cdOffset >= tailOffset && eocd.cdOffset + eocd.cdSize <= info.size) {
    const rel = eocd.cdOffset - tailOffset;
    cdBytes = tail.subarray(rel, rel + eocd.cdSize);
  } else {
    cdBytes = await fetchRange(eocd.cdOffset, eocd.cdSize);
  }
  const entries = parseZipCentralDirectory(cdBytes, eocd.totalEntries);
  return { entries, totalEntries: eocd.totalEntries, extract: null };
}

function parseTar(bytes) {
  const entries = [];
  let pos = 0, paxPath = null, gnuLongName = null;
  const dec = new TextDecoder("utf-8", { fatal: false });
  const readStr = (start, len) => {
    let end = start;
    while (end < start + len && bytes[end] !== 0) end++;
    return dec.decode(bytes.subarray(start, end));
  };
  const readNum = (start, len) => {
    if (bytes[start] & 0x80) {
      let val = 0;
      for (let i = start + 1; i < start + len; i++) val = val * 256 + bytes[i];
      return val;
    }
    const raw = readStr(start, len).trim();
    return raw ? parseInt(raw, 8) || 0 : 0;
  };
  while (pos + 512 <= bytes.byteLength && entries.length < MAX_ARCHIVE_ENTRIES) {
    let zero = true;
    for (let i = 0; i < 512; i++) { if (bytes[pos + i] !== 0) { zero = false; break; } }
    if (zero) break;
    const rawName = readStr(pos, 100);
    const size = readNum(pos + 124, 12);
    const mtime = readNum(pos + 136, 12);
    const typeFlag = String.fromCharCode(bytes[pos + 156]);
    const prefix = readStr(pos + 345, 155);
    const dataStart = pos + 512;
    const dataEnd = Math.min(dataStart + size, bytes.byteLength);
    if (typeFlag === "L") {
      gnuLongName = dec.decode(bytes.subarray(dataStart, dataEnd)).replace(/\0+$/, "");
    } else if (typeFlag === "x") {
      const text = dec.decode(bytes.subarray(dataStart, dataEnd));
      const m = text.match(/\d+ path=([^\n]+)\n/);
      if (m) paxPath = m[1];
    } else if (typeFlag !== "g") {
      const name = paxPath || gnuLongName || (prefix ? `${prefix}/${rawName}` : rawName);
      paxPath = gnuLongName = null;
      const isDir = typeFlag === "5" || name.endsWith("/");
      const modified = mtime ? new Date(mtime * 1000).toISOString().slice(0, 16).replace("T", " ") : "";
      entries.push({ name, isDir, uncompSize: size, compSize: size, modified, dataStart, dataEnd });
    }
    pos = dataStart + Math.ceil(size / 512) * 512;
  }
  return entries;
}

function buildArchiveView(entries, totalEntries, extractFn, signal) {
  const wrap = el("div", "fp-archive-wrap");
  const bar = el("div", "fp-toolbar");
  const search = document.createElement("input");
  search.type = "search";
  search.className = "fp-search";
  search.placeholder = "Filter archive files…";
  search.setAttribute("aria-label", "Filter archive files");
  const fileEntries = entries.filter((e) => !e.isDir);
  const totalUncomp = fileEntries.reduce((s, e) => s + (e.uncompSize || 0), 0);
  const stat = el("span", "fp-stat", `${fileEntries.length.toLocaleString()} file${fileEntries.length === 1 ? "" : "s"} · ${fileSize(totalUncomp)} uncompressed`);
  bar.append(search, stat);
  wrap.append(bar);

  const listWrap = el("div", "fp-archive-list");
  const inspector = el("div", "fp-archive-inspector");
  inspector.hidden = true;
  wrap.append(listWrap, inspector);

  const inspectEntry = async (entry) => {
    if (!extractFn || entry.isDir) return;
    inspector.hidden = false;
    inspector.replaceChildren(el("p", "fp-note", "Extracting " + entry.name + "…"));
    try {
      const data = await extractFn(entry);
      if (!data) {
        inspector.replaceChildren(el("p", "fp-note", entry.encrypted ? "Entry is encrypted." : "Cannot extract entry."));
        return;
      }
      const head = el("div", "fp-toolbar");
      const closeBtn = el("button", "fp-chip-btn", "Close entry");
      closeBtn.type = "button";
      closeBtn.onclick = () => { inspector.hidden = true; inspector.replaceChildren(); };
      head.append(el("strong", "fp-arch-insp-name", entry.name), el("span", "fp-stat", fileSize(data.byteLength)), closeBtn);
      const ext = fileExtension(entry.name);
      const mime = MEDIA_MIMES[ext];
      if (mime && mime.startsWith("image/")) {
        const img = document.createElement("img");
        img.className = "fp-inline-img";
        img.alt = entry.name;
        img.src = makeBlobUrl(data, mime, signal);
        inspector.replaceChildren(head, img);
      } else {
        // Check if looks binary
        const sample = data.subarray(0, Math.min(512, data.byteLength));
        let nulls = 0;
        for (let i = 0; i < sample.length; i++) if (sample[i] === 0) nulls++;
        if (nulls > 0) {
          inspector.replaceChildren(head, el("p", "fp-note", `Binary entry (${fileSize(data.byteLength)}).`));
        } else {
          const text = decodeUtf8(data.subarray(0, 128 * 1024));
          const pre = el("pre", "fp-arch-pre", text);
          inspector.replaceChildren(head, pre);
        }
      }
    } catch (e) {
      inspector.replaceChildren(el("div", "fp-error-box", e.message || "Could not inspect entry."));
    }
  };

  const renderList = () => {
    const q = search.value.trim().toLowerCase();
    const filtered = q ? entries.filter((e) => e.name.toLowerCase().includes(q)) : entries;
    const frag = document.createDocumentFragment();
    for (const entry of filtered.slice(0, 600)) {
      const row = el(extractFn && !entry.isDir ? "button" : "div", "fp-arch-row" + (entry.isDir ? " is-dir" : ""));
      if (row.tagName === "BUTTON") {
        row.type = "button";
        row.onclick = () => inspectEntry(entry);
      }
      const ico = el("span", "fp-arch-ico");
      ico.innerHTML = icon(entry.isDir ? "folder" : "file");
      const name = el("span", "fp-arch-name", entry.name);
      const size = el("span", "fp-arch-size", entry.isDir ? "dir" : fileSize(entry.uncompSize || 0));
      const date = el("span", "fp-arch-date", entry.modified || "");
      row.append(ico, name, size, date);
      frag.append(row);
    }
    if (!filtered.length) frag.append(el("p", "fp-note", "No matching entries."));
    else if (filtered.length > 600) frag.append(el("p", "fp-note", `Showing first 600 of ${filtered.length.toLocaleString()} entries.`));
    if (totalEntries && totalEntries > entries.length) {
      frag.append(el("p", "fp-note", `Archive contains ${totalEntries.toLocaleString()} total entries (showing first ${entries.length.toLocaleString()}).`));
    }
    listWrap.replaceChildren(frag);
  };
  search.oninput = renderList;
  renderList();
  return { node: wrap, stats: stat.textContent };
}

async function buildTarOrGzipView(bytes, name, ext, signal) {
  const isGzMagic = bytes.length >= 2 && bytes[0] === 0x1f && bytes[1] === 0x8b;
  let data = bytes;
  if (isGzMagic || ext === "tgz" || ext === "gz" || ext === "gzip") {
    if (!isGzMagic) throw Error("File is not a valid gzip stream.");
    data = await decompressBounded(bytes, "gzip", MAX_ZIP_ENTRY_BYTES);
  }
  const looksTar = ext === "tar" || ext === "tgz" || /\.tar\.gz$/i.test(name) ||
    (data.length >= 265 && decodeUtf8(data.subarray(257, 262)) === "ustar");
  if (looksTar) {
    const entries = parseTar(data);
    if (!entries.length) throw Error("No TAR archive entries found.");
    const extract = async (e) => data.subarray(e.dataStart, e.dataEnd);
    return buildArchiveView(entries, entries.length, extract, signal);
  }
  // Plain single gzipped file (e.g. app.log.gz, data.json.gz)
  const innerName = name.replace(/\.(?:gz|gzip)$/i, "");
  const innerExt = fileExtension(innerName);
  const text = decodeUtf8(data);
  if (innerExt === "json" || innerExt === "geojson") return buildJsonView(text, innerExt);
  if (innerExt === "csv" || innerExt === "tsv") return buildCsvView(text, innerExt);
  return buildCodeView(text, innerExt || "txt", null, { isLog: innerExt === "log" });
}

// ── Office Documents (DOCX, XLSX, PPTX, ODT, ODS, ODP) & EPUB & RTF ────────
function resolveRelPath(baseDir, target) {
  if (!target) return "";
  if (target.startsWith("/")) return target.slice(1);
  const parts = (baseDir ? baseDir.split("/") : []).concat(target.split("/"));
  const out = [];
  for (const p of parts) {
    if (!p || p === ".") continue;
    if (p === "..") out.pop();
    else out.push(p);
  }
  return out.join("/");
}

async function parseRels(zip, relsPath, baseDir) {
  const map = new Map();
  const data = await zip.extract(relsPath).catch(() => null);
  if (!data) return map;
  const doc = parseXml(data);
  if (!doc) return map;
  for (const rel of byLocal(doc, "Relationship")) {
    const id = rel.getAttribute("Id");
    const target = rel.getAttribute("Target");
    if (id && target && rel.getAttribute("TargetMode") !== "External") {
      map.set(id, resolveRelPath(baseDir, target));
    }
  }
  return map;
}

async function buildDocxView(bytes, signal) {
  const zip = parseZipBuffer(bytes);
  if (!zip) throw Error("Not a valid DOCX package.");
  const xmlBytes = await zip.extract("word/document.xml");
  if (!xmlBytes) throw Error("Missing word/document.xml in DOCX.");
  const doc = parseXml(xmlBytes);
  if (!doc) throw Error("Could not parse DOCX document XML.");
  const rels = await parseRels(zip, "word/_rels/document.xml.rels", "word");
  const imgCache = new Map();
  const loadMedia = async (rId) => {
    const path = rels.get(rId);
    if (!path) return null;
    if (imgCache.has(path)) return imgCache.get(path);
    const mime = MEDIA_MIMES[fileExtension(path)];
    if (!mime || !mime.startsWith("image/")) return null;
    const raw = await zip.extract(path).catch(() => null);
    if (!raw) return null;
    const url = makeBlobUrl(raw, mime, signal);
    imgCache.set(path, url);
    return url;
  };

  const wrap = el("div", "fp-doc");
  const body = byLocal(doc, "body")[0] || doc.documentElement;
  let paraCount = 0;

  const renderParagraph = async (pNode) => {
    const pPr = directLocal(pNode, "pPr")[0];
    const styleVal = pPr ? attrLocal(directLocal(pPr, "pStyle")[0] || { attributes: [] }, "val") : "";
    const isList = !!(pPr && directLocal(pPr, "numPr").length);
    const headingMatch = styleVal.match(/^(?:Heading|Title|Subtitle)(\d)?/i);
    let tag = "p";
    if (headingMatch) {
      const lvl = styleVal.toLowerCase() === "title" ? 1 : styleVal.toLowerCase() === "subtitle" ? 2 : Math.min(6, Math.max(1, Number(headingMatch[1] || 2)));
      tag = "h" + lvl;
    }
    const block = el(tag, isList ? "fp-doc-li" : "");
    for (const child of pNode.children) {
      const runs = child.localName === "r" ? [child] : (child.localName === "hyperlink" ? directLocal(child, "r") : []);
      for (const r of runs) {
        const rPr = directLocal(r, "rPr")[0];
        const bold = !!(rPr && directLocal(rPr, "b").length && attrLocal(directLocal(rPr, "b")[0], "val") !== "0");
        const italic = !!(rPr && directLocal(rPr, "i").length && attrLocal(directLocal(rPr, "i")[0], "val") !== "0");
        const strike = !!(rPr && directLocal(rPr, "strike").length);
        for (const piece of r.children) {
          if (piece.localName === "t") {
            let node = document.createTextNode(piece.textContent);
            if (bold) { const s = document.createElement("strong"); s.append(node); node = s; }
            if (italic) { const e = document.createElement("em"); e.append(node); node = e; }
            if (strike) { const d = document.createElement("del"); d.append(node); node = d; }
            block.append(node);
          } else if (piece.localName === "br") {
            block.append(document.createElement("br"));
          } else if (piece.localName === "tab") {
            block.append(document.createTextNode("\t"));
          } else if (piece.localName === "drawing") {
            for (const blip of byLocal(piece, "blip")) {
              const rId = attrLocal(blip, "embed");
              const url = rId ? await loadMedia(rId) : null;
              if (url) {
                const img = document.createElement("img");
                img.src = url;
                img.alt = "Embedded document image";
                img.className = "fp-inline-img";
                block.append(img);
              }
            }
          }
        }
      }
    }
    if (block.childNodes.length) {
      paraCount++;
      return block;
    }
    return null;
  };

  for (const child of body.children) {
    if (child.localName === "p") {
      const p = await renderParagraph(child);
      if (p) wrap.append(p);
    } else if (child.localName === "tbl") {
      const box = el("div", "fp-table-scroll");
      const table = el("table", "fp-grid");
      const tbody = document.createElement("tbody");
      for (const trNode of directLocal(child, "tr")) {
        const tr = document.createElement("tr");
        for (const tcNode of directLocal(trNode, "tc")) {
          const td = document.createElement("td");
          for (const pNode of directLocal(tcNode, "p")) {
            const p = await renderParagraph(pNode);
            if (p) td.append(p);
          }
          tr.append(td);
        }
        tbody.append(tr);
      }
      table.append(tbody);
      box.append(table);
      wrap.append(box);
    }
  }
  if (!wrap.childNodes.length) wrap.append(el("p", "fp-note", "Document has no extractable text."));
  return { node: wrap, stats: `Word document · ${paraCount} paragraph${paraCount === 1 ? "" : "s"}` };
}

function colRefToIndex(ref) {
  const letters = (ref || "").match(/^[A-Z]+/i)?.[0]?.toUpperCase() || "";
  let idx = 0;
  for (let i = 0; i < letters.length; i++) idx = idx * 26 + (letters.charCodeAt(i) - 64);
  return Math.max(0, idx - 1);
}

async function buildXlsxView(bytes) {
  const zip = parseZipBuffer(bytes);
  if (!zip) throw Error("Not a valid XLSX workbook.");
  const shared = [];
  const ssBytes = await zip.extract("xl/sharedStrings.xml").catch(() => null);
  if (ssBytes) {
    const ssDoc = parseXml(ssBytes);
    if (ssDoc) {
      for (const si of byLocal(ssDoc, "si")) {
        shared.push(byLocal(si, "t").map((t) => t.textContent).join(""));
      }
    }
  }
  const rels = await parseRels(zip, "xl/_rels/workbook.xml.rels", "xl");
  const sheets = [];
  const wbBytes = await zip.extract("xl/workbook.xml").catch(() => null);
  if (wbBytes) {
    const wbDoc = parseXml(wbBytes);
    if (wbDoc) {
      for (const sh of byLocal(wbDoc, "sheet")) {
        const name = sh.getAttribute("name") || `Sheet ${sheets.length + 1}`;
        const rId = attrLocal(sh, "id");
        const path = rels.get(rId);
        if (path && zip.byName.has(path)) sheets.push({ name, path });
      }
    }
  }
  if (!sheets.length) {
    zip.entries.filter((e) => /^xl\/worksheets\/sheet\d+\.xml$/i.test(e.name))
      .sort((a, b) => a.name.localeCompare(b.name, undefined, { numeric: true }))
      .forEach((e, i) => sheets.push({ name: `Sheet ${i + 1}`, path: e.name }));
  }
  if (!sheets.length) throw Error("No worksheets found in XLSX workbook.");

  const parsedSheets = [];
  for (const s of sheets.slice(0, 24)) {
    const xml = await zip.extract(s.path).catch(() => null);
    if (!xml) continue;
    const doc = parseXml(xml);
    if (!doc) continue;
    const rows = [];
    for (const r of byLocal(doc, "row").slice(0, 2000)) {
      const cells = [];
      let nextCol = 0;
      for (const c of directLocal(r, "c")) {
        const ref = c.getAttribute("r");
        const col = ref ? colRefToIndex(ref) : nextCol;
        nextCol = col + 1;
        if (col > 200) continue;
        const t = c.getAttribute("t") || "";
        let val = "";
        if (t === "inlineStr") {
          val = byLocal(c, "t").map((x) => x.textContent).join("");
        } else {
          const v = directLocal(c, "v")[0]?.textContent ?? "";
          if (t === "s") val = shared[Number(v)] ?? v;
          else if (t === "b") val = v === "1" ? "TRUE" : "FALSE";
          else val = v;
        }
        cells[col] = val;
      }
      if (cells.some((x) => x !== undefined && x !== "")) {
        rows.push(Array.from({ length: cells.length }, (_, i) => cells[i] ?? ""));
      }
    }
    parsedSheets.push({ name: s.name, rows });
  }
  return buildTabbedSheetsView(parsedSheets, "Spreadsheet");
}

function buildTabbedSheetsView(sheets, label) {
  const wrap = el("div", "fp-sheets-wrap");
  const tabs = el("div", "fp-sheet-tabs");
  const host = el("div", "fp-sheet-host");
  let active = 0;
  const renderSheet = (idx) => {
    active = idx;
    tabs.querySelectorAll("button").forEach((b, i) => b.setAttribute("aria-pressed", String(i === idx)));
    const rows = sheets[idx]?.rows || [];
    if (!rows.length) {
      host.replaceChildren(el("p", "fp-note", "Empty sheet."));
      return;
    }
    const headers = rows[0].map((h, i) => h || `Col ${i + 1}`);
    host.replaceChildren(buildGridView(headers, rows.slice(1)));
  };
  sheets.forEach((s, i) => {
    const btn = el("button", "fp-chip-btn", s.name);
    btn.type = "button";
    btn.onclick = () => renderSheet(i);
    tabs.append(btn);
  });
  if (sheets.length > 1) wrap.append(tabs);
  wrap.append(host);
  renderSheet(0);
  return { node: wrap, stats: `${label} · ${sheets.length} sheet${sheets.length === 1 ? "" : "s"}` };
}

async function buildPptxView(bytes, signal) {
  const zip = parseZipBuffer(bytes);
  if (!zip) throw Error("Not a valid PPTX deck.");
  const presRels = await parseRels(zip, "ppt/_rels/presentation.xml.rels", "ppt");
  let slidePaths = [];
  const presBytes = await zip.extract("ppt/presentation.xml").catch(() => null);
  if (presBytes) {
    const doc = parseXml(presBytes);
    if (doc) {
      for (const sld of byLocal(doc, "sldId")) {
        const rId = attrLocal(sld, "id");
        const path = presRels.get(rId);
        if (path && zip.byName.has(path)) slidePaths.push(path);
      }
    }
  }
  if (!slidePaths.length) {
    slidePaths = zip.entries
      .filter((e) => /^ppt\/slides\/slide\d+\.xml$/i.test(e.name))
      .sort((a, b) => a.name.localeCompare(b.name, undefined, { numeric: true }))
      .map((e) => e.name);
  }
  if (!slidePaths.length) throw Error("No slides found in PPTX.");

  const slides = [];
  for (let i = 0; i < Math.min(slidePaths.length, 100); i++) {
    const path = slidePaths[i];
    const xml = await zip.extract(path).catch(() => null);
    if (!xml) continue;
    const doc = parseXml(xml);
    if (!doc) continue;
    const file = path.split("/").pop();
    const sRels = await parseRels(zip, `ppt/slides/_rels/${file}.rels`, "ppt/slides");
    const blocks = [];
    for (const sp of byLocal(doc, "sp")) {
      const paras = byLocal(sp, "p").map((p) => {
        const lvl = Number(directLocal(p, "pPr")[0]?.getAttribute("lvl") || 0);
        const txt = byLocal(p, "t").map((t) => t.textContent).join("").trim();
        return txt ? { txt, lvl } : null;
      }).filter(Boolean);
      if (paras.length) blocks.push({ type: "text", paras });
    }
    for (const tbl of byLocal(doc, "tbl")) {
      const rows = directLocal(tbl, "tr").map((tr) =>
        directLocal(tr, "tc").map((tc) => byLocal(tc, "t").map((t) => t.textContent).join("").trim())
      );
      if (rows.length) blocks.push({ type: "table", rows });
    }
    const images = [];
    for (const blip of byLocal(doc, "blip")) {
      const rId = attrLocal(blip, "embed");
      const mediaPath = rId ? sRels.get(rId) : null;
      const mime = mediaPath ? MEDIA_MIMES[fileExtension(mediaPath)] : null;
      if (mediaPath && mime?.startsWith("image/")) {
        const raw = await zip.extract(mediaPath).catch(() => null);
        if (raw) images.push(makeBlobUrl(raw, mime, signal));
      }
    }
    let notes = "";
    for (const target of sRels.values()) {
      if (target.includes("notesSlide")) {
        const nXml = await zip.extract(target).catch(() => null);
        const nDoc = nXml ? parseXml(nXml) : null;
        if (nDoc) {
          notes = byLocal(nDoc, "t").map((t) => t.textContent).join(" ").trim();
        }
      }
    }
    slides.push({ num: i + 1, blocks, images, notes });
  }
  return buildSlidesDeckView(slides, "Presentation");
}

function buildSlidesDeckView(slides, label) {
  const wrap = el("div", "fp-slides-wrap");
  const bar = el("div", "fp-toolbar");
  let idx = 0;
  const prev = el("button", "fp-chip-btn", "← Prev");
  const next = el("button", "fp-chip-btn", "Next →");
  const allBtn = el("button", "fp-chip-btn", "All slides");
  prev.type = next.type = allBtn.type = "button";
  const counter = el("span", "fp-stat");
  bar.append(prev, counter, next, allBtn);
  const stage = el("div", "fp-slides-stage");
  wrap.append(bar, stage);

  const renderCard = (s) => {
    const card = el("article", "fp-slide-card");
    card.append(el("div", "fp-slide-num", `Slide ${s.num} of ${slides.length}`));
    s.blocks.forEach((b, bi) => {
      if (b.type === "text") {
        b.paras.forEach((p, pi) => {
          if (bi === 0 && pi === 0) card.append(el("h3", "fp-slide-title", p.txt));
          else {
            const line = el("p", "fp-slide-bullet", p.txt);
            if (p.lvl > 0) line.style.paddingLeft = (p.lvl * 18) + "px";
            card.append(line);
          }
        });
      } else if (b.type === "table") {
        card.append(buildGridView(b.rows[0], b.rows.slice(1), { searchable: false, sortable: false }));
      }
    });
    for (const url of s.images || []) {
      const img = document.createElement("img");
      img.src = url;
      img.alt = `Slide ${s.num} graphic`;
      img.className = "fp-inline-img";
      card.append(img);
    }
    if (s.notes) {
      const det = document.createElement("details");
      det.className = "fp-slide-notes";
      det.append(el("summary", "", "Speaker notes"), el("p", "", s.notes));
      card.append(det);
    }
    return card;
  };

  let showAll = false;
  const update = () => {
    allBtn.setAttribute("aria-pressed", String(showAll));
    prev.disabled = showAll || idx <= 0;
    next.disabled = showAll || idx >= slides.length - 1;
    counter.textContent = showAll ? `${slides.length} slides` : `Slide ${idx + 1} / ${slides.length}`;
    stage.replaceChildren(...(showAll ? slides.map(renderCard) : [renderCard(slides[idx])]));
  };
  prev.onclick = () => { if (idx > 0) { idx--; update(); } };
  next.onclick = () => { if (idx < slides.length - 1) { idx++; update(); } };
  allBtn.onclick = () => { showAll = !showAll; update(); };
  update();
  return { node: wrap, stats: `${label} · ${slides.length} slide${slides.length === 1 ? "" : "s"}` };
}

async function buildOdfView(bytes, kind) {
  const zip = parseZipBuffer(bytes);
  if (!zip) throw Error("Not a valid OpenDocument archive.");
  const xml = await zip.extract("content.xml");
  if (!xml) throw Error("Missing content.xml in OpenDocument file.");
  const doc = parseXml(xml);
  if (!doc) throw Error("Could not parse OpenDocument XML.");

  if (kind === "ods") {
    const sheets = [];
    for (const tbl of byLocal(doc, "table").slice(0, 24)) {
      const name = attrLocal(tbl, "name") || `Sheet ${sheets.length + 1}`;
      const rows = [];
      for (const tr of directLocal(tbl, "table-row").slice(0, 2000)) {
        const cells = [];
        for (const tc of directLocal(tr, "table-cell")) {
          const rep = Math.min(Number(attrLocal(tc, "number-columns-repeated") || 1), 64);
          const txt = byLocal(tc, "p").map((p) => p.textContent).join("\n").trim();
          if (!txt && cells.length > 50) break;
          for (let r = 0; r < rep && cells.length < 100; r++) cells.push(txt);
        }
        while (cells.length && !cells[cells.length - 1]) cells.pop();
        if (cells.length) rows.push(cells);
      }
      sheets.push({ name, rows });
    }
    return buildTabbedSheetsView(sheets, "OpenDocument Spreadsheet");
  }

  if (kind === "odp") {
    const slides = byLocal(doc, "page").slice(0, 100).map((page, i) => {
      const paras = byLocal(page, "p").map((p) => p.textContent.trim()).filter(Boolean).map((txt) => ({ txt, lvl: 0 }));
      return { num: i + 1, blocks: paras.length ? [{ type: "text", paras }] : [], images: [], notes: "" };
    });
    if (!slides.length) throw Error("No slides found in ODP.");
    return buildSlidesDeckView(slides, "OpenDocument Presentation");
  }

  // ODT text document
  const wrap = el("div", "fp-doc");
  const body = byLocal(doc, "text")[0] || doc.documentElement;
  let count = 0;
  for (const child of body.children) {
    if (child.localName === "h") {
      const lvl = Math.min(6, Math.max(1, Number(attrLocal(child, "outline-level") || 2)));
      const txt = child.textContent.trim();
      if (txt) { wrap.append(el("h" + lvl, "", txt)); count++; }
    } else if (child.localName === "p") {
      const txt = child.textContent.trim();
      if (txt) { wrap.append(el("p", "", txt)); count++; }
    } else if (child.localName === "list") {
      const ul = document.createElement("ul");
      for (const item of byLocal(child, "list-item")) {
        const txt = item.textContent.trim();
        if (txt) ul.append(el("li", "", txt));
      }
      if (ul.childNodes.length) { wrap.append(ul); count++; }
    } else if (child.localName === "table") {
      const rows = directLocal(child, "table-row").map((tr) =>
        directLocal(tr, "table-cell").map((tc) => tc.textContent.trim())
      ).filter((r) => r.length);
      if (rows.length) wrap.append(buildGridView(rows[0], rows.slice(1), { searchable: false, sortable: false }));
    }
  }
  return { node: wrap, stats: `OpenDocument · ${count} block${count === 1 ? "" : "s"}` };
}

function projectSafeDom(srcNode, outParent, resolveImage) {
  const ALLOWED = new Set(["H1", "H2", "H3", "H4", "H5", "H6", "P", "BLOCKQUOTE", "UL", "OL", "LI", "PRE", "CODE", "STRONG", "B", "EM", "I", "BR", "HR", "TABLE", "THEAD", "TBODY", "TR", "TH", "TD", "DIV", "SECTION", "ARTICLE", "SPAN", "FIGCAPTION", "FIGURE"]);
  for (const child of srcNode.childNodes) {
    if (child.nodeType === Node.TEXT_NODE) {
      outParent.append(document.createTextNode(child.nodeValue));
    } else if (child.nodeType === Node.ELEMENT_NODE) {
      const tag = child.tagName.toUpperCase();
      if (["SCRIPT", "STYLE", "IFRAME", "OBJECT", "EMBED", "FORM", "NAV", "SVG"].includes(tag)) continue;
      if (tag === "IMG") {
        const url = resolveImage?.(child.getAttribute("src") || "");
        if (url) {
          const img = document.createElement("img");
          img.src = url;
          img.alt = child.getAttribute("alt") || "Book illustration";
          img.className = "fp-inline-img";
          outParent.append(img);
        }
        continue;
      }
      if (ALLOWED.has(tag)) {
        const clone = document.createElement(tag.toLowerCase());
        projectSafeDom(child, clone, resolveImage);
        outParent.append(clone);
      } else {
        projectSafeDom(child, outParent, resolveImage);
      }
    }
  }
}

async function buildEpubView(bytes, signal) {
  const zip = parseZipBuffer(bytes);
  if (!zip) throw Error("Not a valid EPUB package.");
  const contXml = await zip.extract("META-INF/container.xml");
  if (!contXml) throw Error("Missing META-INF/container.xml.");
  const contDoc = parseXml(contXml);
  const opfPath = contDoc ? byLocal(contDoc, "rootfile")[0]?.getAttribute("full-path") : "";
  if (!opfPath) throw Error("Missing OPF rootfile path.");
  const opfBytes = await zip.extract(opfPath);
  const opfDoc = opfBytes ? parseXml(opfBytes) : null;
  if (!opfDoc) throw Error("Could not parse EPUB OPF metadata.");
  const opfDir = opfPath.includes("/") ? opfPath.slice(0, opfPath.lastIndexOf("/")) : "";
  const title = byLocal(opfDoc, "title")[0]?.textContent?.trim() || "EPUB Book";
  const author = byLocal(opfDoc, "creator")[0]?.textContent?.trim() || "";
  const manifest = new Map();
  for (const item of byLocal(opfDoc, "item")) {
    const id = item.getAttribute("id"), href = item.getAttribute("href");
    if (id && href) manifest.set(id, resolveRelPath(opfDir, href));
  }
  const spine = byLocal(opfDoc, "itemref")
    .map((ref) => manifest.get(ref.getAttribute("idref")))
    .filter((p) => p && zip.byName.has(p));
  if (!spine.length) throw Error("EPUB spine has no readable chapters.");

  const wrap = el("div", "fp-slides-wrap");
  const bar = el("div", "fp-toolbar");
  const prev = el("button", "fp-chip-btn", "← Prev");
  const next = el("button", "fp-chip-btn", "Next →");
  prev.type = next.type = "button";
  const select = document.createElement("select");
  select.className = "fp-select";
  select.setAttribute("aria-label", "Select chapter");
  spine.forEach((p, i) => select.append(new Option(`Chapter ${i + 1}: ${p.split("/").pop()}`, String(i))));
  bar.append(prev, select, next);
  const reader = el("div", "fp-doc fp-epub-reader");
  wrap.append(bar, reader);

  const imgCache = new Map();
  let cur = 0;
  const openChapter = async (idx) => {
    cur = Math.max(0, Math.min(spine.length - 1, idx));
    select.value = String(cur);
    prev.disabled = cur === 0;
    next.disabled = cur >= spine.length - 1;
    reader.replaceChildren(el("p", "fp-note", "Loading chapter…"));
    const chapPath = spine[cur];
    const chapDir = chapPath.includes("/") ? chapPath.slice(0, chapPath.lastIndexOf("/")) : "";
    const raw = await zip.extract(chapPath);
    const parsed = new DOMParser().parseFromString(decodeUtf8(raw), "text/html");
    // Preload any referenced images inside this chapter
    for (const img of parsed.querySelectorAll("img")) {
      const target = resolveRelPath(chapDir, img.getAttribute("src") || "");
      if (target && !imgCache.has(target)) {
        const mime = MEDIA_MIMES[fileExtension(target)];
        if (mime?.startsWith("image/")) {
          const imgBytes = await zip.extract(target).catch(() => null);
          if (imgBytes) imgCache.set(target, makeBlobUrl(imgBytes, mime, signal));
        }
      }
    }
    const content = el("div", "fp-epub-chapter");
    projectSafeDom(parsed.body || parsed.documentElement, content, (src) => imgCache.get(resolveRelPath(chapDir, src)));
    reader.replaceChildren(content);
    reader.scrollTop = 0;
  };
  prev.onclick = () => openChapter(cur - 1);
  next.onclick = () => openChapter(cur + 1);
  select.onchange = () => openChapter(Number(select.value));
  await openChapter(0);
  return { node: wrap, stats: [title, author, `${spine.length} chapters`].filter(Boolean).join(" · ") };
}

function buildRtfView(source) {
  // Lightweight RTF text/paragraph extractor with Unicode & hex escape decoding.
  const SKIP_GROUPS = new Set(["fonttbl", "colortbl", "stylesheet", "info", "pict", "header", "footer", "object", "datastore", "themedata", "colorschememapping"]);
  const stack = [{ skip: false, uc: 1 }];
  let out = "", i = 0;
  while (i < source.length) {
    const ch = source[i];
    const top = stack[stack.length - 1];
    if (ch === "{") {
      stack.push({ skip: top.skip, uc: top.uc });
      i++;
    } else if (ch === "}") {
      if (stack.length > 1) stack.pop();
      i++;
    } else if (ch === "\\") {
      i++;
      if (i >= source.length) break;
      const next = source[i];
      if (next === "'" && i + 2 < source.length) {
        const code = parseInt(source.slice(i + 1, i + 3), 16);
        if (!top.skip && !Number.isNaN(code)) out += String.fromCharCode(code);
        i += 3;
      } else if (next === "*" ) {
        top.skip = true;
        i++;
      } else if (next === "\\" || next === "{" || next === "}") {
        if (!top.skip) out += next;
        i++;
      } else if (next === "~") {
        if (!top.skip) out += "\u00a0";
        i++;
      } else if (next === "\n" || next === "\r") {
        if (!top.skip) out += "\n";
        i++;
      } else {
        let word = "";
        while (i < source.length && /[a-zA-Z]/.test(source[i])) word += source[i++];
        let param = "";
        if (source[i] === "-") param += source[i++];
        while (i < source.length && /\d/.test(source[i])) param += source[i++];
        if (source[i] === " ") i++;
        if (SKIP_GROUPS.has(word)) top.skip = true;
        else if (word === "uc" && param) top.uc = Math.max(0, Number(param));
        else if (!top.skip) {
          if (word === "par" || word === "line") out += "\n";
          else if (word === "tab") out += "\t";
          else if (word === "u" && param) {
            let cp = Number(param);
            if (cp < 0) cp += 65536;
            out += String.fromCodePoint(cp);
            // Skip uc replacement chars
            for (let s = 0; s < top.uc && i < source.length; s++) {
              if (source[i] === "\\" && source[i + 1] === "'") i += 4;
              else if (source[i] !== "{" && source[i] !== "}") i++;
            }
          }
        }
      }
    } else if (ch === "\r" || ch === "\n") {
      i++;
    } else {
      if (!top.skip) out += ch;
      i++;
    }
  }
  const wrap = el("div", "fp-doc");
  const paras = out.split(/\n+/).map((p) => p.trim()).filter(Boolean);
  paras.forEach((p) => wrap.append(el("p", "", p)));
  if (!paras.length) wrap.append(el("p", "fp-note", "No readable text found in RTF."));
  return { node: wrap, stats: `RTF · ${paras.length} paragraph${paras.length === 1 ? "" : "s"}` };
}

// ── Subtitles (.srt, .vtt, .lrc) ───────────────────────────────────────────
function buildSubtitleView(source, ext) {
  const cues = [];
  if (ext === "lrc") {
    for (const line of source.split(/\r?\n/)) {
      const m = line.match(/^\[(\d{1,2}:\d{2}(?:\.\d{1,3})?)\]\s*(.*)$/);
      if (m) cues.push({ time: m[1], text: m[2] });
    }
  } else {
    const blocks = source.replace(/\r\n/g, "\n").replace(/^WEBVTT[^\n]*\n+/, "").split(/\n\n+/);
    for (const block of blocks) {
      const lines = block.split("\n").map((l) => l.trim()).filter(Boolean);
      const tIdx = lines.findIndex((l) => l.includes("-->"));
      if (tIdx >= 0) {
        cues.push({ time: lines[tIdx], text: lines.slice(tIdx + 1).join("\n").replace(/<[^>]+>/g, "") });
      }
    }
  }
  const wrap = el("div", "fp-list-wrap");
  const bar = el("div", "fp-toolbar");
  const search = document.createElement("input");
  search.type = "search";
  search.className = "fp-search";
  search.placeholder = "Filter cues…";
  const stat = el("span", "fp-stat", `${cues.length} cues`);
  bar.append(search, stat);
  const list = el("div", "fp-cues");
  wrap.append(bar, list);
  const render = () => {
    const q = search.value.trim().toLowerCase();
    const shown = q ? cues.filter((c) => c.text.toLowerCase().includes(q) || c.time.toLowerCase().includes(q)) : cues;
    const frag = document.createDocumentFragment();
    for (const c of shown.slice(0, 1000)) {
      const row = el("div", "fp-cue");
      row.append(el("span", "fp-cue-time", c.time), el("span", "fp-cue-text", c.text));
      frag.append(row);
    }
    list.replaceChildren(frag);
    stat.textContent = `${shown.length} of ${cues.length} cues`;
  };
  search.oninput = render;
  render();
  return { node: wrap, stats: `${cues.length} cues` };
}

// ── iCalendar (.ics) & vCard (.vcf) ────────────────────────────────────────
function unfoldIcal(source) {
  return source.replace(/\r\n/g, "\n").replace(/\n[ \t]/g, "").split("\n");
}

function formatIcalDate(raw) {
  const m = String(raw || "").match(/^(\d{4})(\d{2})(\d{2})(?:T(\d{2})(\d{2})(\d{2})(Z)?)?$/);
  if (!m) return raw || "";
  const d = `${m[1]}-${m[2]}-${m[3]}`;
  return m[4] ? `${d} ${m[4]}:${m[5]}${m[7] ? " UTC" : ""}` : d;
}

function buildCalendarView(source) {
  const events = [];
  let cur = null;
  for (const line of unfoldIcal(source)) {
    if (line === "BEGIN:VEVENT") cur = {};
    else if (line === "END:VEVENT" && cur) { events.push(cur); cur = null; }
    else if (cur && line.includes(":")) {
      const idx = line.indexOf(":");
      const key = line.slice(0, idx).split(";")[0].toUpperCase();
      const val = line.slice(idx + 1).replace(/\\n/g, "\n").replace(/\\,/g, ",").replace(/\\;/g, ";");
      cur[key] = val;
    }
  }
  const wrap = el("div", "fp-cards");
  if (!events.length) wrap.append(el("p", "fp-note", "No VEVENT entries found."));
  for (const ev of events.slice(0, 200)) {
    const card = el("article", "fp-card");
    card.append(el("h3", "", ev.SUMMARY || "Untitled Event"));
    const when = [formatIcalDate(ev.DTSTART), formatIcalDate(ev.DTEND)].filter(Boolean).join(" → ");
    if (when) card.append(el("div", "fp-card-meta", when));
    if (ev.LOCATION) card.append(el("div", "fp-card-meta", "Location: " + ev.LOCATION));
    if (ev.ORGANIZER) card.append(el("div", "fp-card-meta", "Organizer: " + ev.ORGANIZER.replace(/^mailto:/i, "")));
    if (ev.DESCRIPTION) card.append(el("p", "fp-card-body", ev.DESCRIPTION));
    wrap.append(card);
  }
  return { node: wrap, stats: `${events.length} event${events.length === 1 ? "" : "s"}` };
}

function buildVcardView(source) {
  const cards = [];
  let cur = null;
  for (const line of unfoldIcal(source)) {
    if (line.toUpperCase() === "BEGIN:VCARD") cur = { emails: [], tels: [] };
    else if (line.toUpperCase() === "END:VCARD" && cur) { cards.push(cur); cur = null; }
    else if (cur && line.includes(":")) {
      const idx = line.indexOf(":");
      const key = line.slice(0, idx).split(";")[0].toUpperCase();
      const val = line.slice(idx + 1).trim();
      if (key === "FN") cur.name = val;
      else if (key === "ORG") cur.org = val.replace(/;/g, " · ");
      else if (key === "TITLE") cur.title = val;
      else if (key === "EMAIL") cur.emails.push(val);
      else if (key === "TEL") cur.tels.push(val);
      else if (key === "URL") cur.url = val;
      else if (key === "ADR") cur.adr = val.split(";").filter(Boolean).join(", ");
    }
  }
  const wrap = el("div", "fp-cards");
  if (!cards.length) wrap.append(el("p", "fp-note", "No vCard contacts found."));
  for (const c of cards.slice(0, 200)) {
    const card = el("article", "fp-card");
    card.append(el("h3", "", c.name || "Contact"));
    if (c.title || c.org) card.append(el("div", "fp-card-meta", [c.title, c.org].filter(Boolean).join(" · ")));
    c.emails.forEach((e) => card.append(el("div", "fp-card-meta", "Email: " + e)));
    c.tels.forEach((t) => card.append(el("div", "fp-card-meta", "Phone: " + t)));
    if (c.adr) card.append(el("div", "fp-card-meta", "Address: " + c.adr));
    if (c.url) card.append(el("div", "fp-card-meta", "URL: " + c.url));
    wrap.append(card);
  }
  return { node: wrap, stats: `${cards.length} contact${cards.length === 1 ? "" : "s"}` };
}

// ── Font Specimen Viewer (.ttf, .otf, .woff, .woff2) ───────────────────────
async function buildFontView(bytes, name, signal) {
  const family = "AcePreviewFont_" + Math.random().toString(36).slice(2, 8);
  const face = new FontFace(family, bytes.slice().buffer);
  await face.load();
  document.fonts.add(face);
  signal?.addEventListener("abort", () => { try { document.fonts.delete(face); } catch {} }, { once: true });

  const wrap = el("div", "fp-font-wrap");
  const bar = el("div", "fp-toolbar");
  const input = document.createElement("input");
  input.type = "text";
  input.className = "fp-search";
  input.value = "The quick brown fox jumps over the lazy dog — 0123456789";
  input.setAttribute("aria-label", "Sample text");
  bar.append(input);
  const body = el("div", "fp-font-samples");
  const samples = [];
  for (const sz of [44, 30, 20, 15]) {
    const row = el("div", "fp-font-row");
    row.append(el("small", "fp-stat", sz + "px"));
    const sample = el("div", "fp-font-line", input.value);
    sample.style.fontFamily = `"${family}", sans-serif`;
    sample.style.fontSize = sz + "px";
    row.append(sample);
    body.append(row);
    samples.push(sample);
  }
  const charset = el("div", "fp-font-charset", "ABCDEFGHIJKLMNOPQRSTUVWXYZ\nabcdefghijklmnopqrstuvwxyz\n0123456789 !@#$%^&*()_+-=[]{}|;:',.<>?/");
  charset.style.fontFamily = `"${family}", sans-serif`;
  body.append(charset);
  input.oninput = () => samples.forEach((s) => { s.textContent = input.value || name; });
  wrap.append(bar, body);
  return { node: wrap, stats: `Font specimen · ${fileExtension(name).toUpperCase()}` };
}

// ── 3D Model Viewer (.stl, .obj, .ply) on 2D Canvas ────────────────────────
function parseStl(bytes) {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  if (bytes.byteLength >= 84) {
    const count = view.getUint32(80, true);
    if (count > 0 && 84 + count * 50 === bytes.byteLength) {
      const tris = [];
      let off = 84;
      const step = Math.max(1, Math.ceil(count / 12000));
      for (let i = 0; i < count; i++, off += 50) {
        if (i % step !== 0) continue;
        tris.push([
          [view.getFloat32(off + 12, true), view.getFloat32(off + 16, true), view.getFloat32(off + 20, true)],
          [view.getFloat32(off + 24, true), view.getFloat32(off + 28, true), view.getFloat32(off + 32, true)],
          [view.getFloat32(off + 36, true), view.getFloat32(off + 40, true), view.getFloat32(off + 44, true)],
        ]);
      }
      return { tris, totalTris: count, format: "Binary STL" };
    }
  }
  // ASCII STL
  const text = decodeUtf8(bytes);
  const verts = [];
  const re = /vertex\s+([+-]?\d*\.?\d+(?:[eE][+-]?\d+)?)\s+([+-]?\d*\.?\d+(?:[eE][+-]?\d+)?)\s+([+-]?\d*\.?\d+(?:[eE][+-]?\d+)?)/g;
  let m;
  while ((m = re.exec(text)) !== null) verts.push([Number(m[1]), Number(m[2]), Number(m[3])]);
  const totalTris = Math.floor(verts.length / 3);
  const step = Math.max(1, Math.ceil(totalTris / 12000));
  const tris = [];
  for (let i = 0; i < totalTris; i += step) {
    tris.push([verts[i * 3], verts[i * 3 + 1], verts[i * 3 + 2]]);
  }
  return { tris, totalTris, format: "ASCII STL" };
}

function parseObj(bytes) {
  const verts = [], faces = [];
  for (const line of decodeUtf8(bytes).split(/\r?\n/)) {
    const t = line.trim();
    if (t.startsWith("v ")) {
      const p = t.split(/\s+/);
      if (p.length >= 4) verts.push([Number(p[1]), Number(p[2]), Number(p[3])]);
    } else if (t.startsWith("f ")) {
      const idxs = t.slice(2).trim().split(/\s+/).map((tok) => {
        const raw = parseInt(tok.split("/")[0], 10);
        return raw < 0 ? verts.length + raw : raw - 1;
      }).filter((i) => i >= 0 && i < verts.length);
      for (let i = 1; i + 1 < idxs.length; i++) faces.push([idxs[0], idxs[i], idxs[i + 1]]);
    }
  }
  const step = Math.max(1, Math.ceil(faces.length / 12000));
  const tris = [];
  for (let i = 0; i < faces.length; i += step) {
    const [a, b, c] = faces[i];
    tris.push([verts[a], verts[b], verts[c]]);
  }
  return { tris, totalTris: faces.length, verts: verts.length, format: "OBJ" };
}

function parsePly(bytes) {
  const text = decodeUtf8(bytes);
  const endHeader = text.indexOf("end_header");
  if (endHeader < 0) return { tris: [], totalTris: 0, format: "PLY" };
  const header = text.slice(0, endHeader);
  if (!/format\s+ascii/i.test(header)) throw Error("Binary PLY preview is not supported; save the file to open locally.");
  const vCount = Number(header.match(/element\s+vertex\s+(\d+)/)?.[1] || 0);
  const fCount = Number(header.match(/element\s+face\s+(\d+)/)?.[1] || 0);
  const bodyLines = text.slice(text.indexOf("\n", endHeader) + 1).split(/\r?\n/).filter((l) => l.trim());
  const verts = [];
  for (let i = 0; i < Math.min(vCount, bodyLines.length); i++) {
    const p = bodyLines[i].trim().split(/\s+/);
    verts.push([Number(p[0]), Number(p[1]), Number(p[2])]);
  }
  const faces = [];
  for (let i = vCount; i < Math.min(vCount + fCount, bodyLines.length); i++) {
    const p = bodyLines[i].trim().split(/\s+/).map(Number);
    const n = p[0];
    for (let k = 1; k + 1 < n; k++) {
      const a = p[1], b = p[1 + k], c = p[2 + k];
      if (verts[a] && verts[b] && verts[c]) faces.push([a, b, c]);
    }
  }
  const step = Math.max(1, Math.ceil(faces.length / 12000));
  const tris = [];
  for (let i = 0; i < faces.length; i += step) {
    tris.push([verts[faces[i][0]], verts[faces[i][1]], verts[faces[i][2]]]);
  }
  return { tris, totalTris: faces.length, verts: verts.length, format: "ASCII PLY" };
}

function build3dView(bytes, ext) {
  const mesh = ext === "stl" ? parseStl(bytes) : ext === "obj" ? parseObj(bytes) : parsePly(bytes);
  if (!mesh.tris.length) throw Error(`Could not find 3D triangles in ${ext.toUpperCase()} file.`);
  let minX = Infinity, maxX = -Infinity, minY = Infinity, maxY = -Infinity, minZ = Infinity, maxZ = -Infinity;
  for (const t of mesh.tris) {
    for (const [x, y, z] of t) {
      if (x < minX) minX = x; if (x > maxX) maxX = x;
      if (y < minY) minY = y; if (y > maxY) maxY = y;
      if (z < minZ) minZ = z; if (z > maxZ) maxZ = z;
    }
  }
  const cx = (minX + maxX) / 2, cy = (minY + maxY) / 2, cz = (minZ + maxZ) / 2;
  const radius = Math.max(Math.hypot(maxX - minX, maxY - minY, maxZ - minZ) / 2, 1e-6);
  const normTris = mesh.tris.map((t) => t.map(([x, y, z]) => [(x - cx) / radius, (y - cy) / radius, (z - cz) / radius]));

  const wrap = el("div", "fp-3d-wrap");
  const bar = el("div", "fp-toolbar");
  const wireBtn = el("button", "fp-chip-btn", "Wireframe");
  const resetBtn = el("button", "fp-chip-btn", "Reset view");
  wireBtn.type = resetBtn.type = "button";
  wireBtn.setAttribute("aria-pressed", "false");
  const stat = el("span", "fp-stat", `${mesh.format} · ${mesh.totalTris.toLocaleString()} tris · drag to orbit`);
  bar.append(wireBtn, resetBtn, stat);

  const canvas = document.createElement("canvas");
  canvas.className = "fp-3d-canvas";
  canvas.setAttribute("aria-label", "Interactive 3D model preview");
  wrap.append(bar, canvas);

  let rotX = -0.45, rotY = 0.65, zoom = 1, wireframe = false, dragging = false, lx = 0, ly = 0;
  const draw = () => {
    const rect = canvas.getBoundingClientRect();
    const w = Math.max(280, Math.round(rect.width || 600));
    const h = Math.max(240, Math.round(rect.height || 420));
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    if (canvas.width !== w * dpr || canvas.height !== h * dpr) {
      canvas.width = w * dpr;
      canvas.height = h * dpr;
    }
    const ctx = canvas.getContext("2d");
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, w, h);
    const sx = Math.sin(rotX), cxR = Math.cos(rotX), sy = Math.sin(rotY), cyR = Math.cos(rotY);
    const scale = Math.min(w, h) * 0.42 * zoom;
    const projected = [];
    for (const tri of normTris) {
      const p = tri.map(([x, y, z]) => {
        const x1 = x * cyR + z * sy;
        const z1 = -x * sy + z * cyR;
        const y2 = y * cxR - z1 * sx;
        const z2 = y * sx + z1 * cxR;
        const persp = 3.2 / (3.2 - z2 * 0.6);
        return [w / 2 + x1 * scale * persp, h / 2 - y2 * scale * persp, z2];
      });
      const ux = p[1][0] - p[0][0], uy = p[1][1] - p[0][1], uz = p[1][2] - p[0][2];
      const vx = p[2][0] - p[0][0], vy = p[2][1] - p[0][1], vz = p[2][2] - p[0][2];
      const nx = uy * vz - uz * vy, ny = uz * vx - ux * vz, nz = ux * vy - uy * vx;
      const nLen = Math.hypot(nx, ny, nz) || 1;
      const shade = Math.max(0.18, Math.min(1, Math.abs((nx * 0.35 - ny * 0.55 + nz * 0.75) / nLen)));
      projected.push({ p, z: (p[0][2] + p[1][2] + p[2][2]) / 3, shade });
    }
    projected.sort((a, b) => a.z - b.z);
    for (const item of projected) {
      const [a, b, c] = item.p;
      ctx.beginPath();
      ctx.moveTo(a[0], a[1]);
      ctx.lineTo(b[0], b[1]);
      ctx.lineTo(c[0], c[1]);
      ctx.closePath();
      if (wireframe) {
        ctx.strokeStyle = "rgba(96, 195, 255, 0.75)";
        ctx.lineWidth = 0.8;
        ctx.stroke();
      } else {
        const l = Math.round(32 + item.shade * 42);
        ctx.fillStyle = `hsl(202, 58%, ${l}%)`;
        ctx.fill();
        ctx.strokeStyle = `hsl(202, 40%, ${Math.max(18, l - 12)}%)`;
        ctx.lineWidth = 0.4;
        ctx.stroke();
      }
    }
  };

  canvas.onpointerdown = (e) => { dragging = true; lx = e.clientX; ly = e.clientY; canvas.setPointerCapture?.(e.pointerId); };
  canvas.onpointermove = (e) => {
    if (!dragging) return;
    rotY += (e.clientX - lx) * 0.01;
    rotX += (e.clientY - ly) * 0.01;
    lx = e.clientX; ly = e.clientY;
    draw();
  };
  canvas.onpointerup = canvas.onpointercancel = () => { dragging = false; };
  canvas.onwheel = (e) => {
    e.preventDefault();
    zoom = Math.max(0.35, Math.min(3.5, zoom * (e.deltaY > 0 ? 0.9 : 1.1)));
    draw();
  };
  wireBtn.onclick = () => { wireframe = !wireframe; wireBtn.setAttribute("aria-pressed", String(wireframe)); draw(); };
  resetBtn.onclick = () => { rotX = -0.45; rotY = 0.65; zoom = 1; draw(); };
  requestAnimationFrame(draw);
  return { node: wrap, stats: `${mesh.format} · ${mesh.totalTris.toLocaleString()} tris` };
}

// ── Simple Offline Diagram Preview (.mmd, .mermaid, .dot, .gv) ─────────────
function buildDiagramView(source, ext) {
  const nodes = new Map();
  const edges = [];
  const addNode = (id, label) => {
    if (!id) return;
    const prev = nodes.get(id);
    if (!prev || (label && label !== id)) nodes.set(id, label || prev || id);
  };
  if (ext === "dot" || ext === "gv") {
    const re = /(?:"([^"]+)"|([A-Za-z0-9_]+))\s*-[->]\s*(?:"([^"]+)"|([A-Za-z0-9_]+))(?:\s*\[[^\]]*label\s*=\s*"([^"]+)"[^\]]*\])?/g;
    let m;
    while ((m = re.exec(source)) !== null && edges.length < 120) {
      const a = m[1] || m[2], b = m[3] || m[4];
      addNode(a, a); addNode(b, b);
      edges.push({ from: a, to: b, label: m[5] || "" });
    }
  } else {
    for (const line of source.split(/\r?\n/)) {
      const m = line.match(/([A-Za-z0-9_]+)(?:\["?([^"\]]+)"?\]|\("?([^")]+)"?\)|\{([^}]+)\})?\s*(?:--+>|==+>|-\.+->|-->|--)\s*(?:\|([^|]+)\|\s*)?([A-Za-z0-9_]+)(?:\["?([^"\]]+)"?\]|\("?([^")]+)"?\)|\{([^}]+)\})?/);
      if (m && edges.length < 120) {
        addNode(m[1], m[2] || m[3] || m[4] || m[1]);
        addNode(m[6], m[7] || m[8] || m[9] || m[6]);
        edges.push({ from: m[1], to: m[6], label: (m[5] || "").trim() });
      }
    }
  }
  if (!nodes.size) return null;
  // Layered BFS topological layout
  const ids = Array.from(nodes.keys());
  const indeg = new Map(ids.map((id) => [id, 0]));
  const adj = new Map(ids.map((id) => [id, []]));
  edges.forEach((e) => { adj.get(e.from)?.push(e.to); indeg.set(e.to, (indeg.get(e.to) || 0) + 1); });
  const layer = new Map();
  const queue = ids.filter((id) => (indeg.get(id) || 0) === 0);
  if (!queue.length) queue.push(ids[0]);
  queue.forEach((id) => layer.set(id, 0));
  for (let q = 0; q < queue.length; q++) {
    const u = queue[q], l = layer.get(u) || 0;
    for (const v of adj.get(u) || []) {
      if (!layer.has(v)) { layer.set(v, l + 1); queue.push(v); }
    }
  }
  ids.forEach((id) => { if (!layer.has(id)) layer.set(id, 0); });
  const cols = new Map();
  for (const id of ids) {
    const l = layer.get(id);
    if (!cols.has(l)) cols.set(l, []);
    cols.get(l).push(id);
  }
  const boxW = 160, boxH = 44, gapX = 56, gapY = 26, pad = 24;
  const pos = new Map();
  let maxX = 400, maxY = 180;
  for (const [l, list] of cols) {
    list.forEach((id, row) => {
      const x = pad + l * (boxW + gapX);
      const y = pad + row * (boxH + gapY);
      pos.set(id, { x, y });
      maxX = Math.max(maxX, x + boxW + pad);
      maxY = Math.max(maxY, y + boxH + pad);
    });
  }
  const NS = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(NS, "svg");
  svg.setAttribute("viewBox", `0 0 ${maxX} ${maxY}`);
  svg.setAttribute("class", "fp-diagram-svg");
  svg.setAttribute("role", "img");
  svg.setAttribute("aria-label", "Diagram preview");
  for (const e of edges) {
    const a = pos.get(e.from), b = pos.get(e.to);
    if (!a || !b) continue;
    const line = document.createElementNS(NS, "line");
    line.setAttribute("x1", String(a.x + boxW));
    line.setAttribute("y1", String(a.y + boxH / 2));
    line.setAttribute("x2", String(b.x));
    line.setAttribute("y2", String(b.y + boxH / 2));
    line.setAttribute("class", "fp-diag-edge");
    svg.append(line);
    if (e.label) {
      const txt = document.createElementNS(NS, "text");
      txt.setAttribute("x", String((a.x + boxW + b.x) / 2));
      txt.setAttribute("y", String((a.y + b.y + boxH) / 2 - 4));
      txt.setAttribute("class", "fp-diag-elabel");
      txt.textContent = e.label.slice(0, 24);
      svg.append(txt);
    }
  }
  for (const [id, label] of nodes) {
    const { x, y } = pos.get(id);
    const rect = document.createElementNS(NS, "rect");
    rect.setAttribute("x", String(x));
    rect.setAttribute("y", String(y));
    rect.setAttribute("width", String(boxW));
    rect.setAttribute("height", String(boxH));
    rect.setAttribute("rx", "8");
    rect.setAttribute("class", "fp-diag-node");
    const txt = document.createElementNS(NS, "text");
    txt.setAttribute("x", String(x + boxW / 2));
    txt.setAttribute("y", String(y + boxH / 2 + 4));
    txt.setAttribute("class", "fp-diag-label");
    txt.textContent = label.length > 20 ? label.slice(0, 19) + "…" : label;
    svg.append(rect, txt);
  }
  const wrap = el("div", "fp-diagram-wrap");
  wrap.append(svg);
  return { node: wrap, stats: `${nodes.size} nodes · ${edges.length} edges` };
}

// ── PDF Multi-Page Viewer (Host-Rendered + Text + Graceful Fallback) ───────
export async function buildPdfViewer({ info, readPdf, readBytes, signal }) {
  const wrap = el("div", "fp-pdf-wrap");
  const bar = el("div", "fp-toolbar");
  const prev = el("button", "fp-chip-btn", "← Prev");
  const next = el("button", "fp-chip-btn", "Next →");
  prev.type = next.type = "button";
  const pageInput = document.createElement("input");
  pageInput.type = "number";
  pageInput.min = "1";
  pageInput.value = "1";
  pageInput.className = "fp-page-input";
  pageInput.setAttribute("aria-label", "Page number");
  const totalLabel = el("span", "fp-stat", "/ 1");
  const modePage = el("button", "fp-chip-btn", "Page");
  const modeText = el("button", "fp-chip-btn", "Text");
  modePage.type = modeText.type = "button";
  modePage.setAttribute("aria-pressed", "true");
  modeText.setAttribute("aria-pressed", "false");
  const zOut = el("button", "fp-chip-btn", "−");
  const zFit = el("button", "fp-chip-btn", "Fit");
  const zIn = el("button", "fp-chip-btn", "+");
  zOut.type = zFit.type = zIn.type = "button";
  bar.append(prev, pageInput, totalLabel, next, modePage, modeText, zOut, zFit, zIn);

  const stage = el("div", "fp-pdf-stage");
  const img = document.createElement("img");
  img.className = "fp-pdf-img";
  img.alt = "PDF page preview";
  const textPane = el("pre", "fp-pdf-text");
  textPane.hidden = true;
  const loader = el("p", "fp-note", "Rendering PDF page 1…");
  stage.append(loader, img, textPane);
  wrap.append(bar, stage);

  const pageCache = new Map();
  const textCache = new Map();
  signal?.addEventListener("abort", () => {
    for (const url of pageCache.values()) URL.revokeObjectURL(url);
    pageCache.clear();
  }, { once: true });

  let curPage = 1, totalPages = 1, showingText = false, zoom = 1;
  const applyZoom = (z) => {
    zoom = Math.max(0.5, Math.min(3, z));
    img.style.width = zoom === 1 ? "" : Math.round(zoom * 100) + "%";
  };
  zOut.onclick = () => applyZoom(zoom / 1.2);
  zFit.onclick = () => applyZoom(1);
  zIn.onclick = () => applyZoom(zoom * 1.2);

  const first = await readPdf(1, false);
  if (!first?.supported) {
    // Graceful fallback when host lacks pdftoppm
    const fallback = el("div", "fp-doc");
    fallback.append(el("h3", "", first?.title || info.name));
    const meta = [
      first?.pages ? `${first.pages} pages` : null,
      first?.author ? `Author: ${first.author}` : null,
      fileSize(info.size),
    ].filter(Boolean).join(" · ");
    fallback.append(el("p", "fp-note", meta + " — Host PDF rasterizer (pdftoppm) is not installed."));
    if (!window.AceNative && info.size <= 16 * MiB && readBytes) {
      const openBtn = el("button", "btn", "Open PDF in browser frame");
      openBtn.type = "button";
      openBtn.onclick = async () => {
        openBtn.disabled = true;
        try {
          const bytes = await readBytes();
          const frame = document.createElement("iframe");
          frame.title = "PDF preview";
          frame.className = "fp-pdf-frame";
          frame.src = makeBlobUrl(bytes, "application/pdf", signal);
          fallback.replaceChildren(frame);
        } catch (e) {
          openBtn.disabled = false;
          fallback.append(el("div", "fp-error-box", e.message || "Could not load PDF."));
        }
      };
      fallback.append(openBtn);
    }
    return { node: fallback, stats: first?.pages ? `PDF · ${first.pages} pages` : "PDF" };
  }

  totalPages = Math.max(1, Number(first.pages) || 1);
  pageInput.max = String(totalPages);
  totalLabel.textContent = `/ ${totalPages}`;
  if (first.data) {
    pageCache.set(1, makeBlobUrl(decodeBase64Bytes(first.data), first.mime || "image/jpeg", signal));
  }

  const showPage = async (n) => {
    curPage = Math.max(1, Math.min(totalPages, n));
    pageInput.value = String(curPage);
    prev.disabled = curPage <= 1;
    next.disabled = curPage >= totalPages;
    modePage.setAttribute("aria-pressed", String(!showingText));
    modeText.setAttribute("aria-pressed", String(showingText));
    zOut.hidden = zFit.hidden = zIn.hidden = showingText;
    if (showingText) {
      img.hidden = true;
      textPane.hidden = false;
      if (!textCache.has(curPage)) {
        loader.hidden = false;
        loader.textContent = `Extracting text from page ${curPage}…`;
        textPane.textContent = "";
        try {
          const res = await readPdf(curPage, true);
          textCache.set(curPage, res?.text?.trim() || "(No selectable text on this page.)");
        } catch (e) {
          textCache.set(curPage, e.message || "Could not extract page text.");
        }
      }
      loader.hidden = true;
      textPane.textContent = textCache.get(curPage);
    } else {
      textPane.hidden = true;
      if (!pageCache.has(curPage)) {
        img.hidden = true;
        loader.hidden = false;
        loader.textContent = `Rendering page ${curPage}…`;
        try {
          const res = await readPdf(curPage, false);
          if (res?.data) {
            pageCache.set(curPage, makeBlobUrl(decodeBase64Bytes(res.data), res.mime || "image/jpeg", signal));
          }
        } catch (e) {
          loader.textContent = e.message || "Could not render page.";
          return;
        }
      }
      loader.hidden = true;
      img.hidden = false;
      img.src = pageCache.get(curPage);
      img.alt = `${info.name} — page ${curPage} of ${totalPages}`;
    }
    stage.scrollTop = 0;
  };

  prev.onclick = () => showPage(curPage - 1);
  next.onclick = () => showPage(curPage + 1);
  pageInput.onchange = () => showPage(Number(pageInput.value) || 1);
  modePage.onclick = () => { showingText = false; showPage(curPage); };
  modeText.onclick = () => { showingText = true; showPage(curPage); };
  const onKey = (e) => {
    if (e.target === pageInput) return;
    if (e.key === "ArrowLeft") { e.preventDefault(); showPage(curPage - 1); }
    else if (e.key === "ArrowRight") { e.preventDefault(); showPage(curPage + 1); }
  };
  document.addEventListener("keydown", onKey, { signal });

  await showPage(1);
  const titleBits = [first.title, `${totalPages} page${totalPages === 1 ? "" : "s"}`].filter(Boolean).join(" · ");
  return { node: wrap, stats: titleBits };
}

// ── Media Preview inside File Dialog (Images / Audio / Video) ──────────────
function buildMediaView(bytes, name, kind, signal) {
  const ext = fileExtension(name);
  const mime = MEDIA_MIMES[ext] || (kind === "image" ? "image/png" : kind === "video" ? "video/mp4" : "audio/mpeg");
  const url = makeBlobUrl(bytes, mime, signal);
  const wrap = el("div", "fp-media-wrap");
  if (kind === "image") {
    const img = document.createElement("img");
    img.src = url;
    img.alt = name;
    img.className = "fp-media-img";
    wrap.append(img);
  } else if (kind === "video") {
    const vid = document.createElement("video");
    vid.src = url;
    vid.controls = true;
    vid.playsInline = true;
    vid.className = "fp-media-video";
    wrap.append(vid);
  } else {
    const aud = document.createElement("audio");
    aud.src = url;
    aud.controls = true;
    aud.className = "fp-media-audio";
    wrap.append(aud);
  }
  return { node: wrap, stats: `${ext.toUpperCase()} ${kind}` };
}

// ── Main Dispatcher ────────────────────────────────────────────────────────
// Returns { views: [{ id, label, node }], caption, sourceText?, copyLabel? }
export async function buildRichPreview({ kind, name, bytes, truncated = false, lineRange = null, signal }) {
  const ext = fileExtension(name);
  const suffix = truncated ? " · first 256 KiB" : "";

  if (kind === "markdown") {
    const source = decodeUtf8(bytes);
    const words = source.trim() ? source.trim().split(/\s+/).length : 0;
    return {
      views: [{ id: "preview", label: "Preview", node: renderSafeMarkdown(source) }],
      sourceText: source,
      copyLabel: "Copy Markdown",
      caption: `Markdown · ${words.toLocaleString()} words${suffix}`,
    };
  }

  if (kind === "svg") {
    const source = decodeUtf8(bytes);
    const { node, stats } = buildSvgView(source, signal);
    return {
      views: [{ id: "preview", label: "Preview", node }],
      sourceText: source,
      copyLabel: "Copy SVG",
      caption: stats + suffix,
    };
  }

  if (kind === "csv") {
    const source = decodeUtf8(bytes);
    const { node, stats } = buildCsvView(source, ext);
    return {
      views: [{ id: "table", label: "Table", node }],
      sourceText: source,
      copyLabel: "Copy " + ext.toUpperCase(),
      caption: `${ext.toUpperCase()} · ${stats}${suffix}`,
    };
  }

  if (kind === "json") {
    const source = decodeUtf8(bytes);
    const { node, mapNode, stats, pretty } = buildJsonView(source, ext);
    const views = mapNode
      ? [{ id: "map", label: "Map", node: mapNode }, { id: "tree", label: "Tree", node }]
      : [{ id: "tree", label: "Tree", node }];
    return {
      views,
      sourceText: source,
      copyLabel: "Copy JSON",
      copyText: pretty,
      caption: `${ext.toUpperCase()} · ${stats}${suffix}`,
    };
  }

  if (kind === "jsonl") {
    const source = decodeUtf8(bytes);
    const { node, stats } = buildJsonlView(source);
    return {
      views: [{ id: "records", label: "Records", node }],
      sourceText: source,
      copyLabel: "Copy JSONL",
      caption: `JSONL · ${stats}${suffix}`,
    };
  }

  if (kind === "xml") {
    const source = decodeUtf8(bytes);
    const { node, mapNode, stats } = buildXmlView(source, ext);
    const views = mapNode
      ? [{ id: "map", label: "Map", node: mapNode }, { id: "tree", label: "Tree", node }]
      : [{ id: "tree", label: "Tree", node }];
    return {
      views,
      sourceText: source,
      copyLabel: "Copy XML",
      caption: `${ext.toUpperCase()} · ${stats}${suffix}`,
    };
  }

  if (kind === "diff") {
    const source = decodeUtf8(bytes);
    const { node, stats } = buildDiffView(source);
    return {
      views: [{ id: "diff", label: "Diff", node }],
      sourceText: source,
      copyLabel: "Copy diff",
      caption: `Diff · ${stats}${suffix}`,
    };
  }

  if (kind === "ipynb") {
    const source = decodeUtf8(bytes);
    const { node, stats } = buildNotebookView(source);
    return {
      views: [{ id: "notebook", label: "Notebook", node }],
      sourceText: source,
      copyLabel: "Copy JSON",
      caption: `Notebook · ${stats}${suffix}`,
    };
  }

  if (kind === "docx") {
    const { node, stats } = await buildDocxView(bytes, signal);
    return { views: [{ id: "preview", label: "Document", node }], caption: stats };
  }

  if (kind === "xlsx") {
    const { node, stats } = await buildXlsxView(bytes);
    return { views: [{ id: "preview", label: "Sheets", node }], caption: stats };
  }

  if (kind === "pptx") {
    const { node, stats } = await buildPptxView(bytes, signal);
    return { views: [{ id: "preview", label: "Slides", node }], caption: stats };
  }

  if (kind === "odt" || kind === "ods" || kind === "odp") {
    const { node, stats } = await buildOdfView(bytes, kind);
    return { views: [{ id: "preview", label: "Preview", node }], caption: stats };
  }

  if (kind === "epub") {
    const { node, stats } = await buildEpubView(bytes, signal);
    return { views: [{ id: "preview", label: "Book", node }], caption: stats };
  }

  if (kind === "rtf") {
    const source = decodeUtf8(bytes);
    const { node, stats } = buildRtfView(source);
    return {
      views: [{ id: "preview", label: "Document", node }],
      sourceText: source,
      copyLabel: "Copy RTF",
      caption: stats + suffix,
    };
  }

  if (kind === "zip") {
    const zip = parseZipBuffer(bytes);
    if (!zip) throw Error("File is not a valid ZIP archive.");
    const { node, stats } = buildArchiveView(zip.entries, zip.totalEntries, zip.extract, signal);
    return { views: [{ id: "archive", label: "Contents", node }], caption: `${ext.toUpperCase()} · ${stats}` };
  }

  if (kind === "tar") {
    const { node, stats } = await buildTarOrGzipView(bytes, name, ext, signal);
    return { views: [{ id: "archive", label: "Contents", node }], caption: `${ext.toUpperCase()} · ${stats}` };
  }

  if (kind === "subtitle") {
    const source = decodeUtf8(bytes);
    const { node, stats } = buildSubtitleView(source, ext);
    return {
      views: [{ id: "timeline", label: "Timeline", node }],
      sourceText: source,
      copyLabel: "Copy text",
      caption: `${ext.toUpperCase()} · ${stats}${suffix}`,
    };
  }

  if (kind === "calendar") {
    const source = decodeUtf8(bytes);
    const { node, stats } = buildCalendarView(source);
    return {
      views: [{ id: "cards", label: "Events", node }],
      sourceText: source,
      copyLabel: "Copy ICS",
      caption: `Calendar · ${stats}${suffix}`,
    };
  }

  if (kind === "vcard") {
    const source = decodeUtf8(bytes);
    const { node, stats } = buildVcardView(source);
    return {
      views: [{ id: "cards", label: "Contacts", node }],
      sourceText: source,
      copyLabel: "Copy vCard",
      caption: `Contacts · ${stats}${suffix}`,
    };
  }

  if (kind === "font") {
    const { node, stats } = await buildFontView(bytes, name, signal);
    return { views: [{ id: "specimen", label: "Specimen", node }], caption: stats };
  }

  if (kind === "model3d") {
    const { node, stats } = build3dView(bytes, ext);
    return { views: [{ id: "model", label: "3D View", node }], caption: stats };
  }

  if (kind === "diagram") {
    const source = decodeUtf8(bytes);
    const diag = buildDiagramView(source, ext);
    const code = buildCodeView(source, ext, lineRange);
    const views = diag
      ? [{ id: "diagram", label: "Diagram", node: diag.node }, { id: "code", label: "Code", node: code.node }]
      : [{ id: "code", label: "Code", node: code.node }];
    return {
      views,
      sourceText: source,
      copyLabel: "Copy source",
      caption: `${ext.toUpperCase()} · ${diag ? diag.stats : code.stats}${suffix}`,
    };
  }

  if (kind === "log") {
    const source = decodeUtf8(bytes);
    const { node, stats } = buildCodeView(source, ext, lineRange, { isLog: true });
    return {
      views: [{ id: "log", label: "Log", node }],
      sourceText: source,
      copyLabel: "Copy log",
      caption: `Log · ${stats}${suffix}`,
    };
  }

  if (kind === "image" || kind === "video" || kind === "audio") {
    const { node, stats } = buildMediaView(bytes, name, kind, signal);
    return { views: [{ id: "media", label: "Preview", node }], caption: stats };
  }

  // Default: rich code / text viewer with line numbers, #L highlight & search
  const source = decodeUtf8(bytes);
  const { node, stats } = buildCodeView(source, ext, lineRange);
  const lang = LANG_LABELS[ext] || (ext ? ext.toUpperCase() : "Text");
  const rangeNote = lineRange ? ` · L${lineRange.start}${lineRange.end > lineRange.start ? "-L" + lineRange.end : ""}` : "";
  return {
    views: [{ id: "code", label: "Formatted", node }],
    sourceText: source,
    copyLabel: "Copy text",
    caption: `${lang} · ${stats}${rangeNote}${suffix}`,
  };
}

export function buildArchiveTailPreview(zipResult, ext, signal) {
  const { node, stats } = buildArchiveView(zipResult.entries, zipResult.totalEntries, null, signal);
  return {
    views: [{ id: "archive", label: "Contents", node }],
    caption: `${ext.toUpperCase()} · ${stats}`,
  };
}
