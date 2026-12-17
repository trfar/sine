//! Jellyfin 12.x REST client for Sine.
//!
//! Auth follows Jellyfin 12.0 rules: only the `Authorization: MediaBrowser Token=...`
//! header and the `?ApiKey=` (capital A) query parameter work. Renderer-fetched
//! stream URLs must carry ?ApiKey= because the speaker cannot send headers.

use anyhow::{anyhow, Context, Result};
use serde_json::Value;
use std::time::Duration;

/// LSX II network playback supports (KEF spec): MQA, DSD, FLAC, WAV, AIFF, ALAC,
/// AAC, WMA, MP3, M4A, LPCM, Ogg Vorbis — up to 384kHz/24bit. Everything else
/// (e.g. Opus) gets transcoded losslessly to FLAC by the bridge.
const DIRECT_STREAM_CODECS: &[&str] = &[
    "flac", "alac", "mp3", "aac", "vorbis", "wma", "pcm_s16le", "pcm_s24le",
    "pcm_s32le", "pcm_s16be", "pcm_f32le", "mqa", "dsd", "adpcm", "truehd",
];

/// Container-level decision (GetItems responses carry Container, not MediaStreams).
/// Excluded on purpose: ape, wv, oga (vorbis/opus ambiguous) — KEF doesn't list
/// them; they get transcoded to FLAC losslessly instead.
const DIRECT_STREAM_CONTAINERS: &[&str] = &[
    "flac", "wav", "aiff", "aif", "aifc", "mp3", "m4a", "mp4", "m4b", "ogg",
    "wma", "asf", "dsf", "dff", "mqa", "adts", "aac",
];

fn in_set(s: &str, set: &[&str]) -> bool {
    set.iter().any(|x| *x == s)
}

fn mime_by_codec(codec: &str) -> Option<&'static str> {
    Some(match codec {
        "flac" => "audio/flac",
        "alac" => "audio/mp4",
        "mp3" => "audio/mpeg",
        "aac" => "audio/mp4",
        "vorbis" => "audio/ogg",
        "wav" => "audio/wav",
        "pcm_s16le" | "pcm_s24le" | "pcm_s32le" => "audio/wav",
        "m4a" | "mp4" => "audio/mp4",
        "ogg" => "audio/ogg",
        "wma" => "audio/x-ms-wma",
        "dsf" | "dff" => "audio/dsd",
        "mqa" => "audio/flac",
        _ => return None,
    })
}

/// Max artwork side requested from Jellyfin. Capping here bounds the encoded
/// bytes we cache and the decoded RAM cost; tuned for a phone PWA rather than
/// a desktop hi-res panel.
const ART_MAX_SIDE: u32 = 800;

pub struct Jellyfin {
    url: String,
    key: String,
    http: reqwest::Client,
    uid: std::sync::Mutex<Option<String>>,
}

impl Jellyfin {
    pub fn new(url: &str, api_key: &str) -> Jellyfin {
        Jellyfin {
            url: url.trim_end_matches('/').to_string(),
            key: api_key.to_string(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .expect("reqwest client"),
            uid: std::sync::Mutex::new(None),
        }
    }

    fn auth_header(&self) -> String {
        format!(
            "MediaBrowser Token=\"{}\", Client=\"sine\", Device=\"sine\", \
             DeviceId=\"sine-001\", Version=\"1.0.0\"",
            self.key
        )
    }

    async fn get(&self, path: &str, params: &[(String, String)]) -> Result<Value> {
        let resp = self
            .http
            .get(format!("{}{}", self.url, path))
            .query(params)
            .header("AUTHORIZATION", self.auth_header())
            .header("ACCEPT", "application/json")
            .send()
            .await
            .with_context(|| format!("{path} request"))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let snippet: String = text.chars().take(200).collect();
            return Err(anyhow!("{path} -> HTTP {status}: {snippet}"));
        }
        Ok(resp.json().await.context("json decode")?)
    }

