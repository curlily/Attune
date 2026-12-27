//! Finding and connecting the music app.
//!
//! The frontend hears about connection changes through the
//! `provider-changed` event (the connected [`ProviderId`], or `null`), and
//! `provider-lost` (the app's name) when the music app goes away on its own.

use std::{
    sync::{Arc, Weak},
    time::Duration,
};

use crate::{error::AppError, settings::LimusicLink, state::AppState};
use attune_core::{
    bridge_controller::{BridgeController, BridgeEvent},
    cider::{self, CiderBridge},
    controller::MusicController,
    detect::{detect_providers, provider_config, ProviderAvailability},
    limusic::{self, LimusicBridge},
    protocol::SessionMusicState,
    structs::{PlayState, ProviderId},
};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::broadcast;
use tracing::{info, warn};

/// The connected provider, without holding the lock across provider calls.
pub(crate) async fn connected_controller(
    state: &AppState,
) -> Result<Arc<MusicController>, AppError> {
    let controller = state
        .controller
        .lock()
        .await
        .clone()
        .ok_or(attune_core::Error::NotConnected)?;
    // Gone, and about to be let go of (see `watch_for_loss`).
    if controller.is_closed() {
        return Err(attune_core::Error::NotConnected.into());
    }
    Ok(controller)
}

/// Connect one provider and remember it for next time. The same mutex guard
/// is held through initialisation, so two concurrent connect requests can't
/// create competing controllers.
pub(crate) async fn connect(
    app: &AppHandle,
    state: &AppState,
    id: ProviderId,
    code: Option<String>,
) -> Result<(), AppError> {
    let mut controller_slot = state.controller.lock().await;
    if controller_slot.is_some() {
        return Err(attune_core::Error::AlreadyConnected.into());
    }
    let _connecting = state.mark_connecting(id);
    let controller = if id == ProviderId::Cider {
        connect_cider(state).await?
    } else if id == ProviderId::Limusic {
        connect_limusic(state, code).await?
    } else {
        MusicController::Cdp(Box::new(
            BridgeController::initialise(provider_config(id)?).await?,
        ))
    };
    let controller = Arc::new(controller);
    watch_for_loss(app.clone(), &controller);
    crate::discord::follow_music_app(app.clone(), &controller);
    *controller_slot = Some(controller);
    drop(controller_slot);

    if let Err(error) = state.update_settings(|settings| {
        settings.last_provider = Some(id);
        Ok(())
    }) {
        warn!(%error, "Could not remember the provider");
    }
    let _ = app.emit("provider-changed", Some(id));
    Ok(())
}

/// Connect Cider through its local HTTP API. Uses the saved token when
/// Cider still accepts it; otherwise asks Cider for a new one (Cider shows
/// a consent dialog) and remembers it.
async fn connect_cider(state: &AppState) -> Result<MusicController, AppError> {
    let base = cider::base_url();
    if cider::probe(&base).await.is_none() {
        return Err(attune_core::Error::CiderUnavailable {
            url: base,
            message: "Cider isn't answering on its local API".to_owned(),
        }
        .into());
    }
    if let Some(token) = state.store.load_cider_token() {
        match CiderBridge::initialise(base.clone(), token).await {
            Ok(bridge) => return Ok(MusicController::Cider(bridge)),
            Err(error) if cider::is_auth_error(&error) => {
                state.store.clear_cider_token();
            }
            Err(error) => return Err(error.into()),
        }
    }
    let credentials = cider::request_credentials(&base).await?;
    if let Err(error) = state
        .store
        .save_cider_token(&credentials.token, &credentials.scopes)
    {
        warn!(%error, "Could not save the Cider token");
    }
    let bridge = CiderBridge::initialise(base, credentials.token).await?;
    Ok(MusicController::Cider(bridge))
}

