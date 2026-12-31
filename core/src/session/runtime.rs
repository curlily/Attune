//! Session runtime: keeps one provider in step with one session.
//!
//! A single worker task owns the [`SessionClient`] and a session *mirror*
//! (the session state as of the last applied sequence) and reacts to three
//! inputs: local provider events, session events, and user commands. All of
//! them are handled one at a time, so the provider sees changes strictly in
//! session order.
//!
//! # Ordering
//!
//! Accepted changes, both our own (from acks) and others' (broadcasts), go
//! into a buffer keyed by sequence and are applied only when they are next.
//! Our own changes update the mirror only, since the provider already has
//! them. Remote changes update the mirror and, while synced, the provider.
//!
//! # Songs this provider can't play
//!
//! The provider's queue is the session queue minus the entries this
//! provider couldn't find (`unavailable`). The runtime keeps that set,
//! reports it to the server, re-inserts those entries into local queue
//! edits, and waits instead of playing when one of them becomes current.
//!
//! # Timing
//!
//! The mirror is on the server's clock, the provider on the local one; the
//! client's [`ClockEstimate`] converts between them. Positions handed to the
//! provider are caught up to the moment they're applied (a seek that took
//! 80 ms to arrive lands 80 ms further on), and positions published are
//! moved ahead by the time they take to reach the server.
//!
//! # Autoplay
//!
//! Only the host's autoplay counts. It's the music app's own setting: the
//! runtime reads it live, and changes it only when the user switches it in
//! Attune (the same as the app's switch). When the last
//! song starts and the host has autoplay on, the host's runtime adds what
//! the app's radio for that song plays next to the session queue, and the
//! following songs from the same list after that, as the app's autoplay
//! would. Everyone moves on to them like to any queued song.
//!
//! An app whose autoplay is on but doesn't count (a listener's, or the
//! host's when its song beat the runtime's) plays a song of its own once
//! the session's queue runs out. Its adapter pauses it and says so
//! ([`BridgeEvent::OwnAutoplay`]); the runtime puts the session's last song
//! back, ended, as an app with autoplay off would show it.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    future::Future,
    pin::Pin,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde_json::Value;
use tokio::{
    sync::{broadcast, mpsc, oneshot, watch},
    task::JoinHandle,
    time::{Instant, sleep},
};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::{
    Error, Result,
    bridge_controller::{ApplyOutcome, BridgeEvent, Interruption},
    network::{
        ClockEstimate, CloseReason, JoinCredentials, SessionClient, SessionClientConfig,
        SessionEvent, SubmitOutcome,
    },
    protocol::{
        FoundTrack, MAX_FOUND_TRACKS_PER_MESSAGE, PROTOCOL_VERSION, Participant, ParticipantStatus,
        QueueEntry, RejectCode, RepeatMode, ReplacePlayback, SessionControl, SessionMusicState,
        SessionOperation, SessionSnapshot, TrackDescriptor, state,
    },
    session::{
        activity::{self, Activity},
        bridge::ProviderBridge,
        status::{Notice, QueueItem, RuntimeStatus, SyncState, UnavailableWarning},
    },
};

const NOTICE_CAPACITY: usize = 32;
/// A song moving on within this much of its end finished on its own (not a
/// skip). Matches the server's allowance.
const SONG_END_SLACK_MS: u64 = 5_000;
/// This long after a repeated song started over here, a report of moving on
/// may still be this app's own end of it (`is_late_song_end`).
const LATE_SONG_END: Duration = Duration::from_secs(3);
/// This long after a song's end, a client that can't play it moves the
/// session on itself: the ones that can would have by now.
const OVERDUE_GRACE: Duration = Duration::from_secs(5);
/// How often such a client tries, should the server not take it.
const OVERDUE_RETRY: Duration = Duration::from_secs(10);
/// Tell the user at most this often that a change of theirs was undone.
const REFUSAL_NOTICE_EVERY: Duration = Duration::from_secs(20);
const COMMAND_CAPACITY: usize = 8;
/// Accepted changes waiting for an earlier sequence. More means we are
/// badly out of step, and a snapshot is cheaper.
const MAX_PENDING: usize = 256;
/// How long the provider's state must stay unchanged before it is trusted.
/// After the bridge attaches, TIDAL briefly reports an empty queue and then
/// restores its real one.
const SETTLE_INTERVAL: Duration = Duration::from_millis(500);
const SETTLE_TIMEOUT: Duration = Duration::from_secs(6);
/// Most a position is moved for delivery time. A change that took longer
/// than this to reach us is caught up by the next snapshot, not guessed at.
const MAX_CATCH_UP_MS: u64 = 10_000;
/// Loading a new list, the provider gets the current song and this many
/// songs it doesn't have yet at once; the rest is looked up beside other
/// changes and added afterwards (`defer_long_tail`). Looking up 80 songs
/// took 6–15 s (verified live), and every change waited for it.
const LOAD_NOW: usize = 8;
/// How often the music app's position is compared with the session's.
/// Adapters don't take a position read while buffering for a seek (it
/// threw everyone back), so a player that
/// buffered on a slow connection stayed seconds behind, shown in sync.
const DRIFT_CHECK_EVERY: Duration = Duration::from_secs(1);
/// Further off than this counts as out of step. Above the protocol's
/// position tolerance, which is what loading a song may leave.
const DRIFT_TOLERANCE_MS: u64 = 2_000;
/// Readings in a row that must be off before it shows: a moment of
/// buffering, or a provider still settling after a seek, isn't worth it.
const DRIFT_READINGS: u32 = 3;
/// Readings in a row with another song here before the session is loaded
/// again. More than above: a song the user just started is reported within
/// a few seconds.
const WRONG_SONG_READINGS: u32 = 5;
/// How often that is tried for one song: if it doesn't help, more won't.
const MAX_RELOADS_PER_SONG: u32 = 3;
/// How long after a failure the session is loaded again. Doubled with each
/// further failure, up to the maximum: a music app that can't, won't.
const RECOVER_AFTER: Duration = Duration::from_secs(5);
const RECOVER_AFTER_MAX: Duration = Duration::from_secs(60);
/// After a pause, a provider further than this from the session's paused
/// position is moved there.
const PAUSE_ALIGN_TOLERANCE_MS: u64 = 250;
/// Catching up is a seek to the session's position, made once the music
/// app plays on again (seeking a player that is still stuck changes
/// nothing). At most this often, and this many times per song: on a
/// connection too slow to keep up, seeking ahead again and again only
/// makes it buffer more.
const CATCH_UP_EVERY: Duration = Duration::from_secs(5);
const MAX_CATCH_UPS_PER_SONG: u32 = 3;
/// A reading counts as playing on if the position moved at least this
/// share of the time that passed.
const PLAYING_ON_SHARE: f64 = 0.8;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// Whether a change is about which songs play, not how the current one does.
fn changes_queue(operation: &SessionOperation) -> bool {
    !matches!(
        operation,
        SessionOperation::PlaybackSetPlaying { .. }
            | SessionOperation::PlaybackSeek { .. }
            | SessionOperation::PlaybackSetRepeat { .. }
    )
}

/// `operation` with its playback position moved `by_ms` later, if it has one
/// and playback runs from it. Kept within the track when its length is known.
fn shift_position(
    operation: &SessionOperation,
    playing: bool,
    by_ms: u64,
    duration_ms: Option<u64>,
) -> SessionOperation {
    let shift = |position: u64| {
        let shifted = position.saturating_add(by_ms.min(MAX_CATCH_UP_MS));
        duration_ms.map_or(shifted, |duration| shifted.min(duration))
    };
    let mut operation = operation.clone();
    match &mut operation {
        SessionOperation::PlaybackSeek { position_ms, .. } if playing => {
            *position_ms = shift(*position_ms)
        }
        SessionOperation::PlaybackAdvance {
            position_ms,
            is_playing: true,
            ..
        }
        | SessionOperation::PlaybackSelect {
            position_ms,
            is_playing: true,
            ..
        } => *position_ms = shift(*position_ms),
        SessionOperation::QueueReplace {
            entries,
            current_entry_id,
            playback:
                Some(ReplacePlayback {
                    position_ms,
                    is_playing: true,
                }),
        } => {
            // The new current song's length, from the replace itself.
            let current = current_entry_id
                .as_deref()
                .and_then(|id| entries.iter().find(|entry| entry.entry_id == id))
                .or(entries.first());
            let shifted = position_ms.saturating_add(by_ms.min(MAX_CATCH_UP_MS));
            *position_ms = match current.and_then(|entry| entry.track.duration_ms) {
                Some(duration) => shifted.min(duration),
                None => shifted,
            };
        }
        _ => {}
    }
    operation
}

/// Whether `entry_id` is in the session queue.
fn in_queue_owned(state: &SessionMusicState, entry_id: &str) -> bool {
    state.queue.iter().any(|entry| entry.entry_id == entry_id)
}

fn queue_ids(state: &SessionMusicState) -> Vec<&str> {
    state
        .queue
        .iter()
        .map(|entry| entry.entry_id.as_str())
        .collect()
}

/// Wait until the provider's queue and play state stop changing (and the
/// queue isn't empty, unless the timeout passes), then return it. After a
/// reload TIDAL restores its queue and then resumes playback by itself
/// (verified live); both must be over before its state is used.
async fn settled_state<B: ProviderBridge>(bridge: &B) -> Result<SessionMusicState> {
    let deadline = Instant::now() + SETTLE_TIMEOUT;
    let mut previous: Option<(Vec<String>, Option<String>, bool)> = None;
    loop {
        let current = bridge.get_state().await?;
        let key = (
            queue_ids(&current).into_iter().map(str::to_owned).collect(),
            current.current_entry_id.clone(),
            current.playback.is_playing,
        );
        let stable = previous.as_ref() == Some(&key);
        if (stable && !current.queue.is_empty()) || Instant::now() >= deadline {
            return Ok(current);
        }
        previous = Some(key);
        sleep(SETTLE_INTERVAL).await;
    }
}

/// A queue change made in Attune's own UI. Deliberately only queue edits:
/// playback is controlled in the music client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueEdit {
    Move {
        entry_id: String,
        to_index: usize,
    },
    Remove {
        entry_id: String,
    },
    /// Repeat the current song, or stop repeating it.
    Repeat(RepeatMode),
}

impl QueueEdit {
    fn operation(self) -> SessionOperation {
        match self {
            Self::Move { entry_id, to_index } => SessionOperation::QueueMove { entry_id, to_index },
            Self::Remove { entry_id } => SessionOperation::QueueRemove { entry_id },
            Self::Repeat(mode) => SessionOperation::PlaybackSetRepeat { mode },
        }
    }
}

/// Switch off what a session can't follow; failures only cost that.
async fn prepare<B: ProviderBridge>(bridge: &B) -> Value {
    bridge.prepare_for_session().await.unwrap_or_else(|error| {
        warn!(%error, "Could not prepare the music client for the session");
        Value::Null
    })
}

/// Whether the user's music app has autoplay on, as `prepare_for_session`
/// found it (it reads the setting and leaves it alone). Adapters name it
/// `autoplay` (YouTube Music, Apple Music) or `autoPlay` (TIDAL, Spotify);
/// unknown is off.
fn autoplay_setting(settings: &Value) -> bool {
    ["autoplay", "autoPlay"]
        .iter()
        .any(|key| settings.get(key) == Some(&Value::Bool(true)))
}

/// Put the user's settings back after a session.
async fn restore<B: ProviderBridge>(bridge: &B, settings: &Value) {
    if settings.is_null() {
        return;
    }
    if let Err(error) = bridge.restore_after_session(settings).await {
        warn!(%error, "Could not restore the music client's settings");
    }
}

enum Command {
    StepOut,
    Resync,
    /// This user's "Allow others to change what's playing".
    AllowOthers(bool),
    /// The host removes someone, by client ID.
    Remove(String, oneshot::Sender<Result<()>>),
    Edit(QueueEdit, oneshot::Sender<Result<()>>),
    /// The user switched autoplay in Attune.
    Autoplay(bool, oneshot::Sender<Result<()>>),
    Leave(oneshot::Sender<Result<()>>),
}

/// Handle to a running session. Dropping it closes the session connection
/// without leaving; call [`SessionRuntime::leave`] to leave.
pub struct SessionRuntime {
    commands: mpsc::Sender<Command>,
    status: watch::Receiver<RuntimeStatus>,
    notices: broadcast::Sender<Notice>,
    activity: broadcast::Sender<Activity>,
    credentials: JoinCredentials,
    task: JoinHandle<()>,
}

