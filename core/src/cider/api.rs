//! Minimal client for Cider's local HTTP API (v2).
//!
//! Cider exposes a local API on `127.0.0.1:10767` guarded by an `apptoken`
//! header. Every response wraps its payload in `data` and errors in
//! `error: { code, message }`.

use std::time::Duration;

use reqwest::{Client, Method, RequestBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Error, Result};

pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:10767";
pub const APP_NAME: &str = "Attune";
/// Scopes Attune asks for when connecting to Cider.
pub const SCOPES: [&str; 3] = ["playback", "queue", "library"];

/// Where Cider's local API listens. `ATTUNE_CIDER_URL` overrides it.
pub fn base_url() -> String {
    std::env::var("ATTUNE_CIDER_URL").unwrap_or_else(|_| DEFAULT_BASE_URL.to_owned())
}

#[derive(Debug, Clone, Deserialize)]
pub struct CiderCredentials {
    pub token: String,
    #[serde(default)]
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ClientInfo {
    pub version: Option<String>,
    pub platform: Option<String>,
}

/// A song as Cider describes it, from the queue, now-playing or a search.
#[derive(Debug, Clone, Default, Serialize)]
pub struct TrackData {
    pub catalog_id: Option<String>,
    pub title: String,
    pub artists: Vec<String>,
    pub isrc: Option<String>,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
    pub cover_url: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct PlaybackInfo {
    pub state: String,
    pub playing: bool,
    pub position_ms: u64,
    pub duration_ms: Option<u64>,
    pub repeat: String,
    pub shuffle: bool,
    pub autoplay: bool,
    pub now: Option<TrackData>,
}

#[derive(Debug, Clone, Default)]
pub struct QueueItem {
    pub track: TrackData,
}

#[derive(Debug, Clone, Default)]
pub struct QueueSnapshot {
    pub items: Vec<QueueItem>,
    /// Index of the current song in `items`, when Cider reports one.
    pub position: Option<usize>,
    pub total: usize,
}

#[derive(Clone)]
pub struct CiderApi {
    client: Client,
    base: String,
    token: Option<String>,
}

impl CiderApi {
    pub fn new(base: impl Into<String>, token: Option<String>) -> Result<Self> {
        let base = base.into();
        let client = Client::builder()
            .connect_timeout(Duration::from_millis(700))
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|source| Error::CiderUnavailable {
                url: base.clone(),
                message: source.to_string(),
            })?;
        Ok(Self {
            client,
            base,
            token,
        })
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    async fn finish(&self, request: RequestBuilder, path: &str) -> Result<Value> {
        let response = request
            .send()
            .await
            .map_err(|source| Error::CiderUnavailable {
                url: self.base.clone(),
                message: source.to_string(),
            })?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|source| Error::CiderUnavailable {
                url: self.base.clone(),
                message: source.to_string(),
            })?;
        let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if let Some(error) = parsed.get("error").filter(|error| !error.is_null()) {
            let code = error
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("UNKNOWN")
                .to_owned();
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Cider request failed")
                .to_owned();
            return Err(Error::CiderApi {
                path: path.to_owned(),
                code,
                message,
            });
        }
        if !status.is_success() {
            return Err(Error::CiderApi {
                path: path.to_owned(),
                code: format!("HTTP_{}", status.as_u16()),
                message: format!("Cider answered with HTTP {}", status.as_u16()),
            });
        }
        Ok(parsed)
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<Value>,
    ) -> Result<Value> {
        let mut url = format!("{}{}", self.base, path);
        if !query.is_empty() {
            let pairs: Vec<String> = query
                .iter()
                .map(|(key, value)| format!("{}={}", encode_query(key), encode_query(value)))
                .collect();
            url.push('?');
            url.push_str(&pairs.join("&"));
        }
        let mut request = self.client.request(method, &url);
        if let Some(token) = &self.token {
            request = request.header("apptoken", token);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        self.finish(request, path).await
    }

    async fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Value> {
        self.request(Method::GET, path, query, None).await
    }

    async fn post(&self, path: &str, body: Value) -> Result<Value> {
        self.request(Method::POST, path, &[], Some(body)).await
    }

    async fn put(&self, path: &str, body: Value) -> Result<Value> {
        self.request(Method::PUT, path, &[], Some(body)).await
    }

    async fn delete(&self, path: &str) -> Result<Value> {
        self.request(Method::DELETE, path, &[], None).await
    }

    pub async fn info(&self) -> Result<ClientInfo> {
        let envelope = self.get("/api/v2/client/info", &[]).await?;
        Ok(
            serde_json::from_value(envelope.get("data").cloned().unwrap_or(Value::Null))
                .unwrap_or_default(),
        )
    }

    pub async fn playback(&self) -> Result<PlaybackInfo> {
        let envelope = self.get("/api/v2/playback", &[]).await?;
        let data = envelope.get("data").cloned().unwrap_or(Value::Null);
        Ok(parse_playback(&data))
    }

    pub async fn queue(&self) -> Result<QueueSnapshot> {
        let mut items = Vec::new();
        let mut position = None;
        let mut total = 0usize;
        let mut offset = 0usize;
        for page in 0..10 {
            let envelope = self
                .get(
                    "/api/v2/queue",
                    &[("offset", offset.to_string()), ("limit", "200".to_owned())],
                )
                .await?;
            let data = envelope.get("data").cloned().unwrap_or(Value::Null);
            if page == 0 {
                total = envelope
                    .pointer("/meta/total")
                    .and_then(Value::as_u64)
                    .or_else(|| data.get("total").and_then(Value::as_u64))
                    .unwrap_or(0) as usize;
                position = data
                    .get("position")
                    .and_then(Value::as_u64)
                    .map(|value| value as usize);
            }
            let page_items = data
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if page_items.is_empty() {
                break;
            }
            offset += page_items.len();
            for item in page_items {
                items.push(parse_queue_item(&item));
            }
            if total == 0 {
                total = items.len();
            }
            if offset >= total {
                break;
            }
        }
        Ok(QueueSnapshot {
            items,
            position,
            total,
        })
    }

    pub async fn search_songs(&self, term: &str, limit: u32) -> Result<Vec<TrackData>> {
        let envelope = self
            .get(
                "/api/v2/amapi/search",
                &[
                    ("term", term.to_owned()),
                    ("types", "songs".to_owned()),
                    ("limit", limit.clamp(1, 25).to_string()),
                ],
            )
            .await?;
        let data = envelope.get("data").cloned().unwrap_or(Value::Null);
        let songs = data
            .pointer("/results/songs/data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(songs.iter().filter_map(parse_catalog_song).collect())
    }

    pub async fn play_id(&self, id: &str) -> Result<()> {
        self.post(
            "/api/v2/playback/play-id",
            json!({ "type": "songs", "id": id }),
        )
        .await?;
        Ok(())
    }

    pub async fn play(&self) -> Result<()> {
        self.post("/api/v2/playback/play", json!({})).await?;
        Ok(())
    }

    pub async fn pause(&self) -> Result<()> {
        self.post("/api/v2/playback/pause", json!({})).await?;
        Ok(())
    }

    pub async fn stop(&self) -> Result<()> {
        self.post("/api/v2/playback/stop", json!({})).await?;
        Ok(())
    }

    pub async fn next(&self) -> Result<()> {
        self.post("/api/v2/playback/next", json!({})).await?;
        Ok(())
    }

    pub async fn previous(&self) -> Result<()> {
        self.post("/api/v2/playback/previous", json!({})).await?;
        Ok(())
    }

    pub async fn seek(&self, position_ms: u64) -> Result<()> {
        self.post(
            "/api/v2/playback/seek",
            json!({ "position": position_ms as f64 / 1000.0 }),
        )
        .await?;
        Ok(())
    }

    pub async fn set_repeat(&self, mode: &str) -> Result<()> {
        self.put("/api/v2/playback/repeat", json!({ "mode": mode }))
            .await?;
        Ok(())
    }

    pub async fn set_shuffle(&self, enabled: bool) -> Result<()> {
        self.put("/api/v2/playback/shuffle", json!({ "enabled": enabled }))
            .await?;
        Ok(())
    }

    pub async fn set_autoplay(&self, enabled: bool) -> Result<()> {
        self.put("/api/v2/playback/autoplay", json!({ "enabled": enabled }))
            .await?;
        Ok(())
    }

    pub async fn clear_queue(&self) -> Result<()> {
        self.delete("/api/v2/queue").await?;
        Ok(())
    }

    pub async fn add_later(&self, id: &str) -> Result<()> {
        self.post(
            "/api/v2/queue/add-later",
            json!({ "type": "songs", "id": id }),
        )
        .await?;
        Ok(())
    }

    pub async fn add_next(&self, id: &str) -> Result<()> {
        self.post(
            "/api/v2/queue/add-next",
            json!({ "type": "songs", "id": id }),
        )
        .await?;
        Ok(())
    }

    pub async fn queue_jump(&self, index: usize) -> Result<()> {
        self.post("/api/v2/queue/jump", json!({ "index": index }))
            .await?;
        Ok(())
    }

    pub async fn queue_move(&self, from: usize, to: usize) -> Result<usize> {
        self.post("/api/v2/queue/move", json!({ "from": from, "to": to }))
            .await?;
        Ok(to)
    }

    pub async fn delete_queue_item(&self, index: usize) -> Result<()> {
        self.delete(&format!("/api/v2/queue/items/{index}")).await?;
        Ok(())
    }

    /// Ask Cider for a token. Cider shows the user a consent dialog and
    /// returns the token in the response once they approve.
    pub async fn request_token(
        base: &str,
        app_name: &str,
        scopes: &[&str],
    ) -> Result<CiderCredentials> {
        let client = Client::builder()
            .connect_timeout(Duration::from_millis(800))
            .timeout(Duration::from_secs(135))
            .build()
            .map_err(|source| Error::CiderUnavailable {
                url: base.to_owned(),
                message: source.to_string(),
            })?;
        let path = "/api/v2/auth/request";
        let request = client
            .post(format!("{base}{path}"))
            .json(&json!({ "app_name": app_name, "scopes": scopes }));
        let response = request
            .send()
            .await
            .map_err(|source| Error::CiderUnavailable {
                url: base.to_owned(),
                message: source.to_string(),
            })?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|source| Error::CiderUnavailable {
                url: base.to_owned(),
                message: source.to_string(),
            })?;
        let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if let Some(error) = parsed.get("error").filter(|error| !error.is_null()) {
            return Err(Error::CiderApi {
                path: path.to_owned(),
                code: error
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("UNKNOWN")
                    .to_owned(),
                message: error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Cider refused the request")
                    .to_owned(),
            });
        }
        if !status.is_success() {
            return Err(Error::CiderApi {
                path: path.to_owned(),
                code: format!("HTTP_{}", status.as_u16()),
                message: format!("Cider answered with HTTP {}", status.as_u16()),
            });
        }
        serde_json::from_value::<CiderCredentials>(
            parsed.get("data").cloned().unwrap_or(Value::Null),
        )
        .map_err(|_| Error::CiderApi {
            path: path.to_owned(),
            code: "AUTH_RESPONSE_MALFORMED".to_owned(),
            message: "Cider's consent response had no token".to_owned(),
        })
    }

    /// Check whether Cider is up (no token needed).
    pub async fn probe(base: &str) -> Option<ClientInfo> {
        let client = Client::builder()
            .connect_timeout(Duration::from_millis(300))
            .timeout(Duration::from_millis(900))
            .build()
            .ok()?;
        let response = client
            .get(format!("{base}/api/v2/client/info"))
            .send()
            .await
            .ok()?;
        let status = response.status();
        let parsed: Value = response.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            return Some(
                serde_json::from_value(parsed.get("data").cloned().unwrap_or(Value::Null))
                    .unwrap_or_default(),
            );
        }
        // Cider 4.1 answers 403 UNAUTHORIZED_APP_TOKEN on /client/info without a
        // token (despite documenting it as scope-free). Any HTTP answer still
        // proves the local API is up; the token check happens on connect.
        Some(ClientInfo::default())
    }
}

fn encode_query(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char);
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

fn string_at<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .filter(|text| !text.trim().is_empty())
}

