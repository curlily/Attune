//! Limusic music provider.
//!
//! Limusic is a native YouTube Music desktop client. It has no local HTTP API,
//! but its "device link" lets another device pair with the desktop through
//! Limusic's sync server and remotely read its queue and playback, change
//! tracks, seek, reorder the queue and so on. Attune joins the link as a remote
//! device: the same role Limusic's phone app plays.

pub mod protocol;
mod ytm;

pub use protocol::WireTrack;

use std::{
    collections::HashMap,
    future::Future,
    sync::{
        Arc, Mutex as SyncMutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    net::TcpStream,
    sync::{Mutex, broadcast, mpsc},
    task::JoinHandle,
    time::sleep,
};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::{
    Error, Result,
    bridge_controller::{ApplyOutcome, AutoplayChange, BridgeEvent},
    protocol::{
        QueueEntry, RepeatMode, SessionMusicState, SessionOperation, SessionPlayback,
        SessionSnapshot, TrackDescriptor,
    },
    structs::{PlayState, ProviderId, QueueState, Track},
};

use protocol::{
    LinkStatus, PlaybackKind, RemoteAction, RoomState, SERVICE, descriptor_from_wire,
    is_youtube_id, split_artists, video_id_valid, wire_from_descriptor,
};

pub const DEFAULT_SERVER: &str = "wss://sync.limusic.app/ws";

const JOIN_TIMEOUT: Duration = Duration::from_secs(12);
const PAIR_TIMEOUT: Duration = Duration::from_secs(12);
const PING_INTERVAL: Duration = Duration::from_secs(20);
const SEEK_THRESHOLD_MS: i64 = 1_500;
const POSITION_TOLERANCE_MS: u64 = 900;
const SEEK_MIN_MS: u64 = 300;
const QUEUE_SETTLE_MS: u64 = 5_000;
const SUPPRESS_AFTER_APPLY_MS: u64 = 300;
const SUPPRESS_DURING_APPLY_SECS: u64 = 4;
const RECONNECT_LOST_AFTER: Duration = Duration::from_secs(20);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// The sync server Attune connects to unless one is given.
pub fn server_url() -> String {
    std::env::var("ATTUNE_LIMUSIC_SERVER").unwrap_or_else(|_| DEFAULT_SERVER.to_owned())
}

fn tls_connector() -> Result<Connector> {
    let mut roots = rustls::RootCertStore::empty();
    let loaded = rustls_native_certs::load_native_certs();
    for error in &loaded.errors {
        warn!(%error, "Could not load a system root certificate");
    }
    let (added, _ignored) = roots.add_parsable_certificates(loaded.certs);
    if added == 0 {
        return Err(Error::NoRootCertificates);
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(Error::Tls)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Connector::Rustls(Arc::new(config)))
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn connect_ws(url: &str) -> Result<Socket> {
    let url = url.trim();
    let connector = if url.starts_with("wss://") {
        Some(tls_connector()?)
    } else if url.starts_with("ws://") {
        None
    } else {
        return Err(Error::LimusicUnavailable {
            message: "the server address must start with ws:// or wss://".to_owned(),
        });
    };
    let config = WebSocketConfig::default()
        .max_message_size(Some(512 * 1024))
        .max_frame_size(Some(512 * 1024));
    let (socket, _response) = connect_async_tls_with_config(url, Some(config), true, connector)
        .await
        .map_err(|error| Error::LimusicUnavailable {
            message: error.to_string(),
        })?;
    Ok(socket)
}

fn send_json(outbound: &mpsc::UnboundedSender<String>, value: Value) {
    if let Ok(text) = serde_json::to_string(&value) {
        let _ = outbound.send(text);
    }
}

/// Trade a 6-character pairing code shown in Limusic for the link secret.
pub async fn pair_device(server: &str, code: &str) -> Result<String> {
    let code = code.trim().to_uppercase();
    if code.is_empty() {
        return Err(Error::LimusicPairing {
            code: "pair_code_missing".to_owned(),
            message: "Enter the pairing code Limusic shows under Devices.".to_owned(),
        });
    }
    let mut socket = connect_ws(server).await?;
    let claim = json!({ "type": "pair_claim", "code": code }).to_string();
    socket
        .send(Message::Text(claim.into()))
        .await
        .map_err(|error| Error::LimusicUnavailable {
            message: error.to_string(),
        })?;
    let deadline = Instant::now() + PAIR_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Error::LimusicPairing {
                code: "pair_code_expired".to_owned(),
                message: "Limusic's pairing code wasn't accepted in time.".to_owned(),
            });
        }
        let message = tokio::time::timeout(remaining, socket.next())
            .await
            .map_err(|_| Error::LimusicPairing {
                code: "pair_code_expired".to_owned(),
                message: "Limusic's pairing code wasn't accepted in time.".to_owned(),
            })?;
        let Some(Ok(message)) = message else {
            return Err(Error::LimusicUnavailable {
                message: "the sync server closed the connection".to_owned(),
            });
        };
        let Message::Text(text) = message else {
            continue;
        };
        let value: Value = serde_json::from_str(text.as_str()).unwrap_or(Value::Null);
        match value.get("type").and_then(Value::as_str) {
            Some("paired") => {
                if let Some(secret) = value.get("secret").and_then(Value::as_str) {
                    return Ok(secret.to_owned());
                }
            }
            Some("error") => {
                return Err(Error::LimusicPairing {
                    code: value
                        .get("code")
                        .and_then(Value::as_str)
                        .unwrap_or("pair_error")
                        .to_owned(),
                    message: value
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("Limusic refused the pairing code.")
                        .to_owned(),
                });
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone)]
struct MappedEntry {
    entry_id: String,
    video_id: Option<String>,
    track: TrackDescriptor,
}

impl MappedEntry {
    fn from_resolved(resolved: &ResolvedEntry) -> Self {
        Self {
            entry_id: resolved.entry_id.clone(),
            video_id: video_id_valid(&resolved.wire.id).then(|| resolved.wire.id.clone()),
            track: resolved.track.clone(),
        }
    }

    fn key(&self) -> String {
        match self.video_id.as_deref().filter(|id| video_id_valid(id)) {
            Some(id) => format!("id:{id}"),
            None => format!(
                "text:{}|{}",
                self.track.title.trim().to_lowercase(),
                self.track.artists.join(",").to_lowercase()
            ),
        }
    }

    fn to_wire(&self) -> Option<WireTrack> {
        let id = self.video_id.as_deref().filter(|id| video_id_valid(id))?;
        Some(wire_from_descriptor(&self.track, id))
    }

    fn to_queue_entry(&self) -> QueueEntry {
        QueueEntry {
            entry_id: self.entry_id.clone(),
            track: self.track.clone(),
            added_by: None,
        }
    }
}

fn wire_key(track: &WireTrack) -> String {
    if video_id_valid(&track.id) {
        format!("id:{}", track.id)
    } else {
        format!(
            "text:{}|{}",
            track.title.trim().to_lowercase(),
            track.artist.trim().to_lowercase()
        )
    }
}

#[derive(Debug, Clone)]
struct ResolvedEntry {
    entry_id: String,
    wire: WireTrack,
    track: TrackDescriptor,
}

#[derive(Debug, Clone, Copy, Default)]
struct PlaybackWanted {
    position_ms: u64,
    is_playing: bool,
}

impl PlaybackWanted {
    fn start() -> Self {
        Self {
            position_ms: 0,
            is_playing: true,
        }
    }
}

#[derive(Debug, Clone)]
struct Baseline {
    entries: Vec<MappedEntry>,
    current_id: Option<String>,
    playing: bool,
    position_ms: u64,
    captured_at: Instant,
    repeat: String,
}

impl Baseline {
    fn new(
        entries: Vec<MappedEntry>,
        playing: bool,
        position_ms: u64,
        at: Instant,
        repeat: String,
    ) -> Self {
        let empty = entries.is_empty();
        Self {
            current_id: entries.first().map(|entry| entry.entry_id.clone()),
            entries,
            playing: !empty && playing,
            position_ms: if empty { 0 } else { position_ms },
            captured_at: at,
            repeat,
        }
    }
}

struct Inner {
    room: RoomState,
    anchor: Instant,
    status: Option<LinkStatus>,
    entries: Vec<MappedEntry>,
    baseline: Option<Baseline>,
    session_settings: Option<Value>,
    reported_autoplay: Option<bool>,
    reported_repeat: String,
    connected: bool,
    joined_once: bool,
    join_error: Option<(String, String)>,
    hold_empty_for: Option<String>,
    suppress_until: Instant,
}

impl Inner {
    fn new() -> Self {
        Self {
            room: RoomState::default(),
            anchor: Instant::now(),
            status: None,
            entries: Vec::new(),
            baseline: None,
            session_settings: None,
            reported_autoplay: None,
            reported_repeat: "off".to_owned(),
            connected: false,
            joined_once: false,
            join_error: None,
            hold_empty_for: None,
            suppress_until: Instant::now(),
        }
    }

    fn rebase(&mut self, now: Instant) {
        let (current, upcoming, playing, position) = view(self, now);
        let entries = reconcile(&self.entries, current.as_ref(), &upcoming);
        let repeat = self
            .status
            .as_ref()
            .map(|status| status.repeat.clone())
            .unwrap_or_else(|| "off".to_owned());
        self.baseline = Some(Baseline::new(
            entries.clone(),
            playing,
            position,
            now,
            repeat,
        ));
        self.entries = entries;
    }
}

fn current_upcoming(inner: &Inner) -> (Option<WireTrack>, Vec<WireTrack>) {
    if let Some(status) = &inner.status {
        if !status.items.is_empty() {
            let index = status.current.min(status.items.len() - 1);
            let current = status.items[index].track.clone();
            let upcoming = status.items[index + 1..]
                .iter()
                .map(|item| item.track.clone())
                .collect();
            return (Some(current), upcoming);
        }
    }
    (inner.room.current_track.clone(), inner.room.queue.clone())
}

fn current_track_of(inner: &Inner) -> Option<WireTrack> {
    if let Some(status) = &inner.status {
        if !status.items.is_empty() {
            let index = status.current.min(status.items.len() - 1);
            return Some(status.items[index].track.clone());
        }
    }
    inner.room.current_track.clone()
}

fn view(inner: &Inner, now: Instant) -> (Option<WireTrack>, Vec<WireTrack>, bool, u64) {
    if let Some(held) = &inner.hold_empty_for {
        let current = current_track_of(inner);
        if current.as_ref().map(|track| track.id.as_str()) == Some(held.as_str()) {
            return (None, Vec::new(), false, 0);
        }
    }
    let (current, upcoming) = current_upcoming(inner);
    let playing = inner.room.is_playing && current.is_some();
    let base = inner.room.position_ms.max(0) as u64;
    let position = if inner.room.is_playing {
        base.saturating_add(now.saturating_duration_since(inner.anchor).as_millis() as u64)
    } else {
        base
    };
    (current, upcoming, playing, position)
}

fn merge_descriptor(original: &TrackDescriptor, item: &TrackDescriptor) -> TrackDescriptor {
    TrackDescriptor {
        title: if item.title.is_empty() {
            original.title.clone()
        } else {
            item.title.clone()
        },
        artists: if item.artists.is_empty() {
            original.artists.clone()
        } else {
            item.artists.clone()
        },
        isrc: item.isrc.clone().or_else(|| original.isrc.clone()),
        album: item.album.clone().or_else(|| original.album.clone()),
        duration_ms: item.duration_ms.or(original.duration_ms),
        cover_url: item
            .cover_url
            .clone()
            .or_else(|| original.cover_url.clone()),
        provider: item.provider.clone().or_else(|| original.provider.clone()),
        provider_track_id: item
            .provider_track_id
            .clone()
            .or_else(|| original.provider_track_id.clone()),
    }
}

fn reconcile(
    old: &[MappedEntry],
    current: Option<&WireTrack>,
    upcoming: &[WireTrack],
) -> Vec<MappedEntry> {
    let items: Vec<&WireTrack> = current.into_iter().chain(upcoming.iter()).collect();
    let mut used = vec![false; old.len()];
    let mut result = Vec::with_capacity(items.len());
    for (index, item) in items.into_iter().enumerate() {
        let key = wire_key(item);
        let mut chosen = None;
        if index < old.len() && !used[index] && old[index].key() == key {
            chosen = Some(index);
        }
        if chosen.is_none() {
            for (candidate, entry) in old.iter().enumerate() {
                if !used[candidate] && entry.key() == key {
                    chosen = Some(candidate);
                    break;
                }
            }
        }
        let descriptor = descriptor_from_wire(item);
        let entry = if let Some(candidate) = chosen {
            used[candidate] = true;
            let previous = &old[candidate];
            MappedEntry {
                entry_id: previous.entry_id.clone(),
                video_id: video_id_valid(&item.id)
                    .then(|| item.id.clone())
                    .or_else(|| previous.video_id.clone()),
                track: merge_descriptor(&previous.track, &descriptor),
            }
        } else {
            MappedEntry {
                entry_id: Uuid::new_v4().to_string(),
                video_id: video_id_valid(&item.id).then(|| item.id.clone()),
                track: descriptor,
            }
        };
        result.push(entry);
    }
    result
}

fn apply_playback(room: &mut RoomState, playback: &protocol::Playback) {
    match playback.kind {
        PlaybackKind::Play => {
            room.is_playing = true;
            room.position_ms = playback.position_ms;
        }
        PlaybackKind::Pause => {
            room.is_playing = false;
            room.position_ms = playback.position_ms;
        }
        PlaybackKind::Seek => {
            room.position_ms = playback.position_ms;
        }
        PlaybackKind::ChangeTrack => {
            room.current_track = playback.track.clone();
            room.position_ms = playback.position_ms;
            room.is_playing = playback.playing;
            if let Some(queue) = &playback.queue {
                room.queue = queue.clone();
            }
        }
        PlaybackKind::SyncQueue => {
            if let Some(queue) = &playback.queue {
                room.queue = queue.clone();
            }
        }
        PlaybackKind::SetVolume => room.volume = playback.volume,
    }
}

fn queue_edit_operations(
    before: &[MappedEntry],
    after: &[MappedEntry],
) -> Option<Vec<SessionOperation>> {
    let before_ids: Vec<&str> = before.iter().map(|entry| entry.entry_id.as_str()).collect();
    let after_ids: Vec<&str> = after.iter().map(|entry| entry.entry_id.as_str()).collect();
    if before_ids == after_ids {
        return Some(Vec::new());
    }
    let added: Vec<&MappedEntry> = after
        .iter()
        .filter(|entry| !before_ids.contains(&entry.entry_id.as_str()))
        .collect();
    let removed: Vec<&str> = before_ids
        .iter()
        .copied()
        .filter(|id| !after_ids.contains(id))
        .collect();
    if removed.is_empty() && !added.is_empty() && added.len() <= 20 {
        let kept: Vec<&str> = after_ids
            .iter()
            .copied()
            .filter(|id| before_ids.contains(id))
            .collect();
        if kept == before_ids {
            return Some(
                added
                    .into_iter()
                    .map(|entry| SessionOperation::QueueInsert {
                        entry: entry.to_queue_entry(),
                        index: after_ids
                            .iter()
                            .position(|id| *id == entry.entry_id)
                            .unwrap_or(0),
                    })
                    .collect(),
            );
        }
    }
    if added.is_empty() && !removed.is_empty() && removed.len() <= 20 {
        let kept: Vec<&str> = before_ids
            .iter()
            .copied()
            .filter(|id| after_ids.contains(id))
            .collect();
        if kept == after_ids {
            return Some(
                removed
                    .into_iter()
                    .map(|entry_id| SessionOperation::QueueRemove {
                        entry_id: entry_id.to_owned(),
                    })
                    .collect(),
            );
        }
    }
    if added.is_empty() && removed.is_empty() && before_ids.len() == after_ids.len() {
        let first = before_ids
            .iter()
            .zip(after_ids.iter())
            .position(|(left, right)| left != right)?;
        for moved in [before_ids[first], after_ids[first]] {
            let left: Vec<&str> = before_ids
                .iter()
                .copied()
                .filter(|id| *id != moved)
                .collect();
            let right: Vec<&str> = after_ids
                .iter()
                .copied()
                .filter(|id| *id != moved)
                .collect();
            if left == right {
                let to_index = after_ids.iter().position(|id| *id == moved)?;
                return Some(vec![SessionOperation::QueueMove {
                    entry_id: moved.to_owned(),
                    to_index,
                }]);
            }
        }
    }
    None
}

pub struct LimusicBridge {
    http: reqwest::Client,
    inner: Arc<Mutex<Inner>>,
    cache: Arc<SyncMutex<HashMap<String, String>>>,
    event_tx: broadcast::Sender<BridgeEvent>,
    closed: Arc<AtomicBool>,
    disposed: Arc<AtomicBool>,
    outbound: mpsc::UnboundedSender<String>,
    tasks: Arc<SyncMutex<Vec<JoinHandle<()>>>>,
    ops: Mutex<()>,
}

impl Drop for LimusicBridge {
    fn drop(&mut self) {
        let handles: Vec<JoinHandle<()>> = {
            let mut tasks = self
                .tasks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *tasks)
        };
        for handle in handles {
            handle.abort();
        }
        self.closed.store(true, Ordering::Relaxed);
    }
}