impl SessionRuntime {
    /// Create a session from the provider's current state.
    pub async fn create<B: ProviderBridge>(
        bridge: Arc<B>,
        config: SessionClientConfig,
    ) -> Result<Self> {
        let settings = prepare(bridge.as_ref()).await;
        match Self::create_prepared(bridge.clone(), config, settings.clone()).await {
            Ok(runtime) => Ok(runtime),
            Err(error) => {
                restore(bridge.as_ref(), &settings).await;
                Err(error)
            }
        }
    }

    async fn create_prepared<B: ProviderBridge>(
        bridge: Arc<B>,
        config: SessionClientConfig,
        settings: Value,
    ) -> Result<Self> {
        let mut initial = settled_state(bridge.as_ref()).await?;
        initial.queue.truncate(state::MAX_QUEUE_ENTRIES);
        if initial.queue.is_empty() {
            initial.current_entry_id = None;
            initial.playback.is_playing = false;
            initial.playback.position_ms = 0;
        }
        let allow_others = config.others_can_control;
        let (client, start) = SessionClient::create(config, initial).await?;
        let mut worker = Worker::new(
            bridge,
            client,
            start.events,
            start.snapshot,
            SyncState::Synced,
        );
        worker.autoplay = autoplay_setting(&settings);
        worker.provider_settings = settings;
        worker.allow_others = allow_others;
        Ok(Self::spawn(worker, start.credentials))
    }

    /// Join a session and apply its current state before returning.
    pub async fn join<B: ProviderBridge>(
        bridge: Arc<B>,
        config: SessionClientConfig,
        credentials: JoinCredentials,
    ) -> Result<Self> {
        let settings = prepare(bridge.as_ref()).await;
        match Self::join_prepared(bridge.clone(), config, credentials, settings.clone()).await {
            Ok(runtime) => Ok(runtime),
            Err(error) => {
                restore(bridge.as_ref(), &settings).await;
                Err(error)
            }
        }
    }

    async fn join_prepared<B: ProviderBridge>(
        bridge: Arc<B>,
        config: SessionClientConfig,
        credentials: JoinCredentials,
        settings: Value,
    ) -> Result<Self> {
        // Let a freshly attached provider finish restoring its own queue, so
        // that restore isn't published as a local edit later.
        settled_state(bridge.as_ref()).await?;
        let allow_others = config.others_can_control;
        let (client, start) = SessionClient::join(config, credentials).await?;
        let snapshot = start.snapshot.clone();
        let mut worker = Worker::new(
            bridge,
            client,
            start.events,
            start.snapshot,
            SyncState::Resyncing,
        );
        worker.autoplay = autoplay_setting(&settings);
        worker.provider_settings = settings;
        worker.allow_others = allow_others;
        // What others found already, so loading the list can use it.
        worker.note_found(start.found);
        worker.apply_snapshot(snapshot).await;
        Ok(Self::spawn(worker, start.credentials))
    }

    fn spawn<B: ProviderBridge>(mut worker: Worker<B>, credentials: JoinCredentials) -> Self {
        let (commands, receiver) = mpsc::channel(COMMAND_CAPACITY);
        worker.commands = Some(receiver);
        let status = worker.status.subscribe();
        let notices = worker.notices.clone();
        let activity = worker.activity.clone();
        let task = tokio::spawn(worker.run());
        Self {
            commands,
            status,
            notices,
            activity,
            credentials,
            task,
        }
    }

    pub fn credentials(&self) -> &JoinCredentials {
        &self.credentials
    }

    pub fn status(&self) -> RuntimeStatus {
        self.status.borrow().clone()
    }

    pub fn watch_status(&self) -> watch::Receiver<RuntimeStatus> {
        self.status.clone()
    }

    pub fn notices(&self) -> broadcast::Receiver<Notice> {
        self.notices.subscribe()
    }

    /// What other people do in the session, as it arrives.
    pub fn activity(&self) -> broadcast::Receiver<Activity> {
        self.activity.subscribe()
    }

    /// Stop following until [`SessionRuntime::resync`].
    pub async fn step_out(&self) -> Result<()> {
        self.commands
            .send(Command::StepOut)
            .await
            .map_err(|_| Error::SessionClosed)
    }

    /// This user's "Allow others to change what's playing". It takes
    /// effect while they're the host (now, or once they become it).
    pub async fn set_others_can_control(&self, allowed: bool) -> Result<()> {
        self.commands
            .send(Command::AllowOthers(allowed))
            .await
            .map_err(|_| Error::SessionClosed)
    }

    /// As host, take someone out of the session for as long as it runs.
    pub async fn remove_participant(&self, client_id: String) -> Result<()> {
        let (reply, response) = oneshot::channel();
        self.commands
            .send(Command::Remove(client_id, reply))
            .await
            .map_err(|_| Error::SessionClosed)?;
        response.await.map_err(|_| Error::SessionClosed)?
    }

    /// Switch the music app's own autoplay, as its own switch would. Only
    /// the host's adds songs to the session. Returns once the app has it.
    pub async fn set_autoplay(&self, enabled: bool) -> Result<()> {
        let (reply, response) = oneshot::channel();
        self.commands
            .send(Command::Autoplay(enabled, reply))
            .await
            .map_err(|_| Error::SessionClosed)?;
        response.await.map_err(|_| Error::SessionClosed)?
    }

    /// Apply the session's current state and follow again.
    pub async fn resync(&self) -> Result<()> {
        self.commands
            .send(Command::Resync)
            .await
            .map_err(|_| Error::SessionClosed)
    }

    /// Change the session queue. Works whatever the sync state: the queue
    /// belongs to the session, so even someone who stepped out (or can't play
    /// the song) can reorder or remove it. Returns once the server accepted
    /// it.
    pub async fn edit_queue(&self, edit: QueueEdit) -> Result<()> {
        let (reply, response) = oneshot::channel();
        self.commands
            .send(Command::Edit(edit, reply))
            .await
            .map_err(|_| Error::SessionClosed)?;
        response.await.map_err(|_| Error::SessionClosed)?
    }

    /// Stop without leaving (the seat is kept for a rejoin, e.g. when Attune
    /// quits). Waits until the provider's settings are restored and the
    /// connection is closed.
    pub async fn close(self) {
        drop(self.commands);
        let _ = self.task.await;
    }

    /// Leave the session. The provider stays connected.
    pub async fn leave(self) -> Result<()> {
        let (reply, response) = oneshot::channel();
        if self.commands.send(Command::Leave(reply)).await.is_err() {
            return Ok(()); // already ended
        }
        let result = response.await.unwrap_or(Ok(()));
        let _ = self.task.await;
        result
    }
}

/// An accepted change waiting for its turn.
enum Pending {
    /// Ours: already in the provider; mirror only.
    Own(SessionOperation, u64),
    /// Someone else's (or the server's): mirror and, if synced, provider.
    Remote(SessionOperation, u64),
}

enum Flow {
    Continue,
    Stop,
}

/// How the music app's position compares with the session's while synced
/// (`Worker::check_drift`). Reset whenever the sync state changes.
#[derive(Default)]
struct Drift {
    /// Readings in a row further off than `DRIFT_TOLERANCE_MS`.
    readings_off: u32,
    /// What's shown: how far behind (negative: ahead), once it lasted.
    behind_ms: Option<i64>,
    /// The last reading: local position and when it was read (local clock).
    last: Option<(u64, u64)>,
    /// The song the catch-ups below were for.
    entry_id: Option<String>,
    catch_ups: u32,
    last_catch_up: Option<Instant>,
    /// Readings in a row with the session's song paused here while the
    /// session plays, or the other way round.
    wrong_playing_readings: u32,
    /// Readings in a row with another song here than the session's.
    wrong_song_readings: u32,
    /// Readings in a row with the session's song here.
    right_song_readings: u32,
}

struct Worker<B> {
    bridge: Arc<B>,
    client: SessionClient,
    client_events: broadcast::Receiver<SessionEvent>,
    bridge_events: broadcast::Receiver<BridgeEvent>,
    commands: Option<mpsc::Receiver<Command>>,
    status: watch::Sender<RuntimeStatus>,
    notices: broadcast::Sender<Notice>,
    activity: broadcast::Sender<Activity>,

    session_id: String,
    mirror: SessionMusicState,
    applied: u64,
    pending: BTreeMap<u64, Pending>,
    sync: SyncState,
    /// Entry the provider couldn't play while waiting for the next song.
    waiting_for: Option<String>,
    /// The song this client waits out, and when it first saw it over (the
    /// session's position stops at a song's length, so it can't tell).
    overdue_since: Option<(String, Instant)>,
    /// When this client last moved the session on past a song it couldn't
    /// play (`end_overdue_song`).
    overdue_attempt: Option<Instant>,
    /// The session's song the provider was last reloaded for because it was
    /// on another, and how often (`resync_if_elsewhere`).
    reloaded_for: Option<(String, u32)>,
    /// When the repeated song last started over here (`is_late_song_end`).
    started_over: Option<Instant>,
    /// When loading the session last failed, and how often in a row
    /// (`recover`).
    failed: Option<(Instant, u32)>,
    /// Whether to return to SteppedOut after a reconnect.
    stepped_out_before_reconnect: bool,
    unavailable: HashSet<String>,
    /// Entries left out of the provider until a background lookup is done
    /// (`defer_long_tail`). Treated like `unavailable` for the provider's
    /// queue, but not reported: they are expected to play.
    deferred: HashSet<String>,
    /// Increased with every new deferral; a lookup for an older one is
    /// ignored.
    deferral: u64,
    prefetched_tx: mpsc::UnboundedSender<(u64, Result<ApplyOutcome>)>,
    prefetched_rx: mpsc::UnboundedReceiver<(u64, Result<ApplyOutcome>)>,
    reported_unavailable: Option<Vec<String>>,
    /// This provider's service as its adapter names it (`Tidal`, …),
    /// learned from the IDs it puts on its own songs.
    service: Option<String>,
    /// Songs listeners' services found, by entry: service -> ID, and an
    /// ISRC if the song came without one.
    found: HashMap<String, (BTreeMap<String, String>, Option<String>)>,
    /// Entries whose song this provider's ID was reported for.
    reported_found: HashSet<String>,
    reported_status: Option<ParticipantStatus>,
    participants: Vec<Participant>,
    /// Whether the server has sent the participant list yet. The first one
    /// is who was already here: not reported as joining.
    participants_known: bool,
    /// Who hosts and whether others may change what's playing, as the
    /// server last said.
    control: Option<SessionControl>,
    /// This user's own "Allow others to change what's playing", sent to the
    /// server whenever they're the host and it differs.
    allow_others: bool,
    /// When the user was last told a change of theirs was undone.
    last_refusal_notice: Option<Instant>,
    /// The user's provider settings from before the session, restored when
    /// it ends (however it ends).
    provider_settings: Value,
    /// The provider was interrupted (e.g. by an advertisement) and this
    /// runtime stepped out because of it; it rejoins when that is over.
    interrupted: bool,
    /// ... and it will be over by itself (an advertisement; previews without
    /// a subscription may never be).
    interruption_ends: bool,
    /// Covers this computer's music app shows for session entries, by
    /// entry ID. Preferred over the cover the session carries (from the
    /// provider that queued the song), which this provider's listener may
    /// not be able to load. Kept while stepped out.
    local_covers: HashMap<String, String>,
    /// The session queue's entry IDs when `local_covers` was last read.
    covers_read_for: Vec<String>,
    drift: Drift,
    /// The music app's autoplay setting, as the app reports it. Counts
    /// while this user hosts.
    autoplay: bool,
    /// The last song autoplay followed; each is followed once.
    autoplay_seed: Option<String>,
    /// The rest of the radio list autoplay plays from, in order.
    autoplay_next: VecDeque<TrackDescriptor>,
    /// Entries autoplay added: its list goes on after them.
    autoplay_added: HashSet<String>,
    recommended_tx: mpsc::UnboundedSender<(String, Result<Vec<TrackDescriptor>>)>,
    recommended_rx: mpsc::UnboundedReceiver<(String, Result<Vec<TrackDescriptor>>)>,
}

