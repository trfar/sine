/* Sine service worker — app shell for fast loads + offline fallback.
   API calls (/api/*) and album art always hit the network; static assets are
   served NETWORK-FIRST (fresh when online, cache only when offline). */
"use strict";

const VERSION = "sine-v4";
const SHELL = [
  "/",
  "/index.html",
  "/style.css",
  "/app.js",
  "/manifest.webmanifest",
  "/icons/icon-192.png",
  "/icons/icon-512.png",
  "/icons/icon-512-maskable.png",
];

self.addEventListener("install", (event) => {
  event.waitUntil(
    caches.open(VERSION).then((cache) => cache.addAll(SHELL)).then(() => self.skipWaiting())
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches.keys()
      .then((keys) => Promise.all(keys.filter((k) => k !== VERSION).map((k) => caches.delete(k))))
      .then(() => self.clients.claim())
  );
});

/* Browse JSON worth keeping for offline home-screen use. Network-first with the
   cache as fallback. Art, status, queue and mutations stay network-only. */
const OFFLINE_JSON = ["/api/albums", "/api/artists"];

self.addEventListener("fetch", (event) => {
  const req = event.request;
  if (req.method !== "GET") return;

  const url = new URL(req.url);
  if (url.origin !== self.location.origin) return;

  // Other API + proxied art: always network, never cache.
  if (url.pathname.startsWith("/api/") && !OFFLINE_JSON.includes(url.pathname)) return;

  // App shell + offline JSON: NETWORK-FIRST. When online the fresh response wins
  // immediately (deploys visible on next launch); the cache is only the offline
  // fallback, so the home-screen app can still show its library on a blip.
  event.respondWith(
    fetch(req)
      .then((res) => {
        if (res && res.status === 200) {
          const copy = res.clone();
          caches.open(VERSION).then((cache) => cache.put(req, copy));
        }
        return res;
      })
      .catch(() => caches.match(req).then((cached) => cached || Response.error()))
  );
});