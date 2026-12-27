//! Cider music provider.
//!
//! Cider is an Apple Music desktop client with an official local HTTP API.
//! This module implements the same provider contract as the CDP adapters
//! (`ProviderBridge`) directly over that API: it reads Cider's queue and
//! playback, translates Attune session operations into Cider calls, and
//! reports changes the user makes in Cider back to the session.

mod api;

pub use api::{
    APP_NAME, CiderApi, CiderCredentials, ClientInfo, DEFAULT_BASE_URL, SCOPES, base_url,
    is_auth_error,
};

use std::{
    collections::HashMap,
    future::Future,
    path::PathBuf,
    sync::{
        Arc, Mutex as SyncMutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use futures_util::future::join_all;
use serde_json::{Value, json};
use tokio::{
    sync::{Mutex, broadcast},
    task::JoinHandle,
    time::sleep,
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

use api::{PlaybackInfo, QueueSnapshot, TrackData};

/// How the provider is named inside track descriptors. Cider plays from the
/// Apple Music catalog, so its IDs are Apple Music catalog IDs and other
/// Apple Music clients can use them directly.
const SERVICE: &str = "AppleMusic";

const POLL_INTERVAL: Duration = Duration::from_millis(450);
const CLOSED_MISSES: u32 = 3;
const SEEK_THRESHOLD_MS: i64 = 1_500;
const POSITION_TOLERANCE_MS: u64 = 900;
const SEEK_MIN_MS: u64 = 300;
const SUPPRESS_AFTER_APPLY_MS: u64 = 700;
const SUPPRESS_DURING_APPLY_SECS: u64 = 3;
const RESOLVE_CONCURRENCY: usize = 4;
const SEARCH_LIMIT: u32 = 25;
const WAIT_FOR_CURRENT_MS: u64 = 3_000;
const QUEUE_SETTLE_MS: u64 = 10_000;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

fn is_catalog_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|ch| ch.is_ascii_digit())
}

fn is_apple_music_track(track: &TrackDescriptor) -> Option<&str> {
    let provider = track.provider.as_deref()?;
    if !(provider.eq_ignore_ascii_case("applemusic")
        || provider.eq_ignore_ascii_case("apple-music")
        || provider.eq_ignore_ascii_case("cider"))
    {
        return None;
    }
    let id = track.provider_track_id.as_deref()?;
    is_catalog_id(id).then_some(id)
}

fn provider_from_label(label: &str) -> Option<ProviderId> {
    match label.to_lowercase().as_str() {
        "spotify" => Some(ProviderId::Spotify),
        "tidal" => Some(ProviderId::Tidal),
        "youtubemusic" | "youtube-music" => Some(ProviderId::YoutubeMusic),
        "applemusic" | "apple-music" => Some(ProviderId::AppleMusic),
        "soundcloud" => Some(ProviderId::SoundCloud),
        "cider" => Some(ProviderId::Cider),
        "limusic" => Some(ProviderId::Limusic),
        _ => None,
    }
}

fn provider_label(provider: ProviderId) -> &'static str {
    match provider {
        ProviderId::Spotify => "Spotify",
        ProviderId::Tidal => "Tidal",
        ProviderId::YoutubeMusic => "YoutubeMusic",
        ProviderId::AppleMusic => "AppleMusic",
        ProviderId::SoundCloud => "SoundCloud",
        ProviderId::Cider => "AppleMusic",
        ProviderId::Limusic => "YoutubeMusic",
    }
}

fn legacy_track(descriptor: &TrackDescriptor) -> Track {
    Track {
        title: descriptor.title.clone(),
        artists: descriptor.artists.clone(),
        isrc: descriptor.isrc.clone(),
        provider: descriptor.provider.as_deref().and_then(provider_from_label),
        provider_track_id: descriptor.provider_track_id.clone(),
        cover_url: descriptor.cover_url.clone(),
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
        provider: track.provider.map(provider_label).map(str::to_owned),
        provider_track_id: track.provider_track_id.clone(),
    }
}

fn descriptor_from_track(track: &TrackData) -> TrackDescriptor {
    let catalog_id = track
        .catalog_id
        .as_deref()
        .filter(|id| is_catalog_id(id))
        .map(str::to_owned);
    TrackDescriptor {
        title: track.title.clone(),
        artists: track.artists.clone(),
        isrc: track.isrc.clone(),
        album: track.album.clone(),
        duration_ms: track.duration_ms,
        cover_url: track.cover_url.clone(),
        provider: catalog_id.as_ref().map(|_| SERVICE.to_owned()),
        provider_track_id: catalog_id,
    }
}

fn merge_descriptor(original: &TrackDescriptor, item: &TrackData) -> TrackDescriptor {
    let catalog_id = item
        .catalog_id
        .as_deref()
        .filter(|id| is_catalog_id(id))
        .map(str::to_owned)
        .or_else(|| is_apple_music_track(original).map(str::to_owned));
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
        provider: catalog_id
            .as_ref()
            .map(|_| SERVICE.to_owned())
            .or_else(|| original.provider.clone()),
        provider_track_id: catalog_id.or_else(|| original.provider_track_id.clone()),
    }
}

fn track_key(catalog_id: Option<&str>, track: &TrackDescriptor) -> String {
    match catalog_id.filter(|id| !id.is_empty()) {
        Some(id) => format!("id:{id}"),
        None => format!(
            "text:{}|{}",
            track.title.trim().to_lowercase(),
            track.artists.join(",").to_lowercase()
        ),
    }
}

fn track_data_key(track: &TrackData) -> String {
    match track.catalog_id.as_deref().filter(|id| !id.is_empty()) {
        Some(id) => format!("id:{id}"),
        None => format!(
            "text:{}|{}",
            track.title.trim().to_lowercase(),
            track.artists.join(",").to_lowercase()
        ),
    }
}

#[derive(Debug, Clone)]
struct MappedEntry {
    entry_id: String,
    catalog_id: Option<String>,
    track: TrackDescriptor,
}

impl MappedEntry {
    fn from_resolved(resolved: &ResolvedEntry) -> Self {
        Self {
            entry_id: resolved.entry_id.clone(),
            catalog_id: Some(resolved.catalog_id.clone()),
            track: resolved.track.clone(),
        }
    }

    fn key(&self) -> String {
        track_key(self.catalog_id.as_deref(), &self.track)
    }

    fn to_queue_entry(&self) -> QueueEntry {
        QueueEntry {
            entry_id: self.entry_id.clone(),
            track: self.track.clone(),
            added_by: None,
        }
    }
}

