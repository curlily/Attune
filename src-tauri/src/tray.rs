//! Tray icon: the cat's head with a status mark, and a small menu.
//!
//! Left click shows or hides the widget next to the icon. The dot tells the
//! state at a glance without opening anything, by colour and by shape: a
//! green disc in sync, an amber ring catching up, reconnecting or waiting, a
//! red cross out of sync, a grey bar stepped out, none outside a session.

use std::sync::Mutex;

use attune_core::session::SyncState;
use tauri::{
    image::Image,
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, Runtime,
};
use tracing::warn;

use crate::{commands::session, state::AppState, window};

const TRAY_ID: &str = "main";

/// What the dot shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayStatus {
    Idle,
    Synced,
    CatchingUp,
    Reconnecting,
    Waiting,
    SteppedOut,
    Error,
}

/// The dot's shape, so it doesn't take colour to tell states apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    Disc,
    Ring,
    Bar,
    Cross,
}

impl Shape {
    /// Distance in pixels from the shape's edge at `(x, y)` from its
    /// centre, for a dot of radius `r`; negative inside.
    fn distance(self, x: f32, y: f32, r: f32) -> f32 {
        let d = (x * x + y * y).sqrt();
        let half = r * 0.34;
        // A box of half-size (w, h).
        let slab = |x: f32, y: f32, w: f32, h: f32| (x.abs() - w).max(y.abs() - h);
        match self {
            Self::Disc => d - r,
            Self::Ring => (d - r * 0.72).abs() - r * 0.28,
            Self::Bar => slab(x, y, r, half),
            Self::Cross => {
                let (u, v) = ((x + y) / 2f32.sqrt(), (x - y) / 2f32.sqrt());
                slab(u, v, r, half).min(slab(v, u, r, half))
            }
        }
    }
}

impl TrayStatus {
    pub fn from_sync(sync: Option<SyncState>) -> Self {
        match sync {
            None | Some(SyncState::Ended) => Self::Idle,
            Some(SyncState::Synced) => Self::Synced,
            Some(SyncState::Resyncing) => Self::CatchingUp,
            Some(SyncState::Reconnecting) => Self::Reconnecting,
            Some(SyncState::WaitingForNextSong) => Self::Waiting,
            Some(SyncState::SteppedOut) => Self::SteppedOut,
            Some(SyncState::Error) => Self::Error,
        }
    }

    fn dot(self) -> Option<(Shape, [u8; 3])> {
        match self {
            Self::Idle => None,
            Self::Synced => Some((Shape::Disc, [0x53, 0xc9, 0x8f])),
            Self::CatchingUp | Self::Reconnecting | Self::Waiting => {
                Some((Shape::Ring, [0xe6, 0xb3, 0x4f]))
            }
            Self::SteppedOut => Some((Shape::Bar, [0x8a, 0x8e, 0x98])),
            Self::Error => Some((Shape::Cross, [0xf0, 0x74, 0x74])),
        }
    }

    fn tooltip(self) -> &'static str {
        match self {
            Self::Idle => "Attune",
            Self::Synced => "Attune: in sync",
            Self::CatchingUp => "Attune: catching up",
            Self::Reconnecting => "Attune: reconnecting",
            Self::Waiting => "Attune: waiting for the next song",
            Self::SteppedOut => "Attune: stepped out",
            Self::Error => "Attune: out of sync",
        }
    }
}

/// Menu entries whose text or availability follows the session.
pub struct TrayMenu<R: Runtime> {
    follow: MenuItem<R>,
    leave: MenuItem<R>,
    status: Mutex<Option<TrayStatus>>,
}

pub fn create<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<TrayIcon<R>> {
    let show = MenuItem::with_id(app, "show", "Show Attune", true, None::<&str>)?;
    let follow = MenuItem::with_id(app, "follow", "Step out", false, None::<&str>)?;
    let leave = MenuItem::with_id(app, "leave", "Leave the session", false, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Attune", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &show,
            &PredefinedMenuItem::separator(app)?,
            &follow,
            &leave,
            &PredefinedMenuItem::separator(app)?,
            &quit,
        ],
    )?;
    app.manage(TrayMenu {
        follow,
        leave,
        status: Mutex::new(None),
    });

    let tray = TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon(TrayStatus::Idle))
        .tooltip(TrayStatus::Idle.tooltip())
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| on_menu(app, event.id().as_ref()))
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                window::toggle_from_tray(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(tray)
}

