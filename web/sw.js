// Keeps the app, so that it can be installed and opened without a
// connection. Each build has a cache of its own (web/build.sh writes its
// name into pkg/version.js), so that the script and the module it loads
// always belong together.
importScripts("pkg/version.js");

const NAME = "traqueur-" + self.VERSION;
const FILES = [
  "./",
  "manifest.webmanifest",
  "icons/180.png",
  "icons/192.png",
  "icons/512.png",
  "icons/icon.svg",
  "pkg/traqueur.js",
  "pkg/traqueur_bg.wasm",
];

self.addEventListener("install", event => {
  // ("no-cache" asks whether what the page has just loaded is still right,
  // rather than loading it again.)
  const wanted = FILES.map(file => new Request(file, { cache: "no-cache" }));
  event.waitUntil(caches.open(NAME).then(cache => cache.addAll(wanted)));
});

// A new build takes over when a page is about to start (see index.html).
self.addEventListener("message", event => {
  if (event.data === "take over") self.skipWaiting();
});

self.addEventListener("activate", event => {
  const others = names => names.filter(name => name.startsWith("traqueur-") && name !== NAME);
  event.waitUntil(
    caches.keys()
      .then(names => Promise.all(others(names).map(name => caches.delete(name))))
      .then(() => self.clients.claim()));
});

self.addEventListener("fetch", event => {
  const { request } = event;
  if (request.method !== "GET" || !request.url.startsWith(self.registration.scope)) return;
  const wanted = request.mode === "navigate" ? "./" : request;
  event.respondWith(
    caches.open(NAME)
      .then(cache => cache.match(wanted, { ignoreSearch: true }))
      .then(kept => kept || fetch(request)));
});