    pub async fn user_id(&self) -> Result<String> {
        {
            let guard = self.uid.lock().unwrap();
            if let Some(u) = guard.clone() {
                return Ok(u);
            }
        }
        let users = self.get("/Users", &[]).await?;
        let items = users
            .get("Items")
            .and_then(|v| v.as_array())
            .cloned()
            .or_else(|| users.as_array().cloned())
            .unwrap_or_default();
        let mut chosen: Option<String> = None;
        for u in &items {
            let is_admin = u
                .get("Policy")
                .and_then(|p| p.get("IsAdministrator"))
                .and_then(|v| v.as_bool())
                == Some(true);
            if is_admin {
                chosen = u.get("Id").and_then(|v| v.as_str()).map(|s| s.to_string());
                break;
            }
        }
        if chosen.is_none() {
            chosen = items
                .first()
                .and_then(|u| u.get("Id"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
        }
        let chosen = chosen.ok_or_else(|| anyhow!("no users found on server"))?;
        *self.uid.lock().unwrap() = Some(chosen.clone());
        Ok(chosen)
    }

    /// Fetch an item's primary image as raw bytes (server-side proxy keeps the
    /// API key out of the browser). Returns (content_type, bytes).
    pub async fn primary_image(&self, item_id: &str) -> Result<(String, Vec<u8>)> {
        let resp = self
            .http
            .get(format!(
                "{}/Items/{}/Images/Primary?maxWidth={}&maxHeight={}",
                self.url, item_id, ART_MAX_SIDE, ART_MAX_SIDE
            ))
            .header("AUTHORIZATION", self.auth_header())
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .with_context(|| format!("image {item_id} request"))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(anyhow!("image {item_id} -> HTTP {status}"));
        }
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("image/jpeg")
            .to_string();
        let bytes = resp.bytes().await.context("image bytes")?.to_vec();
        Ok((ct, bytes))
    }

    // -------------------------------------------------------------- library

    fn items_of(v: Value) -> Vec<Value> {
        match v {
            Value::Object(mut o) => o
                .remove("Items")
                .and_then(|i| i.as_array().cloned())
                .unwrap_or_default(),
            Value::Array(a) => a,
            _ => vec![],
        }
    }

    pub async fn artists(&self) -> Result<Vec<Value>> {
        let v = self
            .get("/Artists", &[("Recursive".into(), "true".into()), ("SortBy".into(), "SortName".into())])
            .await?;
        Ok(Self::items_of(v))
    }

    pub async fn albums(&self, artist_id: Option<&str>) -> Result<Vec<Value>> {
        let mut params: Vec<(String, String)> = vec![
            ("IncludeItemTypes".into(), "MusicAlbum".into()),
            ("Recursive".into(), "true".into()),
            ("SortBy".into(), "SortName".into()),
            ("EnableImages".into(), "false".into()),
        ];
        if let Some(aid) = artist_id {
            params.push(("ArtistIds".into(), aid.to_string()));
        }
        let v = self.get("/Items", &params).await?;
        Ok(Self::items_of(v))
    }

    pub async fn album_tracks(&self, album_id: &str) -> Result<Vec<Value>> {
        let v = self
            .get(
                "/Items",
                &[
                    ("IncludeItemTypes".into(), "Audio".into()),
                    ("ParentId".into(), album_id.to_string()),
                    ("SortBy".into(), "ParentIndexNumber,IndexNumber".into()),
                ],
            )
            .await?;
        Ok(Self::items_of(v))
    }

    pub async fn playlists(&self) -> Result<Vec<Value>> {
        // 12.x: no GET /Playlists collection — playlists come back as items
        let uid = self.user_id().await?;
        let v = self
            .get(
                &format!("/Users/{uid}/Items"),
                &[("IncludeItemTypes".into(), "Playlist".into()), ("Recursive".into(), "true".into())],
            )
            .await?;
        Ok(Self::items_of(v))
    }

    pub async fn playlist(&self, playlist_id: &str) -> Result<Value> {
        self.get(&format!("/Playlists/{playlist_id}"), &[]).await
    }

    pub async fn playlist_items(&self, playlist_id: &str) -> Result<Vec<Value>> {
        let v = self.get(&format!("/Playlists/{playlist_id}/Items"), &[]).await?;
        Ok(Self::items_of(v))
    }

    pub async fn search(&self, term: &str, limit: i32) -> Result<Vec<Value>> {
        let v = self
            .get(
                "/Items",
                &[
                    ("SearchTerm".into(), term.to_string()),
                    ("Recursive".into(), "true".into()),
                    ("Limit".into(), limit.to_string()),
                    ("IncludeItemTypes".into(), "Audio,MusicAlbum,MusicArtist,Playlist".into()),
                ],
            )
            .await?;
        Ok(Self::items_of(v))
    }

    pub async fn item(&self, item_id: &str) -> Result<Value> {
        let uid = self.user_id().await?;
        self.get(&format!("/Users/{uid}/Items/{item_id}"), &[]).await
    }

    /// Find an album/playlist by (fuzzy) name: exact match first, then substring.
    pub async fn resolve_by_name(&self, name: &str, kind: Option<&str>) -> Result<Option<Value>> {
        let name_l = name.to_lowercase();
        let mut candidates: Vec<( &str, Value)> = vec![];
        if kind.is_none() || kind == Some("album") {
            for a in self.albums(None).await? {
                candidates.push(("album", a));
            }
        }
        if kind.is_none() || kind == Some("playlist") {
            for p in self.playlists().await? {
                candidates.push(("playlist", p));
            }
        }
        let name_of = |v: &Value| v.get("Name").and_then(|n| n.as_str()).unwrap_or("").to_lowercase();
        for (_, it) in &candidates {
            if name_of(it) == name_l {
                return Ok(Some(it.clone()));
            }
        }
        for (_, it) in &candidates {
            if name_of(it).contains(&name_l) {
                return Ok(Some(it.clone()));
            }
        }
        Ok(None)
    }

    // ---------------------------------------------------------------- audio

    pub fn audio_stream(item: &Value) -> Option<&Value> {
        item.get("MediaStreams")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.iter().find(|ms| ms.get("Type").and_then(|t| t.as_str()) == Some("Audio")))
    }

