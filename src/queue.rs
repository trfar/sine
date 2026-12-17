//! Queue playback with gapless auto-advance.
//!
//! A single long-lived monitor task watches the renderer every 2s and:
//!   * adopts renderer-side auto-advances (SetNextAVTransportURI pre-loading),
//!   * falls back to reactive advance on STOPPED / end-of-track,
//!   * keeps pre-loading the following track so transitions stay near-seamless.

use crate::jellyfin::Jellyfin;
use crate::kef::Kef;
use anyhow::Result;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

#[derive(Debug, Clone, serde::Serialize)]
pub struct TrackEntry {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub mime: String,
    pub transcode: bool,
    #[serde(skip)]
    pub url: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct QueueSnapshot {
    pub label: String,
    pub index: usize, // 1-based for display; 0 when empty
    pub total: usize,
    pub current: Option<TrackEntry>,
    pub user_stopped: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct QueueView {
    pub label: String,
    pub index: usize,
    pub total: usize,
    pub tracks: Vec<TrackEntry>,
    pub user_stopped: bool,
}

#[derive(Default)]
struct QueueInner {
    tracks: Vec<TrackEntry>,
    index: isize, // -1 when empty
    label: String,
    user_stopped: bool,
    next_preloaded: bool,
}

fn parse_hms(s: &str) -> f64 {
    if s.is_empty() || s == "-" || s == "0:00:00" {
        return 0.0;
    }
    let mut sec = 0.0f64;
    for p in s.split(':') {
        match p.parse::<f64>() {
            Ok(v) => sec = sec * 60.0 + v,
            Err(_) => return 0.0,
        }
    }
    sec
}

fn uri_track_id(uri: &str) -> Option<String> {
    uri.split("/audio/")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .map(|s| s.to_string())
}

type Inner = Arc<Mutex<QueueInner>>;

async fn do_start_track(kef: &Kef, inner: &Inner, index: usize) -> Result<()> {
    let entry = { inner.lock().await.tracks.get(index).cloned() };
    let Some(e) = entry else { return Ok(()) };
    kef.set_uri(&e.url, &e.title, &e.mime, &e.artist, &e.album).await?;
    kef.play().await?;
    do_preload_next(kef, inner).await;
    Ok(())
}

async fn do_preload_next(kef: &Kef, inner: &Inner) {
    inner.lock().await.next_preloaded = false;
    let nxt = {
        let g = inner.lock().await;
        if g.index >= 0 && (g.index as usize) + 1 < g.tracks.len() {
            Some(g.tracks[(g.index as usize) + 1].clone())
        } else {
            None
        }
    };
    let Some(n) = nxt else { return };
    if kef.set_next_uri(&n.url, &n.title, &n.mime).await.is_ok() {
        inner.lock().await.next_preloaded = true;
    }
}

async fn do_advance(kef: &Kef, inner: &Inner) {
    let next_idx = {
        let mut g = inner.lock().await;
        if g.index >= 0 && (g.index as usize) + 1 < g.tracks.len() {
            g.index += 1;
            g.index as usize
        } else {
            usize::MAX
        }
    };
    if next_idx != usize::MAX {
        if let Err(e) = do_start_track(kef, inner, next_idx).await {
            eprintln!("advance failed: {e}");
        }
    }
}

async fn monitor_loop(kef: Arc<Kef>, inner: Inner) {
    let mut last_state: Option<String> = None;
    let mut end_streak = 0u32;
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;

        let (user_stopped, index) = {
            let g = inner.lock().await;
            (g.user_stopped, g.index)
        };
        if user_stopped || index < 0 {
            last_state = None;
            end_streak = 0;
            continue;
        }

        let ti = match kef.transport_info().await {
            Ok(t) => t,
            Err(_) => continue,
        };
        let pi = match kef.position_info().await {
            Ok(p) => p,
            Err(_) => continue,
        };
        let cur_id = uri_track_id(&pi.uri);
        let cur_track_id = {
            let g = inner.lock().await;
            g.tracks.get(index as usize).map(|t| t.id.clone())
        };

        // Renderer auto-advanced (or user jumped) — adopt the new URI.
        if let (Some(cur), Some(cid)) = (&cur_track_id, &cur_id) {
            if cid != cur {
                let synced = {
                    let mut g = inner.lock().await;
                    if let Some(i) = g.tracks.iter().position(|t| t.id == *cid) {
                        g.index = i as isize;
                        true
                    } else {
                        false
                    }
                };
                if synced {
                    do_preload_next(&kef, &inner).await;
                    last_state = None;
                    end_streak = 0;
                    continue;
                }
            }
        }

        // Reactive fallback: renderer went STOPPED after playing.
        if ti.state == "STOPPED"
            && matches!(last_state.as_deref(), Some("PLAYING") | Some("TRANSITIONING"))
            && !user_stopped
        {
            do_advance(&kef, &inner).await;
            last_state = None;
            end_streak = 0;
            continue;
        }

        // Reactive fallback: track reached its end while PLAYING.
        if ti.state == "PLAYING" && last_state.as_deref() == Some("PLAYING") {
            let dur = parse_hms(&pi.duration);
            let rel = parse_hms(&pi.rel_time);
            let preloaded = inner.lock().await.next_preloaded;
            if dur > 0.0 && rel >= dur - 1.0 {
                end_streak += 1;
                // Extra grace when a next track is pre-loaded: the renderer may
                // still be mid-transition; don't skip it.
                let grace = if preloaded { 3 } else { 2 };
                if end_streak >= grace && !user_stopped {
                    do_advance(&kef, &inner).await;
                    end_streak = 0;
                }
            } else {
                end_streak = 0;
            }
        }
        last_state = Some(ti.state);
    }
}

#[derive(Clone)]
pub struct QueueManager {
    kef: Arc<Kef>,
    jf: Arc<Jellyfin>,
    lan_url: String,
    inner: Inner,
    monitor_started: Arc<AtomicBool>,
}

impl QueueManager {
    pub fn new(kef: Arc<Kef>, jf: Arc<Jellyfin>, lan_url: String) -> QueueManager {
        QueueManager {
            kef,
            jf,
            lan_url,
            inner: Arc::new(Mutex::new(QueueInner::default())),
            monitor_started: Arc::new(AtomicBool::new(false)),
        }
    }

