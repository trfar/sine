//! KEF LSX II control over the local network — no SSDP/multicast required.
//!
//! Two control planes, both unicast:
//!   * Rygel UPnP AVTransport/RenderingControl SOAP on port 16500 (stream URI,
//!     transport, volume) — what any DLNA control point uses.
//!   * KEF's own local HTTP API on port 80 (power/source/now-playing/mute).

use anyhow::{anyhow, Context, Result};
use quick_xml::events::Event;
use quick_xml::Reader;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

const AVT_NS: &str = "urn:schemas-upnp-org:service:AVTransport:2";
const RC_NS: &str = "urn:schemas-upnp-org:service:RenderingControl:2";

/// Escape a string for use as XML text/attribute content.
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Unwrap KEF typed values: {"type": "string_", "string_": v} -> v, and
/// single-element arrays -> the element.
fn unwrap_kef(v: Value) -> Value {
    let v = match v {
        Value::Array(a) if !a.is_empty() => a.into_iter().next().unwrap(),
        other => other,
    };
    if let Some(obj) = v.as_object() {
        if let Some(t) = obj.get("type").and_then(|t| t.as_str()) {
            if let Some(val) = obj.get(t) {
                return val.clone();
            }
        }
    }
    v
}

/// Parse a SOAP response body into the action-response's child elements.
/// Returns Err on a SOAP Fault or missing response.
fn soap_parse(body: &str) -> Result<HashMap<String, String>> {
    let mut reader = Reader::from_str(body);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut depth: i32 = 0;
    let mut resp_child_depth: Option<i32> = None;
    let mut resp_found = false;
    let mut out: HashMap<String, String> = HashMap::new();
    let mut cur: Option<String> = None;
    let mut in_fault = false;
    let mut capturing_fault = false;
    let mut fault_msg = String::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                depth += 1;
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if local == "Fault" {
                    in_fault = true;
                }
                if local == "faultstring" {
                    capturing_fault = true;
                }
                if local.ends_with("Response") {
                    resp_found = true;
                    if resp_child_depth.is_none() {
                        resp_child_depth = Some(depth + 1);
                    }
                }
                if resp_child_depth == Some(depth) && cur.is_none() {
                    cur = Some(local);
                }
            }
            Ok(Event::Empty(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if local.ends_with("Response") {
                    resp_found = true;
                    if resp_child_depth.is_none() {
                        resp_child_depth = Some(depth + 2);
                    }
                }
                if resp_child_depth == Some(depth) {
                    out.insert(local, String::new());
                }
            }
            Ok(Event::Text(e)) => {
                let text = e
                    .unescape()
                    .context("SOAP text unescape")?
                    .trim()
                    .to_string();
                if capturing_fault {
                    fault_msg = text;
                } else if resp_child_depth == Some(depth) {
                    if let Some(tag) = &cur {
                        out.insert(tag.clone(), text);
                    }
                }
            }
            Ok(Event::CData(e)) => {
                let text = String::from_utf8_lossy(&e).trim().to_string();
                if resp_child_depth == Some(depth) {
                    if let Some(tag) = &cur {
                        out.insert(tag.clone(), text);
                    }
                }
            }
            Ok(Event::End(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if local == "faultstring" {
                    capturing_fault = false;
                }
                depth -= 1;
                cur = None;
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(anyhow!("XML parse error: {e}")),
            _ => {}
        }
        buf.clear();
    }

    if in_fault {
        return Err(anyhow!("SOAP fault: {}", if fault_msg.is_empty() { "(no detail)" } else { &fault_msg }));
    }
    if !resp_found {
        return Err(anyhow!("no response element in body"));
    }
    Ok(out)
}

#[derive(Clone)]
pub struct Kef {
    avt: String,
    rc: String,
    api: String,
    http: reqwest::Client,
}

