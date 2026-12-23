mod commands;
mod discord;
mod error;
mod links;
mod log;
mod notify;
mod settings;
mod state;
mod theme;
mod tray;
mod updates;
mod window;

use std::time::Duration;

use tauri::{Manager, RunEvent};
use tauri_plugin_autostart::MacosLauncher;
use tauri_plugin_deep_link::DeepLinkExt;

use crate::state::AppState;

/// Passed when Windows starts Attune: stay in the tray. Otherwise Attune
/// opens as a normal window.
const HIDDEN_ARG: &str = "--hidden";

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // chromiumoxide 0.9 warns on every CDP message it cannot parse from
    // newer Chromium builds; those are harmless, and filtered out there.
    log::init();

    let commands: fn(tauri::ipc::Invoke) -> bool = tauri::generate_handler![
        commands::settings::get_settings,
        commands::settings::update_settings,
        commands::settings::open_notices,
        updates::check_for_update,
        updates::install_update,
        updates::skip_update,
        commands::playback::get_providers,
        commands::playback::connect_provider,
        commands::playback::disconnect_provider,
        commands::playback::get_playstate,
        commands::playback::get_session_state,
        commands::session::create_session,
        commands::session::join_session,
        commands::session::get_rejoin_offer,
        commands::session::rejoin_session,
        commands::session::dismiss_rejoin,
        commands::session::leave_session,
        commands::session::remove_participant,
        commands::session::step_out,
        commands::session::resync,
        commands::session::queue_move,
        commands::session::queue_remove,
        commands::session::set_repeat,
        commands::session::set_autoplay,
        commands::session::queue_play_now,
        commands::session::get_session_status,
        commands::session::get_join_code,
        window::set_window_pinned,
        window::hide_window,
        links::take_join_link,
        links::get_autostart,
        links::set_autostart,
        log::save_log,
        notify::test_overlay,
        notify::overlay::overlay_ready,
    ];

    tauri::Builder::default()
        // First, so a second launch (e.g. from an attune:// link) is handed to
        // the running copy before anything else starts.
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            window::show(app);
            links::handle(app, argv.iter().map(String::as_str));
        }))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec![HIDDEN_ARG]),
        ))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_notification::init())
        .on_window_event(window::on_event)
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            let state = AppState::new(data_dir);
            let (show, listen_along) = {
                let settings = state.settings();
                (settings.discord_presence, settings.discord_listen_along)
            };
            app.manage(state);
            app.manage(discord::DiscordPresence::start(show, listen_along));
            app.manage(window::WindowState::default());
            app.manage(links::PendingJoin::default());
            app.manage(updates::PendingUpdate::default());
            tray::create(app.handle())?;
            theme::follow_taskbar(app.handle());

            // Links that reach the running app, and the one that started it.
            let handle = app.handle().clone();
            app.deep_link().on_open_url(move |event| {
                let urls: Vec<String> = event.urls().iter().map(ToString::to_string).collect();
                links::handle(&handle, urls.iter().map(String::as_str));
            });
            let args: Vec<String> = std::env::args().collect();
            links::handle(app.handle(), args.iter().map(String::as_str));

            let at_login = args.iter().any(|arg| arg == HIDDEN_ARG);
            if at_login {
                window::start_hidden(app.handle());
            } else {
                window::show(app.handle());
            }

            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let state = handle.state::<AppState>();
                commands::playback::auto_connect(&handle, &state, at_login).await;
            });
            Ok(())
        })
        .invoke_handler(move |invoke| {
            // The overlay only says it's ready; every other command is the
            // main window's. (App commands aren't covered by capabilities.)
            let from_overlay = invoke.message.webview().label() != "main";
            if from_overlay && invoke.message.command() != "overlay_ready" {
                invoke.resolver.reject("Not allowed from this window");
                return true;
            }
            if let tauri::ipc::InvokeBody::Json(args) = invoke.message.payload() {
                log::command(invoke.message.command(), args);
            }
            commands(invoke)
        })
        .build(tauri::generate_context!())
        .expect("error while building the tauri application")
        .run(|app, event| {
            if let RunEvent::Exit = event {
                close_session(app);
            }
        });
}

/// On quit, stop the session without leaving (so it can be rejoined) and
/// give the music client its shuffle/repeat/autoplay settings back. Bounded,
/// so a stuck client can't keep Attune from exiting.
fn close_session(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    tauri::async_runtime::block_on(async {
        // The lock is inside the bound too: a create or join stuck on an
        // unresponsive music app holds it, and must not keep Attune open.
        let closed = tokio::time::timeout(Duration::from_secs(3), async {
            if let Some(runtime) = state.session.lock().await.take() {
                runtime.close().await;
            }
        })
        .await;
        if closed.is_err() {
            tracing::warn!("Closing the session on exit timed out");
        }
    });
}