impl<B: ProviderBridge> Worker<B> {
    fn new(
        bridge: Arc<B>,
        client: SessionClient,
        client_events: broadcast::Receiver<SessionEvent>,
        snapshot: SessionSnapshot,
        sync: SyncState,
    ) -> Self {
        let bridge_events = bridge.subscribe();
        let session_id = snapshot.session_id.clone();
        let initial_status = RuntimeStatus {
            session_id: session_id.clone(),
            client_id: client.client_id().to_owned(),
            sync,
            behind_ms: None,
            sequence: snapshot.revision,
            queue: Vec::new(),
            playback: snapshot.state.playback.clone(),
            participants: Vec::new(),
            warnings: Vec::new(),
            host_client_id: None,
            can_remove: false,
            others_can_control: true,
            repeat: Default::default(),
            autoplay: false,
        };
        let (status, _) = watch::channel(initial_status);
        let (notices, _) = broadcast::channel(NOTICE_CAPACITY);
        let (activity, _) = broadcast::channel(NOTICE_CAPACITY);
        let (prefetched_tx, prefetched_rx) = mpsc::unbounded_channel();
        let (recommended_tx, recommended_rx) = mpsc::unbounded_channel();
        let worker = Self {
            bridge,
            client,
            client_events,
            bridge_events,
            commands: None,
            status,
            notices,
            activity,
            session_id,
            applied: snapshot.revision,
            mirror: snapshot.state,
            pending: BTreeMap::new(),
            sync,
            waiting_for: None,
            overdue_since: None,
            overdue_attempt: None,
            reloaded_for: None,
            started_over: None,
            failed: None,
            stepped_out_before_reconnect: false,
            unavailable: HashSet::new(),
            deferred: HashSet::new(),
            deferral: 0,
            prefetched_tx,
            prefetched_rx,
            reported_unavailable: None,
            service: None,
            found: HashMap::new(),
            reported_found: HashSet::new(),
            reported_status: sync.participant_status(),
            participants: Vec::new(),
            participants_known: false,
            control: None,
            allow_others: true,
            last_refusal_notice: None,
            provider_settings: Value::Null,
            interrupted: false,
            interruption_ends: false,
            local_covers: HashMap::new(),
            covers_read_for: Vec::new(),
            drift: Drift::default(),
            autoplay: false,
            autoplay_seed: None,
            autoplay_next: VecDeque::new(),
            autoplay_added: HashSet::new(),
            recommended_tx,
            recommended_rx,
        };
        worker.publish();
        worker
    }

    fn client(&self) -> &SessionClient {
        &self.client
    }

    /// Until the first clock probe returns, assume the clocks agree.
    fn clock(&self) -> ClockEstimate {
        self.client.clock().unwrap_or_default()
    }

    fn server_now(&self) -> u64 {
        self.clock().server_time(now_ms())
    }

    /// Length of the track at `entry_id` in the mirror, if known.
    fn duration_of(&self, entry_id: &str) -> Option<u64> {
        self.mirror
            .queue
            .iter()
            .find(|entry| entry.entry_id == entry_id)
            .and_then(|entry| entry.track.duration_ms)
    }

    fn target_duration(&self, operation: &SessionOperation) -> Option<u64> {
        match operation {
            SessionOperation::PlaybackSeek { entry_id, .. }
            | SessionOperation::PlaybackSelect { entry_id, .. }
            | SessionOperation::PlaybackAdvance {
                target_entry_id: entry_id,
                ..
            } => self.duration_of(entry_id),
            _ => None,
        }
    }

    fn notify(&self, notice: Notice) {
        let _ = self.notices.send(notice);
    }

    fn report(&self, activity: Activity) {
        let _ = self.activity.send(activity);
    }

    fn display_name(&self, client_id: &str) -> Option<String> {
        self.participants
            .iter()
            .find(|p| p.client_id == client_id)
            .map(|p| p.display_name.clone())
    }

    async fn run(mut self) {
        let Some(mut commands) = self.commands.take() else {
            return;
        };
        self.refresh_local_covers(true).await;
        self.publish();
        self.note_interruption().await;
        let mut drift_check = tokio::time::interval(DRIFT_CHECK_EVERY);
        drift_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let leave_reply = loop {
            let flow = tokio::select! {
                _ = drift_check.tick() => {
                    self.check_drift().await;
                    self.end_overdue_song().await;
                    self.recover().await;
                    Flow::Continue
                }
                command = commands.recv() => match command {
                    None => break None, // handle dropped: close without leaving
                    Some(Command::Leave(reply)) => break Some(reply),
                    Some(Command::StepOut) => {
                        // Their own choice now: don't rejoin for them.
                        self.interrupted = false;
                        self.step_out().await;
                        self.report_status().await;
                        Flow::Continue
                    }
                    Some(Command::Resync) => { self.resync().await; Flow::Continue }
                    Some(Command::Autoplay(enabled, reply)) => {
                        let result = self.bridge.set_autoplay(enabled).await;
                        if result.is_ok() {
                            self.on_autoplay_setting(enabled).await;
                        }
                        let _ = reply.send(result);
                        Flow::Continue
                    }
                    Some(Command::AllowOthers(allowed)) => {
                        self.allow_others = allowed;
                        self.apply_own_rule().await;
                        Flow::Continue
                    }
                    Some(Command::Remove(client_id, reply)) => {
                        let _ = reply.send(self.client().remove(client_id).await);
                        Flow::Continue
                    }
                    Some(Command::Edit(edit, reply)) => {
                        let _ = reply.send(self.edit(edit).await);
                        Flow::Continue
                    }
                },
                Some((deferral, outcome)) = self.prefetched_rx.recv() => {
                    self.on_prefetched(deferral, outcome).await;
                    Flow::Continue
                }
                Some((seed, recommended)) = self.recommended_rx.recv() => {
                    self.on_recommended(seed, recommended).await;
                    Flow::Continue
                }
                event = self.client_events.recv() => match event {
                    Ok(event) => self.on_session_event(event).await,
                    Err(broadcast::error::RecvError::Lagged(missed)) => {
                        warn!(missed, "Session events lagged; resyncing");
                        self.resync().await;
                        Flow::Continue
                    }
                    Err(broadcast::error::RecvError::Closed) => Flow::Stop,
                },
                event = self.bridge_events.recv() => match event {
                    Ok(BridgeEvent::Operation(operation)) => { self.on_local(operation).await; Flow::Continue }
                    Ok(BridgeEvent::Autoplay(change)) => {
                        self.on_autoplay_setting(change.enabled).await;
                        Flow::Continue
                    }
                    Ok(BridgeEvent::OwnAutoplay) => {
                        self.on_own_autoplay().await;
                        Flow::Continue
                    }
                    Ok(BridgeEvent::Interruption(interruption)) => {
                        self.on_interruption(interruption).await;
                        Flow::Continue
                    }
                    Ok(_) => Flow::Continue,
                    Err(broadcast::error::RecvError::Lagged(missed)) => {
                        // Local changes were lost; the session's state wins.
                        warn!(missed, "Provider events lagged; resyncing");
                        self.resync().await;
                        Flow::Continue
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        self.notify(Notice::Desynchronized { message: "the music client disconnected".to_owned() });
                        self.set_sync(SyncState::Error).await;
                        Flow::Continue
                    }
                },
            };
            if let Flow::Stop = flow {
                break None;
            }
            self.autoplay_if_ending().await;
        };

        self.set_sync(SyncState::Ended).await;
        restore(self.bridge.as_ref(), &self.provider_settings).await;
        let notices = self.notices.clone();
        let session_id = self.session_id.clone();
        let client = self.client; // the worker is done with everything else
        match leave_reply {
            Some(reply) => {
                let _ = reply.send(client.leave().await);
                let _ = notices.send(Notice::Ended {
                    reason: "left".to_owned(),
                });
            }
            None => client.close().await,
        }
        info!(%session_id, "Session runtime stopped");
    }

    // -----------------------------------------------------------------------
    // State and reporting
    // -----------------------------------------------------------------------

    /// Move to `next` if the transition is legal; report it to the session.
    async fn set_sync(&mut self, next: SyncState) -> bool {
        if self.sync == next {
            return true;
        }
        if !self.sync.can_become(next) {
            warn!(from = ?self.sync, to = ?next, "Ignoring an illegal sync transition");
            return false;
        }
        debug!(from = ?self.sync, to = ?next, "Sync state");
        self.sync = next;
        self.drift = Drift::default();
        if !matches!(next, SyncState::Error | SyncState::Resyncing) {
            self.failed = None;
        }
        if next != SyncState::WaitingForNextSong {
            self.waiting_for = None;
        }
        self.report_status().await;
        self.publish();
        true
    }

    /// Tell the others how this client is doing: falling behind shows as
    /// catching up (protocol 1 has no status of its own for it). So does an
    /// advertisement: "stepped out" means not coming back by oneself, and the
    /// server then skips every song the remaining listeners lack, for good
    /// (seen live: seven songs lost to the host's advertisement).
    async fn report_status(&mut self) {
        let status = match self.sync {
            SyncState::Synced if self.drift.behind_ms.is_some() => {
                Some(ParticipantStatus::Resyncing)
            }
            SyncState::SteppedOut if self.interrupted && self.interruption_ends => {
                Some(ParticipantStatus::Resyncing)
            }
            sync => sync.participant_status(),
        };
        if let Some(status) = status {
            if self.reported_status != Some(status)
                && self.client().set_status(status).await.is_ok()
            {
                self.reported_status = Some(status);
            }
        }
    }

    /// Compare the music app's position with the session's, show when it
    /// stays off, and catch up once the app plays on.
    async fn check_drift(&mut self) {
        // Paused, the song is compared, and that nothing plays. Seen live (2026-12-30): someone
        // paused just as this listener pressed Next. That Next came during a
        // remote change and wasn't reported, so the app stayed on the next
        // song, shown in sync, until the session played again.
        let in_step = self.sync == SyncState::Synced
            && self.mirror.current_entry_id.is_some()
            // Apps move on to the next song at slightly different moments.
            && !self.song_is_ending();
        if !in_step {
            return self.set_drift(None).await;
        }
        let Ok(local) = self.bridge.get_state().await else {
            return;
        };
        if local.current_entry_id != self.mirror.current_entry_id {
            // The provider's events usually report that.
            self.drift.wrong_playing_readings = 0;
            self.set_drift(None).await;
            return self.resync_if_elsewhere().await;
        }
        self.drift.wrong_song_readings = 0;
        self.drift.right_song_readings += 1;
        if self.drift.right_song_readings >= WRONG_SONG_READINGS {
            // Loading it again helped, so it may again.
            self.reloaded_for = None;
        }
        if local.playback.is_playing != self.mirror.playback.is_playing {
            self.drift.wrong_playing_readings += 1;
            self.set_drift(None).await;
            return self.start_or_pause_with_session().await;
        }
        self.drift.wrong_playing_readings = 0;
        if !self.mirror.playback.is_playing {
            return self.set_drift(None).await;
        }
        let local_now = now_ms();
        let here = state::position_at(&local, local_now);
        let session = state::position_at(&self.mirror, self.clock().server_time(local_now));
        let playing_on = self.drift.last.is_some_and(|(position, at)| {
            let elapsed = local_now.saturating_sub(at) as f64;
            here.saturating_sub(position) as f64 >= elapsed * PLAYING_ON_SHARE
        });
        self.drift.last = Some((here, local_now));
        if self.drift.entry_id != self.mirror.current_entry_id {
            self.drift.entry_id = self.mirror.current_entry_id.clone();
            self.drift.catch_ups = 0;
        }

        if here.abs_diff(session) <= DRIFT_TOLERANCE_MS {
            self.drift.readings_off = 0;
            if self.drift.behind_ms.is_some() {
                info!(session_id = %self.session_id, "Back in step with the session");
                self.notify(Notice::Resynced);
            }
            return self.set_drift(None).await;
        }
        self.drift.readings_off += 1;
        if self.drift.readings_off < DRIFT_READINGS {
            return;
        }
        let behind = session as i64 - here as i64;
        if self.drift.behind_ms.is_none() {
            info!(session_id = %self.session_id, behind_ms = behind, "The music app fell out of step");
        }
        self.set_drift(Some(behind)).await;

        let may_catch_up = playing_on
            && self.drift.catch_ups < MAX_CATCH_UPS_PER_SONG
            && self
                .drift
                .last_catch_up
                .is_none_or(|at| at.elapsed() >= CATCH_UP_EVERY);
        if !may_catch_up {
            return;
        }
        let Some(entry_id) = self.mirror.current_entry_id.clone() else {
            return;
        };
        self.drift.catch_ups += 1;
        self.drift.last_catch_up = Some(Instant::now());
        self.drift.last = None; // the position jumps
        let position_ms = state::position_at(&self.mirror, self.server_now());
        debug!(
            behind_ms = behind,
            position_ms, "Catching up with the session"
        );
        if let Err(error) = self
            .bridge
            .apply_operation(&SessionOperation::PlaybackSeek {
                entry_id,
                position_ms,
            })
            .await
        {
            debug!(%error, "Could not catch up with the session");
        }
    }