impl LimusicBridge {
    /// Connect to a paired Limusic desktop through the sync server.
    pub async fn initialise(
        server: impl Into<String>,
        secret: impl Into<String>,
        device_id: impl Into<String>,
    ) -> Result<Self> {
        let server = server.into();
        let secret = secret.into();
        let device_id = device_id.into();
        let (event_tx, _) = broadcast::channel(64);
        let closed = Arc::new(AtomicBool::new(false));
        let disposed = Arc::new(AtomicBool::new(false));
        let inner = Arc::new(Mutex::new(Inner::new()));
        let (outbound, outbound_rx) = mpsc::unbounded_channel::<String>();
        let tasks = Arc::new(SyncMutex::new(Vec::new()));
        let bridge = Self {
            http: ytm::http_client(),
            inner: inner.clone(),
            cache: Arc::new(SyncMutex::new(HashMap::new())),
            event_tx: event_tx.clone(),
            closed: closed.clone(),
            disposed: disposed.clone(),
            outbound: outbound.clone(),
            tasks: tasks.clone(),
            ops: Mutex::new(()),
        };
        let handle = tokio::spawn(connection_loop(
            server,
            secret,
            device_id.clone(),
            "Attune".to_owned(),
            outbound.clone(),
            outbound_rx,
            inner.clone(),
            event_tx,
            closed.clone(),
            disposed.clone(),
        ));
        tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(handle);

        let deadline = Instant::now() + JOIN_TIMEOUT;
        loop {
            {
                let inner = inner.lock().await;
                if inner.joined_once && inner.connected {
                    break;
                }
                if let Some((code, message)) = &inner.join_error {
                    return Err(Error::LimusicPairing {
                        code: code.clone(),
                        message: message.clone(),
                    });
                }
            }
            if Instant::now() >= deadline {
                return Err(Error::LimusicUnavailable {
                    message:
                        "could not join the Limusic link. Check that Limusic is linked and online."
                            .to_owned(),
                });
            }
            sleep(Duration::from_millis(80)).await;
        }
        Ok(bridge)
    }

    pub fn provider_id(&self) -> ProviderId {
        ProviderId::Limusic
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<BridgeEvent> {
        self.event_tx.subscribe()
    }

    pub async fn dispose(&mut self) -> Result<()> {
        if self.disposed.swap(true, Ordering::Relaxed) {
            return Ok(());
        }
        let handles: Vec<JoinHandle<()>> = {
            let mut tasks = self
                .tasks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *tasks)
        };
        for handle in handles {
            handle.abort();
        }
        send_json(&self.outbound, json!({ "type": "leave_room" }));
        self.closed.store(true, Ordering::Relaxed);
        Ok(())
    }

    async fn send_remote(&self, action: &RemoteAction) -> Result<()> {
        if self.is_closed() {
            return Err(Error::ProviderClosed {
                name: "Limusic".to_owned(),
            });
        }
        let connected = self.inner.lock().await.connected;
        if !connected {
            return Err(Error::LimusicUnavailable {
                message: "the Limusic link is reconnecting".to_owned(),
            });
        }
        let action = serde_json::to_value(action)?;
        send_json(
            &self.outbound,
            json!({ "type": "remote", "action": action }),
        );
        Ok(())
    }

