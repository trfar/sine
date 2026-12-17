//! HTTP server: JSON API for the PWA + static asset serving + image proxy.

use crate::jellyfin::Jellyfin;
use crate::kef::Kef;
use crate::queue::QueueManager;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use tower_http::services::ServeDir;

pub struct AppState {
    pub kef: Arc<Kef>,
    pub jf: Arc<Jellyfin>,
    pub qm: QueueManager,
    pub static_dir: PathBuf,
    image_cache: StdMutex<LruCache<(String, Vec<u8>)>>,
    browse_cache: StdMutex<LruCache<Value>>,
}

/// How much of a cache's budget one entry consumes.
trait CacheSize {
    fn cache_size(&self) -> usize;
}

/// Artwork is counted in BYTES, so a handful of large covers can't balloon RAM
/// (the image cache is bounded by total bytes, not entry count).
impl CacheSize for (String, Vec<u8>) {
    fn cache_size(&self) -> usize {
        self.1.len()
    }
}

/// Browse responses (track lists, per-artist album lists) are the slowest reads;
/// caching makes revisits instant. Counted one-per-entry (bounded by count).
impl CacheSize for Value {
    fn cache_size(&self) -> usize {
        1
    }
}

/// Size-bounded LRU cache. Bounded by the sum of `cache_size()` over all entries;
/// evicts least-recently-used first once the budget is exceeded. Backs both the
/// artwork cache (byte budget) and the Jellyfin browse cache (entry budget).
struct LruCache<V: CacheSize> {
    map: HashMap<String, V>,
    stamps: HashMap<String, u64>,
    total: usize,
    clock: u64,
    budget: usize,
}

/// Hard ceiling on cached artwork bytes. Sized to hold an entire library's
/// cover art plus artist images with headroom, so browsing never thrashes.
const IMAGE_CACHE_BYTES: usize = 128 * 1024 * 1024;

/// Entry cap for browse responses. Sized to hold every album's track list plus
/// album/artist lists and recent searches, so revisits stay instant.
const BROWSE_CACHE_CAP: usize = 512;

impl<V: CacheSize + Clone> LruCache<V> {
    fn new(budget: usize) -> Self {
        Self {
            map: HashMap::new(),
            stamps: HashMap::new(),
            total: 0,
            clock: 0,
            budget,
        }
    }
    fn get(&mut self, key: &str) -> Option<V> {
        if self.map.contains_key(key) {
            self.clock += 1;
            self.stamps.insert(key.to_string(), self.clock);
        }
        self.map.get(key).cloned()
    }
    fn put(&mut self, key: String, val: V) {
        self.total += val.cache_size();
        self.map.insert(key.clone(), val);
        self.clock += 1;
        self.stamps.insert(key, self.clock);
        while self.total > self.budget {
            let Some(oldest) = self
                .stamps
                .iter()
                .min_by_key(|(_, c)| **c)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(v) = self.map.remove(&oldest) {
                self.total = self.total.saturating_sub(v.cache_size());
            }
            self.stamps.remove(&oldest);
        }
    }
}

impl AppState {
    pub fn new(kef: Arc<Kef>, jf: Arc<Jellyfin>, qm: QueueManager, static_dir: PathBuf) -> AppState {
        AppState {
            kef,
            jf,
            qm,
            static_dir,
            image_cache: StdMutex::new(LruCache::new(IMAGE_CACHE_BYTES)),
            browse_cache: StdMutex::new(LruCache::new(BROWSE_CACHE_CAP)),
        }
    }
}

pub struct ApiError {
    err: anyhow::Error,
    status: StatusCode,
}

