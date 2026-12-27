use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProviderId {
    Spotify,
    Tidal,
    YoutubeMusic,
    AppleMusic,
    SoundCloud,
    Cider,
    Limusic,
}

impl ProviderId {
    /// Display label shared with other participants.
    pub fn label(self) -> &'static str {
        match self {
            Self::Spotify => "spotify",
            Self::Tidal => "tidal",
            Self::YoutubeMusic => "youtube-music",
            Self::AppleMusic => "apple-music",
            Self::SoundCloud => "soundcloud",
            Self::Cider => "cider",
            Self::Limusic => "limusic",
        }
    }

    /// The service's own name, as people know it.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Spotify => "Spotify",
            Self::Tidal => "TIDAL",
            Self::YoutubeMusic => "YouTube Music",
            Self::AppleMusic => "Apple Music",
            Self::SoundCloud => "SoundCloud",
            Self::Cider => "Cider",
            Self::Limusic => "Limusic",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProviderConfig {
    pub id: ProviderId,
    pub display_name: String,
    pub executable_path: PathBuf,
    pub page_url: String,
    /// Dedicated loopback CDP port for this provider process.
    pub debugging_port: u16,
    pub bridge_script: String,
    /// Run in the page just before the reload Attune attaches with.
    pub before_reload: Option<&'static str>,
    /// Keep the page running at full speed while its window is hidden and
    /// silent, as if it were in front (only for as long as Attune is attached).
    pub awake_in_background: bool,
    /// Set when the provider is a website in a browser rather than a
    /// desktop app of its own.
    pub browser: Option<BrowserPage>,
}

/// A provider that runs as a page in a Chromium browser.
///
/// The executable is the user's browser, so Attune must never close it to
/// restart it: it opens a window of its own, with a profile of its own
/// (browsers ignore the debug port on the user's default profile).
#[derive(Debug, Clone)]
pub struct BrowserPage {
    /// The page to open, as an app window.
    pub start_url: String,
    /// Browser profile used only for this provider.
    pub profile_dir: PathBuf,
    /// The browser it opens in, to show ("Edge").
    pub browser_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Track {
    pub title: String,
    pub artists: Vec<String>,
    pub isrc: Option<String>,
    pub provider: Option<ProviderId>,
    pub provider_track_id: Option<String>,
    pub cover_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlayState {
    pub track: Option<Track>,
    pub position_ms: Option<u64>,
    pub timestamp_ms: Option<u64>,
    pub playing: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueState {
    pub queue: Vec<Track>,
}