    async fn wait_for_state<F>(&self, timeout_ms: u64, mut predicate: F) -> bool
    where
        F: FnMut(&Inner, Instant) -> bool,
    {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            {
                let inner = self.inner.lock().await;
                if predicate(&inner, Instant::now()) {
                    return true;
                }
            }
            if Instant::now() >= deadline {
                return false;
            }
            sleep(Duration::from_millis(60)).await;
        }
    }

    // ---------------------------------------------------------------------
    // Resolving tracks on YouTube Music
    // ---------------------------------------------------------------------

    fn cache_key(track: &TrackDescriptor) -> String {
        format!(
            "{}\u{1f}{}\u{1f}{}",
            track.title.trim().to_lowercase(),
            track.artists.join(",").to_lowercase(),
            track.isrc.as_deref().unwrap_or_default()
        )
    }

    async fn resolve_track_wire(&self, track: &TrackDescriptor) -> Result<Option<WireTrack>> {
        if let Some(id) = is_youtube_id(track) {
            return Ok(Some(wire_from_descriptor(track, id)));
        }
        let key = Self::cache_key(track);
        if let Some(id) = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
            .cloned()
        {
            let mut found = track.clone();
            found.provider = Some(SERVICE.to_owned());
            found.provider_track_id = Some(id.clone());
            return Ok(Some(wire_from_descriptor(&found, &id)));
        }
        let mut best: Option<(TrackDescriptor, f64)> = None;
        for term in crate::matcher::search_terms(track) {
            if term.trim().is_empty() {
                continue;
            }
            let candidates = ytm::search_songs(&self.http, &term).await?;
            if let Some((candidate, score)) = crate::matcher::pick_best(track, &candidates) {
                if let Some(id) = candidate
                    .provider_track_id
                    .clone()
                    .filter(|id| video_id_valid(id))
                    && best
                        .as_ref()
                        .is_none_or(|(_, best_score)| score > *best_score)
                {
                    best = Some((candidate.clone(), score));
                    let _ = id;
                }
                if crate::matcher::is_confident(score) {
                    break;
                }
            }
        }
        let Some((candidate, score)) = best else {
            return Ok(None);
        };
        if !crate::matcher::acceptable(score) {
            return Ok(None);
        }
        let Some(id) = candidate.provider_track_id.clone() else {
            return Ok(None);
        };
        self.cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, id.clone());
        Ok(Some(wire_from_descriptor(&candidate, &id)))
    }

    async fn resolve_entry(&self, entry: &QueueEntry) -> Result<Option<ResolvedEntry>> {
        let Some(wire) = self.resolve_track_wire(&entry.track).await? else {
            return Ok(None);
        };
        let mut track = entry.track.clone();
        if video_id_valid(&wire.id) {
            track.provider = Some(SERVICE.to_owned());
            track.provider_track_id = Some(wire.id.clone());
        }
        Ok(Some(ResolvedEntry {
            entry_id: entry.entry_id.clone(),
            wire,
            track,
        }))
    }

    async fn resolve_entries(
        &self,
        entries: &[QueueEntry],
    ) -> Result<(Vec<Option<ResolvedEntry>>, Vec<String>)> {
        let mut ordered: Vec<Option<ResolvedEntry>> = entries.iter().map(|_| None).collect();
        let mut missing: Vec<usize> = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            match self.resolve_entry(entry).await? {
                Some(resolved) => ordered[index] = Some(resolved),
                None => missing.push(index),
            }
        }
        let unavailable = missing
            .into_iter()
            .map(|index| entries[index].entry_id.clone())
            .collect();
        Ok((ordered, unavailable))
    }

    async fn resolve_for_load(
        &self,
        entries: &[QueueEntry],
    ) -> Result<(Vec<ResolvedEntry>, ApplyOutcome)> {
        if entries.is_empty() {
            return Ok((Vec::new(), ApplyOutcome::default()));
        }
        let (ordered, unavailable) = self.resolve_entries(entries).await?;
        let mut resolved = Vec::new();
        for (index, item) in ordered.into_iter().enumerate() {
            if let Some(item) = item {
                resolved.push(item);
            } else if index == 0 {
                let mut entry_ids = vec![entries[0].entry_id.clone()];
                entry_ids.extend(
                    unavailable
                        .iter()
                        .filter(|id| **id != entries[0].entry_id)
                        .cloned(),
                );
                return Err(Error::TrackUnavailable {
                    entry_ids,
                    message: format!(
                        "No matching YouTube Music song found for \"{}\"",
                        entries[0].track.title
                    ),
                });
            }
        }
        let outcome = ApplyOutcome {
            unavailable_entry_ids: unavailable
                .into_iter()
                .filter(|id| *id != entries[0].entry_id)
                .collect(),
        };
        Ok((resolved, outcome))
    }

    async fn resolve_mapped(&self, entry: &MappedEntry) -> Result<Option<ResolvedEntry>> {
        if let Some(id) = entry.video_id.as_deref().filter(|id| video_id_valid(id)) {
            let wire = wire_from_descriptor(&entry.track, id);
            let mut track = entry.track.clone();
            track.provider = Some(SERVICE.to_owned());
            track.provider_track_id = Some(id.to_owned());
            return Ok(Some(ResolvedEntry {
                entry_id: entry.entry_id.clone(),
                wire,
                track,
            }));
        }
        let Some(wire) = self.resolve_track_wire(&entry.track).await? else {
            return Ok(None);
        };
        let mut track = entry.track.clone();
        track.provider = Some(SERVICE.to_owned());
        track.provider_track_id = Some(wire.id.clone());
        Ok(Some(ResolvedEntry {
            entry_id: entry.entry_id.clone(),
            wire,
            track,
        }))
    }

    async fn resolve_mapped_list(&self, entries: &[MappedEntry]) -> Result<Vec<ResolvedEntry>> {
        let mut resolved = Vec::new();
        for entry in entries {
            if let Some(item) = self.resolve_mapped(entry).await? {
                resolved.push(item);
            }
        }
        Ok(resolved)
    }

    // ---------------------------------------------------------------------
    // Applying changes
    // ---------------------------------------------------------------------

    async fn align_remote(&self, wanted: PlaybackWanted) -> Result<()> {
        let (playing, position) = {
            let inner = self.inner.lock().await;
            let (_, _, playing, position) = view(&inner, Instant::now());
            (playing, position)
        };
        if wanted.position_ms >= SEEK_MIN_MS
            && position.abs_diff(wanted.position_ms) > POSITION_TOLERANCE_MS
        {
            self.send_remote(&RemoteAction::Seek {
                position_ms: wanted.position_ms as i64,
            })
            .await?;
            let target = wanted.position_ms;
            let sent_at = Instant::now();
            let _ = self
                .wait_for_state(2_500, |inner, now| {
                    let (_, _, _, live) = view(inner, now);
                    if wanted.is_playing {
                        let expected = target.saturating_add(
                            now.saturating_duration_since(sent_at).as_millis() as u64,
                        );
                        live.abs_diff(expected) <= 1_800
                    } else {
                        live.abs_diff(target) <= 1_200
                    }
                })
                .await;
        }
        if playing != wanted.is_playing {
            if wanted.is_playing {
                self.send_remote(&RemoteAction::Play).await?;
            } else {
                self.send_remote(&RemoteAction::Pause).await?;
            }
            let _ = self
                .wait_for_state(2_000, |inner, _| inner.room.is_playing == wanted.is_playing)
                .await;
        }
        Ok(())
    }

    async fn load_resolved(
        &self,
        desired: Vec<ResolvedEntry>,
        wanted: PlaybackWanted,
    ) -> Result<ApplyOutcome> {
        {
            let mut inner = self.inner.lock().await;
            inner.suppress_until = Instant::now() + Duration::from_secs(SUPPRESS_DURING_APPLY_SECS);
            inner.hold_empty_for = None;
        }
        if desired.is_empty() {
            let _ = self.send_remote(&RemoteAction::Pause).await;
            let _ = self.send_remote(&RemoteAction::ClearQueued).await;
            let mut inner = self.inner.lock().await;
            inner.entries.clear();
            let now = Instant::now();
            inner.baseline = Some(Baseline::new(
                Vec::new(),
                false,
                0,
                now,
                inner
                    .status
                    .as_ref()
                    .map(|s| s.repeat.clone())
                    .unwrap_or_default(),
            ));
            inner.suppress_until = now + Duration::from_millis(SUPPRESS_AFTER_APPLY_MS);
            return Ok(ApplyOutcome::default());
        }
        let wires: Vec<WireTrack> = desired.iter().map(|entry| entry.wire.clone()).collect();
        self.send_remote(&RemoteAction::PlayTracks {
            tracks: wires.clone(),
            start: Some(0),
            source_id: None,
            source_name: None,
            shuffle: false,
        })
        .await?;
        let _ = self
            .wait_for_state(QUEUE_SETTLE_MS, |inner, now| {
                queue_matches(inner, now, &wires)
            })
            .await;
        self.align_remote(wanted).await?;
        self.finish_apply(
            desired
                .into_iter()
                .map(|entry| MappedEntry::from_resolved(&entry))
                .collect(),
            wanted,
        )
        .await;
        Ok(ApplyOutcome::default())
    }

    async fn finish_apply(&self, entries: Vec<MappedEntry>, wanted: PlaybackWanted) {
        let mut inner = self.inner.lock().await;
        let now = Instant::now();
        let (_, _, playing, position) = view(&inner, now);
        let _ = wanted;
        inner.entries = entries;
        inner.baseline = Some(Baseline::new(
            inner.entries.clone(),
            playing,
            position,
            now,
            inner
                .status
                .as_ref()
                .map(|s| s.repeat.clone())
                .unwrap_or_default(),
        ));
        inner.suppress_until = now + Duration::from_millis(SUPPRESS_AFTER_APPLY_MS);
    }

    async fn current_entries(&self) -> Vec<MappedEntry> {
        self.inner.lock().await.entries.clone()
    }

    async fn apply_session_state(&self, state: &SessionMusicState) -> Result<ApplyOutcome> {
        let start = match &state.current_entry_id {
            Some(id) => state
                .queue
                .iter()
                .position(|entry| &entry.entry_id == id)
                .ok_or_else(|| Error::BridgeCallFailed {
                    method: "applySnapshot",
                    message: format!("Current queue entry was not found: {id}"),
                })?,
            None => 0,
        };
        let entries = &state.queue[start..];
        let (resolved, outcome) = self.resolve_for_load(entries).await?;
        let _guard = self.ops.lock().await;
        let wanted = PlaybackWanted {
            position_ms: state.playback.position_ms,
            is_playing: state.playback.is_playing,
        };
        self.load_resolved(resolved, wanted).await?;
        Ok(outcome)
    }

    pub async fn apply_snapshot(&self, snapshot: &SessionSnapshot) -> Result<ApplyOutcome> {
        if snapshot.protocol_version != crate::protocol::PROTOCOL_VERSION {
            return Err(Error::UnsupportedProtocolVersion {
                found: snapshot.protocol_version,
            });
        }
        self.apply_session_state(&snapshot.state).await
    }

    async fn select_entry(
        &self,
        target_entry_id: &str,
        position_ms: u64,
        is_playing: bool,
    ) -> Result<ApplyOutcome> {
        let _guard = self.ops.lock().await;
        let entries = self.current_entries().await;
        let Some(index) = entries
            .iter()
            .position(|entry| entry.entry_id == target_entry_id)
        else {
            return Err(Error::BridgeCallFailed {
                method: "applyOperation",
                message: format!("Playback target is not in the queue: {target_entry_id}"),
            });
        };
        let wanted = PlaybackWanted {
            position_ms,
            is_playing,
        };
        if index == 0 {
            self.align_remote(wanted).await?;
            let mut inner = self.inner.lock().await;
            let now = Instant::now();
            let (_, _, playing, position) = view(&inner, now);
            inner.baseline = Some(Baseline::new(
                inner.entries.clone(),
                playing,
                position,
                now,
                inner
                    .status
                    .as_ref()
                    .map(|s| s.repeat.clone())
                    .unwrap_or_default(),
            ));
            return Ok(ApplyOutcome::default());
        }
        let rest = entries[index..].to_vec();
        let resolved = self.resolve_mapped_list(&rest).await?;
        self.load_resolved(resolved, wanted).await?;
        Ok(ApplyOutcome::default())
    }

    pub async fn apply_operation(&self, operation: &SessionOperation) -> Result<ApplyOutcome> {
        match operation {
            SessionOperation::QueueReplace {
                entries,
                current_entry_id,
                playback,
            } => {
                let start = match current_entry_id {
                    Some(id) => entries
                        .iter()
                        .position(|entry| &entry.entry_id == id)
                        .ok_or_else(|| Error::BridgeCallFailed {
                            method: "applyOperation",
                            message: format!("Current queue entry was not found: {id}"),
                        })?,
                    None => 0,
                };
                let slice = &entries[start..];
                let (resolved, outcome) = self.resolve_for_load(slice).await?;
                let _guard = self.ops.lock().await;
                let wanted = match playback {
                    Some(playback) => PlaybackWanted {
                        position_ms: playback.position_ms,
                        is_playing: playback.is_playing,
                    },
                    None => {
                        let inner = self.inner.lock().await;
                        let (_, _, playing, position) = view(&inner, Instant::now());
                        PlaybackWanted {
                            position_ms: position,
                            is_playing: playing,
                        }
                    }
                };
                self.load_resolved(resolved, wanted).await?;
                Ok(outcome)
            }
            SessionOperation::QueueInsert { entry, index } => {
                let resolved = self.resolve_entry(entry).await?;
                let Some(resolved) = resolved else {
                    return Ok(ApplyOutcome {
                        unavailable_entry_ids: vec![entry.entry_id.clone()],
                    });
                };
                let _guard = self.ops.lock().await;
                let mut entries = self.current_entries().await;
                let index = (*index).min(entries.len());
                if entries.is_empty() || index == 0 {
                    let mut desired = vec![resolved];
                    let existing = self.resolve_mapped_list(&entries).await?;
                    desired.extend(existing);
                    self.load_resolved(desired, PlaybackWanted::start()).await?;
                    return Ok(ApplyOutcome::default());
                }
                // Try a cheap in-place insert: PlayNext for the row after current,
                // AddToQueue + Move otherwise.
                let (status, playing, position) = {
                    let inner = self.inner.lock().await;
                    let (_, _, playing, position) = view(&inner, Instant::now());
                    (inner.status.clone(), playing, position)
                };
                let cheap = index == 1
                    || status.as_ref().is_some_and(|status| {
                        let visible_upcoming =
                            status.items.len().saturating_sub(status.current + 1);
                        visible_upcoming < 100 && index > 1
                    });
                if cheap {
                    {
                        let mut inner = self.inner.lock().await;
                        inner.suppress_until =
                            Instant::now() + Duration::from_secs(SUPPRESS_DURING_APPLY_SECS);
                    }
                    if index == 1 {
                        self.send_remote(&RemoteAction::PlayNext {
                            tracks: vec![resolved.wire.clone()],
                        })
                        .await?;
                    } else if let Some(status) = &status {
                        let end_index = status.offset + status.items.len();
                        let target_index = status.offset + status.current + index;
                        self.send_remote(&RemoteAction::AddToQueue {
                            tracks: vec![resolved.wire.clone()],
                        })
                        .await?;
                        let wire_id = resolved.wire.id.clone();
                        let _ = self
                            .wait_for_state(QUEUE_SETTLE_MS, |inner, now| {
                                let (_, upcoming, _, _) = view(inner, now);
                                upcoming.iter().any(|track| track.id == wire_id)
                            })
                            .await;
                        if target_index < end_index {
                            self.send_remote(&RemoteAction::Move {
                                from: end_index,
                                to: target_index,
                            })
                            .await?;
                        }
                    }
                    entries.insert(index, MappedEntry::from_resolved(&resolved));
                    let wires: Vec<WireTrack> =
                        entries.iter().filter_map(MappedEntry::to_wire).collect();
                    let _ = self
                        .wait_for_state(QUEUE_SETTLE_MS, |inner, now| {
                            queue_matches(inner, now, &wires)
                        })
                        .await;
                    self.finish_apply(
                        entries,
                        PlaybackWanted {
                            position_ms: position,
                            is_playing: playing,
                        },
                    )
                    .await;
                    return Ok(ApplyOutcome::default());
                }
                // Long queue: reload the whole list around the insert.
                entries.insert(index, MappedEntry::from_resolved(&resolved));
                let desired = self.resolve_mapped_list(&entries).await?;
                self.load_resolved(
                    desired,
                    PlaybackWanted {
                        position_ms: position,
                        is_playing: playing,
                    },
                )
                .await?;
                Ok(ApplyOutcome::default())
            }
            SessionOperation::QueueRemove { entry_id } => {
                let _guard = self.ops.lock().await;
                let mut entries = self.current_entries().await;
                let Some(index) = entries.iter().position(|entry| &entry.entry_id == entry_id)
                else {
                    return Err(Error::BridgeCallFailed {
                        method: "applyOperation",
                        message: format!("Queue entry not found: {entry_id}"),
                    });
                };
                let (status, playing, position) = {
                    let inner = self.inner.lock().await;
                    let (_, _, playing, position) = view(&inner, Instant::now());
                    (inner.status.clone(), playing, position)
                };
                if index == 0 {
                    let removed = entries.remove(0);
                    if entries.is_empty() {
                        {
                            let mut inner = self.inner.lock().await;
                            inner.suppress_until =
                                Instant::now() + Duration::from_secs(SUPPRESS_DURING_APPLY_SECS);
                            inner.hold_empty_for =
                                Some(removed.video_id.clone().unwrap_or_default());
                        }
                        let _ = self.send_remote(&RemoteAction::Pause).await;
                        let _ = self.send_remote(&RemoteAction::ClearQueued).await;
                        let mut inner = self.inner.lock().await;
                        inner.entries.clear();
                        let now = Instant::now();
                        inner.baseline = Some(Baseline::new(
                            Vec::new(),
                            false,
                            0,
                            now,
                            inner
                                .status
                                .as_ref()
                                .map(|s| s.repeat.clone())
                                .unwrap_or_default(),
                        ));
                        inner.suppress_until = now + Duration::from_millis(SUPPRESS_AFTER_APPLY_MS);
                        return Ok(ApplyOutcome::default());
                    }
                    let desired = self.resolve_mapped_list(&entries).await?;
                    self.load_resolved(
                        desired,
                        PlaybackWanted {
                            position_ms: 0,
                            is_playing: playing,
                        },
                    )
                    .await?;
                    return Ok(ApplyOutcome::default());
                }
                let status = status.ok_or_else(|| Error::BridgeCallFailed {
                    method: "applyOperation",
                    message: "Limusic hasn't sent its queue yet".to_owned(),
                })?;
                let removed = entries[index].clone();
                let whole_index = status.offset + status.current + index;
                self.send_remote(&RemoteAction::Remove {
                    index: whole_index,
                    id: removed.video_id.clone().unwrap_or_default(),
                })
                .await?;
                entries.remove(index);
                let wires: Vec<WireTrack> =
                    entries.iter().filter_map(MappedEntry::to_wire).collect();
                let _ = self
                    .wait_for_state(QUEUE_SETTLE_MS, |inner, now| {
                        queue_matches(inner, now, &wires)
                    })
                    .await;
                self.finish_apply(
                    entries,
                    PlaybackWanted {
                        position_ms: position,
                        is_playing: playing,
                    },
                )
                .await;
                Ok(ApplyOutcome::default())
            }
            SessionOperation::QueueMove { entry_id, to_index } => {
                let _guard = self.ops.lock().await;
                let mut entries = self.current_entries().await;
                let Some(from) = entries.iter().position(|entry| &entry.entry_id == entry_id)
                else {
                    return Err(Error::BridgeCallFailed {
                        method: "applyOperation",
                        message: format!("Queue entry not found: {entry_id}"),
                    });
                };
                let to = *to_index;
                if to >= entries.len() {
                    return Err(Error::BridgeCallFailed {
                        method: "applyOperation",
                        message: "Queue index is out of range".to_owned(),
                    });
                }
                if from == to {
                    return Ok(ApplyOutcome::default());
                }
                let mut desired_entries = entries.clone();
                let moved = desired_entries.remove(from);
                desired_entries.insert(to, moved);
                if from == 0 || to == 0 {
                    let resolved = self.resolve_mapped_list(&desired_entries).await?;
                    self.load_resolved(resolved, PlaybackWanted::start())
                        .await?;
                    return Ok(ApplyOutcome::default());
                }
                let (status, playing, position) = {
                    let inner = self.inner.lock().await;
                    let (_, _, playing, position) = view(&inner, Instant::now());
                    (inner.status.clone(), playing, position)
                };
                let status = status.ok_or_else(|| Error::BridgeCallFailed {
                    method: "applyOperation",
                    message: "Limusic hasn't sent its queue yet".to_owned(),
                })?;
                {
                    let mut inner = self.inner.lock().await;
                    inner.suppress_until =
                        Instant::now() + Duration::from_secs(SUPPRESS_DURING_APPLY_SECS);
                }
                self.send_remote(&RemoteAction::Move {
                    from: status.offset + status.current + from,
                    to: status.offset + status.current + to,
                })
                .await?;
                entries = desired_entries;
                let wires: Vec<WireTrack> =
                    entries.iter().filter_map(MappedEntry::to_wire).collect();
                let _ = self
                    .wait_for_state(QUEUE_SETTLE_MS, |inner, now| {
                        queue_matches(inner, now, &wires)
                    })
                    .await;
                self.finish_apply(
                    entries,
                    PlaybackWanted {
                        position_ms: position,
                        is_playing: playing,
                    },
                )
                .await;
                Ok(ApplyOutcome::default())
            }
            SessionOperation::PlaybackSelect {
                entry_id,
                position_ms,
                is_playing,
            } => self.select_entry(entry_id, *position_ms, *is_playing).await,
            SessionOperation::PlaybackAdvance {
                target_entry_id,
                position_ms,
                is_playing,
            } => {
                self.select_entry(target_entry_id, *position_ms, *is_playing)
                    .await
            }
            SessionOperation::PlaybackSeek {
                entry_id,
                position_ms,
            } => {
                let _guard = self.ops.lock().await;
                {
                    let inner = self.inner.lock().await;
                    if inner.entries.first().map(|entry| &entry.entry_id) != Some(entry_id) {
                        return Err(Error::BridgeCallFailed {
                            method: "applyOperation",
                            message: "Cannot seek a track that is not currently playing".to_owned(),
                        });
                    }
                }
                self.send_remote(&RemoteAction::Seek {
                    position_ms: *position_ms as i64,
                })
                .await?;
                let target = *position_ms;
                let _ = self
                    .wait_for_state(2_000, |inner, now| {
                        let (_, _, _, live) = view(inner, now);
                        live.abs_diff(target) <= 1_800 || !inner.room.is_playing
                    })
                    .await;
                {
                    let mut inner = self.inner.lock().await;
                    let now = Instant::now();
                    let (_, _, playing, position) = view(&inner, now);
                    inner.baseline = Some(Baseline::new(
                        inner.entries.clone(),
                        playing,
                        position,
                        now,
                        inner
                            .status
                            .as_ref()
                            .map(|s| s.repeat.clone())
                            .unwrap_or_default(),
                    ));
                }
                Ok(ApplyOutcome::default())
            }
            SessionOperation::PlaybackSetPlaying { is_playing } => {
                let _guard = self.ops.lock().await;
                if *is_playing {
                    self.send_remote(&RemoteAction::Play).await?;
                } else {
                    self.send_remote(&RemoteAction::Pause).await?;
                }
                let wanted = *is_playing;
                let _ = self
                    .wait_for_state(1_500, |inner, _| inner.room.is_playing == wanted)
                    .await;
                {
                    let mut inner = self.inner.lock().await;
                    let now = Instant::now();
                    let (_, _, playing, position) = view(&inner, now);
                    inner.baseline = Some(Baseline::new(
                        inner.entries.clone(),
                        playing,
                        position,
                        now,
                        inner
                            .status
                            .as_ref()
                            .map(|s| s.repeat.clone())
                            .unwrap_or_default(),
                    ));
                }
                Ok(ApplyOutcome::default())
            }
            SessionOperation::PlaybackSetRepeat { .. } => Ok(ApplyOutcome::default()),
        }
    }

    pub async fn prefetch(&self, entries: &[QueueEntry]) -> Result<ApplyOutcome> {
        let (_ordered, unavailable) = self.resolve_entries(entries).await?;
        Ok(ApplyOutcome {
            unavailable_entry_ids: unavailable,
        })
    }

    pub async fn prepare_for_session(&self) -> Result<Value> {
        let mut inner = self.inner.lock().await;
        let status = inner.status.clone();
        let autoplay = status.as_ref().and_then(|s| s.autoplay).unwrap_or(false);
        let repeat = status
            .as_ref()
            .map(|s| s.repeat.clone())
            .filter(|value| !value.is_empty())
            .or_else(|| {
                inner
                    .baseline
                    .as_ref()
                    .map(|baseline| baseline.repeat.clone())
            })
            .unwrap_or_else(|| "off".to_owned());
        let shuffle = status.as_ref().is_some_and(|s| s.shuffle);
        let previous = json!({
            "autoplay": autoplay,
            "repeatMode": repeat.clone(),
            "shuffleMode": shuffle,
        });
        inner.session_settings = Some(previous.clone());
        inner.reported_autoplay = Some(autoplay);
        inner.reported_repeat = if repeat == "off" || repeat == "none" {
            "off".to_owned()
        } else {
            repeat.clone()
        };
        let off = repeat == "off" || repeat == "none";
        if !off {
            send_json(
                &self.outbound,
                json!({ "type": "remote", "action": RemoteAction::SetRepeat { mode: "off".to_owned() } }),
            );
        }
        if shuffle {
            send_json(
                &self.outbound,
                json!({ "type": "remote", "action": RemoteAction::SetShuffle { on: false } }),
            );
        }
        inner.suppress_until = Instant::now() + Duration::from_millis(1_200);
        Ok(previous)
    }

    pub async fn restore_after_session(&self, previous: &Value) -> Result<()> {
        let mut inner = self.inner.lock().await;
        inner.session_settings = None;
        let repeat = previous
            .get("repeatMode")
            .and_then(Value::as_str)
            .unwrap_or("off");
        if repeat != "off" && repeat != "none" && !repeat.is_empty() {
            send_json(
                &self.outbound,
                json!({ "type": "remote", "action": RemoteAction::SetRepeat { mode: repeat.to_owned() } }),
            );
        }
        inner.suppress_until = Instant::now() + Duration::from_millis(900);
        Ok(())
    }

    pub async fn set_autoplay(&self, enabled: bool) -> Result<()> {
        self.send_remote(&RemoteAction::SetAutoplay { on: enabled })
            .await?;
        self.inner.lock().await.reported_autoplay = Some(enabled);
        Ok(())
    }

    pub async fn recommend(&self, _entry: &QueueEntry) -> Result<Vec<TrackDescriptor>> {
        Ok(Vec::new())
    }

    // ---------------------------------------------------------------------
    // App UI / Discord helpers
    // ---------------------------------------------------------------------

    pub async fn get_session_state(&self) -> Result<SessionMusicState> {
        if self.is_closed() {
            return Err(Error::ProviderClosed {
                name: "Limusic".to_owned(),
            });
        }
        let mut inner = self.inner.lock().await;
        let now = Instant::now();
        let (current, upcoming, playing, position) = view(&inner, now);
        let entries = reconcile(&inner.entries, current.as_ref(), &upcoming);
        let queue: Vec<QueueEntry> = entries.iter().map(MappedEntry::to_queue_entry).collect();
        let current_entry_id = queue.first().map(|entry| entry.entry_id.clone());
        let empty = queue.is_empty();
        inner.entries = entries;
        Ok(SessionMusicState {
            queue,
            current_entry_id,
            playback: SessionPlayback {
                is_playing: playing && !empty,
                position_ms: if empty { 0 } else { position },
                position_captured_at_ms: now_ms(),
            },
            repeat: RepeatMode::Off,
        })
    }

    pub async fn get_playstate(&self) -> Result<PlayState> {
        if self.is_closed() {
            return Err(Error::ProviderClosed {
                name: "Limusic".to_owned(),
            });
        }
        let inner = self.inner.lock().await;
        let now = Instant::now();
        let (current, _, playing, position) = view(&inner, now);
        Ok(playstate_from(current.as_ref(), playing, position))
    }

    pub async fn play_track(&self, track: Track) -> Result<()> {
        let descriptor = descriptor_from_legacy_track(&track);
        let Some(wire) = self.resolve_track_wire(&descriptor).await? else {
            return Err(Error::BridgeCallFailed {
                method: "playTrack",
                message: format!(
                    "No matching YouTube Music song found for \"{}\"",
                    track.title
                ),
            });
        };
        let mut enriched = descriptor;
        enriched.provider = Some(SERVICE.to_owned());
        enriched.provider_track_id = Some(wire.id.clone());
        let resolved = ResolvedEntry {
            entry_id: Uuid::new_v4().to_string(),
            wire,
            track: enriched,
        };
        let _guard = self.ops.lock().await;
        self.load_resolved(vec![resolved], PlaybackWanted::start())
            .await?;
        Ok(())
    }

    pub async fn pause(&self) -> Result<()> {
        self.apply_operation(&SessionOperation::PlaybackSetPlaying { is_playing: false })
            .await
            .map(drop)
    }

    pub async fn resume(&self) -> Result<()> {
        self.apply_operation(&SessionOperation::PlaybackSetPlaying { is_playing: true })
            .await
            .map(drop)
    }

    pub async fn seek(&self, position_ms: u64) -> Result<()> {
        let entry_id = {
            let inner = self.inner.lock().await;
            inner.entries.first().map(|entry| entry.entry_id.clone())
        };
        let Some(entry_id) = entry_id else {
            return Ok(());
        };
        self.apply_operation(&SessionOperation::PlaybackSeek {
            entry_id,
            position_ms,
        })
        .await
        .map(drop)
    }

    pub async fn next(&self) -> Result<()> {
        let target = {
            let inner = self.inner.lock().await;
            inner.entries.get(1).map(|entry| entry.entry_id.clone())
        };
        let Some(target_entry_id) = target else {
            return Ok(());
        };
        self.apply_operation(&SessionOperation::PlaybackAdvance {
            target_entry_id,
            position_ms: 0,
            is_playing: true,
        })
        .await
        .map(drop)
    }

    pub async fn previous(&self) -> Result<()> {
        self.seek(0).await
    }

    pub async fn add_to_queue(&self, tracks: Vec<Track>) -> Result<()> {
        let mut wires = Vec::new();
        for track in tracks {
            let descriptor = descriptor_from_legacy_track(&track);
            let Some(wire) = self.resolve_track_wire(&descriptor).await? else {
                return Err(Error::BridgeCallFailed {
                    method: "addToQueue",
                    message: format!(
                        "No matching YouTube Music song found for \"{}\"",
                        track.title
                    ),
                });
            };
            wires.push(wire);
        }
        let _guard = self.ops.lock().await;
        let mut entries = self.current_entries().await;
        if entries.is_empty() {
            return Err(Error::BridgeCallFailed {
                method: "addToQueue",
                message: "Nothing is playing in Limusic".to_owned(),
            });
        }
        {
            let mut inner = self.inner.lock().await;
            inner.suppress_until = Instant::now() + Duration::from_secs(SUPPRESS_DURING_APPLY_SECS);
        }
        self.send_remote(&RemoteAction::AddToQueue {
            tracks: wires.clone(),
        })
        .await?;
        let wire_ids: Vec<String> = wires.iter().map(|wire| wire.id.clone()).collect();
        let _ = self
            .wait_for_state(QUEUE_SETTLE_MS, |inner, now| {
                let (_, upcoming, _, _) = view(inner, now);
                let tail: Vec<&str> = upcoming
                    .iter()
                    .rev()
                    .take(wire_ids.len())
                    .rev()
                    .map(|t| t.id.as_str())
                    .collect();
                tail.len() == wire_ids.len()
                    && tail
                        .iter()
                        .zip(wire_ids.iter())
                        .all(|(left, right)| *left == right.as_str())
            })
            .await;
        for wire in wires {
            let descriptor = descriptor_from_wire(&wire);
            entries.push(MappedEntry {
                entry_id: Uuid::new_v4().to_string(),
                video_id: video_id_valid(&wire.id).then(|| wire.id.clone()),
                track: descriptor,
            });
        }
        let (playing, position) = {
            let inner = self.inner.lock().await;
            let (_, _, playing, position) = view(&inner, Instant::now());
            (playing, position)
        };
        self.finish_apply(
            entries,
            PlaybackWanted {
                position_ms: position,
                is_playing: playing,
            },
        )
        .await;
        Ok(())
    }

    pub async fn move_queue_item(&self, from_index: u16, to_index: u16) -> Result<()> {
        let entry_id = {
            let inner = self.inner.lock().await;
            inner
                .entries
                .get(from_index as usize)
                .map(|entry| entry.entry_id.clone())
        };
        let Some(entry_id) = entry_id else {
            return Err(Error::BridgeCallFailed {
                method: "moveQueueItem",
                message: "Queue index is out of range".to_owned(),
            });
        };
        self.apply_operation(&SessionOperation::QueueMove {
            entry_id,
            to_index: to_index as usize,
        })
        .await
        .map(drop)
    }

    pub async fn remove_from_queue(&self, index: u16) -> Result<()> {
        let entry_id = {
            let inner = self.inner.lock().await;
            inner
                .entries
                .get(index as usize)
                .map(|entry| entry.entry_id.clone())
        };
        let Some(entry_id) = entry_id else {
            return Err(Error::BridgeCallFailed {
                method: "removeFromQueue",
                message: "Queue index is out of range".to_owned(),
            });
        };
        self.apply_operation(&SessionOperation::QueueRemove { entry_id })
            .await
            .map(drop)
    }
}

