// Keep the initial view inert even on clients that support interactive previews.
const policy = "default-src 'none'; base-uri 'none'; form-action 'none'; " +
  "style-src 'unsafe-inline'; img-src data:; font-src data:";

function staticDocument(source) {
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
  for (const node of root.querySelectorAll("*")) {
    // Foreign style text can contain markup when reparsed as HTML.
    if (node.localName === "style" && !(node instanceof HTMLStyleElement)) {
      node.remove();
      continue;
    }
    for (const attr of Array.from(node.attributes)) {
      const key = attr.localName.toLowerCase();
      if (key.startsWith("on") || (key === "href" && /^\s*javascript:/i.test(attr.value)))
        hasScripts = true;
      if (key === "href" && node instanceof SVGElement && node.localName !== "a" &&
          (attr.value.startsWith("#") || (node.localName === "image" && attr.value.startsWith("data:image/")))) continue;
      if (key.startsWith("on") || ["href", "ping", "action", "formaction", "autofocus", "contenteditable"].includes(key))
        node.removeAttributeNode(attr);
    }
  }
  for (const field of root.querySelectorAll("input,textarea,select")) field.inert = true;
  const html = '<!doctype html><meta http-equiv="Content-Security-Policy" content="' + policy + '">' +
    '<meta name="referrer" content="no-referrer">' + root.innerHTML;
  return { html, hasScripts };
}

export function htmlFrame(source) {
  const frame = document.createElement("iframe");
  frame.title = "HTML preview";
  frame.setAttribute("sandbox", "");
  frame.referrerPolicy = "no-referrer";
  const { html, hasScripts } = staticDocument(source);
  frame.srcdoc = html;
  return { frame, hasScripts };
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