/// Connect Limusic through its device link. A non-empty `code` is the
/// 6-character pairing code Limusic shows under Devices; without one the
/// saved pairing is used.
async fn connect_limusic(
    state: &AppState,
    code: Option<String>,
) -> Result<MusicController, AppError> {
    let code = code.unwrap_or_default().trim().to_owned();
    let saved = state.store.load_limusic_link();
    let (server, secret, device_id, just_paired) = if !code.is_empty() {
        let server = saved
            .as_ref()
            .map(|link| link.server.clone())
            .filter(|server| !server.is_empty())
            .unwrap_or_else(limusic::server_url);
        let secret = limusic::pair_device(&server, &code).await?;
        let device_id = saved
            .as_ref()
            .map(|link| link.device_id.clone())
            .unwrap_or_else(attune_core::network::new_client_id);
        let link = LimusicLink {
            secret: secret.clone(),
            server: server.clone(),
            device_id: device_id.clone(),
        };
        if let Err(error) = state.store.save_limusic_link(&link) {
            warn!(%error, "Could not save the Limusic pairing");
        }
        (server, secret, device_id, true)
    } else if let Some(link) = saved {
        let server = if link.server.is_empty() {
            limusic::server_url()
        } else {
            link.server
        };
        (server, link.secret, link.device_id, false)
    } else {
        return Err(attune_core::Error::LimusicPairing {
            code: "pair_code_missing".to_owned(),
            message: "Enter the pairing code Limusic shows under Devices.".to_owned(),
        }
        .into());
    };
    match LimusicBridge::initialise(server, secret, device_id).await {
        Ok(bridge) => Ok(MusicController::Limusic(Box::new(bridge))),
        Err(error) => {
            if matches!(error, attune_core::Error::LimusicPairing { .. }) {
                state.store.clear_limusic_link();
            }
            let _ = just_paired;
            Err(error.into())
        }
    }
}

/// When the music app goes away (closed, or reopened without the debug
/// port), let go of it: close the session, keeping the seat to rejoin after
/// reconnecting, and send the user back to the connect screen. Holds only a
/// weak reference, so a deliberate disconnect isn't kept waiting.
fn watch_for_loss(app: AppHandle, controller: &Arc<MusicController>) {
    let mut events = controller.subscribe();
    let watched = Arc::downgrade(controller);
    tauri::async_runtime::spawn(async move {
        loop {
            match events.recv().await {
                Ok(BridgeEvent::Closed) => break,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return, // disconnected
            }
        }
        provider_lost(&app, &watched).await;
    });
}

async fn provider_lost(app: &AppHandle, watched: &Weak<MusicController>) {
    let state = app.state::<AppState>();
    let controller = {
        let mut slot = state.controller.lock().await;
        match (slot.as_ref(), watched.upgrade()) {
            (Some(current), Some(lost)) if Arc::ptr_eq(current, &lost) => slot.take(),
            _ => return, // already replaced or disconnected
        }
    };
    let Some(controller) = controller else {
        return;
    };
    let name = controller.provider_id().display_name().to_owned();
    warn!(provider = %name, "Lost the music app");

    // Bounded: a create or join still talking to the dead app holds the
    // slot until its calls fail.
    let session = tokio::time::timeout(Duration::from_secs(5), state.session.lock()).await;
    if let Ok(mut session) = session {
        if let Some(runtime) = session.take() {
            if tokio::time::timeout(Duration::from_secs(3), runtime.close())
                .await
                .is_err()
            {
                warn!("Closing the session after losing the music app timed out");
            }
        }
    }
    drop(controller);
    let _ = app.emit("provider-changed", None::<ProviderId>);
    let _ = app.emit("provider-lost", name);
}