fn on_menu<R: Runtime>(app: &AppHandle<R>, id: &str) {
    match id {
        "show" => window::show(app),
        "quit" => app.exit(0),
        "follow" | "leave" => {
            let app = app.clone();
            let leave = id == "leave";
            tauri::async_runtime::spawn(async move {
                let state = app.state::<AppState>();
                let result = if leave {
                    session::leave(&state).await
                } else {
                    session::toggle_following(&state).await
                };
                if let Err(error) = result {
                    warn!(%error, "Tray action failed");
                }
            });
        }
        _ => {}
    }
}

/// Show `sync` (`None`: not in a session) on the icon and in the menu.
pub fn set_status<R: Runtime>(app: &AppHandle<R>, sync: Option<SyncState>) {
    let status = TrayStatus::from_sync(sync);
    let Some(menu) = app.try_state::<TrayMenu<R>>() else {
        return;
    };
    let in_jam = status != TrayStatus::Idle;
    let rejoin = matches!(sync, Some(SyncState::SteppedOut | SyncState::Error));
    let _ = menu
        .follow
        .set_text(if rejoin { "Resync" } else { "Step out" });
    let _ = menu.follow.set_enabled(in_jam);
    let _ = menu.leave.set_enabled(in_jam);

    let mut last = menu.status.lock().unwrap_or_else(|p| p.into_inner());
    if *last == Some(status) {
        return;
    }
    *last = Some(status);
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_icon(Some(icon(status)));
        let _ = tray.set_tooltip(Some(status.tooltip()));
    }
}

/// Redraw the icon for the taskbar's current colour (after a theme change).
pub fn refresh_icon<R: Runtime>(app: &AppHandle<R>) {
    let status = app
        .try_state::<TrayMenu<R>>()
        .and_then(|menu| *menu.status.lock().unwrap_or_else(|p| p.into_inner()))
        .unwrap_or(TrayStatus::Idle);
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_icon(Some(icon(status)));
    }
}

fn icon(status: TrayStatus) -> Image<'static> {
    let size = tray_size();
    Image::new_owned(
        draw_icon(status.dot(), crate::theme::light_taskbar(), size),
        size,
        size,
    )
}

/// The cat's head without its tile, rendered from src/lib/Logo.svelte's
/// master (src/lib/cat.ts) at each size Windows draws the tray at: 16 px per
/// 100 % of display scaling. Like the system's own tray icons it is a flat
/// glyph: white, recoloured dark for a light taskbar.
/// Each comes twice: the head filling it, and a little smaller in the upper
/// right, leaving the lower left corner to the status mark.
const PICTURES: [(u32, &[u8], &[u8]); 4] = [
    (
        16,
        include_bytes!("../icons/tray-16.png"),
        include_bytes!("../icons/tray-16-marked.png"),
    ),
    (
        20,
        include_bytes!("../icons/tray-20.png"),
        include_bytes!("../icons/tray-20-marked.png"),
    ),
    (
        24,
        include_bytes!("../icons/tray-24.png"),
        include_bytes!("../icons/tray-24-marked.png"),
    ),
    (
        32,
        include_bytes!("../icons/tray-32.png"),
        include_bytes!("../icons/tray-32-marked.png"),
    ),
];
/// The face's colour on a light taskbar (the app icon's tile colour).
const DARK: [u8; 3] = [0x1a, 0x1b, 0x23];

/// The size Windows draws tray icons at now. Handing it exactly that size
/// keeps it from scaling the picture, which blurs it.
#[cfg(windows)]
fn tray_size() -> u32 {
    use windows_sys::Win32::UI::{HiDpi::*, WindowsAndMessaging::SM_CXSMICON};
    let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()) };
    picture_size(u32::try_from(size).unwrap_or(16))
}

#[cfg(not(windows))]
fn tray_size() -> u32 {
    32
}

/// The picture for `wanted` pixels: that one, or else the next larger (or
/// the largest), for Windows to scale down.
fn picture_size(wanted: u32) -> u32 {
    PICTURES
        .iter()
        .map(|&(size, _, _)| size)
        .find(|&size| size >= wanted)
        .unwrap_or(PICTURES[PICTURES.len() - 1].0)
}