    /// Show (and report) how far behind the music app is, if it changed.
    async fn set_drift(&mut self, behind_ms: Option<i64>) {
        if behind_ms.is_none() {
            self.drift.readings_off = 0;
        }
        // Rounded to the second: the UI shows seconds, and every reading
        // differs by a few milliseconds.
        let shown = |ms: Option<i64>| ms.map(|ms| (ms as f64 / 1000.0).round() as i64);
        if shown(self.drift.behind_ms) == shown(behind_ms)
            && self.drift.behind_ms.is_some() == behind_ms.is_some()
        {
            return;
        }
        self.drift.behind_ms = behind_ms;
        self.report_status().await;
        self.publish();
    }

    async fn report_unavailable(&mut self) {
        let in_queue: HashSet<&str> = queue_ids(&self.mirror).into_iter().collect();
        self.unavailable.retain(|id| in_queue.contains(id.as_str()));
        self.deferred.retain(|id| in_queue.contains(id.as_str()));
        let mut report: Vec<String> = self.unavailable.iter().cloned().collect();
        report.sort();
        if self.reported_unavailable.as_ref() != Some(&report)
            && self.client().set_unavailable(report.clone()).await.is_ok()
        {
            self.reported_unavailable = Some(report);
        }
        self.found.retain(|id, _| in_queue_owned(&self.mirror, id));
        self.reported_found
            .retain(|id| in_queue_owned(&self.mirror, id));
        self.report_found().await;
    }

    // -----------------------------------------------------------------------
    // Songs found by listeners
    // -----------------------------------------------------------------------
    //
    // Each client tells the others which ID its service has for each song it
    // found (`tracks.found`). A song handed to this provider then carries an
    // ID for this service if anyone on it found the song already, and the
    // adapter plays exactly that without a search: a listener joining later,
    // a reload, the rest of a long list. ISRCs travel the same way, for
    // services that look songs up by ISRC.

    /// Entries that left the queue are dropped with the next report.
    fn note_found(&mut self, tracks: Vec<FoundTrack>) {
        for track in tracks {
            let (ids, isrc) = self.found.entry(track.entry_id).or_default();
            ids.entry(track.provider).or_insert(track.provider_track_id);
            if isrc.is_none() {
                *isrc = track.isrc;
            }
        }
    }

    /// Learn this provider's service name from its own songs.
    async fn learn_service(&mut self) {
        if self.service.is_some() {
            return;
        }
        if let Ok(local) = self.bridge.get_state().await {
            self.service = local
                .queue
                .iter()
                .find_map(|entry| entry.track.provider.clone());
        }
    }

    /// Songs for this provider with what listeners found: this service's
    /// ID, and an ISRC the song lacked. The mirror keeps the session's own.
    fn with_found(&self, entries: &mut [QueueEntry]) {
        for entry in entries {
            let Some((ids, isrc)) = self.found.get(&entry.entry_id) else {
                continue;
            };
            if let Some(service) = &self.service {
                if entry.track.provider.as_ref() != Some(service) {
                    if let Some(id) = ids.get(service) {
                        entry.track.provider = Some(service.clone());
                        entry.track.provider_track_id = Some(id.clone());
                    }
                }
            }
            if entry.track.isrc.is_none() {
                entry.track.isrc.clone_from(isrc);
            }
        }
    }

    fn with_found_in(&self, mut operation: SessionOperation) -> SessionOperation {
        match &mut operation {
            SessionOperation::QueueReplace { entries, .. } => self.with_found(entries),
            SessionOperation::QueueInsert { entry, .. } => {
                self.with_found(std::slice::from_mut(entry));
            }
            _ => {}
        }
        operation
    }

    /// Tell the others the IDs this provider found for songs queued from
    /// another service (and an ISRC the song lacked), once per entry.
    async fn report_found(&mut self) {
        if self.sync != SyncState::Synced {
            return;
        }
        let Ok(local) = self.bridge.get_state().await else {
            return;
        };
        if self.service.is_none() {
            self.service = local.queue.iter().find_map(|e| e.track.provider.clone());
        }
        let Some(service) = self.service.clone() else {
            return;
        };
        let mut tracks = Vec::new();
        for entry in &local.queue {
            let (Some(provider), Some(id)) =
                (&entry.track.provider, &entry.track.provider_track_id)
            else {
                continue;
            };
            if *provider != service || self.reported_found.contains(&entry.entry_id) {
                continue;
            }
            let Some(session) = self
                .mirror
                .queue
                .iter()
                .find(|e| e.entry_id == entry.entry_id)
            else {
                continue;
            };
            let known = self
                .found
                .get(&entry.entry_id)
                .is_some_and(|(ids, _)| ids.contains_key(&service));
            // Queued from this service (the ID came with it), or found by
            // someone on it already.
            if session.track.provider.as_ref() == Some(&service) || known {
                self.reported_found.insert(entry.entry_id.clone());
                continue;
            }
            let isrc = if session.track.isrc.is_none() {
                entry.track.isrc.clone()
            } else {
                None
            };
            tracks.push(FoundTrack {
                entry_id: entry.entry_id.clone(),
                provider: service.clone(),
                provider_track_id: id.clone(),
                isrc,
            });
        }
        for batch in tracks.chunks(MAX_FOUND_TRACKS_PER_MESSAGE) {
            if self.client().report_found(batch.to_vec()).await.is_err() {
                return; // tried again after the next change
            }
            self.reported_found
                .extend(batch.iter().map(|track| track.entry_id.clone()));
        }
    }

    fn publish(&self) {
        let warnings = self
            .mirror
            .queue
            .iter()
            .enumerate()
            .filter_map(|(songs_ahead, entry)| {
                let missing_for: Vec<String> = self
                    .participants
                    .iter()
                    .filter(|p| p.unavailable_entry_ids.contains(&entry.entry_id))
                    .map(|p| p.display_name.clone())
                    .collect();
                (!missing_for.is_empty()).then(|| UnavailableWarning {
                    entry_id: entry.entry_id.clone(),
                    title: entry.track.title.clone(),
                    artists: entry.track.artists.clone(),
                    songs_ahead,
                    missing_for,
                })
            })
            .collect();
        let queue = self
            .mirror
            .queue
            .iter()
            .map(|entry| QueueItem {
                entry_id: entry.entry_id.clone(),
                track: {
                    let mut track = entry.track.clone();
                    if let Some(cover) = self.local_covers.get(&entry.entry_id) {
                        track.cover_url = Some(cover.clone());
                    }
                    track
                },
                added_by: entry.added_by.clone(),
                playable_here: !self.unavailable.contains(&entry.entry_id),
            })
            .collect();
        let mut playback = self.mirror.playback.clone();
        playback.position_captured_at_ms =
            self.clock().local_time(playback.position_captured_at_ms);
        self.status.send_replace(RuntimeStatus {
            session_id: self.session_id.clone(),
            client_id: self.client.client_id().to_owned(),
            sync: self.sync,
            behind_ms: self.drift.behind_ms,
            sequence: self.applied,
            queue,
            playback,
            participants: self.participants.clone(),
            warnings,
            host_client_id: self.control.as_ref().map(|c| c.host_client_id.clone()),
            can_remove: self.is_host() && self.client.supports_removal(),
            others_can_control: self.control.as_ref().is_none_or(|c| c.others_can_control),
            repeat: self.mirror.repeat,
            autoplay: self.autoplay,
        });
    }

    /// Whether this user may change what's playing (the host's rule).
    fn can_control(&self) -> bool {
        self.control
            .as_ref()
            .is_none_or(|c| c.others_can_control || c.host_client_id == self.client.client_id())
    }

    /// The session's song is playing in its last few seconds: moving on now
    /// is the song ending, not a skip.
    fn song_is_ending(&self) -> bool {
        let Some(duration) = self.target_duration_of_current() else {
            return false;
        };
        self.mirror.playback.is_playing
            && state::position_at(&self.mirror, self.server_now()) + SONG_END_SLACK_MS >= duration
    }

    fn target_duration_of_current(&self) -> Option<u64> {
        self.mirror
            .queue
            .first()
            .and_then(|entry| entry.track.duration_ms)
    }

    /// Tell the user (not too often) that only the host may change things.
    fn notify_not_allowed(&mut self) {
        let recently = self
            .last_refusal_notice
            .is_some_and(|at| at.elapsed() < REFUSAL_NOTICE_EVERY);
        if !recently {
            self.last_refusal_notice = Some(Instant::now());
            self.notify(Notice::NotAllowed {
                host: self.host_name(),
            });
        }
    }

    /// Undo a change made in the provider that the host doesn't allow,
    /// without asking the server: the mirror is what the session plays.
    async fn refuse_local(&mut self, operation: &SessionOperation) {
        self.notify_not_allowed();
        match operation {
            // Small and common: put play state and position back directly.
            SessionOperation::PlaybackSetPlaying { .. } | SessionOperation::PlaybackSeek { .. } => {
                if let Some(entry_id) = self.mirror.current_entry_id.clone() {
                    let position_ms = state::position_at(&self.mirror, self.server_now());
                    let _ = self
                        .bridge
                        .apply_operation(&SessionOperation::PlaybackSeek {
                            entry_id,
                            position_ms,
                        })
                        .await;
                }
                let is_playing = self.mirror.playback.is_playing;
                let _ = self
                    .bridge
                    .apply_operation(&SessionOperation::PlaybackSetPlaying { is_playing })
                    .await;
            }
            // The provider's own repeat stays off; nothing to undo there.
            SessionOperation::PlaybackSetRepeat { .. } => {}
            // Anything else: load the session's state again.
            _ => self.reapply().await,
        }
    }