/// On start: connect the last used provider, but only if that needs no
/// restart. Anything else waits for the user on the connect screen, unless
/// Windows started Attune (`at_login`) and the user asked for their music
/// app to be started with it: then it is started, or restarted with its
/// debug port, and connected.
pub(crate) async fn auto_connect(app: &AppHandle, state: &AppState, at_login: bool) {
    let (last, start_app) = {
        let settings = state.settings();
        (settings.last_provider, settings.start_music_app)
    };
    let Some(id) = last else {
        return;
    };
    if id == ProviderId::Limusic && state.store.load_limusic_link().is_none() {
        return;
    }
    let ready = match detect_providers().await {
        Ok(found) => found
            .iter()
            .any(|provider| provider.id == id && provider.ready),
        Err(error) => {
            warn!(%error, "Could not check for music apps");
            false
        }
    };
    if !ready && !(at_login && start_app) {
        return;
    }
    if !ready {
        info!(?id, "Starting the last music app with Attune");
    }
    match connect(app, state, id, None).await {
        Ok(()) => info!(?id, "Reconnected to the last music app"),
        Err(error) => warn!(%error, "Reconnecting to the last music app failed"),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderOverview {
    pub providers: Vec<ProviderAvailability>,
    pub connected: Option<ProviderId>,
    /// Being connected right now (e.g. the last one, on start).
    pub connecting: Option<ProviderId>,
}

/// Which music apps are installed and running, and which one is connected.
#[tauri::command]
pub async fn get_providers(state: State<'_, AppState>) -> Result<ProviderOverview, AppError> {
    // Not waiting for the lock: a connect holds it until the music app is
    // attached (on start, reconnecting to the last one took seconds, and
    // the window showed nothing meanwhile). It says what it's connecting.
    // Other commands hold the lock only for a moment: wait for those.
    let connected = match state.controller.try_lock() {
        Ok(slot) => slot.as_ref().map(|controller| controller.provider_id()),
        Err(_) if state.connecting().is_some() => None,
        Err(_) => state
            .controller
            .lock()
            .await
            .as_ref()
            .map(|controller| controller.provider_id()),
    };
    let mut providers = detect_providers().await?;
    let limusic_paired = state.store.load_limusic_link().is_some();
    for provider in &mut providers {
        if provider.id == ProviderId::Limusic {
            provider.paired = limusic_paired;
        }
    }
    Ok(ProviderOverview {
        providers,
        connected,
        connecting: state.connecting(),
    })
}

/// Connect a music app. If it runs without Attune's debug port it is
/// restarted (interrupting playback once); if it isn't running it is
/// started. The UI asks the user before calling this in those cases.
#[tauri::command]
pub async fn connect_provider(
    app: AppHandle,
    state: State<'_, AppState>,
    id: ProviderId,
    code: Option<String>,
) -> Result<(), AppError> {
    connect(&app, &state, id, code).await
}

#[tauri::command]
pub async fn get_playstate(state: State<'_, AppState>) -> Result<PlayState, AppError> {
    Ok(connected_controller(&state).await?.get_playstate().await?)
}

#[tauri::command]
pub async fn get_session_state(state: State<'_, AppState>) -> Result<SessionMusicState, AppError> {
    Ok(connected_controller(&state)
        .await?
        .get_session_state()
        .await?)
}

/// Disconnect the provider. Leaves the session first, since a session
/// without a provider has nothing to follow.
#[tauri::command]
pub async fn disconnect_provider(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), AppError> {
    if let Some(runtime) = state.session.lock().await.take() {
        if let Err(error) = runtime.leave().await {
            warn!(%error, "Leaving the session before disconnecting failed");
        }
        state.store.clear_rejoin();
    }

    let Some(controller) = state.controller.lock().await.take() else {
        return Ok(());
    };
    let _ = app.emit("provider-changed", None::<ProviderId>);
    match Arc::try_unwrap(controller) {
        Ok(mut controller) => controller.dispose().await?,
        // A command still holds a reference; its tasks stop when the last
        // reference is dropped (BridgeController's Drop).
        Err(_) => warn!("Provider still in use; it will be released when the last call finishes"),
    }
    Ok(())
}
