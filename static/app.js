/* Sine PWA — phone remote. Audio flows Jellyfin -> speaker directly;
   this app browses + drives transport. */
"use strict";

/* ------------------------------------------------------------- icons (lucide) */
const I = {
  menu: '<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M9 3v18"/>',
  list: '<path d="M3 12h.01"/><path d="M3 18h.01"/><path d="M3 6h.01"/><path d="M8 12h13"/><path d="M8 18h13"/><path d="M8 6h13"/>',
  disc: '<circle cx="12" cy="12" r="10"/><circle cx="12" cy="12" r="3"/>',
  user: '<path d="M19 21v-2a4 4 0 0 0-4-4H9a4 4 0 0 0-4 4v2"/><circle cx="12" cy="7" r="4"/>',
  music: '<path d="M9 18V5l12-2v13"/><circle cx="6" cy="18" r="3"/><circle cx="18" cy="16" r="3"/>',
  search: '<circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/>',
  play: '<polygon points="6,3 20,12 6,21" fill="currentColor" stroke="none"/>',
  pause: '<rect x="6" y="4" width="4" height="16" fill="currentColor" stroke="none"/><rect x="14" y="4" width="4" height="16" fill="currentColor" stroke="none"/>',
  prev: '<polygon points="19,20 9,12 19,4"/><line x1="5" y1="19" x2="5" y2="5"/>',
  next: '<polygon points="5,4 15,12 5,20"/><line x1="19" y1="5" x2="19" y2="19"/>',
  vol: '<polygon points="11,5 6,9 2,9 2,15 6,15 11,19"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/>',
  vol_low: '<polygon points="11,5 6,9 2,9 2,15 6,15 11,19"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/>',
  close: '<line x1="18" y1="6" x2="6" y2="18"/><line x1="6" y1="6" x2="18" y2="18"/>',
  back: '<path d="m12 19-7-7 7-7"/><path d="M19 12H5"/>',
};
function ic(name, size = 20) {
  return `<svg class="ic" width="${size}" height="${size}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">${I[name]}</svg>`;
}

