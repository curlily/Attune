//! Which music apps are installed and running, for the connect screen.
//!
//! Connecting needs the app's debug port. An app that is already running
//! with it attaches without interruption; one running without it has to be
//! restarted once, which the UI should say before the user confirms.

use std::{ffi::OsStr, path::Path};

use serde::Serialize;
use sysinfo::System;

use crate::{
    Result,
    bridge_controller::music_client_running,
    ports, providers,
    structs::{ProviderConfig, ProviderId},
};

/// One provider's state on this computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAvailability {
    pub id: ProviderId,
    pub display_name: String,
    /// The desktop app Attune can launch is installed.
    pub installed: bool,
    pub running: bool,
    /// Running with Attune's debug port: connecting won't restart it.
    pub ready: bool,
    /// Why Attune can't use this install, if it can't (shown as is).
    pub unsupported: Option<String>,
    /// A website in a browser window Attune opens itself. The user signs in
    /// to it there, once.
    pub in_browser: bool,
    /// The browser that window opens in ("Edge").
    pub browser: Option<String>,
    /// A one-time pairing has been done (Limusic device link).
    pub paired: bool,
}

/// Check every known provider.
pub async fn detect_providers() -> Result<Vec<ProviderAvailability>> {
    let system = ports::processes();
    let configs = [
        providers::tidal()?,
        providers::spotify()?,
        providers::youtube_music()?,
        providers::apple_music()?,
        providers::soundcloud()?,
    ];
    // All at once: each may wait on a debug port.
    let mut found =
        futures_util::future::join_all(configs.iter().map(|config| detect(&system, config))).await;
    found.push(detect_cider().await);
    found.push(detect_limusic());
    Ok(found)
}

/// Limusic is a native app with no debug port; Attune pairs with it over its
/// device link.
fn detect_limusic() -> ProviderAvailability {
    let running = crate::limusic::looks_running();
    ProviderAvailability {
        id: ProviderId::Limusic,
        display_name: "Limusic".to_owned(),
        installed: running || crate::limusic::looks_installed(),
        running,
        ready: running,
        unsupported: None,
        in_browser: false,
        browser: None,
        paired: false,
    }
}

/// Cider is reachable through its local HTTP API rather than a debug port.
async fn detect_cider() -> ProviderAvailability {
    let base = crate::cider::base_url();
    let online = crate::cider::probe(&base).await.is_some();
    ProviderAvailability {
        id: ProviderId::Cider,
        display_name: "Cider".to_owned(),
        installed: online || crate::cider::looks_installed(),
        running: online,
        ready: online,
        unsupported: None,
        in_browser: false,
        browser: None,
        paired: false,
    }
}

async fn detect(system: &System, config: &ProviderConfig) -> ProviderAvailability {
    // A page in a browser: the browser running says nothing about the page.
    // It counts as running only once Attune's own window is up.
    // Running with a debug port other than the usual one still counts.
    let port = ports::running_port(system, config).unwrap_or(config.debugging_port);
    if let Some(browser) = &config.browser {
        let ready = music_client_running(port, &config.page_url)
            .await
            .unwrap_or(false);
        return ProviderAvailability {
            id: config.id,
            display_name: config.display_name.clone(),
            installed: config.executable_path.is_file(),
            running: ready,
            ready,
            unsupported: None,
            in_browser: true,
            browser: Some(browser.browser_name.clone()),
            paired: false,
        };
    }

    let exe_name = config
        .executable_path
        .file_name()
        .unwrap_or_else(|| OsStr::new(""));
    let running_from: Vec<&Path> = system
        .processes_by_exact_name(exe_name)
        .filter_map(|process| process.exe())
        .collect();
    let running = system.processes_by_exact_name(exe_name).next().is_some();
    let installed = config.executable_path.is_file();
    let ready = running
        && music_client_running(port, &config.page_url)
            .await
            .unwrap_or(false);

    // Microsoft Store apps live under WindowsApps and are launched through
    // an alias; Attune hasn't been tested with them.
    let store_install = !installed
        && (running_from.iter().any(|path| is_store_path(path))
            || store_alias(exe_name).is_some_and(|alias| alias.is_file()));
    let unsupported = store_install.then(|| {
        format!(
            "The Microsoft Store version of {} isn't supported yet. Install it from the {} website instead.",
            config.display_name, config.display_name
        )
    });

    ProviderAvailability {
        id: config.id,
        display_name: config.display_name.clone(),
        installed,
        running,
        ready,
        unsupported,
        in_browser: false,
        browser: None,
        paired: false,
    }
}

fn is_store_path(path: &Path) -> bool {
    path.components()
        .any(|part| part.as_os_str().eq_ignore_ascii_case("WindowsApps"))
}

/// Where Windows puts the launch alias of a Store app.
fn store_alias(exe_name: &OsStr) -> Option<std::path::PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    Some(
        Path::new(&local)
            .join("Microsoft")
            .join("WindowsApps")
            .join(exe_name),
    )
}

/// The provider's configuration, by ID.
pub fn provider_config(id: ProviderId) -> Result<ProviderConfig> {
    match id {
        ProviderId::Tidal => providers::tidal(),
        ProviderId::Spotify => providers::spotify(),
        ProviderId::YoutubeMusic => providers::youtube_music(),
        ProviderId::AppleMusic => providers::apple_music(),
        ProviderId::SoundCloud => providers::soundcloud(),
        ProviderId::Cider => Ok(providers::cider()),
        ProviderId::Limusic => Ok(providers::limusic()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_paths_are_recognised() {
        assert!(is_store_path(Path::new(
            r"C:\Program Files\WindowsApps\SpotifyAB.SpotifyMusic_1.2.3\Spotify.exe"
        )));
        assert!(!is_store_path(Path::new(
            r"C:\Users\me\AppData\Roaming\Spotify\Spotify.exe"
        )));
    }
}
