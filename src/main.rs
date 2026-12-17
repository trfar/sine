//! sine — stream your Jellyfin library to a KEF LSX II over plain unicast HTTP.
//!
//! No DLNA/SSDP discovery needed: the app browses Jellyfin's REST API, builds
//! stream URLs (bit-perfect direct for supported codecs, lossless FLAC transcode
//! otherwise) and commands the speaker's Rygel AVTransport service to play them.
//!
//! Config (env or ~/.config/sine/config.json):
//!   KEF_IP             speaker IP
//!   JELLYFIN_URL       server base URL
//!   JELLYFIN_API_KEY   API key (Dashboard -> Advanced -> API Keys)
//!   JELLYFIN_LAN_URL   optional separate base URL the speaker must use to fetch
//!                      audio (defaults to JELLYFIN_URL)

mod config;
mod jellyfin;
mod kef;
mod queue;
mod server;

use anyhow::{anyhow, Result};
use clap::{Parser, Subcommand};
use jellyfin::Jellyfin;
use kef::Kef;
use queue::QueueManager;
use std::sync::Arc;

#[derive(Parser)]
#[command(name = "sine", version, about, long_about = None)]
struct Cli {
    /// KEF speaker IP
    #[arg(long, global = true)]
    kef_ip: Option<String>,
    /// Jellyfin base URL
    #[arg(long, global = true)]
    jellyfin_url: Option<String>,
    /// Jellyfin API key
    #[arg(long, global = true)]
    jellyfin_api_key: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Speaker state, volume, position
    Status,
    /// Now playing (KEF native player data)
    Now,
    /// Power on / wake on wifi source
    Wake,
    /// Put speaker in standby
    Sleep,
    /// List Jellyfin artists
    Artists,
    /// List albums (optionally for one artist)
    Albums { artist: Option<String> },
    /// List tracks of an album (id or name)
    Tracks { album: String },
    /// List Jellyfin playlists
    Playlists,
    /// Search library
    Search { term: String },
    /// Play one track (id)
    PlayTrack {
        id: String,
        /// exit after starting (no auto-advance)
        #[arg(long)]
        detach: bool,
    },
    /// Play an album (id or name)
    PlayAlbum {
        reference: String,
        #[arg(long)]
        detach: bool,
    },
    /// Play a playlist (id or name)
    PlayPlaylist {
        reference: String,
        #[arg(long)]
        detach: bool,
    },
    /// Pause
    Pause,
    /// Resume
    Resume,
    /// Toggle play/pause
    Toggle,
    /// Next track
    Next,
    /// Previous track
    Prev,
    /// Stop
    Stop,
    /// Get/set volume, mute, unmute
    Volume {
        level: Option<i32>,
        action: Option<String>,
    },
    /// Web UI + HTTP API (phone control)
    Serve {
        #[arg(long, default_value = "0.0.0.0")]
        host: String,
        #[arg(long, default_value_t = 8080)]
        port: u16,
    },
    /// Liveness probe for container healthchecks (needs no config)
    Healthcheck {
        /// address to probe
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        /// port to probe
        #[arg(long, default_value_t = 8080)]
        port: u16,
    },
}

/// Jellyfin item ids are hex strings (typically 32 chars). Requiring hex — not
/// just alphanumeric — avoids misclassifying a long all-letter name like
/// "GreatestHitsCollection" as an id.
fn looks_like_id(s: &str) -> bool {
    s.len() >= 20 && s.chars().all(|c| c.is_ascii_hexdigit())
}

async fn resolve_album(jf: &Jellyfin, reference: &str) -> Result<String> {
    if looks_like_id(reference) {
        return Ok(reference.to_string());
    }
    match jf.resolve_by_name(reference, Some("album")).await? {
        Some(v) => Ok(v.get("Id").and_then(|i| i.as_str()).unwrap_or("").to_string()),
        None => Err(anyhow!("no album matching '{reference}'")),
    }
}