#[derive(Debug, Clone)]
struct ResolvedEntry {
    entry_id: String,
    catalog_id: String,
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

#[derive(Debug, Clone, Default)]
struct Observed {
    playback: PlaybackInfo,
    items: Vec<TrackData>,
    position: Option<usize>,
}

impl Observed {
    fn from_parts(playback: PlaybackInfo, queue: QueueSnapshot) -> Self {
        Self {
            playback,
            items: queue.items.into_iter().map(|item| item.track).collect(),
            position: queue.position,
        }
    }

    /// Index of the current song in `items`.
    fn current_index(&self) -> Option<usize> {
        if self.items.is_empty() {
            return None;
        }
        if let Some(position) = self.position {
            if position < self.items.len() {
                return Some(position);
            }
            // A position past the end means the queue is over.
            return None;
        }
        if let Some(now_id) = self
            .playback
            .now
            .as_ref()
            .and_then(|now| now.catalog_id.as_deref())
        {
            if let Some(index) = self
                .items
                .iter()
                .position(|item| item.catalog_id.as_deref() == Some(now_id))
            {
                return Some(index);
            }
        }
        Some(0)
    }

    fn current_track(&self) -> Option<TrackData> {
        if let Some(index) = self.current_index() {
            if let Some(item) = self.items.get(index) {
                let mut track = item.clone();
                if track.catalog_id.is_none() {
                    if let Some(now) = &self.playback.now {
                        track.catalog_id = now.catalog_id.clone();
                    }
                }
                return Some(track);
            }
        }
        self.playback.now.clone()
    }

    /// The queue from the current song on, as Cider has it.
    fn session_tracks(&self) -> Vec<TrackData> {
        match self.current_index() {
            Some(index) => {
                let mut tracks = self.items[index..].to_vec();
                if let Some(first) = tracks.first_mut() {
                    if first.catalog_id.is_none() {
                        if let Some(now) = &self.playback.now {
                            first.catalog_id = now.catalog_id.clone();
                        }
                    }
                }
                tracks
            }
            None => self
                .playback
                .now
                .iter()
                .cloned()
                .collect::<Vec<TrackData>>(),
        }
    }
}

fn reconcile(old: &[MappedEntry], items: &[TrackData]) -> Vec<MappedEntry> {
    let mut used = vec![false; old.len()];
    let mut result = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let key = track_data_key(item);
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
        let entry = if let Some(candidate) = chosen {
            used[candidate] = true;
            let previous = &old[candidate];
            let track = merge_descriptor(&previous.track, item);
            MappedEntry {
                entry_id: previous.entry_id.clone(),
                catalog_id: item
                    .catalog_id
                    .clone()
                    .or_else(|| previous.catalog_id.clone()),
                track,
            }
        } else {
            MappedEntry {
                entry_id: Uuid::new_v4().to_string(),
                catalog_id: item.catalog_id.clone(),
                track: descriptor_from_track(item),
            }
        };
        result.push(entry);
    }
    result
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
    fn new(observed: &Observed, entries: Vec<MappedEntry>, at: Instant) -> Self {
        let empty = entries.is_empty();
        Self {
            current_id: entries.first().map(|entry| entry.entry_id.clone()),
            entries,
            playing: !empty && observed.playback.playing,
            position_ms: if empty {
                0
            } else {
                observed.playback.position_ms
            },
            captured_at: at,
            repeat: observed.playback.repeat.clone(),
        }
    }
}

struct Inner {
    entries: Vec<MappedEntry>,
    baseline: Option<Baseline>,
    session_settings: Option<Value>,
    reported_autoplay: Option<bool>,
    suppress_until: Instant,
}

pub struct CiderBridge {
    api: CiderApi,
    event_tx: broadcast::Sender<BridgeEvent>,
    closed: Arc<AtomicBool>,
    disposed: Arc<AtomicBool>,
    inner: Arc<Mutex<Inner>>,
    cache: Arc<SyncMutex<HashMap<String, String>>>,
    tasks: Arc<SyncMutex<Vec<JoinHandle<()>>>>,
}

impl Drop for CiderBridge {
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

impl CiderBridge {
    pub async fn initialise(base: impl Into<String>, token: impl Into<String>) -> Result<Self> {
        let api = CiderApi::new(base, Some(token.into()))?;
        // Check every scope Attune needs before reporting a connection.
        let playback = api.playback().await?;
        api.queue().await?;
        api.search_songs("a", 1).await?;

        let (event_tx, _) = broadcast::channel(64);
        let closed = Arc::new(AtomicBool::new(false));
        let disposed = Arc::new(AtomicBool::new(false));
        let inner = Arc::new(Mutex::new(Inner {
            entries: Vec::new(),
            baseline: None,
            session_settings: None,
            reported_autoplay: Some(playback.autoplay),
            suppress_until: Instant::now(),
        }));
        let cache = Arc::new(SyncMutex::new(HashMap::new()));
        let tasks = Arc::new(SyncMutex::new(Vec::new()));
        let bridge = Self {
            api,
            event_tx,
            closed,
            disposed,
            inner,
            cache,
            tasks,
        };
        let observed = bridge.observe().await?;
        {
            let mut inner = bridge.inner.lock().await;
            inner.entries = reconcile(&[], &observed.session_tracks());
            inner.baseline = Some(Baseline::new(
                &observed,
                inner.entries.clone(),
                Instant::now(),
            ));
        }
        let handle = tokio::spawn(poll_loop(
            bridge.api.clone(),
            bridge.event_tx.clone(),
            bridge.closed.clone(),
            bridge.disposed.clone(),
            bridge.inner.clone(),
        ));
        bridge
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(handle);
        Ok(bridge)
    }

    pub fn provider_id(&self) -> ProviderId {
        ProviderId::Cider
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
        self.closed.store(true, Ordering::Relaxed);
        Ok(())
    }

    async fn observe(&self) -> Result<Observed> {
        if self.is_closed() {
            return Err(Error::ProviderClosed {
                name: "Cider".to_owned(),
            });
        }
        let (playback, queue) = tokio::try_join!(self.api.playback(), self.api.queue())?;
        Ok(Observed::from_parts(playback, queue))
    }

