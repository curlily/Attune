//! The main window: frameless, moved by dragging its header. It opens as a
//! normal window in the taskbar; its close button (and the tray icon) only
//! hide it to the tray, where Attune keeps running.

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};

use tauri::{AppHandle, Emitter, Manager, Runtime, Webview, WebviewWindow, WindowEvent};
use tracing::warn;

const MAIN: &str = "main";
/// Clicking the tray icon takes focus from the window just before the click
/// arrives; focus lost this recently still counts as "in front".
const FOCUS_GRACE: Duration = Duration::from_millis(300);

#[derive(Default)]
pub struct WindowState {
    pinned: AtomicBool,
    focus_lost_at: Mutex<Option<Instant>>,
    /// The page was told it can't be seen (see [`set_page_shown`]).
    page_hidden: AtomicBool,
}

fn main_window<R: Runtime>(app: &AppHandle<R>) -> Option<WebviewWindow<R>> {
    app.get_webview_window(MAIN)
}

/// Tell the page whether it can be seen. Hiding or minimising the window
/// doesn't: WebView2 has to be told separately, and until it is, the page
/// keeps drawing its animations at the screen's full rate for nobody.
fn set_page_shown<R: Runtime>(app: &AppHandle<R>, shown: bool) {
    let Some(window) = main_window(app) else {
        return;
    };
    let hidden = &app.state::<WindowState>().page_hidden;
    if hidden.swap(!shown, Ordering::SeqCst) == !shown {
        return; // it knows
    }
    let page: &Webview<R> = window.as_ref();
    if let Err(error) = if shown { page.show() } else { page.hide() } {
        warn!(%error, shown, "Could not tell the page whether it is seen");
    }
}

/// Attune starts in the tray: the window was never shown.
pub fn start_hidden<R: Runtime>(app: &AppHandle<R>) {
    set_page_shown(app, false);
}

/// Show and focus the window where it was, and let the page play its
/// opening animation.
pub fn show<R: Runtime>(app: &AppHandle<R>) {
    let Some(window) = main_window(app) else {
        return;
    };
    if !window.is_visible().unwrap_or(false) {
        let _ = window.emit("window-shown", ());
    }
    // Before the window, so it doesn't open empty.
    set_page_shown(app, true);
    if let Err(error) = window
        .show()
        .and_then(|()| window.unminimize())
        .and_then(|()| window.set_focus())
    {
        warn!(%error, "Could not show the window");
    }
}

pub fn hide<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = main_window(app) {
        let _ = window.hide();
        set_page_shown(app, false);
    }
}

/// Left click on the tray icon: hide the window if it's in front, otherwise
/// show it (or bring it to the front from behind other windows).
pub fn toggle_from_tray<R: Runtime>(app: &AppHandle<R>) {
    let Some(window) = main_window(app) else {
        return;
    };
    let state = app.state::<WindowState>();
    let recently_focused = lock(&state.focus_lost_at).is_some_and(|at| at.elapsed() < FOCUS_GRACE);
    let in_front = window.is_focused().unwrap_or(false) || recently_focused;
    if window.is_visible().unwrap_or(false) && in_front {
        hide(app);
    } else {
        show(app);
    }
}

pub fn set_pinned<R: Runtime>(app: &AppHandle<R>, pinned: bool) {
    app.state::<WindowState>()
        .pinned
        .store(pinned, Ordering::Relaxed);
    if let Some(window) = main_window(app) {
        let _ = window.set_always_on_top(pinned);
    }
}

/// Window events: close hides to the tray; minimising pauses the page; focus
/// changes are noted for the tray toggle; theme changes recolour the tray icon.
pub fn on_event<R: Runtime>(window: &tauri::Window<R>, event: &WindowEvent) {
    if window.label() != MAIN {
        return;
    }
    let state = window.app_handle().state::<WindowState>();
    match event {
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            hide(window.app_handle());
        }
        // Also sent when the window is minimised and restored.
        WindowEvent::Resized(_) if window.is_visible().unwrap_or(false) => {
            set_page_shown(window.app_handle(), !window.is_minimized().unwrap_or(false));
        }
        WindowEvent::Focused(focused) => {
            *lock(&state.focus_lost_at) = (!focused).then(Instant::now);
            // Cheap, and catches a taskbar colour change that came without
            // a theme change (Windows' "custom" mode).
            if *focused {
                crate::theme::follow_taskbar(window.app_handle());
            }
        }
        // The taskbar and tray icons follow the taskbar's colour.
        WindowEvent::ThemeChanged(_) => crate::theme::follow_taskbar(window.app_handle()),
        _ => {}
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Pin the window: it stays on top of other windows.
#[tauri::command]
pub fn set_window_pinned(app: AppHandle, pinned: bool) {
    set_pinned(&app, pinned);
}

/// Hide the window to the tray.
#[tauri::command]
pub fn hide_window(app: AppHandle) {
    hide(&app);
}
