use std::path::PathBuf;

use crate::{
    Error, Result,
    structs::{BrowserPage, ProviderConfig, ProviderId},
};

// Separate ports let both desktop clients remain open without competing for
// Chromium's single --remote-debugging-port listener.
const TIDAL_CDP_PORT: u16 = 9222;
const SPOTIFY_CDP_PORT: u16 = 9223;
const YOUTUBE_MUSIC_CDP_PORT: u16 = 9224;
const APPLE_MUSIC_CDP_PORT: u16 = 9225;
const SOUNDCLOUD_CDP_PORT: u16 = 9226;

/// The browser profiles' folders in Attune's own, before the browser's suffix.
const YOUTUBE_MUSIC_PROFILE: &str = "YouTubeMusicProfile";
const APPLE_MUSIC_PROFILE: &str = "AppleMusicProfile";
const SOUNDCLOUD_PROFILE: &str = "SoundCloudProfile";

/// Overrides where the browser profile for YouTube Music is kept.
const YOUTUBE_MUSIC_PROFILE_ENV: &str = "ATTUNE_YOUTUBE_MUSIC_PROFILE";
/// Overrides where the browser profile for Apple Music is kept.
const APPLE_MUSIC_PROFILE_ENV: &str = "ATTUNE_APPLE_MUSIC_PROFILE";
/// Overrides where the browser profile for SoundCloud is kept.
const SOUNDCLOUD_PROFILE_ENV: &str = "ATTUNE_SOUNDCLOUD_PROFILE";

fn env_dir(var: &'static str) -> Result<PathBuf> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .ok_or(Error::MissingEnv { var })
}

/// The shared song matcher goes ahead of every adapter, which uses it
/// (`globalThis.__ATTUNE_MATCHER__`). The adapter stays last, so the
/// script still evaluates to its bridge.
fn with_matcher(adapter: &str) -> String {
    format!("{}\n;\n{adapter}", include_str!("adapters/matcher.js"))
}

pub fn spotify() -> Result<ProviderConfig> {
    Ok(ProviderConfig {
        id: ProviderId::Spotify,
        display_name: "Spotify".to_owned(),
        executable_path: env_dir("APPDATA")?.join("Spotify").join("Spotify.exe"),
        page_url: "xpui.app.spotify.com".to_owned(),
        debugging_port: SPOTIFY_CDP_PORT,
        bridge_script: with_matcher(include_str!("adapters/spotify.js")),
        before_reload: None,
        awake_in_background: true,
        browser: None,
    })
}

/// TIDAL saves what is playing, and where, when its window is shown or hidden.
/// A reload counts as that only while the window is visible: a hidden TIDAL
/// came back at an old position, and nothing said it had been playing
/// (verified live, 2.49). So have it save now.
const TIDAL_BEFORE_RELOAD: &str = "document.dispatchEvent(new Event('visibilitychange'))";

pub fn tidal() -> Result<ProviderConfig> {
    Ok(ProviderConfig {
        id: ProviderId::Tidal,
        display_name: "TIDAL".to_owned(),
        executable_path: env_dir("LOCALAPPDATA")?.join("TIDAL").join("TIDAL.exe"),
        page_url: "desktop.tidal.com".to_owned(),
        debugging_port: TIDAL_CDP_PORT,
        bridge_script: with_matcher(include_str!("adapters/tidal.js")),
        before_reload: Some(TIDAL_BEFORE_RELOAD),
        // TIDAL lifts the limit itself while it plays. Ending the emulation
        // cancels that (seen live), so detaching mid-song would slow it down.
        awake_in_background: false,
        browser: None,
    })
}

/// YouTube Music has no desktop app: it runs as a page in an installed
/// Chromium browser, in a profile of its own.
pub fn youtube_music() -> Result<ProviderConfig> {
    let (browser, executable_path) = chromium_browser();
    Ok(ProviderConfig {
        id: ProviderId::YoutubeMusic,
        display_name: "YouTube Music".to_owned(),
        executable_path,
        page_url: "music.youtube.com".to_owned(),
        debugging_port: YOUTUBE_MUSIC_CDP_PORT,
        bridge_script: with_matcher(include_str!("adapters/youtube_music.js")),
        before_reload: None,
        awake_in_background: true,
        browser: Some(BrowserPage {
            start_url: "https://music.youtube.com".to_owned(),
            profile_dir: profile_dir(YOUTUBE_MUSIC_PROFILE_ENV, YOUTUBE_MUSIC_PROFILE, browser)?,
            browser_name: browser.name.to_owned(),
        }),
    })
}