impl ApiError {
    fn bad_request(msg: impl std::fmt::Display) -> Self {
        ApiError {
            err: anyhow::anyhow!("{msg}"),
            status: StatusCode::BAD_REQUEST,
        }
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        ApiError {
            err: e,
            status: StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl From<serde_json::Error> for ApiError {
    fn from(e: serde_json::Error) -> Self {
        ApiError::from(anyhow::Error::new(e))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({ "error": self.err.to_string() })),
        )
            .into_response()
    }
}

type ApiResult<T> = std::result::Result<T, ApiError>;

fn str_field(v: &Value, key: &str) -> Value {
    v.get(key).cloned().unwrap_or(Value::Null)
}

/// Parse a UPnP time string ("H:MM:SS" or "MM:SS") into seconds. Returns 0.0
/// for empty / "NOT_IMPLEMENTED" / malformed values.
fn hms_to_secs(s: &str) -> f64 {
    let s = s.trim();
    if s.is_empty() || s == "NOT_IMPLEMENTED" {
        return 0.0;
    }
    let mut secs = 0.0f64;
    for part in s.split(':') {
        match part.trim().parse::<f64>() {
            Ok(v) => secs = secs * 60.0 + v,
            Err(_) => return 0.0,
        }
    }
    secs
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/status", get(status))
        .route("/api/artists", get(artists))
        .route("/api/albums", get(albums))
        .route("/api/tracks", get(tracks))
        .route("/api/playlists", get(playlists))
        .route("/api/search", get(search))
        .route("/api/queue", get(queue))
        .route("/api/play", post(play))
        .route("/api/pause", post(pause))
        .route("/api/resume", post(resume))
        .route("/api/toggle", post(toggle))
        .route("/api/next", post(next))
        .route("/api/prev", post(prev))
        .route("/api/stop", post(stop))
        .route("/api/seek", post(seek))
        .route("/api/volume", post(volume))
        .route("/api/wake", post(wake))
        .route("/api/sleep", post(sleep))
        .route("/api/art/{id}", get(art))
        .route("/manifest.webmanifest", get(manifest))
        .fallback_service(ServeDir::new(state.static_dir.clone()))
        .with_state(state)
}

// ------------------------------------------------------------------ library

async fn status(State(s): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let mut out = serde_json::Map::new();
    match s.kef.transport_info().await {
        Ok(ti) => {
            out.insert("state".into(), json!(ti.state));
            if let Ok(v) = s.kef.get_volume().await {
                out.insert("volume".into(), json!(v));
            }
            let src = s.kef.source().await.unwrap_or_default();
            if !src.is_empty() {
                out.insert("source".into(), json!(src));
            }
            if let Ok(pi) = s.kef.position_info().await {
                out.insert("position".into(), json!(hms_to_secs(&pi.rel_time)));
                out.insert("duration".into(), json!(hms_to_secs(&pi.duration)));
            }
        }
        Err(e) => {
            out.insert("error".into(), json!(e.to_string()));
        }
    }
    let st = s.qm.state().await;
    if let Some(c) = &st.current {
        out.insert("now".into(), json!(format!("{} - {}", c.artist, c.title)));
        out.insert("queue".into(), json!(format!("{}/{} {}", st.index, st.total, st.label)));
    }
    if !out.contains_key("now") {
        if let Value::Object(pd) = s.kef.player_data().await {
            if let Some(title) = pd.get("track").and_then(|t| t.get("title")).and_then(|t| t.as_str()) {
                out.insert("now".into(), json!(title));
            }
        }
    }
    Ok(Json(Value::Object(out)))
}

async fn artists(State(s): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    if let Some(v) = s.browse_cache.lock().unwrap().get("artists") {
        return Ok(Json(v));
    }
    let list = s.jf.artists().await?;
    let out: Vec<Value> = list
        .iter()
        .map(|a| json!({ "Id": str_field(a, "Id"), "Name": str_field(a, "Name") }))
        .collect();
    let out = Value::Array(out);
    s.browse_cache.lock().unwrap().put("artists".into(), out.clone());
    Ok(Json(out))
}

async fn albums(
    State(s): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    let artist = q.get("artist").filter(|s| !s.is_empty()).map(|s| s.as_str());
    let key = format!("albums?artist={}", artist.unwrap_or(""));
    if let Some(v) = s.browse_cache.lock().unwrap().get(&key) {
        return Ok(Json(v));
    }
    let list = s.jf.albums(artist).await?;
    let out: Vec<Value> = list
        .iter()
        .map(|a| {
            json!({
                "Id": str_field(a, "Id"),
                "Name": str_field(a, "Name"),
                "SongCount": str_field(a, "SongCount"),
            })
        })
        .collect();
    let out = Value::Array(out);
    s.browse_cache.lock().unwrap().put(key, out.clone());
    Ok(Json(out))
}

async fn tracks(
    State(s): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    let album = q.get("album").cloned().unwrap_or_default();
    let key = format!("tracks?album={album}");
    if let Some(v) = s.browse_cache.lock().unwrap().get(&key) {
        return Ok(Json(v));
    }
    let list = s.jf.album_tracks(&album).await?;
    let mut out = vec![];
    for t in &list {
        let ms = Jellyfin::audio_stream(t);
        let codec = ms
            .and_then(|m| m.get("Codec"))
            .and_then(|c| c.as_str())
            .or_else(|| t.get("Container").and_then(|c| c.as_str()))
            .unwrap_or("");
        out.push(json!({
            "Id": str_field(t, "Id"),
            "Name": str_field(t, "Name"),
            "MediaStreams": [{
                "Codec": codec,
                "BitDepth": ms.and_then(|m| m.get("BitDepth")).cloned().unwrap_or(Value::Null),
                "SampleRate": ms.and_then(|m| m.get("SampleRate")).cloned().unwrap_or(Value::Null),
            }],
        }));
    }
    let out = Value::Array(out);
    s.browse_cache.lock().unwrap().put(key, out.clone());
    Ok(Json(out))
}

async fn playlists(State(s): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    if let Some(v) = s.browse_cache.lock().unwrap().get("playlists") {
        return Ok(Json(v));
    }
    let list = s.jf.playlists().await?;
    let out: Vec<Value> = list
        .iter()
        .map(|p| json!({ "Id": str_field(p, "Id"), "Name": str_field(p, "Name") }))
        .collect();
    let out = Value::Array(out);
    s.browse_cache.lock().unwrap().put("playlists".into(), out.clone());
    Ok(Json(out))
}

async fn search(
    State(s): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    let term = q.get("q").cloned().unwrap_or_default();
    let key = format!("search?q={term}");
    if let Some(v) = s.browse_cache.lock().unwrap().get(&key) {
        return Ok(Json(v));
    }
    let list = s.jf.search(&term, 30).await?;
    let out: Vec<Value> = list
        .iter()
        .map(|i| {
            json!({
                "Id": str_field(i, "Id"),
                "Name": str_field(i, "Name"),
                "Type": str_field(i, "Type"),
            })
        })
        .collect();
    let out = Value::Array(out);
    s.browse_cache.lock().unwrap().put(key, out.clone());
    Ok(Json(out))
}

async fn queue(State(s): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    Ok(Json(serde_json::to_value(s.qm.queue_view().await)?))
}

// ----------------------------------------------------------------- playback

#[derive(serde::Deserialize)]
struct PlayBody {
    #[serde(rename = "type")]
    kind: String,
    id: String,
}

async fn play(
    State(s): State<Arc<AppState>>,
    Json(body): Json<PlayBody>,
) -> ApiResult<Json<Value>> {
    let (entries, label) = match body.kind.as_str() {
        "album" => {
            let e = s.qm.build_album(&body.id).await?;
            (e, s.qm.state().await.label)
        }
        "playlist" => {
            let e = s.qm.build_playlist(&body.id).await?;
            (e, s.qm.state().await.label)
        }
        "track" => {
            let e = s.qm.build_single(&body.id).await?;
            let label = e.first().map(|t| t.title.clone()).unwrap_or_else(|| "?".into());
            (e, label)
        }
        other => return Err(ApiError::bad_request(format!("bad type '{other}'"))),
    };
    if entries.is_empty() {
        return Err(ApiError::bad_request("queue is empty"));
    }
    s.qm.play(entries.clone(), 0).await?;
    Ok(Json(json!({ "ok": true, "label": label, "count": entries.len() })))
}

async fn pause(State(s): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    s.qm.pause().await;
    Ok(Json(json!({ "ok": true })))
}

async fn resume(State(s): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    s.qm.resume().await;
    Ok(Json(json!({ "ok": true })))
}

async fn toggle(State(s): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let ti = s.kef.transport_info().await?;
    if ti.state == "PLAYING" {
        s.qm.pause().await;
    } else {
        s.qm.resume().await;
    }
    Ok(Json(json!({ "ok": true })))
}

async fn next(State(s): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    s.qm.next().await?;
    Ok(Json(json!({ "ok": true })))
}

async fn prev(State(s): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    s.qm.prev().await?;
    Ok(Json(json!({ "ok": true })))
}

async fn stop(State(s): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    s.qm.stop().await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(serde::Deserialize)]
struct SeekBody {
    position: f64,
}

/// Seek within the current track. Clamps to the reported track duration so a
/// wild drag can't overshoot the end and trip the gapless auto-advance.
async fn seek(
    State(s): State<Arc<AppState>>,
    Json(body): Json<SeekBody>,
) -> ApiResult<Json<Value>> {
    if !body.position.is_finite() || body.position < 0.0 {
        return Err(ApiError::bad_request("position must be a non-negative number"));
    }
    let mut target = body.position;
    if let Ok(pi) = s.kef.position_info().await {
        let dur = hms_to_secs(&pi.duration);
        if dur > 0.0 {
            target = target.min((dur - 0.5).max(0.0));
        }
    }
    s.kef.seek(target).await?;
    Ok(Json(json!({ "ok": true, "position": target })))
}

async fn volume(
    State(s): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    let level: i32 = q
        .get("level")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
        .clamp(0, 100);
    s.kef.set_volume(level).await?;
    Ok(Json(json!({ "ok": true, "volume": level })))
}

async fn wake(State(s): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    s.kef.wake().await?;
    Ok(Json(json!({ "ok": true })))
}

async fn sleep(State(s): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    s.kef.sleep().await?;
    Ok(Json(json!({ "ok": true })))
}

// --------------------------------------------------------------- image/art

async fn art(
    State(s): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> axum::response::Response {
    // sanitize: ids are hex; reject anything unexpected
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    // Cover art is immutable per item id. Tell the browser to cache it for a week
    // and hand back an ETag, so the album hero (and grid revisits) paint from the
    // browser cache instead of re-fetching every cover over a 6-connection pool.
    let etag = format!("\"{id}\"");
    if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        let weak = format!("W/{etag}");
        let hit = inm.split(',').any(|raw| {
            let t = raw.trim();
            t == "*" || t == etag.as_str() || t == weak.as_str()
        });
        if hit {
            return StatusCode::NOT_MODIFIED.into_response();
        }
    }
    // Fast path: serve from the in-memory cache. Bind the result to a `let` first
    // so the MutexGuard is dropped at the `;` — it must NOT be alive across the
    // Jellyfin `.await` below (StdMutexGuard is !Send, which would make the
    // handler future !Send and break the axum Handler bound).
    let cached = s.image_cache.lock().unwrap().get(&id);
    let (ct, bytes) = match cached {
        Some(v) => v,
        None => match s.jf.primary_image(&id).await {
            Ok(v) => {
                s.image_cache.lock().unwrap().put(id.clone(), v.clone());
                v
            }
            Err(_) => return StatusCode::NOT_FOUND.into_response(),
        },
    };
    (
        [
            (header::CONTENT_TYPE, ct),
            (header::CACHE_CONTROL, "public, max-age=604800".to_string()),
            (header::ETAG, etag),
        ],
        bytes,
    )
        .into_response()
}

async fn manifest(State(s): State<Arc<AppState>>) -> Response {
    let path = s.static_dir.join("manifest.webmanifest");
    match std::fs::read_to_string(&path) {
        Ok(body) => (
            [(header::CONTENT_TYPE, "application/manifest+json")],
            body,
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}