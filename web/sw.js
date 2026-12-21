const CACHE = "ace-prism-" + (new URL(location.href).searchParams.get("ui") || "v68");
const ASSETS = [
  "/",
  "/styles.css",
  "/prism.js",
  "/app.js",
  "/refresh.js",
  "/hosts.js",
  "/loops.js",
  "/schedules.js",
  "/manifest.json",
  "/icon.png",
  "/icon.svg",
  "/prism.jpg",
  "/prism-light.svg",
  "/chat.js",
  "/downloads.js",
  "/permissions.js",
  "/drawer.js",
  "/panel.js",
  "/terminal.js",
  "/peer.js",
  "/internet.js",
  "/profiles.js",
  "/workspaces.js",
  "/icons.js",
  "/vendor/markdown-it.min.js",
  "/vendor/xterm.js",
  "/vendor/xterm-fit.js",
  "/vendor/xterm-links.js",
  "/vendor/xterm.css",
];
self.addEventListener("install", (e) =>
  e.waitUntil(
    caches
      .open(CACHE)
      .then((c) => c.addAll(ASSETS))
      .then(() => self.skipWaiting()),
  ),
);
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
  if (url.origin === location.origin && ASSETS.includes(url.pathname))
    e.respondWith(fetch(e.request).catch(() => caches.match(url.pathname)));
});
