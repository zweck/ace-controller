const CACHE = "ace-prism-" + (self.ACE_UI_REVISION || "v90");
const ASSETS = [
  "/",
  "/styles.css",
  "/prism.js",
  "/app.js",
  "/refresh.js",
  "/pwa.js",
  "/hosts.js",
  "/loops.js",
  "/schedules.js",
  "/manifest.json",
  "/icon.png",
  "/icon.svg",
  "/mark.svg",
  "/prism.jpg",
  "/prism-light.svg",
  "/cache.js",
  "/chat.js",
  "/browser-handoff.js",
  "/browser-handoff.css",
  "/screen-handoff.js",
  "/screen-handoff.css",
  "/stats.js",
  "/stats.css",
  "/downloads.js",
  "/file-preview.js",
  "/html-preview.js",
  "/preview-runner.html",
  "/permissions.js",
  "/drawer.js",
  "/panel.js",
  "/terminal.js",
  "/peer.js",
  "/web-link.js",
  "/whisper-stt.js",
  "/whisper-worker.js",
  "/whisper-capture-worklet.js",
  "/internet.js",
  "/profiles.js",
  "/workspaces.js",
  "/workspace-reorder.js",
  "/icons.js",
  "/vendor/markdown-it.min.js",
  "/vendor/whisper-wasm.js",
  "/vendor/whisper-wasm.wasm",
  "/vendor/xterm.js",
  "/vendor/xterm-fit.js",
  "/vendor/xterm-links.js",
  "/vendor/xterm.css",
];
self.addEventListener("install", (e) => {
  self.skipWaiting();
  e.waitUntil(caches.open(CACHE).then((cache) => {
    // The page can still be fetching these same files during a host update.
    const signal = AbortSignal.timeout(30000);
    return cache.addAll(ASSETS.map((path) => new Request(path, { cache: "no-store", signal })));
  }));
});
self.addEventListener("activate", (e) =>
  e.waitUntil(
    caches
      .keys()
      .then((keys) => Promise.all(keys.filter((k) => k.startsWith("ace-prism-") && k !== CACHE).map((k) => caches.delete(k))))
      .then(() => self.clients.claim()),
  ),
);
self.addEventListener("fetch", (e) => {
  const url = new URL(e.request.url);
  if (e.request.method === "GET" && url.origin === location.origin && ASSETS.includes(url.pathname))
    e.respondWith(fetch(e.request).catch(() => caches.match(url.pathname, { cacheName: CACHE })));
});