    async fn rebase_locked(&self, inner: &mut Inner) {
        match self.observe().await {
            Ok(observed) => {
                let items = observed.session_tracks();
                inner.entries = reconcile(&inner.entries, &items);
                inner.baseline = Some(Baseline::new(
                    &observed,
                    inner.entries.clone(),
                    Instant::now(),
                ));
            }
            Err(error) => {
                debug!(%error, "Could not refresh Cider state after a change");
            }
        }
        inner.suppress_until = Instant::now() + Duration::from_millis(SUPPRESS_AFTER_APPLY_MS);
    }

    // ---------------------------------------------------------------------
    // Track lookup on the Apple Music catalog
    // ---------------------------------------------------------------------

    fn cache_key(track: &TrackDescriptor) -> String {
        format!(
            "{}\u{1f}{}\u{1f}{}",
            track.title.trim().to_lowercase(),
            track.artists.join(",").to_lowercase(),
            track.isrc.as_deref().unwrap_or_default()
        )
    }

    async fn resolve_track_id(&self, track: &TrackDescriptor) -> Result<Option<String>> {
        if let Some(id) = is_apple_music_track(track) {
            return Ok(Some(id.to_owned()));
        }
        let key = Self::cache_key(track);
        if let Some(id) = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
            .cloned()
        {
            return Ok(Some(id));
        }
        let mut best: Option<(String, f64)> = None;
        for term in crate::matcher::search_terms(track) {
            if term.trim().is_empty() {
                continue;
            }
            let candidates: Vec<TrackDescriptor> = self
                .api
                .search_songs(&term, SEARCH_LIMIT)
                .await?
                .iter()
                .map(descriptor_from_track)
                .collect();
            if let Some((candidate, score)) = crate::matcher::pick_best(track, &candidates) {
                if let Some(id) = candidate
                    .provider_track_id
                    .clone()
                    .filter(|id| is_catalog_id(id))
                    && best
                        .as_ref()
                        .is_none_or(|(_, best_score)| score > *best_score)
                {
                    best = Some((id, score));
                }
                if crate::matcher::is_confident(score) {
                    break;
                }
            }
        }
        let Some((id, score)) = best else {
            return Ok(None);
        };
        if !crate::matcher::acceptable(score) {
            return Ok(None);
        }
        self.cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, id.clone());
        Ok(Some(id))
    }

    async fn resolve_entry(&self, entry: &QueueEntry) -> Result<Option<ResolvedEntry>> {
        let Some(catalog_id) = self.resolve_track_id(&entry.track).await? else {
            return Ok(None);
        };
        let mut track = entry.track.clone();
        if is_catalog_id(&catalog_id) {
            track.provider = Some(SERVICE.to_owned());
            track.provider_track_id = Some(catalog_id.clone());
        }
        Ok(Some(ResolvedEntry {
            entry_id: entry.entry_id.clone(),
            catalog_id,
            track,
        }))
    }

    async fn resolve_entries(
        &self,
        entries: &[QueueEntry],
    ) -> Result<(Vec<Option<ResolvedEntry>>, Vec<String>)> {
        let mut ordered: Vec<Option<ResolvedEntry>> = entries.iter().map(|_| None).collect();
        let mut missing: Vec<usize> = Vec::new();
        for (chunk_index, chunk) in entries.chunks(RESOLVE_CONCURRENCY).enumerate() {
            let base = chunk_index * RESOLVE_CONCURRENCY;
            let results = join_all(chunk.iter().map(|entry| self.resolve_entry(entry))).await;
            for (offset, result) in results.into_iter().enumerate() {
                let index = base + offset;
                match result? {
                    Some(resolved) => ordered[index] = Some(resolved),
                    None => missing.push(index),
                }
            }
        }
        missing.sort_unstable();
        let unavailable = missing
            .into_iter()
            .map(|index| entries[index].entry_id.clone())
            .collect();
        Ok((ordered, unavailable))
    }