/// Apple Music runs as music.apple.com in an installed Chromium browser, in
/// a profile of its own. Its Windows app (Microsoft Store) is native WinUI
/// with the player inside its own process, so there is nothing to attach to.
pub fn apple_music() -> Result<ProviderConfig> {
    let (browser, executable_path) = chromium_browser();
    Ok(ProviderConfig {
        id: ProviderId::AppleMusic,
        display_name: "Apple Music".to_owned(),
        executable_path,
        page_url: "music.apple.com".to_owned(),
        debugging_port: APPLE_MUSIC_CDP_PORT,
        bridge_script: with_matcher(include_str!("adapters/apple_music.js")),
        before_reload: None,
        awake_in_background: true,
        browser: Some(BrowserPage {
            start_url: "https://music.apple.com".to_owned(),
            profile_dir: profile_dir(APPLE_MUSIC_PROFILE_ENV, APPLE_MUSIC_PROFILE, browser)?,
            browser_name: browser.name.to_owned(),
        }),
    })
}

/// SoundCloud runs as soundcloud.com in an installed Chromium browser, in a
/// profile of its own. Its Microsoft Store app is React Native for Windows
/// (native UWP, Hermes bytecode) with no debug port in the shipped build, so
/// there is nothing to attach to.
pub fn soundcloud() -> Result<ProviderConfig> {
    let (browser, executable_path) = chromium_browser();
    Ok(ProviderConfig {
        id: ProviderId::SoundCloud,
        display_name: "SoundCloud".to_owned(),
        executable_path,
        page_url: "soundcloud.com".to_owned(),
        debugging_port: SOUNDCLOUD_CDP_PORT,
        bridge_script: with_matcher(include_str!("adapters/soundcloud.js")),
        before_reload: None,
        awake_in_background: true,
        browser: Some(BrowserPage {
            start_url: "https://soundcloud.com".to_owned(),
            profile_dir: profile_dir(SOUNDCLOUD_PROFILE_ENV, SOUNDCLOUD_PROFILE, browser)?,
            browser_name: browser.name.to_owned(),
        }),
    })
}

/// Cider is a native .NET client Attune talks to over its local HTTP API
/// (see `crate::cider`), not over CDP. This entry only carries its name
/// and ID for the shared provider helpers.
pub fn cider() -> ProviderConfig {
    ProviderConfig {
        id: ProviderId::Cider,
        display_name: "Cider".to_owned(),
        executable_path: PathBuf::from("Cider.exe"),
        page_url: String::new(),
        debugging_port: 0,
        bridge_script: String::new(),
        before_reload: None,
        awake_in_background: false,
        browser: None,
    }
}

/// Limusic is a native YouTube Music client Attune talks to through its
/// device link (see `crate::limusic`), not over CDP.
pub fn limusic() -> ProviderConfig {
    ProviderConfig {
        id: ProviderId::Limusic,
        display_name: "Limusic".to_owned(),
        executable_path: PathBuf::from("limusic-app.exe"),
        page_url: String::new(),
        debugging_port: 0,
        bridge_script: String::new(),
        before_reload: None,
        awake_in_background: false,
        browser: None,
    }
}