impl crate::session::ProviderBridge for LimusicBridge {
    fn get_state(&self) -> impl Future<Output = Result<SessionMusicState>> + Send {
        self.get_session_state()
    }

    fn apply_snapshot(
        &self,
        snapshot: &SessionSnapshot,
    ) -> impl Future<Output = Result<ApplyOutcome>> + Send {
        LimusicBridge::apply_snapshot(self, snapshot)
    }

    fn apply_operation(
        &self,
        operation: &SessionOperation,
    ) -> impl Future<Output = Result<ApplyOutcome>> + Send {
        LimusicBridge::apply_operation(self, operation)
    }

    fn subscribe(&self) -> broadcast::Receiver<BridgeEvent> {
        LimusicBridge::subscribe(self)
    }

    async fn prefetch(&self, entries: Vec<QueueEntry>) -> Result<ApplyOutcome> {
        self.prefetch(&entries).await
    }

    fn prepare_for_session(&self) -> impl Future<Output = Result<Value>> + Send {
        self.prepare_for_session()
    }

    fn restore_after_session(&self, previous: &Value) -> impl Future<Output = Result<()>> + Send {
        self.restore_after_session(previous)
    }

    fn set_autoplay(&self, enabled: bool) -> impl Future<Output = Result<()>> + Send {
        self.set_autoplay(enabled)
    }