/* ------------------------------------------------------------------ helpers */
const $ = (s) => document.querySelector(s);
const el = (tag, cls, text) => {
  const n = document.createElement(tag);
  if (cls) n.className = cls;
  if (text != null) n.textContent = text;
  return n;
};
async function api(path, opts) {
  const res = await fetch(path, opts);
  const text = await res.text();
  let body = null;
  try { body = text ? JSON.parse(text) : null; } catch { body = text; }
  if (!res.ok) throw new Error((body && body.error) || res.statusText || ("HTTP " + res.status));
  return body;
}
const get = (p) => api(p);
const post = (p, body) => api(p, body === undefined ? { method: "POST" }
  : { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
/* In-session browse cache: revisiting an album/artist detail page renders
   instantly. The server caches too, so first loads stay fast after restarts. */
const browseCache = new Map();
function cachedGet(url) {
  if (!browseCache.has(url)) {
    const p = get(url).catch((e) => { browseCache.delete(url); throw e; });
    browseCache.set(url, p);
  }
  return browseCache.get(url);
}
function fmtTime(sec) {
  sec = Math.max(0, Math.floor(sec || 0));
  return Math.floor(sec / 60) + ":" + String(sec % 60).padStart(2, "0");
}
function artDiv(id, cls) {
  const d = el("div", cls);
  if (id) d.style.backgroundImage = `url(/api/art/${id})`;
  d.style.backgroundSize = "cover";
  d.style.backgroundPosition = "center";
  return d;
}
/* Lazy cover loader. The albums/artists grids can hold 100+ covers; firing all
   their /api/art requests at once makes them queue behind the browser's ~6
   connection HTTP/1.1 limit, so a just-tapped album's hero cover waits seconds.
   We only request a cover once its card scrolls near the viewport. The observer
   is disconnected on every page swap so removed cards don't pile up. */
let lazyObserver = null;
function lazyArtDiv(id, cls) {
  const d = el("div", cls);
  d.style.backgroundSize = "cover";
  d.style.backgroundPosition = "center";
  if (id) {
    if (!lazyObserver) {
      lazyObserver = new IntersectionObserver(
        (entries) => {
          for (const e of entries) {
            if (!e.isIntersecting) continue;
            const n = e.target;
            lazyObserver.unobserve(n);
            if (n.dataset.artId) n.style.backgroundImage = `url(/api/art/${n.dataset.artId})`;
          }
        },
        { rootMargin: "300px 0px" }
      );
    }
    d.dataset.artId = id;
    lazyObserver.observe(d);
  }
  return d;
}
/* Only rebuild the art node when the id actually changes, so the 1s progress
   tick doesn't re-create (and flash) the image every second. */
function setArt(container, id, cls) {
  const key = id || "";
  if (container.dataset.art === key) return;
  container.dataset.art = key;
  container.innerHTML = "";
  const d = artDiv(id, cls);
  if (!id) d.textContent = "♫";
  container.appendChild(d);
}
let toastTimer;
function toast(msg, ms = 2500) {
  const t = $("#toast"); t.textContent = msg; t.hidden = false;
  clearTimeout(toastTimer); toastTimer = setTimeout(() => (t.hidden = true), ms);
}

/* ------------------------------------------------------------------- state */
const player = { state: "Stopped", volume: 0, duration: 0, basePos: 0, baseTs: 0,
  currentId: null, title: "", artist: "", album: "", volEditing: false };
let mode = "library";
let page = "albums";
let queueOpen = false;

let seekPreview = null; // target seconds while dragging a progress bar
const livePos = () => seekPreview != null ? seekPreview : (player.state === "PLAYING" ? player.basePos + (Date.now() - player.baseTs) / 1000 : player.basePos);

/* ------------------------------------------------------------------ header */
$("#btnMenu").innerHTML = ic("menu", 18);
$("#btnQueue").innerHTML = ic("list", 18);
$("#npClose").innerHTML = ic("close", 18);
$("#npQueue").innerHTML = ic("list", 18);
$("#qClose").innerHTML = ic("close", 18);
$("#searchBox").innerHTML = ic("search", 14) + "<span>Search…</span>";

/* nav drawer */
const NAV = [
  { id: "albums", icon: "disc", label: "Albums" },
  { id: "artists", icon: "user", label: "Artists" },
  { id: "search", icon: "search", label: "Search" },
];
function renderNav() {
  const g = $("#navGroups"); g.innerHTML = "";
  g.appendChild(el("div", "navlabel", "LIBRARY"));
  for (const n of NAV) {
    const b = el("button", "navitem" + (page === n.id ? " on" : ""));
    b.innerHTML = ic(n.icon, 16) + `<span>${n.label}</span>`;
    b.addEventListener("click", () => { page = n.id; closeDrawer(); renderNav(); showPage(); });
    g.appendChild(b);
  }
}
$("#searchBox").addEventListener("click", () => { page = "search"; closeDrawer(); renderNav(); showPage(); });
$("#btnMenu").addEventListener("click", openDrawer);
$("#scrim").addEventListener("click", closeDrawer);
function openDrawer() { $("#drawer").classList.add("show"); $("#scrim").classList.add("show"); }
function closeDrawer() { $("#drawer").classList.remove("show"); $("#scrim").classList.remove("show"); }

/* mode segmented control */
$("#seg").addEventListener("click", (e) => {
  const b = e.target.closest("button"); if (!b) return;
  setMode(b.dataset.mode);
});
function setMode(m) {
  mode = m;
  document.querySelectorAll("#seg button").forEach((b) => b.classList.toggle("on", b.dataset.mode === m));
  $("#nowplaying").classList.toggle("show", m === "player");
  // CSS handles the transitions: player slides in from the right, library
  // parallaxes left, the pill sinks away (see style.css body.player-mode).
  document.body.classList.toggle("player-mode", m === "player");
  renderAll();
}

/* ------------------------------------------------------------------- pages */
const content = $("#content");
function head(title, sub) {
  const h = el("div", "pagehead");
  h.appendChild(el("h1", null, title));
  if (sub) h.appendChild(el("div", "sub", sub));
  h.appendChild(el("div", "rule"));
  return h;
}
/* Remember each grid's scroll position so swiping/back returns you to the same
   spot instead of jumping to the top. Keyed by page id. */
const scrollMem = {};
let renderedPage = null;
function restoreScroll() {
  const y = scrollMem[page];
  if (y != null) window.scrollTo(0, y);
}
function showPage() {
  if (lazyObserver) lazyObserver.disconnect();
  // Save the outgoing grid's scroll before we tear it down.
  if (renderedPage === "albums" || renderedPage === "artists" || renderedPage === "artist") {
    scrollMem[renderedPage] = window.scrollY;
  }
  renderedPage = page;
  content.innerHTML = "";
  if (page === "albums") showAlbums();
  else if (page === "artists") showArtists();
  else if (page === "search") showSearch();
  else if (page === "album") showAlbum(cur.id, cur.name);
  else if (page === "artist") showArtist(cur.id, cur.name);
}
let cur = {};

/* Back navigation for library detail pages (album/artist) — used by both the
   back buttons and the right-swipe gesture. Returns true when consumed. */
let navBusy = false;
function goBack() {
  if (navBusy || (page !== "album" && page !== "artist")) return false;
  navBusy = true;
  content.classList.add("nav-out");
  setTimeout(() => {
    page = page === "album" ? "albums" : "artists";
    showPage();
    content.classList.remove("nav-out");
    content.classList.add("nav-in");
    setTimeout(() => { content.classList.remove("nav-in"); navBusy = false; }, 240);
  }, 170);
  return true;
}

async function showAlbums() {
  content.appendChild(head("Albums"));
  const box = el("div", "loading", "Loading…"); content.appendChild(box);
  try {
    const albums = await cachedGet("/api/albums");
    box.remove();
    if (!albums.length) { content.appendChild(el("div", "empty", "No albums.")); return; }
    const g = el("div", "grid");
    for (const a of albums) {
      const c = el("div", "card");
      c.appendChild(lazyArtDiv(a.Id, "art"));
      c.appendChild(el("div", "t tr", a.Name || "?"));
      if (a.SongCount) c.appendChild(el("div", "s", a.SongCount + " tracks"));
      c.addEventListener("click", () => { cur = { id: a.Id, name: a.Name }; page = "album"; showPage(); });
      g.appendChild(c);
    }
    content.appendChild(g);
    restoreScroll();
  } catch (e) { box.remove(); content.appendChild(el("div", "empty", "Error: " + e.message)); }
}

async function showArtists() {
  content.appendChild(head("Artists"));
  const box = el("div", "loading", "Loading…"); content.appendChild(box);
  try {
    const artists = await cachedGet("/api/artists");
    box.remove();
    if (!artists.length) { content.appendChild(el("div", "empty", "No artists.")); return; }
    const g = el("div", "grid arggrid");
    for (const a of artists) {
      const c = el("div", "card arcard");
      c.appendChild(lazyArtDiv(a.Id, "art"));
      c.appendChild(el("div", "t tr", a.Name || "?"));
      c.addEventListener("click", () => { cur = { id: a.Id, name: a.Name }; page = "artist"; showPage(); });
      g.appendChild(c);
    }
    content.appendChild(g);
    restoreScroll();
  } catch (e) { box.remove(); content.appendChild(el("div", "empty", "Error: " + e.message)); }
}

async function showAlbum(id, name) {
  // Back row (the hero carries the title now, so no pagehead)
  const nav = el("div", "detailnav");
  const back = el("button", "iconbtn"); back.innerHTML = ic("back", 18);
  back.addEventListener("click", () => { goBack(); });
  nav.appendChild(back);
  content.appendChild(nav);
  // Hero: the cover reuses the SAME /api/art/{id} URL as the grid card, so it
  // hits the server image cache + browser cache and paints immediately.
  const hero = el("div", "album-hero");
  hero.appendChild(artDiv(id, "hero-art"));
  const meta = el("div", "hero-meta");
  meta.appendChild(el("div", "hero-title", name || "Album"));
  const sub = el("div", "hero-sub");
  meta.appendChild(sub);
  const btn = el("button", "playbtn hero-play");
  btn.innerHTML = ic("play", 16) + "<span>Play</span>";
  btn.addEventListener("click", () => playItem("album", id, name));
  meta.appendChild(btn);
  hero.appendChild(meta);
  content.appendChild(hero);
  const box = el("div", "loading", "Loading…"); content.appendChild(box);
  try {
    const tracks = await cachedGet("/api/tracks?album=" + encodeURIComponent(id));
    box.remove();
    sub.textContent = tracks.length + (tracks.length === 1 ? " track" : " tracks");
    const rows = el("div", "rows");
    tracks.forEach((t, i) => {
      const r = el("div", "row");
      r.appendChild(el("div", "n", String(i + 1)));
      const m = el("div", "meta"); m.appendChild(el("div", "t tr", t.Name || "?"));
      const ms = (t.MediaStreams && t.MediaStreams[0]) || {};
      const bits = [];
      if (ms.Codec) bits.push(String(ms.Codec).toUpperCase());
      if (ms.BitDepth) bits.push(ms.BitDepth + "-bit");
      if (ms.SampleRate) bits.push(Math.round(ms.SampleRate / 1000) + "k");
      if (bits.length) m.appendChild(el("div", "s", bits.join(" · ")));
      r.appendChild(m);
      r.addEventListener("click", () => playItem("track", t.Id, t.Name));
      rows.appendChild(r);
    });
    content.appendChild(rows);
  } catch (e) { box.remove(); content.appendChild(el("div", "empty", "Error: " + e.message)); }
}

async function showArtist(id, name) {
  content.appendChild(head(name || "Artist"));
  const back = el("button", "iconbtn"); back.innerHTML = ic("back", 16);
  back.addEventListener("click", () => { goBack(); });
  content.querySelector(".pagehead").prepend(back);
  const box = el("div", "loading", "Loading…"); content.appendChild(box);
  try {
    const albums = await cachedGet("/api/albums?artist=" + encodeURIComponent(id));
    box.remove();
    if (!albums.length) { content.appendChild(el("div", "empty", "No albums.")); return; }
    const g = el("div", "grid");
    for (const a of albums) {
      const c = el("div", "card");
      c.appendChild(lazyArtDiv(a.Id, "art"));
      c.appendChild(el("div", "t tr", a.Name || "?"));
      c.addEventListener("click", () => { cur = { id: a.Id, name: a.Name }; page = "album"; showPage(); });
      g.appendChild(c);
    }
    content.appendChild(g);
    restoreScroll();
  } catch (e) { box.remove(); content.appendChild(el("div", "empty", "Error: " + e.message)); }
}

function showSearch() {
  content.appendChild(head("Search"));
  const bar = el("div", "searchbar"); bar.style.padding = "0 19.2px 8px";
  const input = el("input"); input.placeholder = "Artists, albums, tracks…";
  input.style.cssText = "width:100%;background:var(--bg1);border:none;color:var(--fg);border-radius:6px;padding:12px 14px;font-size:15px;outline:none";
  let t; input.addEventListener("input", () => { clearTimeout(t); const q = input.value.trim(); if (q.length < 2) return; t = setTimeout(() => doSearch(q), 350); });
  bar.appendChild(input); content.appendChild(bar);
  content.appendChild(el("div", "empty", "Type at least 2 characters."));
}
async function doSearch(term) {
  content.querySelectorAll(".list,.empty,.grid,.rows").forEach((n) => n.remove());
  try {
    const res = await get("/api/search?q=" + encodeURIComponent(term));
    if (!res.length) { content.appendChild(el("div", "empty", "No results.")); return; }
    const rows = el("div", "rows");
    for (const r of res) {
      const row = el("div", "row");
      const m = el("div", "meta"); m.appendChild(el("div", "t tr", r.Name || "?"));
      m.appendChild(el("div", "s", (r.Type || "").toLowerCase()));
      row.appendChild(m);
      row.addEventListener("click", () => onSearchResult(r));
      rows.appendChild(row);
    }
    content.appendChild(rows);
  } catch (e) { content.appendChild(el("div", "empty", "Error: " + e.message)); }
}
function onSearchResult(r) {
  if (r.Type === "MusicArtist") { cur = { id: r.Id, name: r.Name }; page = "artist"; showPage(); }
  else if (r.Type === "MusicAlbum") { cur = { id: r.Id, name: r.Name }; page = "album"; showPage(); }
  else playItem("track", r.Id, r.Name);
}

/* ---------------------------------------------------------------- playback */
async function playItem(type, id, label) {
  try { await post("/api/play", { type, id }); refreshStatus(); refreshQueue(); }
  catch (e) { toast("Play failed: " + e.message); }
}
async function transport(fn, label) {
  try { await fn(); refreshStatus(); refreshQueue(); } catch (e) { toast(label + " failed: " + e.message); }
}
const tToggle = () => transport(() => post("/api/toggle"), "Play/pause");
$("#npPlay").addEventListener("click", tToggle);
$("#npPrev").addEventListener("click", () => transport(() => post("/api/prev"), "Previous"));
$("#npNext").addEventListener("click", () => transport(() => post("/api/next"), "Next"));
/* The whole pill is one big "open the player" target — no inline transport
   or scrubbing here; the player view carries those. */
$("#pillwrap").addEventListener("click", () => setMode("player"));
$("#npClose").addEventListener("click", () => setMode("library"));

/* -------------------------------------------------------------------- seek */
/* Drag/tap either progress bar to scrub. Pointer events cover touch + mouse;
   CSS gives the thin tracks a fat invisible hit area (see style.css). */
function bindSeekbar(trackSel, posSel) {
  const track = $(trackSel), posLabel = $(posSel);
  let dragging = false;
  const posAt = (e) => {
    const r = track.getBoundingClientRect();
    const frac = Math.min(1, Math.max(0, (e.clientX - r.left) / Math.max(1, r.width)));
    return frac * (player.duration || 0);
  };
  const show = (t) => { seekPreview = t; posLabel.textContent = fmtTime(t); };
  track.addEventListener("pointerdown", (e) => {
    if (!player.duration) return;
    e.preventDefault();
    dragging = true;
    track.setPointerCapture(e.pointerId);
    show(posAt(e));
  });
  track.addEventListener("pointermove", (e) => { if (dragging) show(posAt(e)); });
  track.addEventListener("pointerup", (e) => {
    if (!dragging) return;
    dragging = false;
    const target = posAt(e);
    seekPreview = null;
    player.basePos = target; player.baseTs = Date.now();
    post("/api/seek", { position: target }).catch((err) => toast("Seek failed: " + err.message));
  });
  track.addEventListener("pointercancel", () => { dragging = false; seekPreview = null; });
}
bindSeekbar("#npTrack", "#npPos");

/* volume */
let volTimer;
function bindVol(input) {
  input.addEventListener("input", () => {
    player.volEditing = true; player.volume = +input.value || 0;
    clearTimeout(volTimer);
    volTimer = setTimeout(() => post("/api/volume?level=" + player.volume)
      .then(() => (player.volEditing = false))
      .catch(() => (player.volEditing = false)), 250);
  });
}
bindVol($("#npVol"));

/* -------------------------------------------------------------------- swipe */
/* Horizontal swipe navigation, iPhone-style:
     drawer  →  library  →  player  →  queue
   Swipe left = forward, right = back. Overlays (drawer/queue) close to reveal
   whatever is underneath. Vertical scrolling and interactive controls
   (volume slider, seek bars, inputs) are ignored. */
function viewIndex() {
  if ($("#drawer").classList.contains("show")) return 0;
  if (queueOpen) return 3;
  return mode === "player" ? 2 : 1;
}
function swipeNext() {
  switch (viewIndex()) {
    case 0: closeDrawer(); break;
    case 1: setMode("player"); break;
    case 2: toggleQueue(true); break;
  }
}
function swipeBack() {
  switch (viewIndex()) {
    case 3: toggleQueue(false); break;
    case 2: setMode("library"); break;
    case 1:
      if (navBusy) break;
      if (goBack()) break; // on a detail page: right-swipe goes back, not to the drawer
      openDrawer();
      break;
  }
}
let swipe = null;
document.addEventListener("touchstart", (e) => {
  if (e.touches.length !== 1) { swipe = null; return; }
  if (e.target.closest("input, textarea, select, .track")) { swipe = null; return; }
  swipe = { x: e.touches[0].clientX, y: e.touches[0].clientY, fired: false };
}, { passive: true });
document.addEventListener("touchmove", (e) => {
  if (!swipe || swipe.fired || e.touches.length !== 1) return;
  const dx = e.touches[0].clientX - swipe.x;
  const dy = e.touches[0].clientY - swipe.y;
  if (Math.abs(dx) >= 60 && Math.abs(dx) >= Math.abs(dy) * 1.5) {
    swipe.fired = true;
    // stop the rest of this gesture from scrolling the view we just navigated to
    e.preventDefault();
    if (dx < 0) swipeNext(); else swipeBack();
  }
}, { passive: false });
document.addEventListener("touchend", () => { swipe = null; }, { passive: true });
document.addEventListener("touchcancel", () => { swipe = null; }, { passive: true });

/* ------------------------------------------------------------------- queue */
$("#btnQueue").addEventListener("click", () => toggleQueue());
$("#npQueue").addEventListener("click", () => toggleQueue());
$("#qClose").addEventListener("click", () => toggleQueue(false));
function toggleQueue(force) {
  queueOpen = force === undefined ? !queueOpen : force;
  $("#queue").classList.toggle("show", queueOpen);
  if (queueOpen) renderQueue();
}

/* --------------------------------------------------------------- rendering */
function renderPill() {
  $("#pillTitle").textContent = player.title || "Nothing playing";
  $("#pillSub").textContent = [player.artist, player.album].filter(Boolean).join(" — ");
  const pos = livePos();
  $("#pillFill").style.width = (player.duration ? Math.min(100, (pos / player.duration) * 100) : 0) + "%";
  setArt($("#pillThumb"), player.currentId, player.currentId ? "thumb" : "ph");
}
function renderNP() {
  const playing = player.state === "PLAYING";
  $("#npPlay").innerHTML = ic(playing ? "pause" : "play", 26);
  $("#npPrev").innerHTML = ic("prev", 22);
  $("#npNext").innerHTML = ic("next", 22);
  $("#npTitle").textContent = player.title || "Nothing playing";
  $("#npArtist").textContent = player.artist || "";
  $("#npAlbum").textContent = player.album || "";
  const pos = livePos();
  $("#npPos").textContent = fmtTime(pos);
  $("#npDur").textContent = player.duration ? fmtTime(player.duration) : "0:00";
  $("#npFill").style.width = (player.duration ? Math.min(100, (pos / player.duration) * 100) : 0) + "%";
  setArt($("#npArt"), player.currentId, player.currentId ? "np-art" : "np-ph");
  if (!player.volEditing) $("#npVol").value = player.volume;
  $("#npVolIcon").innerHTML = ic(player.volume > 50 ? "vol" : "vol_low", 20);
}
function renderQueue() {
  const list = $("#queueList"); list.innerHTML = "";
  get("/api/queue").then((q) => {
    if (!q || !q.tracks || !q.tracks.length) { list.appendChild(el("div", "empty", "Queue is empty.")); return; }
    q.tracks.forEach((t, i) => {
      const r = el("div", "qrow" + (i === q.index - 1 ? " cur" : ""));
      r.appendChild(artDiv(t.id, "thumb"));
      const m = el("div", "meta"); m.appendChild(el("div", "t tr", t.title || "?"));
      m.appendChild(el("div", "s tr", [t.artist, t.album].filter(Boolean).join(" — ")));
      r.appendChild(m);
      list.appendChild(r);
    });
  }).catch(() => {});
}
function renderAll() { renderPill(); renderNP(); }

async function refreshStatus() {
  try {
    const st = await get("/api/status");
    player.state = st.state || "Stopped";
    if (st.volume != null && !player.volEditing) player.volume = st.volume;
    if (st.duration != null) player.duration = st.duration;
    if (st.position != null) { player.basePos = st.position; player.baseTs = Date.now(); }
    renderAll();
  } catch { /* ignore */ }
}
async function refreshQueue() {
  try {
    const q = await get("/api/queue");
    if (q && q.tracks && q.tracks.length && q.index > 0) {
      const c = q.tracks[q.index - 1];
      player.currentId = c.id; player.title = c.title; player.artist = c.artist; player.album = c.album;
    } else { player.currentId = null; }
    renderAll();
    if (queueOpen) renderQueue();
  } catch { /* ignore */ }
}

/* -------------------------------------------------------------------- boot */
if ("serviceWorker" in navigator) navigator.serviceWorker.register("/sw.js").catch(() => {});
renderNav(); showPage(); renderAll();
refreshStatus(); refreshQueue();
setInterval(refreshStatus, 3000);
setInterval(refreshQueue, 5000);
setInterval(renderAll, 1000);
/* iOS suspends timers when the screen locks or the home-screen app is swiped
   away. On resume the interpolated position is stale (baseTs froze while the
   clock kept running), so resync immediately instead of waiting for the next
   poll. */
function resync() { refreshStatus(); refreshQueue(); }
document.addEventListener("visibilitychange", () => { if (document.visibilityState === "visible") resync(); });
window.addEventListener("pageshow", (e) => { if (e.persisted) resync(); });