/// A browser Attune can use: Chromium-based, for the debug port and `--app`.
struct ChromiumBrowser {
    name: &'static str,
    /// Where it installs, under Program Files or the user's local app data.
    install_path: [&'static str; 4],
    /// How Windows names it as the default browser; a per-user install adds
    /// a suffix (`ChromeHTML.ABC…`).
    prog_id: &'static str,
    /// Ends the profile folder's name. Each browser has a profile of its
    /// own, since one can't rely on reading another's. Edge's has no suffix:
    /// it was the usual choice before there was more than one folder.
    profile_suffix: &'static str,
}

/// In order of preference when the default browser isn't one of them. Edge
/// first: Windows ships it.
const BROWSERS: [ChromiumBrowser; 5] = [
    ChromiumBrowser {
        name: "Edge",
        install_path: ["Microsoft", "Edge", "Application", "msedge.exe"],
        prog_id: "MSEdgeHTM",
        profile_suffix: "",
    },
    ChromiumBrowser {
        name: "Chrome",
        install_path: ["Google", "Chrome", "Application", "chrome.exe"],
        prog_id: "ChromeHTML",
        profile_suffix: "-Chrome",
    },
    ChromiumBrowser {
        name: "Brave",
        install_path: ["BraveSoftware", "Brave-Browser", "Application", "brave.exe"],
        prog_id: "BraveHTML",
        profile_suffix: "-Brave",
    },
    // Helium installs per-user under AppData\Local\imput and registers a
    // per-install ProgId ("Helium.<suffix>"), so only the prefix matches.
    ChromiumBrowser {
        name: "Helium",
        install_path: ["imput", "Helium", "Application", "chrome.exe"],
        prog_id: "Helium.",
        profile_suffix: "-Helium",
    },
    // Brave Origin is Brave's separate minimalist build, installed beside
    // Brave (or alone) under Brave-Origin instead of Brave-Browser.
    ChromiumBrowser {
        name: "Brave Origin",
        install_path: ["BraveSoftware", "Brave-Origin", "Application", "brave.exe"],
        prog_id: "BraveOriginHTML",
        profile_suffix: "-BraveOrigin",
    },
];

/// The browser to open a provider's page in and its executable: the user's
/// default one if Attune can use it, else the first installed. With none
/// installed, where Edge would be, so "not installed" still names something.
fn chromium_browser() -> (&'static ChromiumBrowser, PathBuf) {
    let default = default_browser_prog_id();
    preferred_order(default.as_deref())
        .into_iter()
        .find_map(|browser| Some((browser, installed_path(browser)?)))
        .unwrap_or_else(|| (&BROWSERS[0], PathBuf::from("msedge.exe")))
}

/// [`BROWSERS`] with the default browser, if it's one of them, first.
fn preferred_order(default_prog_id: Option<&str>) -> Vec<&'static ChromiumBrowser> {
    let mut order: Vec<_> = BROWSERS.iter().collect();
    // Stable: the others keep their order.
    order.sort_by_key(|browser| {
        !default_prog_id.is_some_and(|prog_id| prog_id.starts_with(browser.prog_id))
    });
    order
}

fn installed_path(browser: &ChromiumBrowser) -> Option<PathBuf> {
    ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|root| {
            let mut path = PathBuf::from(root);
            path.extend(browser.install_path);
            path
        })
        .find(|path| path.is_file())
}

/// What Windows opens https links with.
#[cfg(windows)]
fn default_browser_prog_id() -> Option<String> {
    windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice")
        .and_then(|key| key.get_string("ProgId"))
        .ok()
}

#[cfg(not(windows))]
fn default_browser_prog_id() -> Option<String> {
    None
}

/// The profile folder for a provider's page: the one `var` names, else
/// `name` in Attune's folder, one per browser.
fn profile_dir(var: &'static str, name: &str, browser: &ChromiumBrowser) -> Result<PathBuf> {
    match std::env::var_os(var) {
        Some(dir) => Ok(PathBuf::from(dir)),
        None => Ok(env_dir("LOCALAPPDATA")?
            .join("Attune")
            .join(format!("{name}{}", browser.profile_suffix))),
    }
}

/// Every profile folder Attune may have made, for each browser. Not ones
/// moved with the variables above: those are the user's own.
pub(crate) fn default_profile_dirs() -> Vec<PathBuf> {
    let Ok(local) = env_dir("LOCALAPPDATA") else {
        return Vec::new();
    };
    [
        YOUTUBE_MUSIC_PROFILE,
        APPLE_MUSIC_PROFILE,
        SOUNDCLOUD_PROFILE,
    ]
    .into_iter()
    .flat_map(|name| BROWSERS.iter().map(move |browser| (name, browser)))
    .map(|(name, browser)| {
        local
            .join("Attune")
            .join(format!("{name}{}", browser.profile_suffix))
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first(default_prog_id: Option<&str>) -> &'static str {
        preferred_order(default_prog_id)[0].name
    }

    #[test]
    fn the_default_browser_comes_first_if_usable() {
        assert_eq!(first(Some("ChromeHTML")), "Chrome");
        assert_eq!(first(Some("BraveHTML.K7PQ")), "Brave");
        assert_eq!(first(Some("Helium.H22JQXOQWQLOQDQ3SUYKOAWTOQ")), "Helium");
        assert_eq!(first(Some("MSEdgeHTM")), "Edge");
    }

    #[test]
    fn other_default_browsers_leave_the_usual_order() {
        for prog_id in [
            Some("FirefoxURL-308046B0AF4A39CB"),
            Some("ChromeBHTML"),
            None,
        ] {
            let names: Vec<_> = preferred_order(prog_id).iter().map(|b| b.name).collect();
            assert_eq!(names, ["Edge", "Chrome", "Brave", "Helium", "Brave Origin"]);
        }
    }

    #[test]
    fn browsers_dont_share_a_profile() {
        let mut suffixes: Vec<_> = BROWSERS.iter().map(|b| b.profile_suffix).collect();
        suffixes.sort_unstable();
        suffixes.dedup();
        assert_eq!(suffixes.len(), BROWSERS.len());
    }
}