    /// Apply the session's state (as this client knows it) to the provider.
    ///
    /// Boxed like `resync`: it's reachable from itself (follow -> reapply
    /// -> apply_snapshot -> drain -> follow).
    fn reapply(&mut self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            let snapshot = SessionSnapshot {
                protocol_version: PROTOCOL_VERSION,
                session_id: self.session_id.clone(),
                revision: self.applied,
                updated_at_ms: self.server_now(),
                state: self.mirror.clone(),
            };
            self.apply_snapshot(snapshot).await;
        })
    }

    /// Repeat one: the song that just ended starts over, here and (through
    /// the server) for everyone. The provider has already moved on and
    /// dropped the song from its queue, so the session's state is loaded
    /// back rather than the song selected.
    async fn restart_current(&mut self) {
        let Some(entry_id) = self.mirror.current_entry_id.clone() else {
            return;
        };
        // Someone else may have restarted it already; either way the
        // mirror ends up at the start of the song.
        self.submit_local(SessionOperation::PlaybackSeek {
            entry_id,
            position_ms: 0,
        })
        .await;
        // During an interruption the rejoin after it does this.
        if self.sync != SyncState::SteppedOut {
            self.reapply().await;
            self.started_over = Some(Instant::now());
        }
    }

    /// The repeated song ended in this app as well, moments after another's
    /// end started it over, and only now is that report's turn. The session
    /// is at the song's start by then, so it looked like someone's Next: seen
    /// live (2026-12-30), 20 ms apart, and everyone moved on. The song has
    /// been loaded again since, which tells it from a real Next.
    async fn is_late_song_end(&self, operation: &SessionOperation) -> bool {
        self.mirror.repeat == RepeatMode::One
            && matches!(operation, SessionOperation::PlaybackAdvance { .. })
            && self
                .started_over
                .is_some_and(|at| at.elapsed() < LATE_SONG_END)
            && self
                .bridge
                .get_state()
                .await
                .is_ok_and(|local| local.current_entry_id == self.mirror.current_entry_id)
    }

    /// A restart of the repeated song, as opposed to an ordinary seek.
    fn is_repeat_restart(&self, operation: &SessionOperation) -> bool {
        const RESTART_SLACK_MS: u64 = 3_000;
        self.mirror.repeat == RepeatMode::One
            && matches!(operation, SessionOperation::PlaybackSeek { position_ms, .. } if *position_ms <= RESTART_SLACK_MS)
    }

    fn is_host(&self) -> bool {
        self.control
            .as_ref()
            .is_some_and(|c| c.host_client_id == self.client.client_id())
    }

    /// As host, make the session follow this user's rule.
    async fn apply_own_rule(&mut self) {
        let differs = self
            .control
            .as_ref()
            .is_some_and(|c| c.others_can_control != self.allow_others);
        if self.is_host() && differs {
            if let Err(error) = self.client().set_control(self.allow_others).await {
                debug!(%error, "Could not set who can change what's playing");
            }
        }
    }

    /// The host's display name, for messages.
    fn host_name(&self) -> String {
        self.control
            .as_ref()
            .and_then(|c| {
                self.participants
                    .iter()
                    .find(|p| p.client_id == c.host_client_id)
            })
            .map_or_else(|| "the host".to_owned(), |p| p.display_name.clone())
    }

    /// Read the covers this computer's music app has for the session's
    /// entries, if the session queue changed since the last read (or
    /// `force`, after the provider added songs by itself). Every adapter
    /// describes its queue songs with its own art (TIDAL album covers,
    /// Spotify images, YouTube Music thumbnails).
    async fn refresh_local_covers(&mut self, force: bool) {
        let ids: Vec<String> = queue_ids(&self.mirror)
            .into_iter()
            .map(str::to_owned)
            .collect();
        if !force && ids == self.covers_read_for {
            return;
        }
        self.covers_read_for = ids;
        let in_queue: HashSet<&str> = self.covers_read_for.iter().map(String::as_str).collect();
        self.local_covers
            .retain(|id, _| in_queue.contains(id.as_str()));
        let Ok(local) = self.bridge.get_state().await else {
            return;
        };
        for entry in local.queue {
            if !in_queue.contains(entry.entry_id.as_str()) {
                continue; // the app's own songs, e.g. while stepped out
            }
            if let Some(cover) = entry
                .track
                .cover_url
                .filter(|url| url.starts_with("https://"))
            {
                self.local_covers.insert(entry.entry_id, cover);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Commands
    // -----------------------------------------------------------------------

    /// Submit a queue edit from the UI. Once accepted it is applied like
    /// anyone else's change: to the mirror, and to the provider if synced.
    async fn edit(&mut self, edit: QueueEdit) -> Result<()> {
        self.submit_own(edit.operation()).await
    }

    /// Submit a change made by Attune rather than in the music app. Once
    /// the server has it, it reaches the provider like anyone else's.
    async fn submit_own(&mut self, operation: SessionOperation) -> Result<()> {
        match self
            .client()
            .submit_operation(operation.clone(), self.applied)
            .await?
        {
            SubmitOutcome::Applied {
                sequence,
                accepted_at_ms,
            } => {
                self.pending
                    .insert(sequence, Pending::Remote(operation, accepted_at_ms));
                self.drain().await;
                Ok(())
            }
            SubmitOutcome::Unchanged { .. } => Ok(()),
            SubmitOutcome::Rejected { code, message, .. } => {
                Err(Error::EditRejected { code, message })
            }
        }
    }

    // -----------------------------------------------------------------------
    // Autoplay
    // -----------------------------------------------------------------------

    /// As host with autoplay on, add the next song from the music app's
    /// radio list once the session's last song is current. Then, not when
    /// it ends: everyone has the length of the song to find the next one,
    /// and the queue never runs out (at its end every app stops on its own,
    /// and each one's autoplay would have picked something else).
    ///
    /// Like the apps' own autoplay, it plays one list in order: the radio
    /// of the last song someone queued, asked for once, and a new one only
    /// when that list is used up.
    async fn autoplay_if_ending(&mut self) {
        if !self.autoplay_applies() || self.mirror.queue.len() != 1 {
            return;
        }
        let Some(mut seed) = self.mirror.queue.first().cloned() else {
            return;
        };
        if self.autoplay_seed.as_ref() == Some(&seed.entry_id) {
            return;
        }
        self.autoplay_seed = Some(seed.entry_id.clone());
        if self.autoplay_added.contains(&seed.entry_id) && !self.autoplay_next.is_empty() {
            self.add_autoplay_song().await;
            return;
        }
        // Someone queued this song: its radio starts a new list.
        self.autoplay_next.clear();
        // The app finds the song by its own ID when anyone has it.
        self.with_found(std::slice::from_mut(&mut seed));
        debug!(entry_id = %seed.entry_id, "Autoplay: asking for the last song's radio");
        let bridge = self.bridge.clone();
        let results = self.recommended_tx.clone();
        tokio::spawn(async move {
            let entry_id = seed.entry_id.clone();
            let recommended = bridge.recommend(seed).await;
            let _ = results.send((entry_id, recommended));
        });
    }

    /// Autoplay is this client's to do: it hosts, its user has autoplay on,
    /// it follows the session, and the song isn't on repeat (it never ends).
    fn autoplay_applies(&self) -> bool {
        self.autoplay
            && self.is_host()
            && self.sync == SyncState::Synced
            && self.mirror.repeat == RepeatMode::Off
    }

    /// The radio list for `seed` arrived: play on from it if that song is
    /// still the last one.
    async fn on_recommended(&mut self, seed: String, recommended: Result<Vec<TrackDescriptor>>) {
        let tracks = match recommended {
            Ok(tracks) => tracks,
            Err(error) => {
                debug!(%error, "Autoplay: the music app has no radio for the song");
                return;
            }
        };
        if self.autoplay_seed.as_ref() != Some(&seed) {
            return; // turned off and on again: a newer request is on its way
        }
        self.autoplay_next = tracks.into();
        self.add_autoplay_song().await;
    }

    /// Add the list's next song after the last one, if that is still the
    /// last one and autoplay still applies.
    async fn add_autoplay_song(&mut self) {
        let still_last =
            self.mirror.queue.len() == 1 && self.mirror.current_entry_id == self.autoplay_seed;
        if !self.autoplay_applies() || !still_last {
            return; // someone queued something meanwhile, or moved on
        }
        let Some(track) = self.autoplay_next.pop_front() else {
            debug!("Autoplay: the radio list is empty");
            return;
        };
        // The last song may have finished while the app was asked (a short
        // one, or hosting began near its end): then go on to the new one.
        let ended = self.last_song_ended();
        let entry = QueueEntry {
            entry_id: format!("{}{}", activity::AUTOPLAY_ENTRY_PREFIX, Uuid::new_v4()),
            track,
            added_by: None,
        };
        info!(title = %entry.track.title, "Autoplay: adding a song after the last");
        let entry_id = entry.entry_id.clone();
        self.autoplay_added.insert(entry_id.clone());
        if let Err(error) = self
            .submit_own(SessionOperation::QueueInsert { entry, index: 1 })
            .await
        {
            debug!(%error, "Autoplay: adding the song failed");
            return;
        }
        if ended {
            if let Err(error) = self
                .submit_own(SessionOperation::PlaybackAdvance {
                    target_entry_id: entry_id,
                    position_ms: 0,
                    is_playing: true,
                })
                .await
            {
                debug!(%error, "Autoplay: moving on to the added song failed");
            }
        }
    }

    /// The user switched autoplay on or off, in their music app or in
    /// Attune. Off while
    /// they host, the songs autoplay added that haven't started leave the
    /// queue; on, the last song's radio is asked for.
    async fn on_autoplay_setting(&mut self, enabled: bool) {
        if self.autoplay == enabled {
            return;
        }
        self.autoplay = enabled;
        self.autoplay_seed = None;
        self.autoplay_next.clear();
        if !enabled && self.is_host() {
            let upcoming: Vec<String> = self
                .mirror
                .queue
                .iter()
                .skip(1)
                .filter(|entry| self.autoplay_added.contains(&entry.entry_id))
                .map(|entry| entry.entry_id.clone())
                .collect();
            for entry_id in upcoming {
                if let Err(error) = self
                    .submit_own(SessionOperation::QueueRemove { entry_id })
                    .await
                {
                    debug!(%error, "Autoplay: removing an added song failed");
                }
            }
        }
        self.publish();
    }

    /// The music app played a song of its own after the session's last
    /// one (its autoplay), and the adapter paused it. Put the session's
    /// song back as an app with autoplay off shows it: ended, paused. The
    /// session pauses there too if it still plays.
    async fn on_own_autoplay(&mut self) {
        if self.sync != SyncState::Synced || self.mirror.queue.is_empty() {
            return; // not following: what the app plays is the user's
        }
        let mut state = state::at_time(&self.mirror, self.server_now());
        let ended = self
            .target_duration_of_current()
            .is_some_and(|duration| state.playback.position_ms + SONG_END_SLACK_MS >= duration);
        debug!(
            ended,
            "The music app's own autoplay took over; putting the session back"
        );
        if ended && state.playback.is_playing {
            state.playback.is_playing = false;
            if self.can_control() {
                let pause = SessionOperation::PlaybackSetPlaying { is_playing: false };
                if let Err(error) = self.submit_own(pause).await {
                    debug!(%error, "Pausing the ended session failed");
                }
            }
        }
        state.playback.position_captured_at_ms = now_ms();
        let mut snapshot = SessionSnapshot {
            protocol_version: PROTOCOL_VERSION,
            session_id: self.session_id.clone(),
            revision: self.applied,
            updated_at_ms: self.server_now(),
            state,
        };
        self.with_found(&mut snapshot.state.queue);
        match self.bridge.apply_snapshot(&snapshot).await {
            Ok(outcome) => {
                self.unavailable = outcome.unavailable_entry_ids.into_iter().collect();
            }
            Err(error) => {
                debug!(%error, "Putting the session's song back failed; resyncing");
                self.resync().await;
            }
        }
    }

    /// The session stopped at the end of its current song: paused within
    /// the last few seconds of it, as the apps leave it when the queue ends.
    fn last_song_ended(&self) -> bool {
        let Some(duration) = self.target_duration_of_current() else {
            return false;
        };
        !self.mirror.playback.is_playing
            && state::position_at(&self.mirror, self.server_now()) + SONG_END_SLACK_MS >= duration
    }

    /// The provider can't follow for a while (an advertisement), or can
    /// again. The session goes on meanwhile: step out, and rejoin after.
    /// Someone who stepped out themselves stays out.
    async fn on_interruption(&mut self, interruption: Interruption) {
        if interruption.active {
            if matches!(self.sync, SyncState::SteppedOut | SyncState::Ended) {
                return;
            }
            info!(session_id = %self.session_id, "The music client was interrupted; stepping out");
            self.interrupted = true;
            self.interruption_ends = interruption.reason != "preview";
            self.notify(Notice::Interrupted {
                reason: interruption.reason,
            });
            self.step_out().await;
        } else if std::mem::take(&mut self.interrupted) {
            info!(session_id = %self.session_id, "The interruption is over; rejoining");
            self.resync().await;
        }
    }

    /// The music app may be interrupted already when a session starts or is
    /// loaded again, and only reports changes. Seen live (2026-12-30):
    /// rejoining during an advertisement, SoundCloud was on "another song"
    /// and loaded the session again every few seconds.
    async fn note_interruption(&mut self) {
        match self.bridge.interruption().await {
            Ok(Some(interruption)) if interruption.active => {
                self.on_interruption(interruption).await;
            }
            Ok(_) => {}
            Err(error) => debug!(%error, "Could not ask whether the music app is interrupted"),
        }
    }

    async fn step_out(&mut self) {
        if self.sync == SyncState::Reconnecting {
            self.stepped_out_before_reconnect = true;
            return;
        }
        self.set_sync(SyncState::SteppedOut).await;
    }

    /// Fetch and apply the session's current state.
    ///
    /// Boxed because it is reachable from itself (apply_snapshot -> drain ->
    /// resync), and an async fn can't contain its own future.
    fn resync(&mut self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            if self.sync == SyncState::Reconnecting {
                // Rejoining delivers a snapshot anyway.
                self.stepped_out_before_reconnect = false;
                return;
            }
            if !self.set_sync(SyncState::Resyncing).await {
                return;
            }
            match self.client().request_snapshot().await {
                Ok(snapshot) => {
                    self.apply_snapshot(snapshot).await;
                    self.note_interruption().await;
                }
                // A dropped connection reconnects and delivers a snapshot.
                Err(Error::TransportClosed) => {}
                Err(error) => {
                    warn!(%error, "Could not fetch a snapshot");
                    self.fail(error).await;
                }
            }
        })
    }

    /// Loading the session failed: show it (once, not for every retry) and
    /// try again later.
    async fn fail(&mut self, error: Error) {
        let failures = self.failed.map_or(0, |(_, failures)| failures);
        self.failed = Some((Instant::now(), failures.saturating_add(1)));
        if failures == 0 {
            self.notify(Notice::Desynchronized {
                message: error.to_string(),
            });
        }
        self.set_sync(SyncState::Error).await;
    }

    /// Nothing else leads out of an error. Seen live (2026-12-30): a server
    /// that answered too late, but on the same connection, and Spotify not
    /// showing a queue in time left each out of the session for good. Loading
    /// it once more helped.
    async fn recover(&mut self) {
        let Some((at, failures)) = self.failed else {
            return;
        };
        let wait = RECOVER_AFTER
            .saturating_mul(1 << (failures - 1).min(8))
            .min(RECOVER_AFTER_MAX);
        if self.sync == SyncState::Error && at.elapsed() >= wait {
            self.resync().await;
        }
    }

    // -----------------------------------------------------------------------
    // Snapshots
    // -----------------------------------------------------------------------

    /// Whether the provider already shows `state` closely enough that
    /// reloading it would only interrupt playback.
    async fn provider_matches(&self, target: &SessionMusicState) -> bool {
        let Ok(local) = self.bridge.get_state().await else {
            return false;
        };
        let local_now = now_ms();
        let server_now = self.clock().server_time(local_now);
        let expected: Vec<&str> = queue_ids(target)
            .into_iter()
            .filter(|id| !self.lacks(id))
            .collect();
        queue_ids(&local) == expected
            && local.current_entry_id == target.current_entry_id
            && local.playback.is_playing == target.playback.is_playing
            && state::position_at(&local, local_now)
                .abs_diff(state::position_at(target, server_now))
                <= state::POSITION_TOLERANCE_MS
    }

    async fn apply_snapshot(&mut self, snapshot: SessionSnapshot) {
        let from_resync = self.sync == SyncState::Resyncing;
        self.mirror = snapshot.state.clone();
        self.applied = snapshot.revision;
        let revision = snapshot.revision;
        self.pending.retain(|sequence, _| *sequence > revision);
        self.set_sync(SyncState::Resyncing).await;
        self.reset_deferral();

        if self.mirror.queue.is_empty() {
            // Nothing to play. Adapters can't safely unload the active track,
            // so just stop.
            let _ = self.bridge.apply_operation(&pause()).await;
            self.unavailable.clear();
            self.set_sync(SyncState::Synced).await;
        } else if self.provider_matches(&self.mirror.clone()).await {
            debug!("Provider already matches the snapshot");
            self.set_sync(SyncState::Synced).await;
        } else {
            // Adapters apply the position as given, so give the current one,
            // stamped with the local clock.
            let mut current = snapshot.clone();
            let local_now = now_ms();
            current.state = state::at_time(&snapshot.state, self.clock().server_time(local_now));
            current.state.playback.position_captured_at_ms = local_now;
            self.learn_service().await;
            self.with_found(&mut current.state.queue);
            current.state.queue = self.defer_long_tail(current.state.queue, 0).await;
            match self.bridge.apply_snapshot(&current).await {
                Ok(outcome) => {
                    self.unavailable = outcome.unavailable_entry_ids.into_iter().collect();
                    self.set_sync(SyncState::Synced).await;
                }
                Err(Error::TrackUnavailable { entry_ids, .. }) => {
                    self.unavailable = entry_ids.into_iter().collect();
                    let current = self.mirror.current_entry_id.clone();
                    self.wait_for_next_song(current).await;
                }
                Err(error) => {
                    warn!(%error, "Applying the session state failed");
                    self.fail(error).await;
                }
            }
        }

        if from_resync && self.sync == SyncState::Synced {
            self.notify(Notice::Resynced);
        }
        self.report_unavailable().await;
        self.drain().await;
    }

    async fn wait_for_next_song(&mut self, entry_id: Option<String>) {
        if !self.set_sync(SyncState::WaitingForNextSong).await {
            return;
        }
        self.waiting_for = entry_id;
        let title = self
            .mirror
            .queue
            .first()
            .map(|entry| entry.track.title.clone())
            .unwrap_or_default();
        info!(session_id = %self.session_id, "Current song unavailable here; waiting for the next one");
        self.notify(Notice::SongUnavailable { title });
        // Don't keep playing something else while the others hear this song.
        let _ = self.bridge.apply_operation(&pause()).await;
    }

    /// While waiting out a song this provider can't play: once the
    /// session's clock is past its end and nobody who can play it moved
    /// on, move on as its end would have. Otherwise one client going quiet
    /// holds everyone (seen live 2026-12-09: the host, the only one who
    /// could play the song, stopped following; the others waited 8 minutes
    /// until someone removed it). The server takes a song end from anyone.
    async fn end_overdue_song(&mut self) {
        if self.sync != SyncState::WaitingForNextSong
            || self.mirror.current_entry_id != self.waiting_for
            || !self.mirror.playback.is_playing
        {
            return;
        }
        let (Some(current), Some(duration)) = (
            self.mirror.current_entry_id.clone(),
            self.target_duration_of_current(),
        ) else {
            return;
        };
        if state::position_at(&self.mirror, self.server_now()) < duration {
            self.overdue_since = None;
            return;
        }
        let since = match &self.overdue_since {
            Some((entry_id, at)) if *entry_id == current => *at,
            _ => {
                let now = Instant::now();
                self.overdue_since = Some((current.clone(), now));
                now
            }
        };
        if since.elapsed() < OVERDUE_GRACE {
            return;
        }
        if self
            .overdue_attempt
            .is_some_and(|at| at.elapsed() < OVERDUE_RETRY)
        {
            return;
        }
        let operation = if self.mirror.repeat == RepeatMode::One {
            // Repeat one: the song starting over is how it ends.
            SessionOperation::PlaybackSeek {
                entry_id: current,
                position_ms: 0,
            }
        } else if let Some(next) = self.mirror.queue.get(1) {
            SessionOperation::PlaybackAdvance {
                target_entry_id: next.entry_id.clone(),
                position_ms: 0,
                is_playing: true,
            }
        } else {
            return; // the last song: nothing to move on to
        };
        self.overdue_attempt = Some(Instant::now());
        info!(session_id = %self.session_id, "The song is over and nobody moved on; moving on");
        if self.submit_local(operation).await
            && self.sync == SyncState::WaitingForNextSong
            && self.mirror.current_entry_id != self.waiting_for
        {
            info!(session_id = %self.session_id, "Session moved on; rejoining");
            self.resync().await;
        }
    }

    // -----------------------------------------------------------------------
    // Session events
    // -----------------------------------------------------------------------

    async fn on_session_event(&mut self, event: SessionEvent) -> Flow {
        match event {
            SessionEvent::RemoteOperation {
                sequence,
                origin_client_id,
                operation,
                accepted_at_ms,
            } => {
                // Reported as it arrives, not once applied: a pause shows
                // the moment it's known.
                if sequence > self.applied {
                    let by = origin_client_id.as_deref().map(|id| {
                        self.display_name(id)
                            .unwrap_or_else(|| "Someone".to_owned())
                    });
                    let ending = self.song_is_ending();
                    if let Some(done) =
                        activity::from_operation(&operation, by, &self.mirror, ending)
                    {
                        self.report(done);
                    }
                    self.pending
                        .insert(sequence, Pending::Remote(operation, accepted_at_ms));
                }
                self.drain().await;
            }
            // One a snapshot has covered since is no gap any more.
            SessionEvent::SequenceGap { received, .. } if received <= self.applied => {}
            SessionEvent::SequenceGap { .. } => self.resync().await,
            SessionEvent::Participants(participants) => {
                if self.participants_known {
                    let own = self.client.client_id().to_owned();
                    for change in
                        activity::participant_changes(&self.participants, &participants, &own)
                    {
                        self.report(change);
                    }
                }
                self.participants_known = true;
                self.participants = participants;
                self.publish();
            }
            SessionEvent::FoundTracks(tracks) => self.note_found(tracks),
            SessionEvent::Control(control) => {
                let new_host = self
                    .control
                    .as_ref()
                    .is_some_and(|before| before.host_client_id != control.host_client_id);
                if new_host {
                    let you = control.host_client_id == self.client.client_id();
                    let name = self
                        .display_name(&control.host_client_id)
                        .unwrap_or_else(|| "Someone".to_owned());
                    self.report(Activity::NewHost { name, you });
                }
                self.control = Some(control);
                // Just became host, perhaps: the session follows our rule.
                self.apply_own_rule().await;
                self.publish();
            }
            SessionEvent::Reconnecting { .. } => {
                if self.sync != SyncState::Reconnecting {
                    self.stepped_out_before_reconnect = self.sync == SyncState::SteppedOut;
                    self.reported_status = None; // the server marks us disconnected
                    self.set_sync(SyncState::Reconnecting).await;
                }
            }
            SessionEvent::Rejoined { snapshot, found } => {
                // The server forgot nothing, but resend everything we report.
                self.reported_unavailable = None;
                self.note_found(found);
                if self.stepped_out_before_reconnect {
                    self.mirror = snapshot.state;
                    self.applied = snapshot.revision;
                    self.pending.clear();
                    self.set_sync(SyncState::SteppedOut).await;
                    self.report_unavailable().await;
                } else {
                    self.set_sync(SyncState::Resyncing).await;
                    self.apply_snapshot(snapshot).await;
                }
            }
            SessionEvent::ServerError { message, .. } => {
                self.notify(Notice::ServerError { message })
            }
            SessionEvent::Closed { reason } => {
                let reason = match reason {
                    CloseReason::Left => "left",
                    CloseReason::ClientClosed => "closed",
                    CloseReason::SessionEnded => "the session no longer exists",
                    CloseReason::Removed => "removed",
                };
                self.notify(Notice::Ended {
                    reason: reason.to_owned(),
                });
                return Flow::Stop;
            }
        }
        Flow::Continue
    }

    /// Apply buffered changes that are next in sequence.
    async fn drain(&mut self) {
        if self.pending.len() > MAX_PENDING {
            warn!(pending = self.pending.len(), "Too far behind; resyncing");
            self.pending.clear();
            self.resync().await;
            return;
        }
        let mut paused = false;
        while let Some(change) = self.pending.remove(&(self.applied + 1)) {
            let sequence = self.applied + 1;
            let (operation, at, remote) = match change {
                Pending::Own(operation, at) => (operation, at, false),
                Pending::Remote(operation, at) => (operation, at, true),
            };
            paused |= matches!(
                operation,
                SessionOperation::PlaybackSetPlaying { is_playing: false }
            );
            // A move that changes nothing (older servers and clients pass
            // them on) isn't worth reloading a provider's queue for.
            let unchanged = matches!(operation, SessionOperation::QueueMove { .. })
                && state::is_noop(&self.mirror, &operation, at);
            match state::apply(&self.mirror, &operation, at) {
                Ok(next) => self.mirror = next,
                Err(error) => {
                    // Server and client apply the same rules; this means our
                    // mirror is wrong. Start over from a snapshot.
                    warn!(%error, sequence, "Accepted change does not apply to the mirror");
                    self.resync().await;
                    return;
                }
            }
            self.applied = sequence;
            debug!(sequence, remote, operation = %operation_summary(&operation), "Session change");
            if remote && !unchanged {
                self.follow(&operation, at).await;
            }
        }
        if self.sync == SyncState::Synced {
            self.ensure_current_playable().await;
            if paused {
                self.align_paused_position().await;
            }
        }
        self.report_unavailable().await;
        self.refresh_local_covers(false).await;
        self.publish();
    }

    /// The session plays, but the provider sits paused on its song and
    /// reported no pause. A user's pause is published (and pauses the
    /// session) or undone; this is a start that didn't take. Seen live
    /// (2026-11-18): a hidden TIDAL loaded the next song for someone's
    /// Next, its start timed out without a word, and it stayed silent,
    /// shown in sync, until the song after.
    ///
    /// Or the session is paused and the provider plays: seen live
    /// (2026-12-30) when someone pressed play again while a pause was still
    /// being applied to Spotify, so the press wasn't reported.
    async fn start_or_pause_with_session(&mut self) {
        if self.drift.wrong_playing_readings < DRIFT_READINGS {
            return;
        }
        if self.drift.entry_id != self.mirror.current_entry_id {
            self.drift.entry_id = self.mirror.current_entry_id.clone();
            self.drift.catch_ups = 0;
        }
        let due = self.drift.catch_ups < MAX_CATCH_UPS_PER_SONG
            && self
                .drift
                .last_catch_up
                .is_none_or(|at| at.elapsed() >= CATCH_UP_EVERY);
        let Some(entry_id) = self.mirror.current_entry_id.clone() else {
            return;
        };
        if !due {
            return;
        }
        self.drift.catch_ups += 1;
        self.drift.last_catch_up = Some(Instant::now());
        self.drift.wrong_playing_readings = 0;
        self.drift.last = None;
        let is_playing = self.mirror.playback.is_playing;
        let set_playing = SessionOperation::PlaybackSetPlaying { is_playing };
        if !is_playing {
            info!(session_id = %self.session_id, "The music app plays in a paused session; pausing it");
            if let Err(error) = self.bridge.apply_operation(&set_playing).await {
                debug!(%error, "Could not pause the music app");
            }
            return self.align_paused_position().await;
        }
        info!(session_id = %self.session_id, "The music app stopped by itself; starting it again");
        let position_ms = state::position_at(&self.mirror, self.server_now());
        let started = async {
            self.bridge
                .apply_operation(&SessionOperation::PlaybackSeek {
                    entry_id,
                    position_ms,
                })
                .await?;
            self.bridge.apply_operation(&set_playing).await
        };
        if let Err(error) = started.await {
            debug!(%error, "Could not start the music app again");
        }
    }

    /// The provider stays on another song and reported nothing. Seen live
    /// (2026-12-10): after a start that failed, TIDAL played songs of its
    /// own for minutes, shown in sync, until someone's Next failed.
    async fn resync_if_elsewhere(&mut self) {
        self.drift.right_song_readings = 0;
        self.drift.wrong_song_readings += 1;
        if self.drift.wrong_song_readings < WRONG_SONG_READINGS {
            return;
        }
        self.drift.wrong_song_readings = 0;
        let Some(entry_id) = self.mirror.current_entry_id.clone() else {
            return;
        };
        // More than once: seen live (2026-12-30), a second Next lost to
        // someone's pause right after the first left TIDAL on another song
        // for a minute.
        let reloads = match self.reloaded_for.take() {
            Some((song, reloads)) if song == entry_id => reloads,
            _ => 0,
        };
        self.reloaded_for = Some((entry_id, (reloads + 1).min(MAX_RELOADS_PER_SONG)));
        if reloads >= MAX_RELOADS_PER_SONG {
            return;
        }
        info!(session_id = %self.session_id, "The music app is on another song; loading the session again");
        self.resync().await;
    }

    /// After a pause: put the provider where the session paused.
    ///
    /// `playback.setPlaying` carries no position; the server takes it as of
    /// when it accepts the pause, while every app (the one that paused
    /// too) stops wherever its player is. Seen live (2026-11-18): each
    /// pause and play left TIDAL 0.1–0.3 s further behind and Spotify
    /// further ahead, 2.3 s apart after four, unnoticed below the 2 s
    /// drift tolerance. A seek while paused can't be heard.
    async fn align_paused_position(&mut self) {
        if self.mirror.playback.is_playing {
            return;
        }
        let Some(entry_id) = self.mirror.current_entry_id.clone() else {
            return;
        };
        let Ok(local) = self.bridge.get_state().await else {
            return;
        };
        if local.current_entry_id.as_ref() != Some(&entry_id) {
            return;
        }
        let session = self.mirror.playback.position_ms;
        let here = state::position_at(&local, now_ms());
        if !local.playback.is_playing && here.abs_diff(session) <= PAUSE_ALIGN_TOLERANCE_MS {
            return;
        }
        debug!(
            off_by_ms = here as i64 - session as i64,
            "Moving to where the session paused"
        );
        if let Err(error) = self
            .bridge
            .apply_operation(&SessionOperation::PlaybackSeek {
                entry_id,
                position_ms: session,
            })
            .await
        {
            debug!(%error, "Could not move to where the session paused");
        }
    }

    /// Bring the provider along for one remote change (already in the
    /// mirror), accepted by the server at `accepted_at_ms`.
    async fn follow(&mut self, operation: &SessionOperation, accepted_at_ms: u64) {
        // Repeat lives in the session only; providers keep theirs off.
        if matches!(operation, SessionOperation::PlaybackSetRepeat { .. }) {
            return;
        }
        // Someone's song ended and started over. This provider may have
        // moved on already (and dropped the song): load the state back.
        if self.sync == SyncState::Synced && self.is_repeat_restart(operation) {
            self.reapply().await;
            self.started_over = Some(Instant::now());
            return;
        }
        match self.sync {
            SyncState::Synced => {}
            SyncState::WaitingForNextSong => {
                if self.mirror.current_entry_id != self.waiting_for {
                    info!(session_id = %self.session_id, "Session moved on; rejoining");
                    self.resync().await;
                }
                return;
            }
            _ => return, // mirror only
        }

        let current = self.mirror.current_entry_id.clone();
        if current
            .as_ref()
            .is_some_and(|id| self.unavailable.contains(id))
        {
            self.wait_for_next_song(current).await;
            return;
        }
        // A new list is deferred afresh. So is a song the provider hasn't
        // loaded yet becoming current: everything is loaded around it.
        let current_deferred = current
            .as_ref()
            .is_some_and(|id| self.deferred.contains(id));
        let replaces = matches!(operation, SessionOperation::QueueReplace { .. });
        if replaces || current_deferred {
            self.reset_deferral();
        }
        let operation = if current_deferred && !replaces {
            Some(self.provider_queue_replace(Some(ReplacePlayback {
                position_ms: state::position_at(&self.mirror, accepted_at_ms),
                is_playing: self.mirror.playback.is_playing,
            })))
        } else {
            self.provider_operation(operation)
        };
        let Some(operation) = operation else {
            return;
        };
        let operation = match operation {
            SessionOperation::QueueReplace {
                entries,
                current_entry_id,
                playback,
            } => {
                let start = current_entry_id
                    .as_deref()
                    .and_then(|id| entries.iter().position(|entry| entry.entry_id == id))
                    .unwrap_or(0);
                SessionOperation::QueueReplace {
                    entries: self.defer_long_tail(entries, start).await,
                    current_entry_id,
                    playback,
                }
            }
            other => other,
        };
        let in_transit = self.server_now().saturating_sub(accepted_at_ms);
        let operation = shift_position(
            &operation,
            self.mirror.playback.is_playing,
            in_transit,
            self.target_duration(&operation),
        );
        let operation = self.with_found_in(operation);
        match self.bridge.apply_operation(&operation).await {
            Ok(outcome) => self.unavailable.extend(outcome.unavailable_entry_ids),
            Err(Error::TrackUnavailable { entry_ids, .. }) => {
                self.unavailable.extend(entry_ids);
                self.wait_for_next_song(current).await;
            }
            Err(error) => {
                // Loading the whole state doesn't depend on what the
                // provider has now; if that fails too, it says so.
                warn!(%error, "Applying a remote change failed; resyncing");
                self.resync().await;
            }
        }
    }

    /// The operation to give the provider for a remote change, given that
    /// its queue lacks the unavailable entries. `None` if it doesn't concern
    /// the provider at all.
    fn provider_operation(&self, operation: &SessionOperation) -> Option<SessionOperation> {
        let unavailable = |id: &String| self.lacks(id);
        match operation {
            SessionOperation::QueueRemove { entry_id }
            | SessionOperation::QueueMove { entry_id, .. }
                if unavailable(entry_id) =>
            {
                None
            }
            SessionOperation::QueueInsert { entry, .. } if unavailable(&entry.entry_id) => None,
            // Session indices count entries the provider doesn't have.
            // Translate to the provider's queue rather than replacing it,
            // which would restart the current track (verified live on TIDAL).
            SessionOperation::QueueInsert { entry, .. } if self.has_missing() => Some(
                self.provider_index(&entry.entry_id)
                    .map(|index| SessionOperation::QueueInsert {
                        entry: entry.clone(),
                        index,
                    })
                    .unwrap_or_else(|| self.provider_queue_replace(None)),
            ),
            SessionOperation::QueueMove { entry_id, .. } if self.has_missing() => Some(
                self.provider_index(entry_id)
                    .map(|to_index| SessionOperation::QueueMove {
                        entry_id: entry_id.clone(),
                        to_index,
                    })
                    .unwrap_or_else(|| self.provider_queue_replace(None)),
            ),
            // Don't make the provider search again for entries it can't find.
            SessionOperation::QueueReplace { playback, .. } if self.has_missing() => {
                Some(self.provider_queue_replace(*playback))
            }
            other => Some(other.clone()),
        }
    }

    /// Whether the provider's queue leaves `entry_id` out: it can't find it,
    /// or it is still being looked up.
    fn lacks(&self, entry_id: &str) -> bool {
        self.unavailable.contains(entry_id) || self.deferred.contains(entry_id)
    }

    fn has_missing(&self) -> bool {
        !self.unavailable.is_empty() || !self.deferred.is_empty()
    }

    fn missing_here(&self) -> HashSet<String> {
        self.unavailable.union(&self.deferred).cloned().collect()
    }

    /// Forget a deferral; a lookup still running for it is ignored.
    fn reset_deferral(&mut self) {
        self.deferral += 1;
        self.deferred.clear();
    }

    /// Of the entries after `entries[start]` (the current one), keep those
    /// the provider already has and the first [`LOAD_NOW`] it doesn't, and
    /// look the others up in the background. They are added when that is
    /// done (`on_prefetched`); meanwhile the provider follows every other
    /// change. Returns the entries to load now.
    async fn defer_long_tail(&mut self, entries: Vec<QueueEntry>, start: usize) -> Vec<QueueEntry> {
        if entries.len() <= start + 1 + LOAD_NOW {
            return entries;
        }
        let known: HashSet<String> = match self.bridge.get_state().await {
            Ok(local) => local
                .queue
                .into_iter()
                .map(|entry| entry.entry_id)
                .collect(),
            Err(_) => HashSet::new(),
        };
        let mut now = Vec::with_capacity(start + 1 + LOAD_NOW);
        let mut later = Vec::new();
        let mut new_songs = 0;
        for (index, entry) in entries.into_iter().enumerate() {
            if index <= start
                || known.contains(&entry.entry_id)
                || self.unavailable.contains(&entry.entry_id)
            {
                now.push(entry);
            } else if new_songs < LOAD_NOW {
                new_songs += 1;
                now.push(entry);
            } else {
                later.push(entry);
            }
        }
        if later.is_empty() {
            return now;
        }
        debug!(
            now = now.len(),
            later = later.len(),
            "Loading the rest of a long list in the background"
        );
        self.deferred = later.iter().map(|entry| entry.entry_id.clone()).collect();
        let deferral = self.deferral;
        let bridge = self.bridge.clone();
        let done = self.prefetched_tx.clone();
        tokio::spawn(async move {
            let outcome = bridge.prefetch(later).await;
            let _ = done.send((deferral, outcome));
        });
        now
    }

    /// The background lookup for a deferral is done: add its songs.
    async fn on_prefetched(&mut self, deferral: u64, outcome: Result<ApplyOutcome>) {
        if deferral != self.deferral || self.deferred.is_empty() {
            return; // a newer list or a resync took over
        }
        match outcome {
            Ok(outcome) => self.unavailable.extend(outcome.unavailable_entry_ids),
            // The provider then looks them up while adding them.
            Err(error) => warn!(%error, "Looking up the rest of the list failed"),
        }
        self.deferred.clear();
        if self.sync == SyncState::Synced {
            // Same current song: the provider only adds to its queue.
            let operation = self.with_found_in(self.provider_queue_replace(None));
            match self.bridge.apply_operation(&operation).await {
                Ok(outcome) => self.unavailable.extend(outcome.unavailable_entry_ids),
                Err(Error::TrackUnavailable { entry_ids, .. }) => {
                    self.unavailable.extend(entry_ids);
                    let current = self.mirror.current_entry_id.clone();
                    self.wait_for_next_song(current).await;
                }
                Err(error) => {
                    warn!(%error, "Adding the rest of the list failed");
                    self.fail(error).await;
                }
            }
        }
        // Otherwise the next resync loads everything.
        self.report_unavailable().await;
        self.refresh_local_covers(true).await;
        self.publish();
    }

    /// Position of `entry_id` in the provider's queue: the number of entries
    /// before it in the (already updated) mirror that the provider has.
    fn provider_index(&self, entry_id: &str) -> Option<usize> {
        let position = self
            .mirror
            .queue
            .iter()
            .position(|entry| entry.entry_id == entry_id)?;
        Some(
            self.mirror.queue[..position]
                .iter()
                .filter(|entry| !self.lacks(&entry.entry_id))
                .count(),
        )
    }

    fn provider_queue_replace(&self, playback: Option<ReplacePlayback>) -> SessionOperation {
        SessionOperation::QueueReplace {
            entries: self
                .mirror
                .queue
                .iter()
                .filter(|entry| !self.lacks(&entry.entry_id))
                .cloned()
                .collect(),
            current_entry_id: self.mirror.current_entry_id.clone(),
            playback,
        }
    }

    async fn ensure_current_playable(&mut self) {
        let current = self.mirror.current_entry_id.clone();
        if current
            .as_ref()
            .is_some_and(|id| self.unavailable.contains(id))
        {
            self.wait_for_next_song(current).await;
        }
    }

    // -----------------------------------------------------------------------
    // Local changes
    // -----------------------------------------------------------------------

    async fn on_local(&mut self, operation: SessionOperation) {
        // During an advertisement only playback is out of the user's hands:
        // the song they started, or queued, is still for the session. The
        // rejoin afterwards would undo it (seen live: a song started on a
        // free account begins with an advertisement, and was lost).
        let in_interruption =
            self.interrupted && self.sync == SyncState::SteppedOut && changes_queue(&operation);
        if self.sync != SyncState::Synced && !in_interruption {
            return; // not following: local changes stay local
        }
        // Translate first: the provider's view lacks the entries it couldn't
        // find, so its echo of a remote change only matches the session once
        // they are put back (verified live).
        let operation = match self.for_empty_session(operation).await {
            Some(operation) => operation,
            None => return,
        };
        let operation = self.session_operation(operation);
        if state::is_noop(&self.mirror, &operation, self.server_now()) {
            debug!("Dropping a local change that matches the session (echo)");
            return;
        }
        // An entry the session already has (published with the provider's
        // whole queue, see `for_empty_session`) can't be inserted again;
        // the server would refuse it and the refusal cost a resync.
        if let SessionOperation::QueueInsert { entry, .. } = &operation {
            if self
                .mirror
                .queue
                .iter()
                .any(|e| e.entry_id == entry.entry_id)
            {
                debug!("Dropping a local insert of an entry the session has");
                return;
            }
        }
        // A song finishing moves on in every app; anything else is a change
        // someone made.
        let ends_song =
            matches!(operation, SessionOperation::PlaybackAdvance { .. }) && self.song_is_ending();
        if ends_song && self.mirror.repeat == RepeatMode::One {
            self.restart_current().await;
            return;
        }
        if self.is_late_song_end(&operation).await {
            debug!("Dropping the end of a song that has started over since");
            return;
        }
        if !ends_song && !self.can_control() {
            if in_interruption {
                self.notify_not_allowed(); // the rejoin puts the queue back
            } else {
                self.refuse_local(&operation).await;
            }
            return;
        }
        let operation = self.with_actual_playback(operation).await;
        self.submit_local(operation).await;
    }

    /// While the session has nothing to play, what the provider plays
    /// becomes its queue. A provider that joined an empty session keeps
    /// its own queue, so its later changes (inserts, a play) refer to songs
    /// the session doesn't have: the server refused each, and each refusal
    /// resynced to the empty session, which pauses (verified live: Spotify
    /// starting a playlist was paused five times in a row and nothing was
    /// shared). `None`: nothing to publish.
    async fn for_empty_session(&self, operation: SessionOperation) -> Option<SessionOperation> {
        if !self.mirror.queue.is_empty()
            || matches!(operation, SessionOperation::QueueReplace { .. })
        {
            return Some(operation);
        }
        let local = self.bridge.get_state().await.ok()?;
        if local.queue.is_empty() {
            return None;
        }
        let mut entries = local.queue;
        entries.truncate(state::MAX_QUEUE_ENTRIES);
        let current_entry_id = local
            .current_entry_id
            .filter(|id| entries.iter().any(|entry| &entry.entry_id == id));
        Some(SessionOperation::QueueReplace {
            entries,
            current_entry_id,
            playback: None, // filled in by `with_actual_playback`
        })
    }

    /// A replace that changes the current song carries where the provider
    /// really is in it (protocol 2). Without it the session starts the song
    /// at 0, playing, but Spotify resumes an album or playlist part-way
    /// (verified live: 48 s and 164 s in), and a provider sharing its queue
    /// into an empty session may be paused. The others then played that far
    /// behind, and the next resync threw this provider back to the
    /// session's position, which sounds like the song restarting. (A seek
    /// sent after the replace reached the others only once they had looked
    /// up the whole new list: 8 s for 50 songs on YouTube Music.)
    async fn with_actual_playback(&self, operation: SessionOperation) -> SessionOperation {
        let SessionOperation::QueueReplace {
            entries,
            current_entry_id,
            playback: None,
        } = operation
        else {
            return operation;
        };
        let new_current = current_entry_id
            .clone()
            .or_else(|| entries.first().map(|entry| entry.entry_id.clone()));
        let mut playback = None;
        if new_current.is_some() && new_current != self.mirror.current_entry_id {
            if let Ok(local) = self.bridge.get_state().await {
                if local.current_entry_id == new_current {
                    playback = Some(ReplacePlayback {
                        position_ms: state::position_at(&local, now_ms()),
                        is_playing: local.playback.is_playing,
                    });
                }
            }
        }
        SessionOperation::QueueReplace {
            entries,
            current_entry_id,
            playback,
        }
    }

    /// Submit a change made in the provider (already translated). Returns
    /// whether the server applied it.
    async fn submit_local(&mut self, operation: SessionOperation) -> bool {
        // The server takes the position as of when it accepts the change.
        let operation = shift_position(
            &operation,
            self.mirror.playback.is_playing,
            self.clock().one_way_ms(),
            self.target_duration(&operation),
        );

        let outcome = self
            .client()
            .submit_operation(operation.clone(), self.applied)
            .await;
        match outcome {
            Ok(SubmitOutcome::Applied {
                sequence,
                accepted_at_ms,
            }) => {
                self.pending
                    .insert(sequence, Pending::Own(operation, accepted_at_ms));
                self.drain().await;
                return true;
            }
            Ok(SubmitOutcome::Unchanged { .. }) => {}
            Ok(SubmitOutcome::Rejected { code, .. }) => {
                match code {
                    RejectCode::StaleQueue => self.notify(Notice::QueueEditUndone),
                    RejectCode::NotAllowed => self.notify_not_allowed(),
                    RejectCode::InvalidOperation => {}
                }
                // Either way the provider now differs from the session. In
                // an interruption the rejoin after it takes care of that.
                if self.sync != SyncState::SteppedOut {
                    self.resync().await;
                }
            }
            // Connection trouble: reconnecting delivers a snapshot.
            Err(error) => debug!(%error, "Submitting a local change failed"),
        }
        false
    }

    /// Turn a provider-reported change into the session change it means.
    fn session_operation(&self, operation: SessionOperation) -> SessionOperation {
        // The provider doesn't keep who queued what; take it from the
        // session, as the server will.
        let own_name = self
            .participants
            .iter()
            .find(|p| p.client_id == self.client.client_id())
            .map(|p| p.display_name.as_str());
        let operation = state::stamp_added_by(&self.mirror, operation, own_name);
        match operation {
            // The provider's queue lacks our unavailable entries; publishing
            // it as-is would delete them for everyone.
            SessionOperation::QueueReplace {
                entries,
                current_entry_id,
                playback,
            } => SessionOperation::QueueReplace {
                entries: state::reinsert_unavailable(
                    &entries,
                    &self.mirror.queue,
                    &self.missing_here(),
                ),
                current_entry_id,
                playback,
            },
            // A repeat press in the music app (adapters switch the app's
            // own back off) turns the session's repeat on or off.
            SessionOperation::PlaybackSetRepeat { .. } => SessionOperation::PlaybackSetRepeat {
                mode: match self.mirror.repeat {
                    RepeatMode::Off => RepeatMode::One,
                    RepeatMode::One => RepeatMode::Off,
                },
            },
            // The provider's queue can be longer than the session's: Spotify
            // shows more of the playlist it started from as songs end, and
            // reports each as an insert at its own end (seen live,
            // 2026-11-18, 6 songs beyond the session's). Past the session's
            // end the server refused it, and the resync that followed
            // didn't take the songs out of Spotify. Its end is the end.
            SessionOperation::QueueInsert { entry, index } if index > self.mirror.queue.len() => {
                SessionOperation::QueueInsert {
                    entry,
                    index: self.mirror.queue.len(),
                }
            }
            // At song end the provider skips straight to the next song it
            // has. For the session, the song that ended is followed by the
            // one we're missing; advance to that and let it play for others.
            SessionOperation::PlaybackAdvance {
                target_entry_id,
                position_ms,
                is_playing,
            } => {
                let skipped = self
                    .mirror
                    .queue
                    .iter()
                    .position(|entry| entry.entry_id == target_entry_id)
                    .filter(|index| *index > 1)
                    .map(|index| &self.mirror.queue[1..index])
                    .filter(|skipped| {
                        skipped
                            .iter()
                            .all(|entry| self.unavailable.contains(&entry.entry_id))
                    });
                match skipped {
                    Some(skipped) => SessionOperation::PlaybackAdvance {
                        target_entry_id: skipped[0].entry_id.clone(),
                        position_ms: 0,
                        is_playing,
                    },
                    None => SessionOperation::PlaybackAdvance {
                        target_entry_id,
                        position_ms,
                        is_playing,
                    },
                }
            }
            other => other,
        }
    }
}

