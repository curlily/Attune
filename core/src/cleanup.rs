//! Removing what Attune keeps on this computer, for its uninstaller.
//!
//! The uninstaller (`src-tauri/installer/hooks.nsh`) runs `attune.exe
//! --remove-data`, which gets here. It takes care of the rest itself: the
//! settings, the page's own data and the registry.

use std::{
    fs, io,
    path::{Path, PathBuf},
    thread::sleep,
    time::{Duration, Instant},
};

use sysinfo::Pid;

use crate::{ports, providers};

/// A closed browser lets go of its files a moment later.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(10);

/// Remove the music services' browser profiles (sign-ins included), closing
/// the windows that use them, and the installers of past updates. Stops at
/// nothing: what can't be removed is returned.
pub fn remove_data() -> Vec<(PathBuf, io::Error)> {
    let mut folders = providers::default_profile_dirs();
    close_browsers(&folders);
    folders.extend(update_downloads(&std::env::temp_dir()));
    folders
        .into_iter()
        .filter_map(|folder| Some((folder.clone(), remove(&folder, RELEASE_TIMEOUT).err()?)))
        .collect()
}

/// End the browsers running on `profiles`. Only a process started with one
/// of these exact folders counts, never the user's everyday browser.
fn close_browsers(profiles: &[PathBuf]) {
    let system = ports::processes();
    let own = Pid::from_u32(std::process::id());
    for (pid, process) in system.processes() {
        if *pid != own
            && profiles
                .iter()
                .any(|profile| ports::uses_profile(process.cmd(), profile))
        {
            process.kill();
        }
    }
}

/// The folders Tauri's updater downloaded installers to
/// (`Attune-1.0.1-updater-c74EsN`). It leaves them behind.
fn update_downloads(temp: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(temp) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| {
            entry.file_name().to_str().is_some_and(|name| {
                name.strip_prefix("Attune-")
                    .is_some_and(|rest| rest.contains("-updater-"))
            })
        })
        .map(|entry| entry.path())
        .collect()
}

/// Remove `folder`, trying again until `timeout` while something in it is
/// still in use.
fn remove(folder: &Path, timeout: Duration) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        match fs::remove_dir_all(folder) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound && !folder.exists() => {
                return Ok(());
            }
            Err(error) if Instant::now() >= deadline => return Err(error),
            Err(_) => sleep(Duration::from_millis(200)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("attune-cleanup-{name}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn only_attunes_update_downloads_are_found() {
        let dir = temp("updates");
        for name in [
            "Attune-1.0.1-updater-c74EsN",
            "Attune-notes",
            "Other-1.0.1-updater-c74EsN",
        ] {
            fs::create_dir(dir.join(name)).unwrap();
        }
        fs::write(dir.join("Attune-2.0.0-updater-file"), "").unwrap();
        assert_eq!(
            update_downloads(&dir),
            [dir.join("Attune-1.0.1-updater-c74EsN")]
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_folder_goes_with_everything_in_it() {
        let dir = temp("remove");
        fs::create_dir(dir.join("Default")).unwrap();
        fs::write(dir.join("Default").join("Cookies"), "x").unwrap();
        remove(&dir, Duration::ZERO).unwrap();
        assert!(!dir.exists());
        remove(&dir, Duration::ZERO).expect("nothing there is fine too");
    }
}