fn number_at(value: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|key| {
        value.get(*key).and_then(|number| {
            number
                .as_u64()
                .or_else(|| number.as_f64().filter(|n| *n >= 0.0).map(|n| n as u64))
        })
    })
}

fn cover_url(value: &Value) -> Option<String> {
    let raw = match value {
        Value::String(url) => url.clone(),
        Value::Object(_) => string_at(value, &["url"])?.to_owned(),
        _ => return None,
    };
    if raw.is_empty() {
        return None;
    }
    // Apple artwork URLs carry a "{w}x{h}bb.{f}" size template.
    let sized = raw
        .replace("{w}", "600")
        .replace("{h}", "600")
        .replace("{f}", "jpg");
    (sized.starts_with("https://") && sized.len() <= 1024).then_some(sized)
}

fn split_artists(name: &str) -> Vec<String> {
    // A single credited name stays whole ("Simon & Garfunkel"); catalog
    // artist lists use commas.
    name.split(", ")
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse_attributes(attributes: &Value, id_fallback: Option<&str>) -> TrackData {
    let title = string_at(attributes, &["name", "title"])
        .unwrap_or_default()
        .to_owned();
    let artist = string_at(attributes, &["artistName", "artist", "subtitle"]).unwrap_or_default();
    let catalog_id = attributes
        .pointer("/playParams/catalogId")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| Some(id_fallback.unwrap_or_default().to_owned()))
        .filter(|id| !id.is_empty());
    TrackData {
        catalog_id,
        title,
        artists: split_artists(artist),
        isrc: string_at(attributes, &["isrc"]).map(str::to_owned),
        album: string_at(attributes, &["albumName", "album"]).map(str::to_owned),
        duration_ms: number_at(attributes, &["durationInMillis", "durationMs", "duration"]),
        cover_url: attributes
            .get("artwork")
            .and_then(cover_url)
            .or_else(|| attributes.get("artworkURL").and_then(cover_url)),
    }
}