async fn resolve_playlist(jf: &Jellyfin, reference: &str) -> Result<String> {
    if looks_like_id(reference) {
        return Ok(reference.to_string());
    }
    match jf.resolve_by_name(reference, Some("playlist")).await? {
        Some(v) => Ok(v.get("Id").and_then(|i| i.as_str()).unwrap_or("").to_string()),
        None => Err(anyhow!("no playlist matching '{reference}'")),
    }
}

fn extract_dc_title(meta: &str) -> Option<String> {
    const OPEN: &str = "<dc:title>";
    const CLOSE: &str = "</dc:title>";
    let start = meta.find(OPEN)? + OPEN.len();
    let end = meta[start..].find(CLOSE)? + start;
    Some(meta[start..end].to_string())
}

async fn print_status(kef: &Kef) -> Result<()> {
    let ti = kef.transport_info().await?;
    let pi = kef.position_info().await?;
    let vol = kef.get_volume().await.unwrap_or(-1);
    let src = kef.source().await.unwrap_or_default();
    println!(
        "state={:<15} vol={:<3} source={:<10} pos={} / {}",
        ti.state,
        vol,
        src,
        pi.rel_time,
        pi.duration
    );
    Ok(())
}

async fn run_play(qm: &QueueManager, entries: Vec<queue::TrackEntry>, label: String, detach: bool) -> Result<()> {
    if entries.is_empty() {
        return Err(anyhow!("queue is empty"));
    }
    let title = entries[0].title.clone();
    let artist = entries[0].artist.clone();
    let mode = if entries[0].transcode { "(transcode->flac)" } else { "(direct/bit-perfect)" };
    qm.play(entries, 0).await?;
    println!("playing 1/? [{label}]: {artist} - {title}  {mode}");
    if !detach {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                println!("\n(detaching; speaker keeps playing current track, auto-advance stopped)");
            }
        }
    }
    Ok(())
}