    fn recommend(
        &self,
        entry: QueueEntry,
    ) -> impl Future<Output = Result<Vec<TrackDescriptor>>> + Send {
        let _ = entry;
        async { Ok(Vec::new()) }
    }
}

fn queue_matches(inner: &Inner, now: Instant, wanted: &[WireTrack]) -> bool {
    let (current, upcoming, _, _) = view(inner, now);
    let wanted_current = &wanted[0];
    if current.as_ref().map(|track| track.id.as_str()) != Some(wanted_current.id.as_str()) {
        return false;
    }
    // The link's queue window holds the current song and up to 100 upcoming
    // ones. When the wanted list is shorter, extra upcoming rows mean the
    // old status is still around.
    let visible = wanted.len().saturating_sub(1).min(100);
    upcoming.len() == visible
        && upcoming
            .iter()
            .zip(wanted.iter().skip(1))
            .all(|(track, target)| track.id == target.id)
}

fn playstate_from(track: Option<&WireTrack>, playing: bool, position_ms: u64) -> PlayState {
    match track {
        Some(track) => {
            let id = video_id_valid(&track.id).then(|| track.id.clone());
            PlayState {
                track: Some(Track {
                    title: track.title.clone(),
                    artists: split_artists(&track.artist),
                    isrc: None,
                    provider: id.as_ref().map(|_| ProviderId::YoutubeMusic),
                    provider_track_id: id,
                    cover_url: track.thumbnail.clone(),
                }),
                position_ms: Some(position_ms),
                timestamp_ms: Some(now_ms()),
                playing,
            }
        }
        None => PlayState {
            track: None,
            position_ms: None,
            timestamp_ms: Some(now_ms()),
            playing: false,
        },
    }
}

