//! Anonymous YouTube Music catalog search, used to find songs queued from
//! other services on Limusic's YouTube Music backend.
//!
//! Limusic's device link doesn't expose search, so Attune asks YouTube Music's
//! own web endpoint (`music.youtube.com/youtubei/v1/search`) the same way the
//! Limusic app does, without signing in.

use std::time::Duration;

use reqwest::Client;
use serde_json::{Value, json};

use crate::Result;
use crate::protocol::TrackDescriptor;

use super::protocol::SERVICE;

const SEARCH_URL: &str = "https://music.youtube.com/youtubei/v1/search?prettyPrint=false";
const CLIENT_NAME: &str = "WEB_REMIX";
const CLIENT_VERSION: &str = "1.20260213.01.00";
const CLIENT_ID: &str = "67";
const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:140.0) Gecko/20100101 Firefox/140.0";
/// YouTube Music's "songs" search filter.
const FILTER_SONG: &str = "EgWKAQIIAWoKEAkQBRAKEAMQBA%3D%3D";

pub fn http_client() -> Client {
    Client::builder()
        .connect_timeout(Duration::from_secs(4))
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| Client::new())
}

pub async fn search_songs(client: &Client, query: &str) -> Result<Vec<TrackDescriptor>> {
    let body = json!({
        "context": {
            "client": {
                "clientName": CLIENT_NAME,
                "clientVersion": CLIENT_VERSION,
                "hl": "en",
                "gl": "US"
            }
        },
        "query": query,
        "params": FILTER_SONG
    });
    let response = client
        .post(SEARCH_URL)
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .header("x-youtube-client-name", CLIENT_ID)
        .header("x-youtube-client-version", CLIENT_VERSION)
        .header("x-origin", "https://music.youtube.com")
        .header("referer", "https://music.youtube.com/")
        .header("user-agent", USER_AGENT)
        .header("accept-language", "en-US,en;q=0.9")
        .json(&body)
        .send()
        .await
        .map_err(|source| crate::Error::LimusicUnavailable {
            message: format!("YouTube Music search failed: {source}"),
        })?;
    let status = response.status();
    if !status.is_success() {
        return Err(crate::Error::LimusicUnavailable {
            message: format!("YouTube Music search answered HTTP {}", status.as_u16()),
        });
    }
    let value: Value =
        response
            .json()
            .await
            .map_err(|source| crate::Error::LimusicUnavailable {
                message: format!("YouTube Music search returned invalid JSON: {source}"),
            })?;
    Ok(parse_search(&value))
}

fn text_of(node: &Value) -> String {
    if let Some(text) = node.get("simpleText").and_then(Value::as_str) {
        return text.to_owned();
    }
    node.get("runs")
        .and_then(Value::as_array)
        .map(|runs| {
            runs.iter()
                .filter_map(|run| run.get("text").and_then(Value::as_str))
                .collect::<String>()
        })
        .unwrap_or_default()
}

fn parse_clock_ms(value: &str) -> Option<u64> {
    let parts: Vec<&str> = value.trim().split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let mut seconds: u64 = 0;
    for part in &parts {
        let number: u64 = part.trim().parse().ok()?;
        seconds = seconds * 60 + number;
    }
    Some(seconds * 1000)
}

fn parse_search(value: &Value) -> Vec<TrackDescriptor> {
    let mut results = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let sections = value
        .pointer("/contents/tabbedSearchResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for section in sections {
        let Some(rows) = section
            .pointer("/musicShelfRenderer/contents")
            .and_then(Value::as_array)
        else {
            continue;
        };
        for row in rows {
            let Some(renderer) = row.get("musicResponsiveListItemRenderer") else {
                continue;
            };
            let video_id = renderer
                .pointer("/playlistItemData/videoId")
                .and_then(Value::as_str)
                .or_else(|| {
                    renderer
                        .pointer("/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint/videoId")
                        .and_then(Value::as_str)
                })
                .or_else(|| {
                    renderer
                        .pointer("/navigationEndpoint/watchEndpoint/videoId")
                        .and_then(Value::as_str)
                })
                .unwrap_or_default()
                .to_owned();
            if !super::protocol::video_id_valid(&video_id) || !seen.insert(video_id.clone()) {
                continue;
            }
            let title = renderer
                .pointer("/flexColumns/0/musicResponsiveListItemFlexColumnRenderer/text")
                .map(text_of)
                .unwrap_or_default();
            let subtitle = renderer
                .pointer("/flexColumns/1/musicResponsiveListItemFlexColumnRenderer/text")
                .map(text_of)
                .unwrap_or_default();
            let parts: Vec<&str> = subtitle
                .split(" • ")
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .collect();
            if title.is_empty() || parts.is_empty() {
                continue;
            }
            let artist = parts[0].to_owned();
            let mut duration_ms = None;
            let mut album = None;
            let mut end = parts.len();
            if let Some(last) = parts.last() {
                if let Some(ms) = parse_clock_ms(last) {
                    duration_ms = Some(ms);
                    end -= 1;
                }
            }
            if end >= 2 {
                album = Some(parts[1].to_owned());
            }
            let thumbnail = renderer
                .pointer("/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails")
                .and_then(Value::as_array)
                .and_then(|list| list.last())
                .and_then(|thumb| thumb.get("url").and_then(Value::as_str))
                .or_else(|| {
                    renderer
                        .pointer("/thumbnail/thumbnails")
                        .and_then(Value::as_array)
                        .and_then(|list| list.last())
                        .and_then(|thumb| thumb.get("url").and_then(Value::as_str))
                })
                .map(str::to_owned);
            results.push(TrackDescriptor {
                title,
                artists: super::protocol::split_artists(&artist),
                isrc: None,
                album,
                duration_ms,
                cover_url: thumbnail,
                provider: Some(SERVICE.to_owned()),
                provider_track_id: Some(video_id),
            });
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_clock_lengths() {
        assert_eq!(parse_clock_ms("3:34"), Some(214_000));
        assert_eq!(parse_clock_ms("1:02:03"), Some(3_723_000));
        assert_eq!(parse_clock_ms("Live"), None);
    }

    #[test]
    fn parses_a_song_search_row() {
        let value = json!({
            "contents": {
                "tabbedSearchResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "content": {
                                "sectionListRenderer": {
                                    "contents": [{
                                        "musicShelfRenderer": {
                                            "contents": [{
                                                "musicResponsiveListItemRenderer": {
                                                    "playlistItemData": { "videoId": "lYBUbBu4W08" },
                                                    "flexColumns": [
                                                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Never Gonna Give You Up" }] } } },
                                                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Rick Astley • Whenever You Need Somebody • 3:34" }] } } }
                                                    ],
                                                    "thumbnail": { "musicThumbnailRenderer": { "thumbnail": { "thumbnails": [{ "url": "https://lh3.googleusercontent.com/x" }] } } }
                                                }
                                            }]
                                        }
                                    }]
                                }
                            }
                        }
                    }]
                }
            }
        });
        let songs = parse_search(&value);
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].provider_track_id.as_deref(), Some("lYBUbBu4W08"));
        assert_eq!(songs[0].title, "Never Gonna Give You Up");
        assert_eq!(songs[0].artists, ["Rick Astley"]);
        assert_eq!(songs[0].duration_ms, Some(214_000));
        assert_eq!(songs[0].provider.as_deref(), Some("YoutubeMusic"));
    }
}