/// TCP liveness probe used by the container HEALTHCHECK. Connects to the web
/// server's port and exits 0 on success; needs no config or external services.
async fn health_probe(host: &str, port: u16) -> Result<()> {
    let addr = format!("{host}:{port}");
    match tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::net::TcpStream::connect(&addr),
    )
    .await
    {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(anyhow!("healthcheck {addr}: {e}")),
        Err(_) => Err(anyhow!("healthcheck {addr}: timed out")),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    // Container liveness probe: handled before config load so it works even
    // when no speaker/Jellyfin is configured.
    if let Cmd::Healthcheck { host, port } = &cli.cmd {
        return health_probe(host, *port).await;
    }

    let cfg = config::Config::load(cli.kef_ip, cli.jellyfin_url, cli.jellyfin_api_key);
    if cfg.kef_ip.is_empty() {
        return Err(anyhow!(
            "speaker IP not configured: pass --kef-ip, set KEF_IP, or set kef_ip in the config file"
        ));
    }
    if !cfg.jf_key.is_empty() && cfg.jf_url.is_empty() {
        return Err(anyhow!(
            "Jellyfin URL not configured: pass --jellyfin-url, set JELLYFIN_URL, or set jellyfin_url in the config file"
        ));
    }
    let kef = Arc::new(Kef::new(&cfg.kef_ip));
    let jf: Option<Arc<Jellyfin>> = if cfg.jf_key.is_empty() {
        eprintln!(
            "warning: no Jellyfin API key configured (set jellyfin_api_key in config or \
             JELLYFIN_API_KEY env); browse/play commands disabled"
        );
        None
    } else {
        Some(Arc::new(Jellyfin::new(&cfg.jf_url, &cfg.jf_key)))
    };
    let need_jf = || -> Result<Arc<Jellyfin>> {
        jf.clone().ok_or_else(|| anyhow!("Jellyfin API key not configured — see --help"))
    };

    match cli.cmd {
        Cmd::Status => print_status(&kef).await,
        Cmd::Now => {
            let pd = kef.player_data().await;
            if !pd.is_null() {
                let s = serde_json::to_string_pretty(&pd).unwrap_or_default();
                println!("KEF native player: {}", &s.chars().take(800).collect::<String>());
            }
            if let Ok(pi) = kef.position_info().await {
                if let Some(t) = extract_dc_title(&pi.meta) {
                    println!("current title: {t}");
                }
            }
            Ok(())
        }
        Cmd::Wake => {
            kef.wake().await?;
            println!("waking…");
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            println!("source: {}", kef.source().await.unwrap_or_default());
            Ok(())
        }
        Cmd::Sleep => {
            kef.sleep().await?;
            println!("standby set");
            Ok(())
        }
        Cmd::Artists => {
            let jf = need_jf()?;
            for a in jf.artists().await? {
                println!("{}  {}", a.get("Id").and_then(|v| v.as_str()).unwrap_or("?"),
                         a.get("Name").and_then(|v| v.as_str()).unwrap_or("?"));
            }
            Ok(())
        }
        Cmd::Albums { artist } => {
            let jf = need_jf()?;
            let artist_id = match artist {
                Some(name) => {
                    let artists = jf.artists().await?;
                    let id = artists.iter().find(|a| {
                        a.get("Name").and_then(|n| n.as_str()).unwrap_or("").to_lowercase()
                            == name.to_lowercase()
                    }).and_then(|a| a.get("Id").and_then(|v| v.as_str()).map(|s| s.to_string()));
                    match id {
                        Some(id) => Some(id),
                        None => return Err(anyhow!("no artist '{name}'")),
                    }
                }
                None => None,
            };
            for al in jf.albums(artist_id.as_deref()).await? {
                println!("{}  {}  ({} tracks)",
                    al.get("Id").and_then(|v| v.as_str()).unwrap_or("?"),
                    al.get("Name").and_then(|v| v.as_str()).unwrap_or("?"),
                    al.get("SongCount").map(|v| v.to_string()).unwrap_or_else(|| "?".into()));
            }
            Ok(())
        }
        Cmd::Tracks { album } => {
            let jf = need_jf()?;
            let album_id = resolve_album(&jf, &album).await?;
            let tracks = jf.album_tracks(&album_id).await?;
            for (i, t) in tracks.iter().enumerate() {
                let disc = t.get("ParentIndexNumber").and_then(|v| v.as_i64());
                let num = t.get("IndexNumber").and_then(|v| v.as_i64());
                let prefix = match (disc, num) {
                    (Some(d), Some(n)) => format!("{d}-{n:02}"),
                    (None, Some(n)) => format!("{n:02}"),
                    _ => format!("{:02}", i + 1),
                };
                let ms = Jellyfin::audio_stream(t);
                let fmt = ms.and_then(|m| m.get("Codec")).and_then(|c| c.as_str())
                    .or_else(|| t.get("Container").and_then(|c| c.as_str()))
                    .unwrap_or("?").to_uppercase();
                let detail = match ms.and_then(|m| m.get("SampleRate")).and_then(|v| v.as_f64()) {
                    Some(sr) if sr > 0.0 => {
                        let bd = ms.and_then(|m| m.get("BitDepth")).map(|v| v.to_string()).unwrap_or("?".into());
                        format!("{fmt} {bd}/{:.1}k", sr / 1000.0)
                    }
                    _ => fmt,
                };
                println!("{prefix:>6}  {}  {}  [{detail}]",
                    t.get("Id").and_then(|v| v.as_str()).unwrap_or("?"),
                    t.get("Name").and_then(|v| v.as_str()).unwrap_or("?"));
            }
            Ok(())
        }
        Cmd::Playlists => {
            let jf = need_jf()?;
            for p in jf.playlists().await? {
                println!("{}  {}", p.get("Id").and_then(|v| v.as_str()).unwrap_or("?"),
                         p.get("Name").and_then(|v| v.as_str()).unwrap_or("?"));
            }
            Ok(())
        }
        Cmd::Search { term } => {
            let jf = need_jf()?;
            for it in jf.search(&term, 30).await? {
                let kind = it.get("Type").and_then(|v| v.as_str()).unwrap_or("?");
                let extra = it.get("Album").and_then(|v| v.as_str()).unwrap_or("")
                    .to_string();
                let label = jf.track_label(&it);
                println!("[{}] {}{}", kind, label,
                    if extra.is_empty() { String::new() } else { format!("  ({extra})") });
            }
            Ok(())
        }
        Cmd::PlayTrack { id, detach } => {
            let jf = need_jf()?;
            let qm = QueueManager::new(kef.clone(), jf.clone(), cfg.jf_lan_url.clone());
            let entries = qm.build_single(&id).await?;
            let label = entries.first().map(|e| e.title.clone()).unwrap_or_else(|| "?".into());
            run_play(&qm, entries, label, detach).await
        }
        Cmd::PlayAlbum { reference, detach } => {
            let jf = need_jf()?;
            let qm = QueueManager::new(kef.clone(), jf.clone(), cfg.jf_lan_url.clone());
            let album_id = resolve_album(&jf, &reference).await?;
            let entries = qm.build_album(&album_id).await?;
            let label = qm.state().await.label;
            run_play(&qm, entries, label, detach).await
        }
        Cmd::PlayPlaylist { reference, detach } => {
            let jf = need_jf()?;
            let qm = QueueManager::new(kef.clone(), jf.clone(), cfg.jf_lan_url.clone());
            let pl_id = resolve_playlist(&jf, &reference).await?;
            let entries = qm.build_playlist(&pl_id).await?;
            let label = qm.state().await.label;
            run_play(&qm, entries, label, detach).await
        }
        Cmd::Pause => { kef.pause().await?; println!("paused"); Ok(()) }
        Cmd::Resume => { kef.play().await?; println!("resumed"); Ok(()) }
        Cmd::Toggle => {
            let ti = kef.transport_info().await?;
            if ti.state == "PLAYING" { kef.pause().await?; println!("paused"); }
            else { kef.play().await?; println!("resumed"); }
            Ok(())
        }
        Cmd::Next => { kef.next_track().await?; println!("next (renderer)"); Ok(()) }
        Cmd::Prev => { kef.previous_track().await?; println!("prev (renderer)"); Ok(()) }
        Cmd::Stop => { kef.stop().await?; println!("stopped"); Ok(()) }
        Cmd::Volume { level, action } => {
            match (level, action.as_deref()) {
                (Some(l), _) => { kef.set_volume(l).await?; println!("volume -> {l}"); }
                (None, Some("mute")) => { kef.set_mute(true).await?; println!("muted"); }
                (None, Some("unmute")) => { kef.set_mute(false).await?; println!("unmuted"); }
                _ => println!("volume: {} mute: {}", kef.get_volume().await?, kef.get_mute().await?),
            }
            Ok(())
        }
        Cmd::Serve { host, port } => {
            let jf = need_jf()?;
            let static_dir = std::env::var("SINE_STATIC")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|_| std::env::current_dir().unwrap().join("static"));
            let state = Arc::new(server::AppState::new(
                kef.clone(),
                jf.clone(),
                QueueManager::new(kef.clone(), jf.clone(), cfg.jf_lan_url.clone()),
                static_dir,
            ));
            let app = server::router(state);
            let addr = format!("{host}:{port}");
            let listener = tokio::net::TcpListener::bind(&addr).await?;
            println!("sine UI on http://{host}:{port}/  (KEF {}, Jellyfin {})", cfg.kef_ip, cfg.jf_url);
            println!("note: if a firewall is active, allow this port for phone access");
            axum::serve(listener, app).await?;
            Ok(())
        }
        // Handled before config load (see top of main); unreachable here.
        Cmd::Healthcheck { .. } => Ok(()),
    }
}