    fn ensure_monitor(&self) {
        if !self.monitor_started.swap(true, Ordering::SeqCst) {
            let kef = self.kef.clone();
            let inner = self.inner.clone();
            tokio::spawn(async move {
                monitor_loop(kef, inner).await;
            });
        }
    }

    // ------------------------------------------------------- queue building

    /// Extract a display artist string from a Jellyfin item. Album-track items
    /// (ParentId-filtered /Items) omit `Artist`, so fall back across the
    /// variants Jellyfin actually populates.
    fn artist_of(it: &Value) -> String {
        for key in ["Artist", "Artists"] {
            if let Some(arr) = it.get(key).and_then(|a| a.as_array()) {
                let names: Vec<&str> = arr.iter().filter_map(|v| v.as_str()).collect();
                if !names.is_empty() {
                    return names.join(", ");
                }
            }
        }
        if let Some(s) = it.get("AlbumArtist").and_then(|v| v.as_str()) {
            if !s.is_empty() {
                return s.to_string();
            }
        }
        for key in ["AlbumArtists", "ArtistItems"] {
            if let Some(arr) = it.get(key).and_then(|a| a.as_array()) {
                let names: Vec<&str> = arr
                    .iter()
                    .filter_map(|v| v.get("Name").and_then(|n| n.as_str()))
                    .collect();
                if !names.is_empty() {
                    return names.join(", ");
                }
            }
        }
        String::new()
    }

