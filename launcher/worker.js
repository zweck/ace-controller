// SHELL, RELEASE and SIZE are compiled into the HTTPS worker, independently
// of the phone's pairing and the bytes offered by a particular computer.
const launch = ["/", "/web-link.js", "/peer.js", "/boot.js"];
const store = "ace-ui-" + RELEASE;
const key = "/.ace-ui/" + RELEASE;
const types = {
  js: "text/javascript", css: "text/css", html: "text/html; charset=utf-8",
  png: "image/png", jpg: "image/jpeg", svg: "image/svg+xml",
  json: "application/manifest+json", wasm: "application/wasm", LICENSE: "text/plain",
};

self.addEventListener("install", event => {
  // Allow an existing worker to finish its sessions before switching releases.
  event.waitUntil(caches.open(SHELL).then(cache => cache.addAll(
    launch.map(path => new Request(path, { cache: "no-store", redirect: "error" }))
  )));
});
self.addEventListener("activate", event => event.waitUntil((async () => {
  for (const name of await caches.keys()) {
    if (/^ace-(launch|ui)-[\da-f]{64}$/.test(name) && name !== SHELL && name !== store)
      await caches.delete(name);
  }
  await self.clients.claim();
})()));

async function verify(text) {
  if (typeof text !== "string" || text.length !== SIZE) return null;
  const hash = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
  const hex = Array.from(new Uint8Array(hash), b => b.toString(16).padStart(2, "0")).join("");
  return hex === RELEASE ? JSON.parse(text) : null;
}

let verified;
async function read() {
  const entry = await (await caches.open(store)).match(key);
  return entry && verify(await entry.text());
}

// A single cache put commits the entire release. Never cache host-selected
// URLs, headers, scripts for worker registration, or signalling responses.
self.addEventListener("message", event => {
  const reply = event.ports[0];
  if (event.origin !== location.origin || !reply || event.data?.type !== "ace-ui") return;
  event.waitUntil((async () => {
    try {
      if (!await verify(event.data.text)) return reply.postMessage("mismatch");
      const cache = await caches.open(store);
      await cache.put(key, new Response(event.data.text));
      verified = await read();
      reply.postMessage(verified ? "ready" : "storage");
    } catch {
      reply.postMessage("storage");
    }
  })());
});

async function asset(path) {
  const files = verified ||= await read();
  if (!files || !Object.hasOwn(files, path)) return new Response(null, { status: 404 });
  const headers = {
    "Content-Type": types[path.split(".").pop()] || "application/octet-stream",
    "X-Content-Type-Options": "nosniff", "Cache-Control": "no-store",
    "Referrer-Policy": "no-referrer",
    "Content-Security-Policy": path === "/preview-runner.html"
      ? "frame-ancestors 'self'; sandbox allow-scripts"
      : path === "/whisper-worker.js"
        ? "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; frame-ancestors 'none'"
        : path === "/whisper-capture-worklet.js"
          ? "default-src 'none'; script-src 'self'; frame-ancestors 'none'"
          : "default-src 'none'; frame-ancestors 'none'; sandbox",
  };
  return new Response(Uint8Array.from(atob(files[path]), c => c.charCodeAt(0)), { headers });
}

self.addEventListener("fetch", event => {
  const req = event.request;
  const url = new URL(req.url);
  if (url.origin !== location.origin || req.method !== "GET") return;
  const path = url.pathname;
  if (launch.includes(path)) {
    event.respondWith(caches.open(SHELL).then(async cache => await cache.match(path) || fetch(req)));
  } else if (path !== "/sw.js") {
    // The legacy dashboard worker in the bundle can never control this origin.
    // Navigations always enter via the launcher, including an installed PWA.
    if (req.mode === "navigate" && path !== "/preview-runner.html")
      event.respondWith(new Response(null, { status: 404 }));
    else event.respondWith(asset(path));
  }
});