    /// Resolve a session list whose first entry is the current song. The
    /// current song must be found; upcoming ones that can't be found are
    /// reported instead.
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
                        "No matching Apple Music song found for \"{}\"",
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
        let catalog_id = match &entry.catalog_id {
            Some(id) => id.clone(),
            None => match self.resolve_track_id(&entry.track).await? {
                Some(id) => id,
                None => return Ok(None),
            },
        };
        let mut track = entry.track.clone();
        if is_catalog_id(&catalog_id) {
            if track.provider.as_deref() != Some(SERVICE) {
                track.provider = Some(SERVICE.to_owned());
            }
            if track.provider_track_id.is_none() {
                track.provider_track_id = Some(catalog_id.clone());
            }
        }
        Ok(Some(ResolvedEntry {
            entry_id: entry.entry_id.clone(),
            catalog_id,
            track,
        }))
    }

    // ---------------------------------------------------------------------
    // Applying changes to Cider
    // ---------------------------------------------------------------------

    async fn wait_for_current(&self, catalog_id: &str) {
        let deadline = Instant::now() + Duration::from_millis(WAIT_FOR_CURRENT_MS);
        loop {
            if let Ok(observed) = self.observe().await {
                let from_queue = observed.current_track().and_then(|track| track.catalog_id);
                let from_now = observed
                    .playback
                    .now
                    .as_ref()
                    .and_then(|track| track.catalog_id.as_deref());
                if from_queue.as_deref() == Some(catalog_id) || from_now == Some(catalog_id) {
                    return;
                }
            }
            if Instant::now() >= deadline {
                debug!(%catalog_id, "Cider didn't show the requested song in time");
                return;
            }
            sleep(Duration::from_millis(120)).await;
        }
    }

    /// Wait until Cider's queue shows exactly `wanted` from the current song
    /// on. Queue edits land asynchronously (verified live: add-later showed
    /// up in the API about a second later).
    async fn wait_for_queue_ids(&self, wanted: &[String]) {
        let deadline = Instant::now() + Duration::from_millis(QUEUE_SETTLE_MS);
        loop {
            if let Ok(observed) = self.observe().await {
                let tracks = observed.session_tracks();
                let current: Vec<Option<&str>> = tracks
                    .iter()
                    .map(|track| track.catalog_id.as_deref())
                    .collect();
                if current.len() == wanted.len()
                    && current
                        .iter()
                        .zip(wanted.iter())
                        .all(|(left, right)| *left == Some(right.as_str()))
                {
                    return;
                }
            }
            if Instant::now() >= deadline {
                debug!("Cider queue didn't settle in time");
                return;
            }
            sleep(Duration::from_millis(150)).await;
        }
    }

    async fn wait_for_mapped_queue(&self, entries: &[MappedEntry]) {
        let mut wanted = Vec::with_capacity(entries.len());
        for entry in entries {
            match &entry.catalog_id {
                Some(id) => wanted.push(id.clone()),
                None => return,
            }
        }
        self.wait_for_queue_ids(&wanted).await;
    }

    async fn load_queue_resolved(
        &self,
        inner: &mut Inner,
        desired: Vec<ResolvedEntry>,
        wanted: PlaybackWanted,
    ) -> Result<ApplyOutcome> {
        inner.suppress_until = Instant::now() + Duration::from_secs(SUPPRESS_DURING_APPLY_SECS);
        if desired.is_empty() {
            let _ = self.api.pause().await;
            self.api.clear_queue().await?;
            self.wait_for_queue_ids(&[]).await;
            inner.entries.clear();
            self.rebase_locked(inner).await;
            return Ok(ApplyOutcome::default());
        }
        let current = &desired[0];
        // Replace the queue: stop the old list, start the new current song,
        // then line up what follows.
        self.api.clear_queue().await?;
        self.api.play_id(&current.catalog_id).await?;
        self.wait_for_current(&current.catalog_id).await;
        for entry in &desired[1..] {
            self.api.add_later(&entry.catalog_id).await?;
        }
        let wanted_ids: Vec<String> = desired
            .iter()
            .map(|entry| entry.catalog_id.clone())
            .collect();
        self.wait_for_queue_ids(&wanted_ids).await;
        if wanted.position_ms >= SEEK_MIN_MS {
            self.api.seek(wanted.position_ms).await?;
        }
        if !wanted.is_playing {
            self.api.pause().await?;
        }
        inner.entries = desired.iter().map(MappedEntry::from_resolved).collect();
        self.rebase_locked(inner).await;
        Ok(ApplyOutcome::default())
    }

    async fn align_playback(&self, observed: &Observed, wanted: PlaybackWanted) -> Result<()> {
        if wanted.position_ms >= SEEK_MIN_MS
            && observed.playback.position_ms.abs_diff(wanted.position_ms) > POSITION_TOLERANCE_MS
        {
            self.api.seek(wanted.position_ms).await?;
        }
        if observed.playback.playing != wanted.is_playing {
            if wanted.is_playing {
                self.api.play().await?;
            } else {
                self.api.pause().await?;
            }
        }
        Ok(())
    }

    /// Apply a new queue whose current song is already playing in Cider,
    /// without restarting it. `wanted` also lines up position and play
    /// state; `None` leaves them as they are.
    async fn sync_same_current(
        &self,
        inner: &mut Inner,
        desired: Vec<ResolvedEntry>,
        wanted: Option<PlaybackWanted>,
    ) -> Result<ApplyOutcome> {
        inner.suppress_until = Instant::now() + Duration::from_secs(SUPPRESS_DURING_APPLY_SECS);
        let observed = self.observe().await?;
        let base = observed.current_index().unwrap_or(0);
        let desired_current_id = desired
            .first()
            .map(|entry| entry.catalog_id.clone())
            .unwrap_or_default();
        let observed_current_id = observed
            .current_track()
            .and_then(|track| track.catalog_id)
            .unwrap_or_default();

        if observed_current_id != desired_current_id {
            return self
                .load_queue_resolved(inner, desired, wanted.unwrap_or_else(PlaybackWanted::start))
                .await;
        }

        let observed_upcoming: Vec<Option<&str>> = observed
            .items
            .iter()
            .skip(base + 1)
            .map(|track| track.catalog_id.as_deref())
            .collect();
        let desired_upcoming: Vec<&str> = desired
            .iter()
            .skip(1)
            .map(|entry| entry.catalog_id.as_str())
            .collect();
        let same_upcoming = observed_upcoming.len() == desired_upcoming.len()
            && observed_upcoming
                .iter()
                .zip(desired_upcoming.iter())
                .all(|(left, right)| *left == Some(*right));

        if !same_upcoming {
            let mut index = observed.items.len();
            while index > base + 1 {
                index -= 1;
                if let Err(error) = self.api.delete_queue_item(index).await {
                    debug!(%error, "Could not remove a Cider queue item");
                    break;
                }
            }
            for entry in desired.iter().skip(1) {
                self.api.add_later(&entry.catalog_id).await?;
            }
            let wanted_ids: Vec<String> = desired
                .iter()
                .map(|entry| entry.catalog_id.clone())
                .collect();
            self.wait_for_queue_ids(&wanted_ids).await;
        }

        if let Some(wanted) = wanted {
            let current = self.observe().await.unwrap_or(observed);
            self.align_playback(&current, wanted).await?;
        }
        inner.entries = desired.iter().map(MappedEntry::from_resolved).collect();
        self.rebase_locked(inner).await;
        Ok(ApplyOutcome::default())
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
        let mut inner = self.inner.lock().await;
        inner.suppress_until = Instant::now() + Duration::from_secs(SUPPRESS_DURING_APPLY_SECS);
        if resolved.is_empty() {
            self.load_queue_resolved(&mut inner, Vec::new(), PlaybackWanted::start())
                .await?;
            return Ok(outcome);
        }
        let same_current = inner.entries.first().map(|entry| entry.entry_id.clone())
            == resolved.first().map(|entry| entry.entry_id.clone())
            && inner
                .entries
                .first()
                .and_then(|entry| entry.catalog_id.as_deref())
                == Some(resolved[0].catalog_id.as_str());
        let wanted = PlaybackWanted {
            position_ms: state.playback.position_ms,
            is_playing: state.playback.is_playing,
        };
        if same_current {
            self.sync_same_current(&mut inner, resolved, Some(wanted))
                .await?;
        } else {
            self.load_queue_resolved(&mut inner, resolved, wanted)
                .await?;
        }
        Ok(outcome)
    }

    async fn select_entry(
        &self,
        target_entry_id: &str,
        position_ms: u64,
        is_playing: bool,
    ) -> Result<ApplyOutcome> {
        let mut inner = self.inner.lock().await;
        inner.suppress_until = Instant::now() + Duration::from_secs(SUPPRESS_DURING_APPLY_SECS);
        let Some(index) = inner
            .entries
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
            let observed = self.observe().await?;
            self.align_playback(&observed, wanted).await?;
            self.rebase_locked(&mut inner).await;
            return Ok(ApplyOutcome::default());
        }
        let rest = inner.entries[index..].to_vec();
        let mut desired = Vec::new();
        for entry in &rest {
            if let Some(resolved) = self.resolve_mapped(entry).await? {
                desired.push(resolved);
            }
        }
        self.load_queue_resolved(&mut inner, desired, wanted)
            .await?;
        Ok(ApplyOutcome::default())
    }

    pub async fn apply_snapshot(&self, snapshot: &SessionSnapshot) -> Result<ApplyOutcome> {
        if snapshot.protocol_version != crate::protocol::PROTOCOL_VERSION {
            return Err(Error::UnsupportedProtocolVersion {
                found: snapshot.protocol_version,
            });
        }
        self.apply_session_state(&snapshot.state).await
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
                let mut inner = self.inner.lock().await;
                inner.suppress_until =
                    Instant::now() + Duration::from_secs(SUPPRESS_DURING_APPLY_SECS);
                if resolved.is_empty() {
                    self.load_queue_resolved(&mut inner, Vec::new(), PlaybackWanted::start())
                        .await?;
                    return Ok(outcome);
                }
                let same_current = inner.entries.first().map(|entry| entry.entry_id.clone())
                    == resolved.first().map(|entry| entry.entry_id.clone())
                    && inner
                        .entries
                        .first()
                        .and_then(|entry| entry.catalog_id.as_deref())
                        == Some(resolved[0].catalog_id.as_str());
                if same_current {
                    // Keep the current song playing; only the list after it
                    // changes.
                    self.sync_same_current(&mut inner, resolved, None).await?;
                } else {
                    let wanted = match playback {
                        Some(playback) => PlaybackWanted {
                            position_ms: playback.position_ms,
                            is_playing: playback.is_playing,
                        },
                        None => PlaybackWanted::start(),
                    };
                    self.load_queue_resolved(&mut inner, resolved, wanted)
                        .await?;
                }
                Ok(outcome)
            }
            SessionOperation::QueueInsert { entry, index } => {
                let resolved = self.resolve_entry(entry).await?;
                let mut inner = self.inner.lock().await;
                inner.suppress_until =
                    Instant::now() + Duration::from_secs(SUPPRESS_DURING_APPLY_SECS);
                let Some(resolved) = resolved else {
                    return Ok(ApplyOutcome {
                        unavailable_entry_ids: vec![entry.entry_id.clone()],
                    });
                };
                if inner.entries.is_empty() {
                    inner.entries = vec![MappedEntry::from_resolved(&resolved)];
                    self.api.clear_queue().await?;
                    self.api.play_id(&resolved.catalog_id).await?;
                    self.wait_for_current(&resolved.catalog_id).await;
                    self.wait_for_mapped_queue(&inner.entries).await;
                    self.rebase_locked(&mut inner).await;
                    return Ok(ApplyOutcome::default());
                }
                let index = (*index).min(inner.entries.len());
                if index == 0 {
                    let mut desired = vec![resolved];
                    let existing = inner.entries.clone();
                    for entry in &existing {
                        if let Some(found) = self.resolve_mapped(entry).await? {
                            desired.push(found);
                        }
                    }
                    self.load_queue_resolved(&mut inner, desired, PlaybackWanted::start())
                        .await?;
                    return Ok(ApplyOutcome::default());
                }
                let observed = self.observe().await?;
                let base = observed.current_index().unwrap_or(0);
                let existing_len = observed.items.len();
                let target = base + index;
                self.api.add_later(&resolved.catalog_id).await?;
                if target < existing_len {
                    self.api.queue_move(existing_len, target).await?;
                }
                let insert_at = index.min(inner.entries.len());
                inner
                    .entries
                    .insert(insert_at, MappedEntry::from_resolved(&resolved));
                self.wait_for_mapped_queue(&inner.entries).await;
                self.rebase_locked(&mut inner).await;
                Ok(ApplyOutcome::default())
            }
            SessionOperation::QueueRemove { entry_id } => {
                let mut inner = self.inner.lock().await;
                inner.suppress_until =
                    Instant::now() + Duration::from_secs(SUPPRESS_DURING_APPLY_SECS);
                let Some(index) = inner
                    .entries
                    .iter()
                    .position(|entry| &entry.entry_id == entry_id)
                else {
                    return Err(Error::BridgeCallFailed {
                        method: "applyOperation",
                        message: format!("Queue entry not found: {entry_id}"),
                    });
                };
                if index == 0 {
                    let observed = self.observe().await?;
                    let playing = observed.playback.playing;
                    let rest = inner.entries[1..].to_vec();
                    let mut desired = Vec::new();
                    for entry in &rest {
                        if let Some(resolved) = self.resolve_mapped(entry).await? {
                            desired.push(resolved);
                        }
                    }
                    self.load_queue_resolved(
                        &mut inner,
                        desired,
                        PlaybackWanted {
                            position_ms: 0,
                            is_playing: playing,
                        },
                    )
                    .await?;
                    return Ok(ApplyOutcome::default());
                }
                let observed = self.observe().await?;
                let base = observed.current_index().unwrap_or(0);
                let target = base + index;
                self.api.delete_queue_item(target).await?;
                inner.entries.remove(index);
                self.wait_for_mapped_queue(&inner.entries).await;
                self.rebase_locked(&mut inner).await;
                Ok(ApplyOutcome::default())
            }
            SessionOperation::QueueMove { entry_id, to_index } => {
                let mut inner = self.inner.lock().await;
                inner.suppress_until =
                    Instant::now() + Duration::from_secs(SUPPRESS_DURING_APPLY_SECS);
                let Some(from) = inner
                    .entries
                    .iter()
                    .position(|entry| &entry.entry_id == entry_id)
                else {
                    return Err(Error::BridgeCallFailed {
                        method: "applyOperation",
                        message: format!("Queue entry not found: {entry_id}"),
                    });
                };
                let to = *to_index;
                if to >= inner.entries.len() {
                    return Err(Error::BridgeCallFailed {
                        method: "applyOperation",
                        message: "Queue index is out of range".to_owned(),
                    });
                }
                if from == to {
                    return Ok(ApplyOutcome::default());
                }
                let mut desired = inner.entries.clone();
                let moved = desired.remove(from);
                desired.insert(to, moved);
                if from == 0 || to == 0 {
                    let mut resolved = Vec::new();
                    for entry in &desired {
                        if let Some(found) = self.resolve_mapped(entry).await? {
                            resolved.push(found);
                        }
                    }
                    self.load_queue_resolved(&mut inner, resolved, PlaybackWanted::start())
                        .await?;
                    return Ok(ApplyOutcome::default());
                }
                let observed = self.observe().await?;
                let base = observed.current_index().unwrap_or(0);
                self.api.queue_move(base + from, base + to).await?;
                inner.entries = desired;
                self.wait_for_mapped_queue(&inner.entries).await;
                self.rebase_locked(&mut inner).await;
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
                let mut inner = self.inner.lock().await;
                inner.suppress_until =
                    Instant::now() + Duration::from_secs(SUPPRESS_DURING_APPLY_SECS);
                if inner.entries.first().map(|entry| &entry.entry_id) != Some(entry_id) {
                    return Err(Error::BridgeCallFailed {
                        method: "applyOperation",
                        message: "Cannot seek a track that is not currently playing".to_owned(),
                    });
                }
                self.api.seek(*position_ms).await?;
                self.rebase_locked(&mut inner).await;
                Ok(ApplyOutcome::default())
            }
            SessionOperation::PlaybackSetPlaying { is_playing } => {
                let mut inner = self.inner.lock().await;
                inner.suppress_until =
                    Instant::now() + Duration::from_secs(SUPPRESS_DURING_APPLY_SECS);
                if *is_playing {
                    self.api.play().await?;
                } else {
                    self.api.pause().await?;
                }
                self.rebase_locked(&mut inner).await;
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
        let observed = self.observe().await?;
        let previous = json!({
            "autoplay": observed.playback.autoplay,
            "repeatMode": observed.playback.repeat,
            "shuffleMode": observed.playback.shuffle,
        });
        inner.session_settings = Some(previous.clone());
        inner.reported_autoplay = Some(observed.playback.autoplay);
        if observed.playback.repeat != "none" {
            self.api.set_repeat("none").await?;
        }
        if observed.playback.shuffle {
            self.api.set_shuffle(false).await?;
        }
        self.rebase_locked(&mut inner).await;
        Ok(previous)
    }

    pub async fn restore_after_session(&self, previous: &Value) -> Result<()> {
        let mut inner = self.inner.lock().await;
        inner.session_settings = None;
        let repeat = previous
            .get("repeatMode")
            .and_then(Value::as_str)
            .unwrap_or("none");
        if repeat != "none" {
            if let Err(error) = self.api.set_repeat(repeat).await {
                debug!(%error, "Could not restore Cider's repeat setting");
            }
        }
        // Shuffle is left off: turning it on reorders the queue.
        self.rebase_locked(&mut inner).await;
        Ok(())
    }

    pub async fn set_autoplay(&self, enabled: bool) -> Result<()> {
        let mut inner = self.inner.lock().await;
        self.api.set_autoplay(enabled).await?;
        inner.reported_autoplay = Some(enabled);
        self.rebase_locked(&mut inner).await;
        Ok(())
    }

    pub async fn recommend(&self, _entry: &QueueEntry) -> Result<Vec<TrackDescriptor>> {
        Ok(Vec::new())
    }

    // ---------------------------------------------------------------------
    // Commands used by the app UI and Discord presence
    // ---------------------------------------------------------------------

    pub async fn get_session_state(&self) -> Result<SessionMusicState> {
        if self.is_closed() {
            return Err(Error::ProviderClosed {
                name: "Cider".to_owned(),
            });
        }
        let observed = self.observe().await?;
        let mut inner = self.inner.lock().await;
        let items = observed.session_tracks();
        inner.entries = reconcile(&inner.entries, &items);
        Ok(state_from(&observed, &inner.entries))
    }

    pub async fn get_playstate(&self) -> Result<PlayState> {
        if self.is_closed() {
            return Err(Error::ProviderClosed {
                name: "Cider".to_owned(),
            });
        }
        let observed = self.observe().await?;
        Ok(playstate_from(&observed))
    }

    pub async fn play_track(&self, track: Track) -> Result<()> {
        let descriptor = descriptor_from_legacy_track(&track);
        let Some(catalog_id) = self.resolve_track_id(&descriptor).await? else {
            return Err(Error::BridgeCallFailed {
                method: "playTrack",
                message: format!("No matching Apple Music song found for \"{}\"", track.title),
            });
        };
        let mut enriched = descriptor;
        if is_catalog_id(&catalog_id) {
            enriched.provider = Some(SERVICE.to_owned());
            enriched.provider_track_id = Some(catalog_id.clone());
        }
        let resolved = ResolvedEntry {
            entry_id: Uuid::new_v4().to_string(),
            catalog_id,
            track: enriched,
        };
        let mut inner = self.inner.lock().await;
        self.load_queue_resolved(&mut inner, vec![resolved], PlaybackWanted::start())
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
        let next_id = {
            let inner = self.inner.lock().await;
            inner.entries.get(1).map(|entry| entry.entry_id.clone())
        };
        let Some(target_entry_id) = next_id else {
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
        let mut inner = self.inner.lock().await;
        if inner.entries.is_empty() {
            return Err(Error::BridgeCallFailed {
                method: "addToQueue",
                message: "Nothing is playing in Cider".to_owned(),
            });
        }
        for track in tracks {
            let descriptor = descriptor_from_legacy_track(&track);
            let Some(catalog_id) = self.resolve_track_id(&descriptor).await? else {
                return Err(Error::BridgeCallFailed {
                    method: "addToQueue",
                    message: format!("No matching Apple Music song found for \"{}\"", track.title),
                });
            };
            let mut enriched = descriptor;
            if is_catalog_id(&catalog_id) {
                enriched.provider = Some(SERVICE.to_owned());
                enriched.provider_track_id = Some(catalog_id.clone());
            }
            self.api.add_later(&catalog_id).await?;
            inner.entries.push(MappedEntry {
                entry_id: Uuid::new_v4().to_string(),
                catalog_id: Some(catalog_id),
                track: enriched,
            });
        }
        self.wait_for_mapped_queue(&inner.entries).await;
        self.rebase_locked(&mut inner).await;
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

impl crate::session::ProviderBridge for CiderBridge {
    fn get_state(&self) -> impl Future<Output = Result<SessionMusicState>> + Send {
        self.get_session_state()
    }

    fn apply_snapshot(
        &self,
        snapshot: &SessionSnapshot,
    ) -> impl Future<Output = Result<ApplyOutcome>> + Send {
        CiderBridge::apply_snapshot(self, snapshot)
    }

    fn apply_operation(
        &self,
        operation: &SessionOperation,
    ) -> impl Future<Output = Result<ApplyOutcome>> + Send {
        CiderBridge::apply_operation(self, operation)
    }

    fn subscribe(&self) -> broadcast::Receiver<BridgeEvent> {
        CiderBridge::subscribe(self)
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

// -------------------------------------------------------------------------
// Polling: observe Cider and report the user's changes
// -------------------------------------------------------------------------

async fn poll_loop(
    api: CiderApi,
    event_tx: broadcast::Sender<BridgeEvent>,
    closed: Arc<AtomicBool>,
    disposed: Arc<AtomicBool>,
    inner: Arc<Mutex<Inner>>,
) {
    let mut misses = 0u32;
    loop {
        sleep(POLL_INTERVAL).await;
        if disposed.load(Ordering::Relaxed) || closed.load(Ordering::Relaxed) {
            return;
        }
        let (playback, queue) = match tokio::try_join!(api.playback(), api.queue()) {
            Ok(values) => values,
            Err(error) => {
                if matches!(error, Error::CiderUnavailable { .. }) {
                    misses += 1;
                    if misses >= CLOSED_MISSES {
                        if !disposed.load(Ordering::Relaxed)
                            && !closed.swap(true, Ordering::Relaxed)
                        {
                            let _ = event_tx.send(BridgeEvent::Closed);
                        }
                        return;
                    }
                } else {
                    debug!(%error, "Could not read Cider's state");
                }
                continue;
            }
        };
        misses = 0;
        let observed = Observed::from_parts(playback, queue);
        handle_poll(&api, &event_tx, &inner, observed).await;
    }
}

async fn handle_poll(
    api: &CiderApi,
    event_tx: &broadcast::Sender<BridgeEvent>,
    inner: &Mutex<Inner>,
    observed: Observed,
) {
    let mut inner = inner.lock().await;
    let items = observed.session_tracks();
    let mapped = reconcile(&inner.entries, &items);
    let now = Instant::now();

    if now < inner.suppress_until {
        inner.entries = mapped;
        inner.baseline = Some(Baseline::new(&observed, inner.entries.clone(), now));
        return;
    }

    let mut events: Vec<BridgeEvent> = Vec::new();
    if inner.session_settings.is_some() {
        let autoplay = observed.playback.autoplay;
        if inner.reported_autoplay != Some(autoplay) {
            inner.reported_autoplay = Some(autoplay);
            events.push(BridgeEvent::Autoplay(AutoplayChange { enabled: autoplay }));
        }
        if observed.playback.repeat != "none" {
            let previous_repeat = inner
                .baseline
                .as_ref()
                .map(|baseline| baseline.repeat.as_str())
                .unwrap_or("none");
            if previous_repeat == "none" {
                events.push(BridgeEvent::Operation(
                    SessionOperation::PlaybackSetRepeat {
                        mode: RepeatMode::One,
                    },
                ));
            }
            if let Err(error) = api.set_repeat("none").await {
                debug!(%error, "Could not turn Cider's repeat off during a session");
            }
        }
        if observed.playback.shuffle {
            if let Err(error) = api.set_shuffle(false).await {
                debug!(%error, "Could not turn Cider's shuffle off during a session");
            }
        }
    }

    let before = inner.baseline.clone();
    let after_current = mapped.first().map(|entry| entry.entry_id.clone());
    inner.entries = mapped;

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
        let after_playing = observed.playback.playing && !inner.entries.is_empty();
        let playing_changed = before.playing != after_playing;
        let sought = if !current_changed && !playing_changed {
            let actual = observed.playback.position_ms as i64 - before.position_ms as i64;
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
                            position_ms: observed.playback.position_ms,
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
                        position_ms: observed.playback.position_ms,
                    });
                }
            }
            for operation in ops {
                events.push(BridgeEvent::Operation(operation));
            }
            if current_changed || playing_changed || sought {
                events.push(BridgeEvent::PlaystateChange(playstate_from(&observed)));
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
    }

    inner.baseline = Some(Baseline::new(&observed, inner.entries.clone(), now));
    drop(inner);
    for event in events {
        let _ = event_tx.send(event);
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

fn state_from(observed: &Observed, entries: &[MappedEntry]) -> SessionMusicState {
    let queue: Vec<QueueEntry> = entries.iter().map(MappedEntry::to_queue_entry).collect();
    let current_entry_id = queue.first().map(|entry| entry.entry_id.clone());
    let empty = queue.is_empty();
    SessionMusicState {
        queue,
        current_entry_id,
        playback: SessionPlayback {
            is_playing: !empty && observed.playback.playing,
            position_ms: if empty {
                0
            } else {
                observed.playback.position_ms
            },
            position_captured_at_ms: now_ms(),
        },
        repeat: RepeatMode::Off,
    }
}

fn playstate_from(observed: &Observed) -> PlayState {
    let track = observed
        .current_track()
        .or_else(|| observed.playback.now.clone());
    match track {
        Some(track) => {
            let catalog_id = track
                .catalog_id
                .as_deref()
                .filter(|id| is_catalog_id(id))
                .map(str::to_owned);
            PlayState {
                track: Some(Track {
                    title: track.title,
                    artists: track.artists,
                    isrc: track.isrc,
                    provider: catalog_id.as_ref().map(|_| ProviderId::AppleMusic),
                    provider_track_id: catalog_id,
                    cover_url: track.cover_url,
                }),
                position_ms: Some(observed.playback.position_ms),
                timestamp_ms: Some(now_ms()),
                playing: observed.playback.playing,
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

// -------------------------------------------------------------------------
// Setup and discovery helpers
// -------------------------------------------------------------------------

/// Ask Cider for a token (shows Cider's consent dialog).
pub async fn request_credentials(base: &str) -> Result<CiderCredentials> {
    CiderApi::request_token(base, APP_NAME, &SCOPES).await
}

/// Whether Cider answers on its local API.
pub async fn probe(base: &str) -> Option<ClientInfo> {
    CiderApi::probe(base).await
}

/// Best-effort check that Cider is installed when its API isn't answering.
pub fn looks_installed() -> bool {
    let system = crate::ports::processes();
    if system
        .processes_by_exact_name(std::ffi::OsStr::new("Cider.exe"))
        .next()
        .is_some()
    {
        return true;
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(
            PathBuf::from(&local)
                .join("Programs")
                .join("Cider")
                .join("Cider.exe"),
        );
        candidates.push(PathBuf::from(&local).join("Cider").join("Cider.exe"));
    }
    for root in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(program_files) = std::env::var_os(root) {
            candidates.push(
                PathBuf::from(&program_files)
                    .join("Cider")
                    .join("Cider.exe"),
            );
        }
    }
    if candidates.iter().any(|path| path.is_file()) {
        return true;
    }
    // Microsoft Store install: a versioned folder under WindowsApps.
    if let Some(program_files) = std::env::var_os("ProgramFiles") {
        let apps = PathBuf::from(program_files).join("WindowsApps");
        if let Ok(entries) = std::fs::read_dir(apps) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("CiderCollective.Cider")
                    && entry.path().join("Cider").join("Cider.exe").is_file()
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Turn an error from Cider into a short user-facing sentence, when it has
/// one of its own.
pub fn friendly_error(error: &Error) -> Option<String> {
    match error {
        Error::CiderUnavailable { .. } => Some(
            "Cider isn't open, or its local API didn't answer. Open Cider and try again.".to_owned(),
        ),
        Error::CiderApi { code, message, .. } => match code.as_str() {
            "AUTH_REQUEST_DENIED" => Some("The connection request was denied in Cider.".to_owned()),
            "AUTH_REQUEST_TIMEOUT" => {
                Some("Cider didn't get an answer in time. Try connecting again.".to_owned())
            }
            "AUTH_REQUEST_BUSY" => {
                Some("Another connection request is already open in Cider.".to_owned())
            }
            "AUTH_REQUEST_COOLDOWN" => {
                Some("Cider just received a request. Try again in a few seconds.".to_owned())
            }
            "AUTH_REQUEST_BANNED" => Some(
                "Cider is refusing connection requests for a while after too many denials. Try again later."
                    .to_owned(),
            ),
            "UNAUTHORIZED_APP_TOKEN" | "INSUFFICIENT_SCOPE" => Some(
                "Cider didn't accept Attune's access token. Connect again and allow the request."
                    .to_owned(),
            ),
            "INCOMPLETE_SCOPES" => Some(
                "Cider didn't grant all the permissions Attune needs (playback, queue, library). Connect again and allow all of them."
                    .to_owned(),
            ),
            _ => {
                warn!(code = %code, message = %message, "Cider API error");
                Some(format!("Cider couldn't do that: {message}"))
            }
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mapped(entry_id: &str, catalog_id: &str, title: &str) -> MappedEntry {
        MappedEntry {
            entry_id: entry_id.to_owned(),
            catalog_id: Some(catalog_id.to_owned()),
            track: TrackDescriptor {
                title: title.to_owned(),
                artists: vec!["Artist".to_owned()],
                isrc: None,
                album: None,
                duration_ms: None,
                cover_url: None,
                provider: Some(SERVICE.to_owned()),
                provider_track_id: Some(catalog_id.to_owned()),
            },
        }
    }

    fn data(catalog_id: &str, title: &str) -> TrackData {
        TrackData {
            catalog_id: Some(catalog_id.to_owned()),
            title: title.to_owned(),
            artists: vec!["Artist".to_owned()],
            isrc: None,
            album: None,
            duration_ms: None,
            cover_url: None,
        }
    }

    #[test]
    fn reconcile_keeps_entry_ids_when_songs_move() {
        let old = vec![
            mapped("e1", "1", "A"),
            mapped("e2", "2", "B"),
            mapped("e3", "3", "C"),
        ];
        let items = vec![data("1", "A"), data("3", "C"), data("2", "B")];
        let result = reconcile(&old, &items);
        let ids: Vec<&str> = result.iter().map(|entry| entry.entry_id.as_str()).collect();
        assert_eq!(ids, ["e1", "e3", "e2"]);
        assert_eq!(result[1].catalog_id.as_deref(), Some("3"));
    }

    #[test]
    fn reconcile_adds_ids_for_new_songs_and_drops_gone_ones() {
        let old = vec![mapped("e1", "1", "A"), mapped("e2", "2", "B")];
        let items = vec![data("1", "A"), data("4", "D")];
        let result = reconcile(&old, &items);
        assert_eq!(result[0].entry_id, "e1");
        assert_eq!(result.len(), 2);
        assert_ne!(result[1].entry_id, "e2");
        assert_eq!(result[1].catalog_id.as_deref(), Some("4"));
    }

    #[test]
    fn queue_edits_become_small_operations() {
        let before = vec![
            mapped("e1", "1", "A"),
            mapped("e2", "2", "B"),
            mapped("e3", "3", "C"),
        ];
        let added = vec![
            mapped("e1", "1", "A"),
            mapped("e2", "2", "B"),
            mapped("e3", "3", "C"),
            mapped("e4", "4", "D"),
        ];
        let ops = queue_edit_operations(&before, &added).expect("insert");
        assert!(matches!(
            ops.as_slice(),
            [SessionOperation::QueueInsert { entry, index: 3 }] if entry.entry_id == "e4"
        ));

        let removed = vec![mapped("e1", "1", "A"), mapped("e3", "3", "C")];
        let ops = queue_edit_operations(&before, &removed).expect("remove");
        assert!(matches!(
            ops.as_slice(),
            [SessionOperation::QueueRemove { entry_id }] if entry_id == "e2"
        ));

        let moved = vec![
            mapped("e1", "1", "A"),
            mapped("e3", "3", "C"),
            mapped("e2", "2", "B"),
        ];
        let ops = queue_edit_operations(&before, &moved).expect("move");
        assert!(matches!(
            ops.as_slice(),
            [SessionOperation::QueueMove { entry_id, to_index: 2 }] if entry_id == "e2"
        ));

        assert!(queue_edit_operations(&before, &before).is_some_and(|ops| ops.is_empty()));
    }

    #[test]
    fn apple_music_ids_are_used_directly() {
        let mut track = mapped("e1", "1", "A").track;
        track.provider = Some("AppleMusic".to_owned());
        track.provider_track_id = Some("123456".to_owned());
        assert_eq!(is_apple_music_track(&track), Some("123456"));

        track.provider_track_id = Some("i.library".to_owned());
        assert_eq!(is_apple_music_track(&track), None);
    }

    #[test]
    fn current_song_is_first_in_session_tracks() {
        let observed = Observed {
            playback: PlaybackInfo::default(),
            items: vec![data("1", "A"), data("2", "B"), data("3", "C")],
            position: Some(1),
        };
        let tracks = observed.session_tracks();
        let ids: Vec<&str> = tracks
            .iter()
            .filter_map(|track| track.catalog_id.as_deref())
            .collect();
        assert_eq!(ids, ["2", "3"]);
        assert_eq!(observed.current_index(), Some(1));
    }
}