fn descriptor_from_legacy_track(track: &Track) -> TrackDescriptor {
    TrackDescriptor {
        title: track.title.clone(),
        artists: track.artists.clone(),
        isrc: track.isrc.clone(),
        album: None,
        duration_ms: None,
        cover_url: track.cover_url.clone(),
        provider: track.provider.and_then(|provider| {
            (provider == ProviderId::YoutubeMusic).then(|| SERVICE.to_owned())
        }),
        provider_track_id: track.provider_track_id.clone(),
    }
}

fn legacy_track(descriptor: &TrackDescriptor) -> Track {
    Track {
        title: descriptor.title.clone(),
        artists: descriptor.artists.clone(),
        isrc: descriptor.isrc.clone(),
        provider: descriptor.provider.as_deref().and_then(|provider| {
            (provider.eq_ignore_ascii_case("youtubemusic")
                || provider.eq_ignore_ascii_case("youtube-music"))
            .then_some(ProviderId::YoutubeMusic)
        }),
        provider_track_id: descriptor.provider_track_id.clone(),
        cover_url: descriptor.cover_url.clone(),
    }
}

// -------------------------------------------------------------------------
// Incoming messages: report the user's changes to the session
// -------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
async fn connection_loop(
    server: String,
    secret: String,
    device_id: String,
    name: String,
    outbound_tx: mpsc::UnboundedSender<String>,
    mut outbound_rx: mpsc::UnboundedReceiver<String>,
    inner: Arc<Mutex<Inner>>,
    event_tx: broadcast::Sender<BridgeEvent>,
    closed: Arc<AtomicBool>,
    disposed: Arc<AtomicBool>,
) {
    let mut failed_since: Option<Instant> = None;
    loop {
        if disposed.load(Ordering::Relaxed) || closed.load(Ordering::Relaxed) {
            return;
        }
        let socket = match connect_ws(&server).await {
            Ok(socket) => socket,
            Err(error) => {
                debug!(%error, "Could not reach Limusic's sync server");
                if failed_since.is_none() {
                    failed_since = Some(Instant::now());
                }
                if failed_since.is_some_and(|at| at.elapsed() >= RECONNECT_LOST_AFTER) {
                    if !disposed.load(Ordering::Relaxed) && !closed.swap(true, Ordering::Relaxed) {
                        let _ = event_tx.send(BridgeEvent::Closed);
                    }
                    return;
                }
                sleep(Duration::from_millis(800)).await;
                continue;
            }
        };
        {
            let mut inner = inner.lock().await;
            inner.connected = false;
        }
        let (mut sink, mut stream) = socket.split();
        let join = json!({
            "type": "join_link",
            "secret": secret,
            "device_id": device_id,
            "name": name,
        })
        .to_string();
        if sink.send(Message::Text(join.into())).await.is_err() {
            sleep(Duration::from_millis(500)).await;
            continue;
        }
        let mut ping = tokio::time::interval(PING_INTERVAL);
        ping.tick().await;
        'connected: loop {
            tokio::select! {
                incoming = stream.next() => {
                    match incoming {
                        Some(Ok(Message::Text(text))) => {
                            let value: Value = serde_json::from_str(text.as_str()).unwrap_or(Value::Null);
                            if !value.is_null() {
                                handle_incoming(&value, &inner, &event_tx, &outbound_tx, &device_id, &closed).await;
                            }
                        }
                        Some(Ok(Message::Ping(data))) => {
                            let _ = sink.send(Message::Pong(data)).await;
                        }
                        Some(Ok(Message::Close(_))) | None => break 'connected,
                        Some(Ok(_)) => {}
                        Some(Err(error)) => {
                            debug!(%error, "Limusic link socket error");
                            break 'connected;
                        }
                    }
                }
                outbound = outbound_rx.recv() => {
                    match outbound {
                        Some(text) => {
                            if sink.send(Message::Text(text.into())).await.is_err() {
                                break 'connected;
                            }
                        }
                        None => return,
                    }
                }
                _ = ping.tick() => {
                    let _ = sink.send(Message::Text(json!({ "type": "ping" }).to_string().into())).await;
                }
            }
            if disposed.load(Ordering::Relaxed) || closed.load(Ordering::Relaxed) {
                return;
            }
        }
        {
            let mut inner = inner.lock().await;
            inner.connected = false;
        }
        if failed_since.is_none() {
            failed_since = Some(Instant::now());
        }
        if failed_since.is_some_and(|at| at.elapsed() >= RECONNECT_LOST_AFTER) {
            if !disposed.load(Ordering::Relaxed) && !closed.swap(true, Ordering::Relaxed) {
                let _ = event_tx.send(BridgeEvent::Closed);
            }
            return;
        }
        sleep(Duration::from_millis(700)).await;
        // Drop controls queued while disconnected: the state is re-synced anyway.
        while outbound_rx.try_recv().is_ok() {}
    }
}