/// The tray head with an optional status mark in its lower left corner, as
/// `size` × `size` RGBA (`size` one of the pictures').
pub fn draw_icon(dot: Option<(Shape, [u8; 3])>, light_taskbar: bool, size: u32) -> Vec<u8> {
    let (_, plain, marked) = PICTURES
        .iter()
        .find(|&&(at, _, _)| at == size)
        .unwrap_or(&PICTURES[0]);
    let png = if dot.is_some() { marked } else { plain };
    let base = Image::from_bytes(png).expect("the bundled tray icons are valid PNGs");
    let size = base.width();
    let mut rgba = base.rgba().to_vec();
    if light_taskbar {
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel[..3].copy_from_slice(&DARK);
        }
    }
    let Some((shape, dot)) = dot else {
        return rgba;
    };

    let s = size as f32;
    // In the corner the marked picture leaves free.
    let (center_x, center_y) = (s * 0.14, s * 0.86);
    let (dot_radius, ring) = (s * 0.14, (s * 0.05).max(1.0));
    for y in 0..size {
        for x in 0..size {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let (dx, dy) = (px - center_x, py - center_y);
            let d = (dx * dx + dy * dy).sqrt();
            let index = ((y * size + x) * 4) as usize;
            // A clear gap around the mark, so it reads on any taskbar colour.
            let keep = (d - dot_radius - ring).clamp(0.0, 1.0);
            let mut alpha = f32::from(rgba[index + 3]) / 255.0 * keep;
            let dot_alpha = (0.5 - shape.distance(dx, dy, dot_radius)).clamp(0.0, 1.0);
            if dot_alpha > 0.0 {
                rgba[index..index + 3].copy_from_slice(&dot);
                alpha = alpha.max(dot_alpha);
            }
            rgba[index + 3] = (alpha * 255.0).round() as u8;
        }
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(rgba: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * size + x) * 4) as usize;
        [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
    }

    #[test]
    fn every_size_has_its_own_picture() {
        for (size, _, _) in PICTURES {
            let rgba = draw_icon(None, false, size);
            assert_eq!(rgba.len(), (size * size * 4) as usize, "{size} px");
        }
        assert_eq!(picture_size(16), 16);
        assert_eq!(picture_size(20), 20);
        assert_eq!(picture_size(18), 20, "the next larger, scaled down");
        assert_eq!(picture_size(40), 32);
    }

    #[test]
    fn the_icon_is_the_bare_head_without_a_status() {
        let rgba = draw_icon(None, false, 32);
        assert_eq!(pixel(&rgba, 32, 0, 0)[3], 0, "no tile behind the head");
        assert_eq!(pixel(&rgba, 32, 16, 11), [255, 255, 255, 255], "forehead");
        assert!(pixel(&rgba, 32, 9, 20)[3] < 128, "an eye is cut out");
    }

    #[test]
    fn a_light_taskbar_gets_a_dark_face() {
        let rgba = draw_icon(None, true, 32);
        assert_eq!(pixel(&rgba, 32, 16, 11), [0x1a, 0x1b, 0x23, 255]);
        assert_eq!(pixel(&rgba, 32, 0, 0)[3], 0);
    }

    #[test]
    fn the_dot_shows_the_status_colour() {
        let green = TrayStatus::Synced.dot();
        let rgba = draw_icon(green, false, 32);
        assert_eq!(pixel(&rgba, 32, 4, 27), [0x53, 0xc9, 0x8f, 255]);
        assert_eq!(TrayStatus::from_sync(None), TrayStatus::Idle);
        assert_eq!(
            TrayStatus::from_sync(Some(SyncState::WaitingForNextSong)),
            TrayStatus::Waiting
        );
    }

    #[test]
    fn states_differ_by_shape_too() {
        let center = |status: TrayStatus| pixel(&draw_icon(status.dot(), false, 32), 32, 4, 27)[3];
        assert_eq!(center(TrayStatus::Synced), 255, "a filled disc");
        assert_eq!(center(TrayStatus::CatchingUp), 0, "a ring");
        // Above the centre: nothing of the bar or between the cross's arms.
        let above = |status: TrayStatus| pixel(&draw_icon(status.dot(), false, 32), 32, 4, 24)[3];
        assert_eq!(above(TrayStatus::SteppedOut), 0);
        assert_eq!(above(TrayStatus::Synced), 255);
    }
}

#[cfg(test)]
mod preview {
    /// Writes the icons as raw RGBA for a visual check:
    /// `ATTUNE_ICON_DUMP=<dir> cargo test -p attune dump_icons -- --ignored`.
    #[test]
    #[ignore]
    fn dump_icons() {
        let dir = std::env::var("ATTUNE_ICON_DUMP").expect("ATTUNE_ICON_DUMP");
        for (name, status) in [
            ("idle", super::TrayStatus::Idle),
            ("synced", super::TrayStatus::Synced),
            ("busy", super::TrayStatus::CatchingUp),
            ("stepped", super::TrayStatus::SteppedOut),
            ("error", super::TrayStatus::Error),
        ] {
            for (theme, light) in [("dark", false), ("light", true)] {
                for (size, _, _) in super::PICTURES {
                    let rgba = super::draw_icon(status.dot(), light, size);
                    std::fs::write(format!("{dir}/{name}-{theme}-{size}.rgba"), rgba)
                        .expect("write");
                }
            }
        }
    }
}