impl Kef {
    pub fn new(ip: &str) -> Kef {
        Kef {
            avt: format!("http://{ip}:16500/Control/LibRygelRenderer/RygelAVTransport"),
            rc: format!("http://{ip}:16500/Control/LibRygelRenderer/RygelRenderingControl"),
            api: format!("http://{ip}:80"),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(8))
                .build()
                .expect("reqwest client"),
        }
    }

    async fn soap(
        &self,
        url: &str,
        ns: &str,
        action: &str,
        args: &[(&str, String)],
    ) -> Result<HashMap<String, String>> {
        let body_args: String = args
            .iter()
            .map(|(k, v)| format!("<{k}>{v}</{k}>"))
            .collect();
        let envelope = format!(
            concat!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>",
                "<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" ",
                "s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">",
                "<s:Body><u:{action} xmlns:u=\"{ns}\">{body_args}</u:{action}></s:Body>",
                "</s:Envelope>"
            ),
            action = action,
            ns = ns,
            body_args = body_args
        );
        let resp = self
            .http
            .post(url)
            .header("SOAPACTION", format!("\"{ns}#{action}\""))
            .header("CONTENT-TYPE", "text/xml; charset=\"utf-8\"")
            .header("ACCEPT-Encoding", "identity")
            .body(envelope)
            .send()
            .await
            .with_context(|| format!("SOAP {action} request"))?;
        let status = resp.status();
        let raw = resp.text().await.context("SOAP read body")?;
        if !status.is_success() {
            let snippet: String = raw.chars().take(300).collect();
            return Err(anyhow!("SOAP {action} -> HTTP {status}: {snippet}"));
        }
        soap_parse(&raw).with_context(|| format!("SOAP {action}"))
    }

    // ------------------------------------------------------ transport (AVT:2)

    fn didl_meta(uri: &str, title: &str, mime: &str, artist: &str, album: &str) -> String {
        let id_suffix: String = uri.chars().rev().take(16).collect::<Vec<_>>().into_iter().rev().collect();
        format!(
            concat!(
                "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" ",
                "xmlns:dc=\"http://purl.org/dc/elements/1.1/\" ",
                "xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\">",
                "<item id=\"jf-{id}\" parentID=\"-1\" restricted=\"0\">",
                "<dc:title>{title}</dc:title>",
                "<upnp:artist>{artist}</upnp:artist>",
                "<upnp:album>{album}</upnp:album>",
                "<upnp:class>object.item.audioItem.musicTrack</upnp:class>",
                "<res protocolInfo=\"http-get:*:{mime}:*\">{uri}</res>",
                "</item></DIDL-Lite>"
            ),
            id = xml_escape(&id_suffix),
            title = xml_escape(title),
            artist = xml_escape(artist),
            album = xml_escape(album),
            mime = mime,
            uri = xml_escape(uri),
        )
    }

    fn next_meta(uri: &str, title: &str, mime: &str) -> String {
        format!(
            concat!(
                "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" ",
                "xmlns:dc=\"http://purl.org/dc/elements/1.1/\" ",
                "xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\">",
                "<item id=\"jf-next\" parentID=\"-1\" restricted=\"0\">",
                "<dc:title>{title}</dc:title>",
                "<upnp:class>object.item.audioItem.musicTrack</upnp:class>",
                "<res protocolInfo=\"http-get:*:{mime}:*\">{uri}</res>",
                "</item></DIDL-Lite>"
            ),
            title = xml_escape(title),
            mime = mime,
            uri = xml_escape(uri),
        )
    }

    pub async fn set_uri(&self, uri: &str, title: &str, mime: &str, artist: &str, album: &str) -> Result<()> {
        let meta = Self::didl_meta(uri, title, mime, artist, album);
        self.soap(&self.avt, AVT_NS, "SetAVTransportURI", &[
            ("InstanceID", "0".into()),
            ("CurrentURI", xml_escape(uri)),
            ("CurrentURIMetaData", xml_escape(&meta)),
        ]).await?;
        Ok(())
    }

    pub async fn set_next_uri(&self, uri: &str, title: &str, mime: &str) -> Result<()> {
        let meta = Self::next_meta(uri, title, mime);
        self.soap(&self.avt, AVT_NS, "SetNextAVTransportURI", &[
            ("InstanceID", "0".into()),
            ("NextURI", xml_escape(uri)),
            ("NextURIMetaData", xml_escape(&meta)),
        ]).await?;
        Ok(())
    }

    pub async fn play(&self) -> Result<()> {
        self.soap(&self.avt, AVT_NS, "Play", &[("InstanceID", "0".into()), ("Speed", "1".into())]).await?;
        Ok(())
    }

    pub async fn pause(&self) -> Result<()> {
        self.soap(&self.avt, AVT_NS, "Pause", &[("InstanceID", "0".into())]).await?;
        Ok(())
    }

    pub async fn stop(&self) -> Result<()> {
        self.soap(&self.avt, AVT_NS, "Stop", &[("InstanceID", "0".into())]).await?;
        Ok(())
    }

    /// Seek within the current track to an absolute position (seconds).
    /// Rygel only accepts Unit ABS_TIME/REL_TIME/TRACK_NR — "TIME" faults 710.
    pub async fn seek(&self, secs: f64) -> Result<()> {
        let s = secs.max(0.0) as u64;
        let target = format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60);
        self.soap(&self.avt, AVT_NS, "Seek", &[
            ("InstanceID", "0".into()),
            ("Unit", "ABS_TIME".into()),
            ("Target", target),
        ]).await?;
        Ok(())
    }

    pub async fn next_track(&self) -> Result<()> {
        self.soap(&self.avt, AVT_NS, "Next", &[("InstanceID", "0".into()), ("Speed", "1".into())]).await?;
        Ok(())
    }

    pub async fn previous_track(&self) -> Result<()> {
        self.soap(&self.avt, AVT_NS, "Previous", &[("InstanceID", "0".into()), ("Speed", "1".into())]).await?;
        Ok(())
    }

    pub async fn transport_info(&self) -> Result<TransportInfo> {
        let r = self.soap(&self.avt, AVT_NS, "GetTransportInfo", &[("InstanceID", "0".into())]).await?;
        Ok(TransportInfo {
            state: r.get("CurrentTransportState").cloned().unwrap_or_default(),
            status: r.get("CurrentTransportStatus").cloned().unwrap_or_default(),
            speed: r.get("CurrentSpeed").cloned().unwrap_or_default(),
        })
    }

    pub async fn position_info(&self) -> Result<PositionInfo> {
        let r = self.soap(&self.avt, AVT_NS, "GetPositionInfo", &[("InstanceID", "0".into())]).await?;
        Ok(PositionInfo {
            track: r.get("Track").cloned().unwrap_or_default(),
            duration: r.get("TrackDuration").cloned().unwrap_or_default(),
            rel_time: r.get("RelTime").cloned().unwrap_or_default(),
            uri: r.get("TrackURI").cloned().unwrap_or_default(),
            meta: r.get("TrackMetaData").cloned().or_else(|| r.get("TrackMetaData2").cloned()).unwrap_or_default(),
        })
    }

    // ------------------------------------------------- volume (RenderingControl:2)

    pub async fn get_volume(&self) -> Result<i32> {
        let r = self.soap(&self.rc, RC_NS, "GetVolume", &[
            ("InstanceID", "0".into()), ("Channel", "Master".into()),
        ]).await?;
        Ok(r.get("CurrentVolume").and_then(|v| v.parse().ok()).unwrap_or(0))
    }

    pub async fn set_volume(&self, level: i32) -> Result<()> {
        let level = level.clamp(0, 100);
        self.soap(&self.rc, RC_NS, "SetVolume", &[
            ("InstanceID", "0".into()),
            ("Channel", "Master".into()),
            ("DesiredVolume", level.to_string()),
        ]).await?;
        Ok(())
    }

    pub async fn get_mute(&self) -> Result<bool> {
        let r = self.soap(&self.rc, RC_NS, "GetMute", &[
            ("InstanceID", "0".into()), ("Channel", "Master".into()),
        ]).await?;
        Ok(r.get("CurrentMute").map(|v| v == "1").unwrap_or(false))
    }

    pub async fn set_mute(&self, mute: bool) -> Result<()> {
        self.soap(&self.rc, RC_NS, "SetMute", &[
            ("InstanceID", "0".into()),
            ("Channel", "Master".into()),
            ("DesiredMute", if mute { "1" } else { "0" }.into()),
        ]).await?;
        Ok(())
    }

    // --------------------------------------------------------- KEF HTTP API

    pub async fn api_get(&self, path: &str, roles: &str) -> Result<Value> {
        let resp = self
            .http
            .get(format!("{}/api/getData", self.api))
            .query(&[("path", path), ("roles", roles)])
            .header("ACCEPT", "application/json")
            .timeout(Duration::from_secs(6))
            .send()
            .await
            .with_context(|| format!("getData {path}"))?
            .error_for_status()
            .with_context(|| format!("getData {path}"))?;
        let v: Value = resp.json().await.with_context(|| format!("getData {path} json"))?;
        Ok(unwrap_kef(v))
    }

    pub async fn api_set(&self, path: &str, value: Value, role: &str) -> Result<u16> {
        let body = json!({ "path": path, "role": role, "value": value });
        let resp = self
            .http
            .post(format!("{}/api/setData", self.api))
            .header("CONTENT-TYPE", "application/json")
            .json(&body)
            .timeout(Duration::from_secs(6))
            .send()
            .await
            .with_context(|| format!("setData {path}"))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(anyhow!("setData {path}: HTTP {status}"));
        }
        Ok(status)
    }

    // ------------------------------------------------------------- high level

    pub async fn source(&self) -> Result<String> {
        Ok(self.api_get("settings:/kef/play/physicalSource", "value").await.ok()
            .map(|v| v.as_str().unwrap_or_default().to_string())
            .unwrap_or_default())
    }

    pub async fn set_source(&self, source: &str) -> Result<()> {
        self.api_set("settings:/kef/play/physicalSource", json!(source), "value").await?;
        Ok(())
    }

    pub async fn wake(&self) -> Result<()> {
        self.set_source("wifi").await
    }

    pub async fn sleep(&self) -> Result<()> {
        self.set_source("standby").await
    }

    pub async fn player_data(&self) -> Value {
        self.api_get("player:player/data", "value").await.unwrap_or(Value::Null)
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TransportInfo {
    pub state: String,
    pub status: String,
    pub speed: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct PositionInfo {
    pub track: String,
    pub duration: String,
    pub rel_time: String,
    pub uri: String,
    pub meta: String,
}