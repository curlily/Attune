//! The connected music provider, whichever transport it uses.
//!
//! Most providers are Chromium apps driven over CDP through
//! [`BridgeController`]; Cider is driven over its local HTTP API and Limusic
//! through its device link. They all implement [`ProviderBridge`], and this
//! enum lets the app hold one connected provider without caring which
//! transport is behind it.

use std::future::Future;

use serde_json::Value;
use tokio::sync::broadcast;

use crate::{
    Result,
    bridge_controller::{ApplyOutcome, BridgeController, BridgeEvent},
    cider::CiderBridge,
    limusic::LimusicBridge,
    protocol::{QueueEntry, SessionMusicState, SessionOperation, SessionSnapshot, TrackDescriptor},
    session::ProviderBridge,
    structs::{PlayState, ProviderId, Track},
};

pub enum MusicController {
    Cdp(Box<BridgeController>),
    Cider(CiderBridge),
    Limusic(Box<LimusicBridge>),
}

impl MusicController {
    pub fn provider_id(&self) -> ProviderId {
        match self {
            Self::Cdp(controller) => controller.provider_id(),
            Self::Cider(controller) => controller.provider_id(),
            Self::Limusic(controller) => controller.provider_id(),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<BridgeEvent> {
        match self {
            Self::Cdp(controller) => controller.subscribe(),
            Self::Cider(controller) => controller.subscribe(),
            Self::Limusic(controller) => controller.subscribe(),
        }
    }

    pub fn is_closed(&self) -> bool {
        match self {
            Self::Cdp(controller) => controller.is_closed(),
            Self::Cider(controller) => controller.is_closed(),
            Self::Limusic(controller) => controller.is_closed(),
        }
    }

    pub async fn get_session_state(&self) -> Result<SessionMusicState> {
        match self {
            Self::Cdp(controller) => controller.get_session_state().await,
            Self::Cider(controller) => controller.get_session_state().await,
            Self::Limusic(controller) => controller.get_session_state().await,
        }
    }

    pub async fn get_playstate(&self) -> Result<PlayState> {
        match self {
            Self::Cdp(controller) => controller.get_playstate().await,
            Self::Cider(controller) => controller.get_playstate().await,
            Self::Limusic(controller) => controller.get_playstate().await,
        }
    }

    pub async fn play_track(&self, track: Track) -> Result<()> {
        match self {
            Self::Cdp(controller) => controller.play_track(track).await,
            Self::Cider(controller) => controller.play_track(track).await,
            Self::Limusic(controller) => controller.play_track(track).await,
        }
    }

    pub async fn pause(&self) -> Result<()> {
        match self {
            Self::Cdp(controller) => controller.pause().await,
            Self::Cider(controller) => controller.pause().await,
            Self::Limusic(controller) => controller.pause().await,
        }
    }

    pub async fn resume(&self) -> Result<()> {
        match self {
            Self::Cdp(controller) => controller.resume().await,
            Self::Cider(controller) => controller.resume().await,
            Self::Limusic(controller) => controller.resume().await,
        }
    }

    pub async fn seek(&self, position_ms: u64) -> Result<()> {
        match self {
            Self::Cdp(controller) => controller.seek(position_ms).await,
            Self::Cider(controller) => controller.seek(position_ms).await,
            Self::Limusic(controller) => controller.seek(position_ms).await,
        }
    }

    pub async fn next(&self) -> Result<()> {
        match self {
            Self::Cdp(controller) => controller.next().await,
            Self::Cider(controller) => controller.next().await,
            Self::Limusic(controller) => controller.next().await,
        }
    }

    pub async fn previous(&self) -> Result<()> {
        match self {
            Self::Cdp(controller) => controller.previous().await,
            Self::Cider(controller) => controller.previous().await,
            Self::Limusic(controller) => controller.previous().await,
        }
    }

    pub async fn add_to_queue(&self, tracks: Vec<Track>) -> Result<()> {
        match self {
            Self::Cdp(controller) => controller.add_to_queue(tracks).await,
            Self::Cider(controller) => controller.add_to_queue(tracks).await,
            Self::Limusic(controller) => controller.add_to_queue(tracks).await,
        }
    }

    pub async fn move_queue_item(&self, from_index: u16, to_index: u16) -> Result<()> {
        match self {
            Self::Cdp(controller) => controller.move_queue_item(from_index, to_index).await,
            Self::Cider(controller) => controller.move_queue_item(from_index, to_index).await,
            Self::Limusic(controller) => controller.move_queue_item(from_index, to_index).await,
        }
    }

    pub async fn remove_from_queue(&self, index: u16) -> Result<()> {
        match self {
            Self::Cdp(controller) => controller.remove_from_queue(index).await,
            Self::Cider(controller) => controller.remove_from_queue(index).await,
            Self::Limusic(controller) => controller.remove_from_queue(index).await,
        }
    }

    pub async fn dispose(&mut self) -> Result<()> {
        match self {
            Self::Cdp(controller) => controller.dispose().await,
            Self::Cider(controller) => controller.dispose().await,
            Self::Limusic(controller) => controller.dispose().await,
        }
    }
}

impl ProviderBridge for MusicController {
    fn get_state(&self) -> impl Future<Output = Result<SessionMusicState>> + Send {
        self.get_session_state()
    }

    async fn apply_snapshot(&self, snapshot: &SessionSnapshot) -> Result<ApplyOutcome> {
        match self {
            Self::Cdp(controller) => BridgeController::apply_snapshot(controller, snapshot).await,
            Self::Cider(controller) => CiderBridge::apply_snapshot(controller, snapshot).await,
            Self::Limusic(controller) => LimusicBridge::apply_snapshot(controller, snapshot).await,
        }
    }

    async fn apply_operation(&self, operation: &SessionOperation) -> Result<ApplyOutcome> {
        match self {
            Self::Cdp(controller) => BridgeController::apply_operation(controller, operation).await,
            Self::Cider(controller) => CiderBridge::apply_operation(controller, operation).await,
            Self::Limusic(controller) => {
                LimusicBridge::apply_operation(controller, operation).await
            }
        }
    }

    fn subscribe(&self) -> broadcast::Receiver<BridgeEvent> {
        MusicController::subscribe(self)
    }

    async fn prefetch(&self, entries: Vec<QueueEntry>) -> Result<ApplyOutcome> {
        match self {
            Self::Cdp(controller) => BridgeController::prefetch(controller, &entries).await,
            Self::Cider(controller) => controller.prefetch(&entries).await,
            Self::Limusic(controller) => controller.prefetch(&entries).await,
        }
    }

    async fn prepare_for_session(&self) -> Result<Value> {
        match self {
            Self::Cdp(controller) => controller.prepare_for_session().await,
            Self::Cider(controller) => controller.prepare_for_session().await,
            Self::Limusic(controller) => controller.prepare_for_session().await,
        }
    }

    async fn restore_after_session(&self, previous: &Value) -> Result<()> {
        match self {
            Self::Cdp(controller) => controller.restore_after_session(previous).await,
            Self::Cider(controller) => controller.restore_after_session(previous).await,
            Self::Limusic(controller) => controller.restore_after_session(previous).await,
        }
    }

    async fn set_autoplay(&self, enabled: bool) -> Result<()> {
        match self {
            Self::Cdp(controller) => controller.set_autoplay(enabled).await,
            Self::Cider(controller) => controller.set_autoplay(enabled).await,
            Self::Limusic(controller) => controller.set_autoplay(enabled).await,
        }
    }

    async fn recommend(&self, entry: QueueEntry) -> Result<Vec<TrackDescriptor>> {
        match self {
            Self::Cdp(controller) => controller.recommend(&entry).await,
            Self::Cider(controller) => controller.recommend(&entry).await,
            Self::Limusic(controller) => controller.recommend(&entry).await,
        }
    }
}
