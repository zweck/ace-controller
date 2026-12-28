// Keep the initial view inert even on clients that support interactive previews.
const policy = "default-src 'none'; base-uri 'none'; form-action 'none'; " +
  "style-src 'unsafe-inline'; img-src data:; font-src data:";

const IMG_EXT = /\.(?:png|jpe?g|webp|gif|bmp|ico|avif|svg)$/i;
const SAFE_IMAGE_MIME = /^image\/[a-z0-9.+-]+$/i;
const SAFE_BASE64 = /^[A-Za-z0-9+/=]+$/;
const SVG_NS = "http://www.w3.org/2000/svg";
const MAX_HTML_IMAGES = 32;
const MAX_INLINE_RAW_BYTES = 8 * 1024 * 1024;
const IMAGE_CONCURRENCY = 4;

function stripQueryFragment(raw) {
  return String(raw || "").trim().split("#")[0].split("?")[0];
}

export function unwrapApiMediaPath(raw) {
  const s = String(raw || "").trim();
  if (!s.startsWith("/api/media?")) return s;
  try {
    const q = s.slice("/api/media?".length).split("#")[0];
    const params = new URLSearchParams(q);
    const p = params.get("path");
    return p ? p.trim() : s;
  } catch {
    return s;
  }
}

function classifyImageRef(raw) {
  const s = String(raw || "").trim();
  if (!s || s.startsWith("#") || /^data:/i.test(s) || /^blob:/i.test(s)) return "inline";
  if (/^https?:\/\//i.test(s) || s.startsWith("//")) return "external";
  if (s.includes("\\")) return "other";
  if (s.startsWith("/api/media?")) {
    const target = unwrapApiMediaPath(s);
    return target && IMG_EXT.test(stripQueryFragment(target)) ? "local" : "other";
  }
  if (/^file:\/\//i.test(s)) {
    if (!/^file:\/\/(?:localhost)?\/[^/]/i.test(s)) return "other";
    return IMG_EXT.test(stripQueryFragment(s)) ? "local" : "other";
  }
  if (/^[a-z][a-z0-9+.-]*:/i.test(s)) return "other";
  return IMG_EXT.test(stripQueryFragment(s)) ? "local" : "other";
}

function parseSrcset(value) {
  const s = String(value || "");
  const out = [];
  let i = 0;
  const n = s.length;
  const isSpace = c => c === " " || c === "\t" || c === "\n" || c === "\r" || c === "\f";
  while (i < n) {
    while (i < n && (isSpace(s[i]) || s[i] === ",")) i++;
    if (i >= n) break;
    const urlStart = i;
    if (/^data:/i.test(s.slice(i))) {
      // Data URLs contain commas; read until ASCII whitespace.
      while (i < n && !isSpace(s[i])) i++;
    } else {
      while (i < n && !isSpace(s[i])) {
        if (s[i] === "," && (i + 1 >= n || isSpace(s[i + 1]))) break;
        i++;
      }
    }
    let url = s.slice(urlStart, i);
    if (url.endsWith(",") && !/^data:/i.test(url)) {
      url = url.slice(0, -1);
      if (url) out.push({ url, descriptor: "" });
      continue;
    }
    while (i < n && isSpace(s[i])) i++;
    const descStart = i;
    let inParens = 0;
    while (i < n) {
      if (s[i] === "(") inParens++;
      else if (s[i] === ")" && inParens > 0) inParens--;
      else if (s[i] === "," && inParens === 0) break;
      i++;
    }
    const descriptor = s.slice(descStart, i).trim();
    if (i < n && s[i] === ",") i++;
    if (url) out.push({ url, descriptor });
  }
  return out;
}

function scanCssUrls(css, onUrl) {
  const s = String(css || "");
  let out = "";
  let changed = false;
  let i = 0;
  const n = s.length;
  const isIdent = c => /[A-Za-z0-9_-]/.test(c);
  const isSpace = c => c === " " || c === "\t" || c === "\n" || c === "\r" || c === "\f";
  let afterImport = false;

  while (i < n) {
    if (s[i] === "/" && s[i + 1] === "*") {
      const end = s.indexOf("*/", i + 2);
      const next = end === -1 ? n : end + 2;
      out += s.slice(i, next);
      i = next;
      continue;
    }
    if (s[i] === '"' || s[i] === "'") {
      const q = s[i];
      let j = i + 1;
      while (j < n && s[j] !== q) {
        if (s[j] === "\\") j++;
        j++;
      }
      if (j < n) j++;
      out += s.slice(i, j);
      i = j;
      afterImport = false;
      continue;
    }
    if (s[i] === "@" && /^@import(?![A-Za-z0-9_-])/i.test(s.slice(i, i + 8))) {
      out += s.slice(i, i + 7);
      i += 7;
      afterImport = true;
      continue;
    }
    if (s[i] === ";" || s[i] === "{" || s[i] === "}") {
      afterImport = false;
    }
    if ((s[i] === "u" || s[i] === "U") &&
        /^url\(/i.test(s.slice(i, i + 4)) &&
        (i === 0 || !isIdent(s[i - 1]))) {
      let j = i + 4;
      while (j < n && isSpace(s[j])) j++;
      let rawUrl = "";
      let valid = false;
      if (j < n && (s[j] === '"' || s[j] === "'")) {
        const q = s[j++];
        let unescaped = "";
        while (j < n && s[j] !== q) {
          if (s[j] === "\\" && j + 1 < n) {
            unescaped += s[j + 1];
            j += 2;
          } else {
            unescaped += s[j++];
          }
        }
        if (j < n && s[j] === q) {
          j++;
          while (j < n && isSpace(s[j])) j++;
          if (j < n && s[j] === ")") {
            j++;
            rawUrl = unescaped;
            valid = true;
          }
        }
      } else {
        const start = j;
        while (j < n && s[j] !== ")" && s[j] !== '"' && s[j] !== "'" && s[j] !== "(") {
          if (s[j] === "\\" && j + 1 < n) j += 2;
          else j++;
        }
        if (j < n && s[j] === ")") {
          rawUrl = s.slice(start, j).trim().replace(/\\(.)/g, "$1");
          j++;
          valid = true;
        }
      }
      if (valid) {
        const wasImport = afterImport;
        afterImport = false;
        const replacement = wasImport ? null : onUrl(rawUrl);
        if (typeof replacement === "string") {
          out += 'url("' + replacement + '")';
          changed = true;
        } else {
          out += s.slice(i, j);
        }
        i = j;
        continue;
      }
    }
    if (!isSpace(s[i])) afterImport = false;
    out += s[i++];
  }
  return changed ? out : css;
}

function processDocumentImages(root, replacements = null) {
  const localSet = new Set();
  let externalImages = 0;
  let replaced = 0;
  const visitRef = (raw) => {
    const trimmed = String(raw || "").trim();
    const kind = classifyImageRef(trimmed);
    if (kind === "local") {
      localSet.add(trimmed);
      const rep = replacements?.get(trimmed) ?? null;
      if (rep) replaced++;
      return rep;
    }
    if (kind === "external") externalImages++;
    return null;
  };

  for (const node of Array.from(root.querySelectorAll("*"))) {
    const tag = node.localName.toLowerCase();
    const isSvg = node instanceof SVGElement || node.namespaceURI === SVG_NS;
    const inPicture = !isSvg && node.parentElement?.localName.toLowerCase() === "picture";

    if (!isSvg && (tag === "img" || (tag === "input" && (node.getAttribute("type") || "").toLowerCase() === "image"))) {
      if (node.hasAttribute("src")) {
        const rep = visitRef(node.getAttribute("src"));
        if (rep) node.setAttribute("src", rep);
      }
    } else if (!isSvg && tag === "source") {
      const type = (node.getAttribute("type") || "").trim().toLowerCase();
      if (node.hasAttribute("src") && (inPicture || type.startsWith("image/") || IMG_EXT.test(stripQueryFragment(node.getAttribute("src"))))) {
        const rep = visitRef(node.getAttribute("src"));
        if (rep) node.setAttribute("src", rep);
      }
    } else if (!isSvg && tag === "video" && node.hasAttribute("poster")) {
      const rep = visitRef(node.getAttribute("poster"));
      if (rep) node.setAttribute("poster", rep);
    } else if (isSvg && (tag === "image" || tag === "feimage")) {
      for (const attr of Array.from(node.attributes)) {
        if (attr.localName.toLowerCase() !== "href") continue;
        const rep = visitRef(attr.value);
        if (rep) attr.value = rep;
      }
    }

    if (!isSvg && (tag === "img" || tag === "source") && node.hasAttribute("srcset")) {
      const candidates = parseSrcset(node.getAttribute("srcset"));
      let setChanged = false;
      let hadNonInline = false;
      let usableCount = 0;
      const next = candidates.map(({ url, descriptor }) => {
        const kind = classifyImageRef(url);
        if (kind === "inline") {
          usableCount++;
          return { url, descriptor };
        }
        hadNonInline = true;
        const rep = visitRef(url);
        if (rep) {
          setChanged = true;
          usableCount++;
          return { url: rep, descriptor };
        }
        return { url, descriptor };
      });
      if (replacements && inPicture && tag === "source" && hadNonInline && usableCount === 0) {
        // Drop unresolvable <picture><source> so the fallback <img> can render.
        node.remove();
        continue;
      }
      if (setChanged) {
        node.setAttribute(
          "srcset",
          next.map(c => (c.descriptor ? `${c.url} ${c.descriptor}` : c.url)).join(", "),
        );
      }
    }

    if (tag === "style" && node instanceof HTMLStyleElement) {
      const updated = scanCssUrls(node.textContent, visitRef);
      if (updated !== node.textContent) node.textContent = updated;
    }
    if (node.hasAttribute("style")) {
      const styleVal = node.getAttribute("style");
      const updated = scanCssUrls(styleVal, visitRef);
      if (updated !== styleVal) node.setAttribute("style", updated);
    }
  }

  return { localImages: Array.from(localSet), externalImages, replaced };
}

function staticDocument(source, replacements = null) {
  // Parse in a template's inert document. No live URL loads, custom elements
  // or insertion of file contents into ACE's document, even during parsing.
  const inert = document.createElement("template").content.ownerDocument;
  const root = inert.createElement("html");
  root.innerHTML = source;
  let hasScripts = !!root.querySelector("script:not([src])");
  // A sandboxed frame can still navigate itself. Remove links, refreshes,
  // resource hints, embeds and SVG mutations before serializing the preview.
  root.querySelectorAll(
    "script, noscript, base, meta, link, iframe, frame, frameset, object, embed, portal, template, " +
    "animate, animateMotion, animateTransform, set, discard",
  ).forEach(node => node.remove());
  const { localImages, externalImages } = processDocumentImages(root, replacements);
  for (const node of root.querySelectorAll("*")) {
    // Foreign style text can contain markup when reparsed as HTML.
    if (node.localName === "style" && !(node instanceof HTMLStyleElement)) {
      node.remove();
      continue;
    }
    const isSvg = node instanceof SVGElement || node.namespaceURI === SVG_NS;
    const tag = node.localName.toLowerCase();
    const isSvgImage = isSvg && (tag === "image" || tag === "feimage");
    for (const attr of Array.from(node.attributes)) {
      const key = attr.localName.toLowerCase();
      if (key.startsWith("on") || (key === "href" && /^\s*javascript:/i.test(attr.value)))
        hasScripts = true;
      if (key === "href" && isSvg && tag !== "a") {
        const val = attr.value.trim();
        if (val.startsWith("#") || (isSvgImage && /^data:image\//i.test(val))) continue;
      }
      if (key.startsWith("on") || ["href", "ping", "action", "formaction", "autofocus", "contenteditable"].includes(key))
        node.removeAttributeNode(attr);
    }
  }
  for (const field of root.querySelectorAll("input,textarea,select")) field.inert = true;
  const html = '<!doctype html><meta http-equiv="Content-Security-Policy" content="' + policy + '">' +
    '<meta name="referrer" content="no-referrer">' + root.innerHTML;
  return { html, hasScripts, localImages, externalImages };
}

export function htmlFrame(source, replacements = null) {
  const frame = document.createElement("iframe");
  frame.title = "HTML preview";
  frame.setAttribute("sandbox", "");
  frame.referrerPolicy = "no-referrer";
  const { html, hasScripts, localImages, externalImages } = staticDocument(source, replacements);
  frame.srcdoc = html;
  return { frame, hasScripts, localImages, externalImages };
}

export function inlineHtmlImages(source, replacements) {
  if (!replacements || !replacements.size) return source;
  const doc = new DOMParser().parseFromString(source, "text/html");
  const { replaced } = processDocumentImages(doc.documentElement, replacements);
  if (!replaced) return source;
  return "<!doctype html>\n" + doc.documentElement.outerHTML;
}

export async function resolveHtmlImages(refs, loadAsset, signal) {
  const unique = Array.from(new Set(refs || [])).slice(0, MAX_HTML_IMAGES);
  const replacements = new Map();
  const entries = [];
  if (!unique.length || typeof loadAsset !== "function") {
    return { replacements, entries, totalRawBytes: 0 };
  }
  let index = 0;
  let totalRawBytes = 0;
  const worker = async () => {
    while (index < unique.length) {
      if (signal?.aborted) return;
      const ref = unique[index++];
      if (totalRawBytes >= MAX_INLINE_RAW_BYTES) return;
      try {
        const res = await loadAsset(ref);
        if (signal?.aborted) return;
        const mime = typeof res?.mime === "string" ? res.mime.trim() : "";
        const data = typeof res?.data === "string" ? res.data.trim() : "";
        if (!SAFE_IMAGE_MIME.test(mime) || !data || !SAFE_BASE64.test(data)) continue;
        const rawBytes = typeof res.size === "number" && res.size > 0
          ? res.size
          : Math.floor((data.length * 3) / 4);
        if (totalRawBytes + rawBytes > MAX_INLINE_RAW_BYTES) continue;
        totalRawBytes += rawBytes;
        const dataUrl = `data:${mime};base64,${data}`;
        replacements.set(ref, dataUrl);
        entries.push({ ref, dataUrl, rawBytes });
      } catch {
        // Missing, out-of-scope, or oversize images stay skipped cleanly.
      }
    }
  };
  await Promise.all(
    Array.from({ length: Math.min(IMAGE_CONCURRENCY, unique.length) }, worker),
  );
  return { replacements, entries, totalRawBytes };
}

// Android injects its bridges into every subframe. Only its separate,
// bridge-free WebView may run scripts. Never fall back on older native apps.
export function scriptMode() {
  if (typeof window.AceNative?.showHtmlPreview === "function") return "native";
  if (window.AceNative?.isolatedHtmlFrames === true) return "frame";
  if (window.AceNative || window.AceDirect || window.AceHosts || window.webkit?.messageHandlers?.aceBridge)
    return null;
  return "frame";
}

export function scriptedFrame(source, signal, failed) {
  if (scriptMode() !== "frame") throw Error("Isolated frame unavailable");
  const frame = document.createElement("iframe");
  frame.title = "Interactive HTML preview";
  // A sandbox attribute on the outer navigation bypasses the offline cache.
  // HTTPS serves that shell with CSP sandbox instead. Require the opaque
  // origin below in either case. The inner frame always has its own sandbox.
  if (location.protocol !== "https:" || window.AceNative || !navigator.serviceWorker?.controller)
    frame.sandbox = "allow-scripts";
  frame.referrerPolicy = "no-referrer";
  frame.src = "/preview-runner.html";
  // Only send the source over the runner's one-time private port. A sandboxed
  // document has a null origin, which by itself cannot identify the sender.
  const timeout = setTimeout(failed, 10000);
  signal.addEventListener("abort", () => clearTimeout(timeout), { once: true });
  function ready(event) {
    if (event.source !== frame.contentWindow || event.origin !== "null" ||
        event.data !== "ace-preview-ready" || !event.ports[0]) return;
    clearTimeout(timeout);
    window.removeEventListener("message", ready);
    event.ports[0].postMessage(source);
    event.ports[0].close();
  }
  window.addEventListener("message", ready, { signal });
  return frame;
}
