//! Wire types for Limusic's Listen Together / device-link protocol.
//!
//! Mirrors `crates/listen-protocol` in Limusic: JSON over WebSocket. Attune joins a
//! Limusic desktop's link room as a remote device, reads the desktop's queue and
//! playback, and sends it `RemoteAction` controls.

use serde::{Deserialize, Serialize};

use crate::protocol::TrackDescriptor;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WireTrack {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub thumbnail: Option<String>,
    #[serde(default)]
    pub duration_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LinkItem {
    #[serde(flatten)]
    pub track: WireTrack,
    #[serde(default)]
    pub queued: bool,
    #[serde(default)]
    pub queued_end: bool,
    #[serde(default)]
    pub queued_from: Option<String>,
    #[serde(default)]
    pub autoplay: bool,
    #[serde(default)]
    pub suggested: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LinkStatus {
    #[serde(default)]
    pub items: Vec<LinkItem>,
    #[serde(default)]
    pub offset: usize,
    #[serde(default)]
    pub current: usize,
    #[serde(default)]
    pub shuffle: bool,
    #[serde(default)]
    pub dynamic: bool,
    #[serde(default)]
    pub repeat: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub autoplay: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct User {
    #[serde(default)]
    pub user_id: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub is_host: bool,
    #[serde(default)]
    pub is_connected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RoomState {
    #[serde(default)]
    pub room_code: String,
    #[serde(default)]
    pub host_id: String,
    #[serde(default)]
    pub users: Vec<User>,
    #[serde(default)]
    pub current_track: Option<WireTrack>,
    #[serde(default)]
    pub is_playing: bool,
    #[serde(default)]
    pub position_ms: i64,
    #[serde(default)]
    pub last_update_ms: i64,
    #[serde(default)]
    pub volume: f64,
    #[serde(default)]
    pub queue: Vec<WireTrack>,
    #[serde(default)]
    pub guest_control: bool,
    #[serde(default)]
    pub shuffle: bool,
    #[serde(default)]
    pub repeat: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackKind {
    Play,
    Pause,
    Seek,
    ChangeTrack,
    SyncQueue,
    SetVolume,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Playback {
    pub kind: PlaybackKind,
    #[serde(default)]
    pub position_ms: i64,
    #[serde(default)]
    pub server_time_ms: i64,
    #[serde(default)]
    pub track: Option<WireTrack>,
    #[serde(default)]
    pub queue: Option<Vec<WireTrack>>,
    #[serde(default)]
    pub playing: bool,
    #[serde(default)]
    pub volume: f64,
    #[serde(default)]
    pub shuffle: Option<bool>,
    #[serde(default)]
    pub repeat: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RemoteAction {
    Play,
    Pause,
    Next,
    Previous,
    Seek {
        position_ms: i64,
    },
    PlayTrack {
        track: WireTrack,
    },
    PlayTracks {
        tracks: Vec<WireTrack>,
        #[serde(skip_serializing_if = "Option::is_none")]
        start: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        source_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        source_name: Option<String>,
        shuffle: bool,
    },
    PlayIndex {
        index: usize,
        id: String,
    },
    Remove {
        index: usize,
        id: String,
    },
    Move {
        from: usize,
        to: usize,
    },
    PlayNext {
        tracks: Vec<WireTrack>,
    },
    AddToQueue {
        tracks: Vec<WireTrack>,
    },
    ClearQueued,
    SetShuffle {
        on: bool,
    },
    SetRepeat {
        mode: String,
    },
    SetAutoplay {
        on: bool,
    },
}

/// A YouTube video ID Limusic is willing to share with other devices.
pub fn video_id_valid(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The provider name written into track descriptors for YouTube Music songs.
pub const SERVICE: &str = "YoutubeMusic";

pub fn split_artists(artist: &str) -> Vec<String> {
    artist
        .split(", ")
        .flat_map(|part| part.split(" & "))
        .flat_map(|part| part.split(" feat. "))
        .flat_map(|part| part.split(" ft. "))
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn descriptor_from_wire(track: &WireTrack) -> TrackDescriptor {
    let id = video_id_valid(&track.id).then(|| track.id.clone());
    TrackDescriptor {
        title: track.title.clone(),
        artists: split_artists(&track.artist),
        isrc: None,
        album: None,
        duration_ms: (track.duration_ms > 0).then_some(track.duration_ms as u64),
        cover_url: track.thumbnail.clone(),
        provider: id.as_ref().map(|_| SERVICE.to_owned()),
        provider_track_id: id,
    }
}

pub fn wire_from_descriptor(descriptor: &TrackDescriptor, id: &str) -> WireTrack {
    WireTrack {
        id: id.to_owned(),
        title: descriptor.title.clone(),
        artist: descriptor.artists.join(", "),
        thumbnail: descriptor.cover_url.clone(),
        duration_ms: descriptor
            .duration_ms
            .map(|ms| ms as i64)
            .unwrap_or_default(),
        queued_by: None,
    }
}

pub fn is_youtube_id(track: &TrackDescriptor) -> Option<&str> {
    let provider = track.provider.as_deref()?;
    if !(provider.eq_ignore_ascii_case("youtubemusic")
        || provider.eq_ignore_ascii_case("youtube-music"))
    {
        return None;
    }
    let id = track.provider_track_id.as_deref()?;
    video_id_valid(id).then_some(id)
}
