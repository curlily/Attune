//! Which local debug port a music app uses.
//!
//! Each provider has a usual port (9222–9225), but another program may
//! already hold it: Chrome started for debugging commonly takes 9222. So the
//! port a running music app owns is read from its command line, and when
//! Attune starts one it picks a port nothing listens on.

use std::{
    ffi::{OsStr, OsString},
    net::{Ipv4Addr, SocketAddr, TcpListener},
    path::Path,
    time::Duration,
};

use sysinfo::{ProcessRefreshKind, RefreshKind, System, UpdateKind};
use tokio::net::TcpStream;

use crate::structs::ProviderConfig;

/// Ports after the usual one tried before asking Windows for any free one.
/// Fixed steps keep the port predictable for debugging.
const STEP: u16 = 100;
const STEPS: u16 = 5;

/// A listener on this computer answers well within this (see
/// `DEBUG_PORT_CONNECT_TIMEOUT` in the bridge controller).
const CONNECT_TIMEOUT: Duration = Duration::from_millis(250);

/// Processes with their executable and command line read.
pub fn processes() -> System {
    System::new_with_specifics(
        RefreshKind::nothing().with_processes(
            ProcessRefreshKind::nothing()
                .with_exe(UpdateKind::OnlyIfNotSet)
                .with_cmd(UpdateKind::OnlyIfNotSet),
        ),
    )
}

/// The debug port the running music app was started with, if it is running
/// with one. For a provider in a browser, only a browser on the provider's
/// own profile counts, never the user's everyday windows.
pub fn running_port(system: &System, config: &ProviderConfig) -> Option<u16> {
    let exe_name = config.executable_path.file_name()?;
    system
        .processes_by_exact_name(exe_name)
        .find_map(|process| {
            let args = process.cmd();
            if let Some(browser) = &config.browser
                && !uses_profile(args, &browser.profile_dir)
            {
                return None;
            }
            args.iter().find_map(|arg| port_flag(arg))
        })
}

/// Whether a browser with this command line runs on the profile in `dir`.
pub(crate) fn uses_profile(args: &[OsString], dir: &Path) -> bool {
    let flag = format!("--user-data-dir={}", dir.display());
    args.iter().any(|arg| same_arg(arg, &flag))
}

fn same_arg(arg: &OsStr, expected: &str) -> bool {
    arg.to_str()
        .is_some_and(|arg| arg.trim_matches('"').eq_ignore_ascii_case(expected))
}

/// `N` from `--remote-debugging-port=N`.
fn port_flag(arg: &OsStr) -> Option<u16> {
    arg.to_str()?
        .strip_prefix("--remote-debugging-port=")?
        .trim_matches('"')
        .parse()
        .ok()
        .filter(|port| *port != 0)
}

/// A port to start the music app with: the usual one when it is free, else
/// one of a few after it, else whatever Windows offers.
pub async fn free_port(preferred: u16) -> u16 {
    for step in 0..=STEPS {
        let Some(port) = preferred.checked_add(step * STEP) else {
            break;
        };
        if is_free(port).await {
            return port;
        }
    }
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|listener| listener.local_addr())
        .map(|address| address.port())
        .unwrap_or(preferred)
}

/// Whether nothing listens on `port`. Binding alone isn't enough on
/// Windows: binding 127.0.0.1 can succeed while another program listens on
/// all addresses, so a quick connect checks too.
pub async fn is_free(port: u16) -> bool {
    if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_err() {
        return false;
    }
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    !matches!(
        tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await,
        Ok(Ok(_))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_port_flag() {
        assert_eq!(
            port_flag(OsStr::new("--remote-debugging-port=9322")),
            Some(9322)
        );
        assert_eq!(port_flag(OsStr::new("--remote-debugging-port=0")), None);
        assert_eq!(port_flag(OsStr::new("--remote-debugging-pipe")), None);
    }

    #[tokio::test]
    async fn skips_a_port_in_use() {
        let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = held.local_addr().unwrap().port();
        assert!(!is_free(port).await);
        let picked = free_port(port).await;
        assert_ne!(picked, port);
        assert!(is_free(picked).await);
    }
}