    pub fn needs_transcode(&self, item: &Value) -> bool {
        let codec = Self::audio_stream(item)
            .and_then(|ms| ms.get("Codec"))
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .to_lowercase();
        if in_set(&codec, DIRECT_STREAM_CODECS) {
            return false;
        }
        let container = Self::audio_stream(item)
            .and_then(|ms| ms.get("Container"))
            .and_then(|c| c.as_str())
            .or_else(|| item.get("Container").and_then(|c| c.as_str()))
            .unwrap_or("")
            .to_lowercase();
        !in_set(&container, DIRECT_STREAM_CONTAINERS)
    }

    pub fn mime_for(&self, item: &Value) -> String {
        let codec = Self::audio_stream(item)
            .and_then(|ms| ms.get("Codec"))
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .to_lowercase();
        if let Some(m) = mime_by_codec(&codec) {
            return m.to_string();
        }
        let container = Self::audio_stream(item)
            .and_then(|ms| ms.get("Container"))
            .and_then(|c| c.as_str())
            .or_else(|| item.get("Container").and_then(|c| c.as_str()))
            .unwrap_or("")
            .to_lowercase();
        match container.as_str() {
            "flac" => "audio/flac",
            "wav" => "audio/wav",
            "mp3" => "audio/mpeg",
            "m4a" | "mp4" => "audio/mp4",
            "ogg" => "audio/ogg",
            "aiff" | "aif" => "audio/x-aiff",
            _ => "audio/flac",
        }
        .to_string()
    }

    /// URL the KEF fetches directly. Carries ?ApiKey= (12.x query auth).
    pub fn stream_url(&self, item_id: &str, transcode: bool, base_url: Option<&str>) -> String {
        let base = base_url.unwrap_or(&self.url).trim_end_matches('/');
        if transcode {
            format!("{base}/audio/{item_id}/universal?audioCodec=flac&ApiKey={}", self.key)
        } else {
            format!("{base}/audio/{item_id}/stream?static=true&ApiKey={}", self.key)
        }
    }

    pub fn track_label(&self, item: &Value) -> String {
        let name = item
            .get("Name")
            .and_then(|n| n.as_str())
            .or_else(|| item.get("SortName").and_then(|n| n.as_str()))
            .unwrap_or("?");
        let artists = item
            .get("Artist")
            .and_then(|a| a.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        if artists.is_empty() {
            name.to_string()
        } else {
            format!("{artists} - {name}")
        }
    }
}