async fn handle_incoming(
    value: &Value,
    inner: &Mutex<Inner>,
    event_tx: &broadcast::Sender<BridgeEvent>,
    outbound: &mpsc::UnboundedSender<String>,
    self_id: &str,
    closed: &AtomicBool,
) {
    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match kind {
        "link_joined" => {
            let state: RoomState =
                serde_json::from_value(value.get("state").cloned().unwrap_or(Value::Null))
                    .unwrap_or_default();
            let status: Option<LinkStatus> = value
                .get("status")
                .filter(|status| !status.is_null())
                .and_then(|status| serde_json::from_value(status.clone()).ok());
            let mut inner = inner.lock().await;
            inner.room = state;
            inner.anchor = Instant::now();
            inner.status = status;
            inner.connected = true;
            inner.joined_once = true;
            inner.join_error = None;
            inner.hold_empty_for = None;
            inner.rebase(Instant::now());
            inner.reported_autoplay = inner.status.as_ref().and_then(|status| status.autoplay);
        }
        "link_status" => {
            let Some(status) = value
                .get("status")
                .and_then(|status| serde_json::from_value::<LinkStatus>(status.clone()).ok())
            else {
                return;
            };
            let mut inner = inner.lock().await;
            let new_current = {
                if !status.items.is_empty() {
                    Some(
                        status.items[status.current.min(status.items.len() - 1)]
                            .track
                            .id
                            .clone(),
                    )
                } else {
                    None
                }
            };
            if let (Some(held), Some(current)) = (&inner.hold_empty_for, &new_current) {
                if held != current {
                    inner.hold_empty_for = None;
                }
            }
            inner.status = Some(status);
            let now = Instant::now();
            if now < inner.suppress_until {
                let repeat = inner
                    .status
                    .as_ref()
                    .map(|status| status.repeat.clone())
                    .unwrap_or_default();
                if repeat == "off" || repeat == "none" || repeat.is_empty() {
                    inner.reported_repeat = "off".to_owned();
                } else {
                    inner.reported_repeat = repeat;
                }
                inner.reported_autoplay = inner
                    .status
                    .as_ref()
                    .and_then(|status| status.autoplay)
                    .or(inner.reported_autoplay);
                inner.rebase(now);
                return;
            }
            process_link_status(&mut inner, event_tx, outbound, now);
        }
        "sync_playback" => {
            let Ok(playback) = serde_json::from_value::<protocol::Playback>(value.clone()) else {
                return;
            };
            let mut inner = inner.lock().await;
            apply_playback(&mut inner.room, &playback);
            inner.anchor = Instant::now();
            if playback.kind == PlaybackKind::ChangeTrack {
                if let Some(track) = &inner.room.current_track {
                    if let Some(held) = &inner.hold_empty_for {
                        if held != &track.id {
                            inner.hold_empty_for = None;
                        }
                    }
                }
            }
            process_sync_playback(&mut inner, &playback, event_tx, outbound);
        }
        "sync_state" => {
            if let Ok(state) = serde_json::from_value::<RoomState>(
                value.get("state").cloned().unwrap_or(Value::Null),
            ) {
                let mut inner = inner.lock().await;
                inner.room = state;
                inner.anchor = Instant::now();
                let now = Instant::now();
                if now >= inner.suppress_until {
                    process_link_status(&mut inner, event_tx, outbound, now);
                } else {
                    inner.rebase(now);
                }
            }
        }
        "host_changed" => {
            let host_id = value
                .get("host_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if host_id == self_id {
                if !closed.swap(true, Ordering::Relaxed) {
                    let _ = event_tx.send(BridgeEvent::Closed);
                }
            } else {
                inner.lock().await.room.host_id = host_id;
            }
        }
        "kicked" => {
            if !closed.swap(true, Ordering::Relaxed) {
                let _ = event_tx.send(BridgeEvent::Closed);
            }
        }
        "error" => {
            let code = value
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("error")
                .to_owned();
            let message = value
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Limusic reported an error")
                .to_owned();
            debug!(%code, %message, "Limusic link server error");
            let mut inner = inner.lock().await;
            if !inner.joined_once {
                inner.join_error = Some((code, message));
            }
        }
        _ => {}
    }
}

fn process_link_status(
    inner: &mut Inner,
    event_tx: &broadcast::Sender<BridgeEvent>,
    outbound: &mpsc::UnboundedSender<String>,
    now: Instant,
) {
    let mut events: Vec<BridgeEvent> = Vec::new();
    if inner.session_settings.is_some() {
        let autoplay = inner.status.as_ref().and_then(|status| status.autoplay);
        if let Some(autoplay) = autoplay {
            if inner.reported_autoplay != Some(autoplay) {
                inner.reported_autoplay = Some(autoplay);
                events.push(BridgeEvent::Autoplay(AutoplayChange { enabled: autoplay }));
            }
        }
        let repeat = inner
            .status
            .as_ref()
            .map(|status| status.repeat.clone())
            .unwrap_or_default();
        if repeat.is_empty() || repeat == "off" || repeat == "none" {
            inner.reported_repeat = "off".to_owned();
        } else if inner.reported_repeat != repeat {
            inner.reported_repeat = repeat.clone();
            events.push(BridgeEvent::Operation(
                SessionOperation::PlaybackSetRepeat {
                    mode: RepeatMode::One,
                },
            ));
            send_json(
                outbound,
                json!({ "type": "remote", "action": RemoteAction::SetRepeat { mode: "off".to_owned() } }),
            );
        }
        if inner.status.as_ref().is_some_and(|status| status.shuffle) {
            send_json(
                outbound,
                json!({ "type": "remote", "action": RemoteAction::SetShuffle { on: false } }),
            );
        }
    }

    let (current, upcoming, playing, position) = view(inner, now);
    let after = reconcile(&inner.entries, current.as_ref(), &upcoming);
    let after_current = after.first().map(|entry| entry.entry_id.clone());
    let before = inner.baseline.clone();
    inner.entries = after;
    if let Some(before) = before {
        let current_changed = before.current_id != after_current;
        let before_ids: Vec<&str> = before
            .entries
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect();
        let after_ids: Vec<&str> = inner
            .entries
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect();
        let queue_changed = current_changed || before_ids != after_ids;
        let after_playing = playing && !inner.entries.is_empty();
        let playing_changed = before.playing != after_playing;
        let sought = if !current_changed && !playing_changed {
            let actual = position as i64 - before.position_ms as i64;
            let elapsed = now
                .duration_since(before.captured_at)
                .as_millis()
                .min(60_000) as i64;
            let expected = if before.playing { elapsed.max(0) } else { 0 };
            (actual - expected).abs() > SEEK_THRESHOLD_MS
        } else {
            false
        };
        if current_changed || queue_changed || playing_changed || sought {
            let mut ops: Vec<SessionOperation> = Vec::new();
            let mut reported = false;
            if current_changed {
                if let Some(current) = after_current.clone() {
                    if before.entries.get(1).map(|entry| entry.entry_id.as_str())
                        == Some(current.as_str())
                        && let Some(edits) =
                            queue_edit_operations(&before.entries[1..], &inner.entries)
                    {
                        ops.push(SessionOperation::PlaybackAdvance {
                            target_entry_id: current,
                            position_ms: position,
                            is_playing: after_playing,
                        });
                        ops.extend(edits);
                        reported = true;
                    }
                }
            } else if let Some(edits) = queue_edit_operations(&before.entries, &inner.entries) {
                ops.extend(edits);
                reported = true;
            }
            if !reported && queue_changed {
                ops.push(SessionOperation::QueueReplace {
                    entries: inner
                        .entries
                        .iter()
                        .map(MappedEntry::to_queue_entry)
                        .collect(),
                    current_entry_id: after_current.clone(),
                    playback: None,
                });
            }
            if playing_changed {
                ops.push(SessionOperation::PlaybackSetPlaying {
                    is_playing: after_playing,
                });
            }
            if sought {
                if let Some(current) = after_current.clone() {
                    ops.push(SessionOperation::PlaybackSeek {
                        entry_id: current,
                        position_ms: position,
                    });
                }
            }
            for operation in ops {
                events.push(BridgeEvent::Operation(operation));
            }
            if current_changed || playing_changed || sought {
                events.push(BridgeEvent::PlaystateChange(playstate_from(
                    current.as_ref(),
                    after_playing,
                    position,
                )));
            }
            if queue_changed {
                events.push(BridgeEvent::QueueChange(QueueState {
                    queue: inner
                        .entries
                        .iter()
                        .map(|entry| legacy_track(&entry.track))
                        .collect(),
                }));
            }
        }
        let repeat = inner
            .status
            .as_ref()
            .map(|status| status.repeat.clone())
            .unwrap_or_default();
        inner.baseline = Some(Baseline::new(
            inner.entries.clone(),
            after_playing,
            position,
            now,
            repeat,
        ));
    } else {
        inner.rebase(now);
    }
    for event in events {
        let _ = event_tx.send(event);
    }
}