    fn entries(&self, items: &[Value]) -> Vec<TrackEntry> {
        let mut out = vec![];
        for it in items {
            if it.get("Type").and_then(|t| t.as_str()) != Some("Audio") {
                continue;
            }
            let transcode = self.jf.needs_transcode(it);
            let id = it.get("Id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let artist = Self::artist_of(it);
            out.push(TrackEntry {
                id: id.clone(),
                title: it.get("Name").and_then(|n| n.as_str()).unwrap_or("?").to_string(),
                artist,
                album: it.get("Album").and_then(|n| n.as_str()).unwrap_or("").to_string(),
                mime: self.jf.mime_for(it),
                transcode,
                url: self.jf.stream_url(
                    &id,
                    transcode,
                    if self.lan_url.is_empty() { None } else { Some(&self.lan_url) },
                ),
            });
        }
        out
    }

    pub async fn build_album(&self, album_id: &str) -> Result<Vec<TrackEntry>> {
        let album = self.jf.item(album_id).await?;
        let items = self.jf.album_tracks(album_id).await?;
        let label = album.get("Name").and_then(|n| n.as_str()).unwrap_or("Album").to_string();
        let entries = self.entries(&items);
        self.inner.lock().await.label = label;
        Ok(entries)
    }

    pub async fn build_playlist(&self, playlist_id: &str) -> Result<Vec<TrackEntry>> {
        let pl = match self.jf.playlist(playlist_id).await {
            Ok(v) => v,
            Err(_) => self.jf.item(playlist_id).await?,
        };
        let items = self.jf.playlist_items(playlist_id).await?;
        let label = pl.get("Name").and_then(|n| n.as_str()).unwrap_or("Playlist").to_string();
        let entries = self.entries(&items);
        self.inner.lock().await.label = label;
        Ok(entries)
    }

    pub async fn build_single(&self, item_id: &str) -> Result<Vec<TrackEntry>> {
        let item = self.jf.item(item_id).await?;
        let label = self.jf.track_label(&item);
        let entries = self.entries(std::slice::from_ref(&item));
        self.inner.lock().await.label = label;
        Ok(entries)
    }

    // ------------------------------------------------------------- playback

    pub async fn play(&self, entries: Vec<TrackEntry>, index: usize) -> Result<()> {
        {
            let mut g = self.inner.lock().await;
            g.tracks = entries;
            g.index = index as isize;
            g.user_stopped = false;
            g.next_preloaded = false;
        }
        self.ensure_monitor();
        do_start_track(&self.kef, &self.inner, index).await
    }

    pub async fn pause(&self) {
        self.inner.lock().await.user_stopped = true;
        let _ = self.kef.pause().await;
    }

    pub async fn resume(&self) {
        self.inner.lock().await.user_stopped = false;
        let _ = self.kef.play().await;
    }

    pub async fn stop(&self) {
        {
            let mut g = self.inner.lock().await;
            g.user_stopped = true;
            g.next_preloaded = false;
        }
        let _ = self.kef.stop().await;
    }

    pub async fn next(&self) -> Result<()> {
        self.inner.lock().await.user_stopped = false;
        let idx = {
            let mut g = self.inner.lock().await;
            if g.index >= 0 && (g.index as usize) + 1 < g.tracks.len() {
                g.index += 1;
                Some(g.index as usize)
            } else {
                None
            }
        };
        match idx {
            Some(i) => do_start_track(&self.kef, &self.inner, i).await,
            None => self.kef.next_track().await,
        }
    }

    pub async fn prev(&self) -> Result<()> {
        self.inner.lock().await.user_stopped = false;
        let idx = {
            let mut g = self.inner.lock().await;
            if g.index > 0 {
                g.index -= 1;
                Some(g.index as usize)
            } else {
                None
            }
        };
        match idx {
            Some(i) => do_start_track(&self.kef, &self.inner, i).await,
            None => self.kef.previous_track().await,
        }
    }

    pub async fn state(&self) -> QueueSnapshot {
        let g = self.inner.lock().await;
        let current = if g.index >= 0 && (g.index as usize) < g.tracks.len() {
            Some(g.tracks[g.index as usize].clone())
        } else {
            None
        };
        QueueSnapshot {
            label: g.label.clone(),
            index: if g.index >= 0 { g.index as usize + 1 } else { 0 },
            total: g.tracks.len(),
            current,
            user_stopped: g.user_stopped,
        }
    }

    pub async fn queue_view(&self) -> QueueView {
        let g = self.inner.lock().await;
        QueueView {
            label: g.label.clone(),
            index: if g.index >= 0 { g.index as usize + 1 } else { 0 },
            total: g.tracks.len(),
            tracks: g.tracks.clone(),
            user_stopped: g.user_stopped,
        }
    }
}