fn parse_catalog_song(song: &Value) -> Option<TrackData> {
    let attributes = song.get("attributes").unwrap_or(song);
    let id = song.get("id").and_then(Value::as_str);
    let track = parse_attributes(attributes, id);
    (!track.title.is_empty()).then_some(track)
}

fn parse_queue_item(item: &Value) -> QueueItem {
    // Queue entries normally look like `{ track: { id, type, attributes }, ... }`.
    // Tolerate flatter shapes too.
    let track = item
        .get("track")
        .or_else(|| item.get("item"))
        .unwrap_or(item);
    let attributes = track.get("attributes").unwrap_or(track);
    let id = string_at(track, &["id", "catalogId"]);
    let mut data = parse_attributes(attributes, id);
    if data.catalog_id.is_none() {
        data.catalog_id = string_at(item, &["id", "catalogId"]).map(str::to_owned);
    }
    QueueItem { track: data }
}

fn parse_playback(data: &Value) -> PlaybackInfo {
    let state = string_at(data, &["state"]).unwrap_or("stopped").to_owned();
    let playing = state == "playing";
    let position_ms = data
        .get("time")
        .and_then(|time| time.get("currentTime"))
        .and_then(Value::as_f64)
        .filter(|seconds| *seconds >= 0.0)
        .map(|seconds| (seconds * 1000.0).round() as u64)
        .or_else(|| number_at(data, &["positionMs", "currentTimeMs"]))
        .unwrap_or(0);
    let duration_ms = data
        .get("time")
        .and_then(|time| time.get("duration"))
        .and_then(Value::as_f64)
        .filter(|seconds| *seconds > 0.0)
        .map(|seconds| (seconds * 1000.0).round() as u64);
    let repeat = string_at(data, &["repeatMode", "repeat"])
        .unwrap_or("none")
        .to_owned();
    let shuffle = data
        .get("shuffleMode")
        .or_else(|| data.get("shuffle"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let autoplay = data
        .get("autoplay")
        .or_else(|| data.get("autoplayEnabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let now = data
        .get("nowPlaying")
        .filter(|now| !now.is_null())
        .map(|now| {
            let attributes = now.get("attributes").unwrap_or(now);
            let id = string_at(now, &["id", "catalogId"]);
            let mut track = parse_attributes(attributes, id);
            if track.catalog_id.is_none() {
                track.catalog_id = now
                    .pointer("/playParams/catalogId")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            if track.title.is_empty() {
                track.title = string_at(now, &["name", "title"])
                    .unwrap_or_default()
                    .to_owned();
            }
            track
        })
        .filter(|track| !track.title.is_empty());
    PlaybackInfo {
        state,
        playing,
        position_ms,
        duration_ms,
        repeat,
        shuffle,
        autoplay,
        now,
    }
}

/// Whether a failed request means the stored token was refused.
pub fn is_auth_error(error: &Error) -> bool {
    matches!(
        error,
        Error::CiderApi { code, .. }
            if code == "UNAUTHORIZED_APP_TOKEN" || code == "INSUFFICIENT_SCOPE"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_live_playback_shape() {
        let data = json!({
            "state": "paused",
            "nowPlaying": {
                "name": "MONTECARLO",
                "artistName": "Artie 5ive",
                "albumName": "LA BELLAVITA",
                "artwork": { "url": "https://is1-ssl.mzstatic.com/image/thumb/a.jpg/600x600bb.png" },
                "durationInMillis": 165838,
                "isrc": "ITTQB2500024",
                "playParams": { "id": "i.RBr", "catalogId": "1801486314", "isLibrary": true },
                "id": "i.RBr",
                "type": "library-songs"
            },
            "time": { "currentTime": 71.119501, "duration": 165.838 },
            "repeatMode": "all",
            "shuffleMode": true,
            "autoplay": false
        });
        let playback = parse_playback(&data);
        assert!(!playback.playing);
        assert_eq!(playback.position_ms, 71_120);
        assert_eq!(playback.repeat, "all");
        assert!(playback.shuffle);
        let now = playback.now.expect("now playing");
        assert_eq!(now.catalog_id.as_deref(), Some("1801486314"));
        assert_eq!(now.title, "MONTECARLO");
        assert_eq!(now.artists, ["Artie 5ive"]);
        assert_eq!(now.isrc.as_deref(), Some("ITTQB2500024"));
        assert_eq!(now.duration_ms, Some(165_838));
    }

    #[test]
    fn parses_live_queue_item_shape() {
        let item = json!({
            "track": {
                "id": "1650866848",
                "type": "songs",
                "attributes": {
                    "name": "Sturm und drang",
                    "artistName": "Kid Yugi & K-Sub",
                    "albumName": "The Globe",
                    "durationInMillis": 110189,
                    "isrc": "ITYKP2200002",
                    "artwork": { "url": "https://is1-ssl.mzstatic.com/image/thumb/b.jpg/600x600bb.png" }
                }
            },
            "source": "user"
        });
        let parsed = parse_queue_item(&item);
        assert_eq!(parsed.track.catalog_id.as_deref(), Some("1650866848"));
        assert_eq!(parsed.track.title, "Sturm und drang");
        assert_eq!(parsed.track.artists, ["Kid Yugi & K-Sub"]);
        assert_eq!(parsed.track.duration_ms, Some(110_189));
    }

    #[test]
    fn library_queue_items_use_their_catalog_id() {
        let item = json!({
            "track": {
                "id": "i.WmYQmeXh6ZO5qMk",
                "type": "library-songs",
                "attributes": {
                    "name": "BURRO",
                    "artistName": "Someone",
                    "playParams": { "id": "i.WmYQmeXh6ZO5qMk", "catalogId": "1788366806" }
                }
            }
        });
        let parsed = parse_queue_item(&item);
        assert_eq!(parsed.track.catalog_id.as_deref(), Some("1788366806"));
    }

    #[test]
    fn search_results_fill_artwork_size() {
        let song = json!({
            "id": "1559523359",
            "type": "songs",
            "attributes": {
                "name": "Never Gonna Give You Up",
                "artistName": "Rick Astley",
                "durationInMillis": 214720,
                "isrc": "GBARL9300135",
                "artwork": { "url": "https://is1-ssl.mzstatic.com/image/thumb/c.jpg/{w}x{h}bb.{f}" }
            }
        });
        let parsed = parse_catalog_song(&song).expect("song");
        assert_eq!(parsed.catalog_id.as_deref(), Some("1559523359"));
        assert_eq!(
            parsed.cover_url.as_deref(),
            Some("https://is1-ssl.mzstatic.com/image/thumb/c.jpg/600x600bb.jpg")
        );
    }

    #[test]
    fn query_values_are_percent_encoded() {
        assert_eq!(
            encode_query("never gonna give you up"),
            "never%20gonna%20give%20you%20up"
        );
        assert_eq!(encode_query("a-b_c.d~"), "a-b_c.d~");
    }
}