/// A short description of a change for the debug log (a replace lists
/// only its size and current entry).
fn operation_summary(operation: &SessionOperation) -> String {
    let short = |id: &str| id.chars().take(8).collect::<String>();
    match operation {
        SessionOperation::QueueReplace {
            entries,
            current_entry_id,
            playback,
        } => format!(
            "queue.replace {} entries, current {:?}, playback {:?}",
            entries.len(),
            current_entry_id.as_deref().map(short),
            playback
        ),
        SessionOperation::QueueInsert { entry, index } => {
            format!("queue.insert {} at {index}", short(&entry.entry_id))
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn pause() -> SessionOperation {
    SessionOperation::PlaybackSetPlaying { is_playing: false }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seek(position_ms: u64) -> SessionOperation {
        SessionOperation::PlaybackSeek {
            entry_id: "e".to_owned(),
            position_ms,
        }
    }

    #[test]
    fn positions_move_on_only_while_playing() {
        assert_eq!(shift_position(&seek(1_000), true, 80, None), seek(1_080));
        assert_eq!(shift_position(&seek(1_000), false, 80, None), seek(1_000));

        let advance = |position_ms, is_playing| SessionOperation::PlaybackAdvance {
            target_entry_id: "e".to_owned(),
            position_ms,
            is_playing,
        };
        // An advance says itself whether playback runs from it.
        assert_eq!(
            shift_position(&advance(0, true), false, 50, None),
            advance(50, true)
        );
        assert_eq!(
            shift_position(&advance(0, false), true, 50, None),
            advance(0, false)
        );
        // Operations without a position are untouched.
        assert_eq!(shift_position(&pause(), true, 50, None), pause());
    }

    #[test]
    fn shifts_stay_within_the_track_and_the_catch_up_limit() {
        assert_eq!(
            shift_position(&seek(179_900), true, 500, Some(180_000)),
            seek(180_000)
        );
        assert_eq!(
            shift_position(&seek(0), true, 60_000, None),
            seek(MAX_CATCH_UP_MS)
        );
    }
}