fn process_sync_playback(
    inner: &mut Inner,
    playback: &protocol::Playback,
    event_tx: &broadcast::Sender<BridgeEvent>,
    _outbound: &mpsc::UnboundedSender<String>,
) {
    let now = Instant::now();
    if now < inner.suppress_until {
        if playback.kind != PlaybackKind::ChangeTrack {
            let (_, _, playing, position) = view(inner, now);
            if let Some(baseline) = &mut inner.baseline {
                baseline.playing = playing && !baseline.entries.is_empty();
                baseline.position_ms = position;
                baseline.captured_at = now;
            }
        }
        return;
    }
    if playback.kind == PlaybackKind::ChangeTrack {
        // The following LinkStatus carries the new queue; if this is the same
        // track starting over (repeat one), handle it here like a seek. The
        // status still names the previous track here, so compare against the
        // room's freshly updated current track, never `view`.
        let Some(entry) = inner.entries.first() else {
            return;
        };
        let same = inner
            .room
            .current_track
            .as_ref()
            .is_some_and(|track| Some(track.id.as_str()) == entry.video_id.as_deref());
        if !same {
            return;
        }
    }
    let (current, upcoming, playing, position) = view(inner, now);
    let after_playing = playing && !inner.entries.is_empty();
    let Some(baseline) = inner.baseline.clone() else {
        inner.rebase(now);
        return;
    };
    let mut events = Vec::new();
    let playing_changed = baseline.playing != after_playing;
    if playing_changed {
        events.push(BridgeEvent::Operation(
            SessionOperation::PlaybackSetPlaying {
                is_playing: after_playing,
            },
        ));
    }
    let sought = if !playing_changed {
        let actual = position as i64 - baseline.position_ms as i64;
        let elapsed = now
            .duration_since(baseline.captured_at)
            .as_millis()
            .min(60_000) as i64;
        let expected = if baseline.playing { elapsed.max(0) } else { 0 };
        (actual - expected).abs() > SEEK_THRESHOLD_MS
    } else {
        false
    };
    if sought {
        if let Some(current_entry) = baseline.current_id.clone() {
            events.push(BridgeEvent::Operation(SessionOperation::PlaybackSeek {
                entry_id: current_entry,
                position_ms: position,
            }));
        }
    }
    if playing_changed || sought {
        events.push(BridgeEvent::PlaystateChange(playstate_from(
            current.as_ref(),
            after_playing,
            position,
        )));
    }
    let _ = upcoming;
    let repeat = inner
        .status
        .as_ref()
        .map(|status| status.repeat.clone())
        .unwrap_or_default();
    inner.baseline = Some(Baseline::new(
        inner.entries.clone(),
        after_playing,
        position,
        now,
        repeat,
    ));
    for event in events {
        let _ = event_tx.send(event);
    }
}

// -------------------------------------------------------------------------
// Discovery helpers
// -------------------------------------------------------------------------

/// Whether a Limusic process is running on this computer.
pub fn looks_running() -> bool {
    let system = crate::ports::processes();
    system.processes().values().any(|process| {
        process
            .name()
            .to_string_lossy()
            .to_lowercase()
            .contains("limusic")
    })
}

/// Best-effort check that Limusic is installed.
pub fn looks_installed() -> bool {
    if looks_running() {
        return true;
    }
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(
            std::path::PathBuf::from(&local)
                .join("Programs")
                .join("Limusic")
                .join("limusic-app.exe"),
        );
        candidates.push(
            std::path::PathBuf::from(&local)
                .join("Limusic")
                .join("limusic-app.exe"),
        );
    }
    for root in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(program_files) = std::env::var_os(root) {
            candidates.push(
                std::path::PathBuf::from(&program_files)
                    .join("Limusic")
                    .join("limusic-app.exe"),
            );
        }
    }
    candidates.iter().any(|path| path.is_file())
}

/// Turn a Limusic error into a short user-facing sentence.
pub fn friendly_error(error: &Error) -> Option<String> {
    match error {
        Error::LimusicUnavailable { .. } => Some(
            "Couldn't reach Limusic's link service. Check the connection and try again.".to_owned(),
        ),
        Error::LimusicPairing { code, .. } => match code.as_str() {
            "pair_code_invalid" => {
                Some("That pairing code isn't valid. Show a fresh code in Limusic and enter it again.".to_owned())
            }
            "pair_code_expired" | "pair_code_missing" => Some(
                "That pairing code has expired. Show a fresh code in Limusic and enter it again."
                    .to_owned(),
            ),
            "rate_limited" | "too_many_claims" => Some(
                "Too many pairing attempts. Wait a moment and try a fresh code.".to_owned(),
            ),
            "bad_secret" | "room_full" | "server_full" => Some(
                "Limusic no longer accepts this link. Show a new pairing code in Limusic and pair again."
                    .to_owned(),
            ),
            _ => Some(
                "Pairing with Limusic failed. Show a fresh pairing code in Limusic and try again."
                    .to_owned(),
            ),
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str, title: &str) -> WireTrack {
        WireTrack {
            id: id.to_owned(),
            title: title.to_owned(),
            artist: "Artist".to_owned(),
            thumbnail: None,
            duration_ms: 180_000,
            queued_by: None,
        }
    }

    fn wire_item(track: WireTrack) -> protocol::LinkItem {
        protocol::LinkItem {
            track,
            queued: false,
            queued_end: false,
            queued_from: None,
            autoplay: false,
            suggested: false,
        }
    }

    fn inner_with(items: Vec<WireTrack>, current: usize) -> Inner {
        let mut inner = Inner::new();
        inner.status = Some(LinkStatus {
            items: items.into_iter().map(wire_item).collect(),
            offset: 0,
            current,
            shuffle: false,
            dynamic: false,
            repeat: "off".to_owned(),
            source: None,
            autoplay: Some(false),
        });
        inner.rebase(Instant::now());
        inner
    }

    #[test]
    fn queue_matches_needs_exact_upcoming() {
        let now = Instant::now();
        let inner = inner_with(
            vec![
                track("aaaaaaaaaaa", "A"),
                track("bbbbbbbbbbb", "B"),
                track("ccccccccccc", "C"),
            ],
            1,
        );
        let wanted_two = vec![track("bbbbbbbbbbb", "B"), track("ccccccccccc", "C")];
        assert!(queue_matches(&inner, now, &wanted_two));
        let wanted_one = vec![track("bbbbbbbbbbb", "B")];
        assert!(!queue_matches(&inner, now, &wanted_one));
    }

    #[test]
    fn reconcile_keeps_entry_ids_for_known_videos() {
        let mut inner = inner_with(
            vec![track("bbbbbbbbbbb", "B"), track("ccccccccccc", "C")],
            0,
        );
        let before: Vec<String> = inner.entries.iter().map(|e| e.entry_id.clone()).collect();
        let entries = reconcile(
            &inner.entries,
            Some(&track("ccccccccccc", "C")),
            &[track("ddddddddddd", "D")],
        );
        assert_eq!(entries[0].entry_id, before[1]);
        assert_eq!(entries[0].video_id.as_deref(), Some("ccccccccccc"));
        assert_eq!(entries[1].video_id.as_deref(), Some("ddddddddddd"));
        assert_ne!(entries[1].entry_id, before[0]);
        inner.entries = entries;
    }

    #[tokio::test]
    async fn a_local_track_change_reports_one_advance() {
        let inner = Arc::new(Mutex::new(Inner::new()));
        {
            let mut guard = inner.lock().await;
            guard.status = Some(LinkStatus {
                items: vec![
                    wire_item(track("aaaaaaaaaaa", "A")),
                    wire_item(track("bbbbbbbbbbb", "B")),
                    wire_item(track("ccccccccccc", "C")),
                ],
                offset: 0,
                current: 1,
                shuffle: false,
                dynamic: false,
                repeat: "off".to_owned(),
                source: None,
                autoplay: Some(false),
            });
            guard.room.is_playing = true;
            guard.room.position_ms = 5000;
            guard.anchor = Instant::now();
            guard.rebase(Instant::now());
        }
        let next_entry = inner.lock().await.entries[1].entry_id.clone();
        let (tx, mut rx) = broadcast::channel(16);
        let (out_tx, _out_rx) = mpsc::unbounded_channel();
        let closed = AtomicBool::new(false);

        // The desktop switches to C the way Limusic does: ChangeTrack first,
        // then the new queue status. The status still mentions B at this point.
        let change = json!({
            "type": "sync_playback",
            "kind": "change_track",
            "position_ms": 0,
            "track": track("ccccccccccc", "C"),
            "queue": [],
            "playing": true
        });
        handle_incoming(&change, &inner, &tx, &out_tx, "attune", &closed).await;
        assert!(
            rx.try_recv().is_err(),
            "no operation before the new queue arrives"
        );

        let status = json!({
            "type": "link_status",
            "status": {
                "items": [
                    { "id": "aaaaaaaaaaa", "title": "A", "artist": "Artist", "duration_ms": 180000 },
                    { "id": "bbbbbbbbbbb", "title": "B", "artist": "Artist", "duration_ms": 180000 },
                    { "id": "ccccccccccc", "title": "C", "artist": "Artist", "duration_ms": 180000 }
                ],
                "offset": 0,
                "current": 2,
                "shuffle": false,
                "repeat": "off",
                "autoplay": false
            }
        });
        handle_incoming(&status, &inner, &tx, &out_tx, "attune", &closed).await;

        let mut operations = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let BridgeEvent::Operation(operation) = event {
                operations.push(operation);
            }
        }
        assert_eq!(
            operations.len(),
            1,
            "expected exactly one operation: {operations:?}"
        );
        assert!(matches!(
            &operations[0],
            SessionOperation::PlaybackAdvance { target_entry_id, .. }
                if target_entry_id == &next_entry
        ));
    }

    #[test]
    fn invalid_video_ids_are_not_shared() {
        let descriptor = descriptor_from_wire(&track("local-file", "Mine"));
        assert!(descriptor.provider.is_none());
        assert!(descriptor.provider_track_id.is_none());
        let valid = descriptor_from_wire(&track("dQw4w9WgXcQ", "Never Gonna Give You Up"));
        assert_eq!(valid.provider.as_deref(), Some("YoutubeMusic"));
        assert_eq!(valid.provider_track_id.as_deref(), Some("dQw4w9WgXcQ"));
    }
}
