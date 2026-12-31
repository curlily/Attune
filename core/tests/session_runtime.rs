//! `SessionRuntime` with fake providers against the test peer (real coordinator).

mod support;

use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use attune_core::{
    Error, Result,
    bridge_controller::{ApplyOutcome, AutoplayChange, BridgeEvent, Interruption},
    network::{ReconnectPolicy, SessionClientConfig},
    protocol::{
        ParticipantStatus, QueueEntry, RepeatMode, SessionMusicState, SessionOperation as Op,
        SessionPlayback, SessionSnapshot, TrackDescriptor, state,
    },
    session::{Activity, Notice, ProviderBridge, QueueEdit, SessionRuntime, SyncState},
};
use support::TestServer;
use tokio::{sync::broadcast, time::timeout};

const WAIT: Duration = Duration::from_secs(5);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn entry(id: &str) -> QueueEntry {
    QueueEntry {
        entry_id: id.to_owned(),
        track: TrackDescriptor {
            title: format!("Song {id}"),
            artists: vec!["Artist".to_owned()],
            isrc: None,
            album: None,
            duration_ms: Some(200_000),
            cover_url: None,
            provider: None,
            provider_track_id: None,
        },
        added_by: None,
    }
}

fn music(ids: &[&str]) -> SessionMusicState {
    SessionMusicState {
        queue: ids.iter().map(|id| entry(id)).collect(),
        current_entry_id: ids.first().map(|id| (*id).to_owned()),
        playback: SessionPlayback {
            is_playing: true,
            position_ms: 0,
            position_captured_at_ms: now_ms(),
        },
        repeat: Default::default(),
    }
}

// ---------------------------------------------------------------------------
// Fake provider
// ---------------------------------------------------------------------------

/// Behaves like the adapters: loads what it can find, reports the rest,
/// refuses an unfindable current track without changing anything, and
/// emits local changes as `BridgeEvent::Operation`.
struct FakeProvider {
    state: Mutex<SessionMusicState>,
    missing_titles: Mutex<HashSet<String>>,
    /// This many calls from now on fail.
    fail_next: AtomicUsize,
    events: broadcast::Sender<BridgeEvent>,
    loads: Mutex<usize>,
    /// Operation types applied from the session, in order.
    applied: Mutex<Vec<String>>,
    /// prepare/restore calls, in order, with the settings passed around.
    session_settings: Mutex<Vec<String>>,
    /// Background lookups wait until this is set (when `hold_prefetch`).
    hold_prefetch: AtomicBool,
    /// Entry IDs looked up in the background, per call.
    prefetched: Mutex<Vec<Vec<String>>>,
    /// The art this provider shows for songs it loads: `https://<host>/<id>`.
    cover_host: Mutex<Option<String>>,
    /// Buffering: the position stands still (but it still says playing),
    /// until a seek or `stalled = false`.
    stalled: AtomicBool,
    /// A seek doesn't end the stall either (a connection too slow to keep up).
    hold_stall: AtomicBool,
    /// Acting as this service: songs it loads carry its own ID for them
    /// (`<service>:<entry>`, as if looked up), like the adapters'.
    service: Mutex<Option<String>>,
    /// Songs that arrived with an ID for this service already: (entry, ID).
    given_ids: Mutex<Vec<(String, String)>>,
    /// The user had the app's autoplay on before the session.
    autoplay: AtomicBool,
    /// What the app's autoplay would play next, best first.
    recommendations: Mutex<Vec<TrackDescriptor>>,
    /// Entries `recommend` was asked about, in order.
    recommended_for: Mutex<Vec<String>>,
    /// What Attune switched the app's autoplay to, in order.
    autoplay_set: Mutex<Vec<bool>>,
    /// What interrupts the music app now, by reason.
    interrupted_by: Mutex<Option<String>>,
}

impl FakeProvider {
    fn new(ids: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(music(ids)),
            missing_titles: Mutex::default(),
            fail_next: AtomicUsize::new(0),
            events: broadcast::channel(64).0,
            loads: Mutex::new(0),
            applied: Mutex::default(),
            session_settings: Mutex::default(),
            hold_prefetch: AtomicBool::new(false),
            prefetched: Mutex::default(),
            cover_host: Mutex::default(),
            stalled: AtomicBool::new(false),
            hold_stall: AtomicBool::new(false),
            service: Mutex::default(),
            given_ids: Mutex::default(),
            autoplay: AtomicBool::new(false),
            recommendations: Mutex::default(),
            recommended_for: Mutex::default(),
            autoplay_set: Mutex::default(),
            interrupted_by: Mutex::default(),
        })
    }

    /// The user had autoplay on; the app would play `ids`' songs next.
    fn autoplays(&self, ids: &[&str]) {
        self.autoplay.store(true, Ordering::SeqCst);
        *self.recommendations.lock().unwrap() = ids
            .iter()
            .map(|id| TrackDescriptor {
                provider: Some("Fake".to_owned()),
                provider_track_id: Some(format!("fake:{id}")),
                ..entry(id).track
            })
            .collect();
    }

    fn titles(&self) -> Vec<String> {
        self.snapshot()
            .queue
            .into_iter()
            .map(|e| e.track.title)
            .collect()
    }

    fn recommended_for(&self) -> Vec<String> {
        self.recommended_for.lock().unwrap().clone()
    }

    /// The music app's autoplay plays a song of its own after the queue
    /// ran out; the adapter paused it and says so.
    fn own_autoplay(&self) {
        {
            let mut state = self.state.lock().unwrap();
            state.queue = vec![entry("o1")];
            state.current_entry_id = Some("o1".to_owned());
            state.playback.is_playing = false;
            state.playback.position_ms = 0;
        }
        let _ = self.events.send(BridgeEvent::OwnAutoplay);
    }

    /// The user switches autoplay on or off in the music app.
    fn press_autoplay(&self, enabled: bool) {
        let _ = self
            .events
            .send(BridgeEvent::Autoplay(AutoplayChange { enabled }));
    }

    /// Act as `service`, its current songs queued from it.
    fn as_service(&self, service: &str) {
        *self.service.lock().unwrap() = Some(service.to_owned());
        for entry in &mut self.state.lock().unwrap().queue {
            entry.track.provider = Some(service.to_owned());
            entry.track.provider_track_id = Some(format!("{service}:{}", entry.entry_id));
        }
    }

    /// The player buffers: its position stops moving on, though it still
    /// says it is playing (as the adapters do while loading).
    fn stall(&self) {
        let mut state = self.state.lock().unwrap();
        *state = state::at_time(&state, now_ms());
        self.stalled.store(true, Ordering::SeqCst);
    }

    /// The connection recovers: the player plays on from where it stalled.
    fn recover(&self) {
        self.stalled.store(false, Ordering::SeqCst);
        self.state.lock().unwrap().playback.position_captured_at_ms = now_ms();
    }

    /// Where the player is now.
    fn position(&self) -> u64 {
        state::position_at(&self.snapshot(), now_ms())
    }

    fn seeks(&self) -> usize {
        self.applied
            .lock()
            .unwrap()
            .iter()
            .filter(|kind| *kind == "playback.seek")
            .count()
    }

    /// Describe songs with art of this provider's own from now on.
    fn covers_from(&self, host: &str) {
        *self.cover_host.lock().unwrap() = Some(host.to_owned());
        let mut state = self.state.lock().unwrap();
        for entry in &mut state.queue {
            entry.track.cover_url = Some(format!("https://{host}/{}", entry.entry_id));
        }
    }

    fn missing(&self, id: &str) {
        self.missing_titles
            .lock()
            .unwrap()
            .insert(format!("Song {id}"));
    }

    fn snapshot(&self) -> SessionMusicState {
        self.state.lock().unwrap().clone()
    }

    fn ids(&self) -> Vec<String> {
        self.snapshot()
            .queue
            .into_iter()
            .map(|e| e.entry_id)
            .collect()
    }

    fn current(&self) -> Option<String> {
        self.snapshot().current_entry_id
    }

    fn playing(&self) -> bool {
        self.snapshot().playback.is_playing
    }

    fn loads(&self) -> usize {
        *self.loads.lock().unwrap()
    }

    /// The user changes something in the music client.
    fn local(&self, operation: Op) {
        let next =
            state::apply(&self.snapshot(), &operation, now_ms()).expect("local change applies");
        *self.state.lock().unwrap() = next;
        let _ = self.events.send(BridgeEvent::Operation(operation));
    }

    /// The music client is taken over by an advertisement, or released.
    fn interruption(&self, active: bool) {
        self.interruption_by("advertisement", active);
    }

    fn interruption_by(&self, reason: &str, active: bool) {
        *self.interrupted_by.lock().unwrap() = active.then(|| reason.to_owned());
        let _ = self.events.send(BridgeEvent::Interruption(Interruption {
            active,
            reason: reason.to_owned(),
        }));
    }

    /// The music client reports a change without it being applied here.
    fn emit(&self, operation: Op) {
        let _ = self.events.send(BridgeEvent::Operation(operation));
    }

    fn take_failure(&self, method: &'static str) -> Result<()> {
        // One runtime calls a provider, one call at a time.
        if self.fail_next.load(Ordering::SeqCst) > 0 {
            self.fail_next.fetch_sub(1, Ordering::SeqCst);
            return Err(Error::BridgeCallFailed {
                method,
                message: "injected failure".to_owned(),
            });
        }
        Ok(())
    }

    fn load(&self, target: SessionMusicState) -> Result<ApplyOutcome> {
        let missing = self.missing_titles.lock().unwrap().clone();
        let Some(current) = target.queue.first() else {
            *self.state.lock().unwrap() = target;
            return Ok(ApplyOutcome::default());
        };
        if missing.contains(&current.track.title) {
            return Err(Error::TrackUnavailable {
                entry_ids: vec![current.entry_id.clone()],
                message: format!("{} unavailable", current.track.title),
            });
        }
        let (mut kept, skipped): (Vec<_>, Vec<_>) = target
            .queue
            .into_iter()
            .partition(|e| !missing.contains(&e.track.title));
        if let Some(host) = self.cover_host.lock().unwrap().as_deref() {
            for entry in &mut kept {
                entry.track.cover_url = Some(format!("https://{host}/{}", entry.entry_id));
            }
        }
        if let Some(service) = self.service.lock().unwrap().clone() {
            for entry in &mut kept {
                match (&entry.track.provider, &entry.track.provider_track_id) {
                    (Some(provider), Some(id)) if *provider == service => {
                        self.given_ids
                            .lock()
                            .unwrap()
                            .push((entry.entry_id.clone(), id.clone()));
                    }
                    _ => {
                        entry.track.provider = Some(service.clone());
                        entry.track.provider_track_id =
                            Some(format!("{service}:{}", entry.entry_id));
                    }
                }
            }
        }
        *self.state.lock().unwrap() = SessionMusicState {
            current_entry_id: kept.first().map(|e| e.entry_id.clone()),
            queue: kept,
            playback: target.playback,
            repeat: Default::default(),
        };
        *self.loads.lock().unwrap() += 1;
        Ok(ApplyOutcome {
            unavailable_entry_ids: skipped.into_iter().map(|e| e.entry_id).collect(),
        })
    }
}

impl ProviderBridge for FakeProvider {
    async fn get_state(&self) -> Result<SessionMusicState> {
        let mut state = self.state.lock().unwrap();
        if self.stalled.load(Ordering::SeqCst) {
            // Read live, the position is where it stalled.
            state.playback.position_captured_at_ms = now_ms();
        }
        Ok(state.clone())
    }

    async fn apply_snapshot(&self, snapshot: &SessionSnapshot) -> Result<ApplyOutcome> {
        self.take_failure("applySnapshot")?;
        self.load(snapshot.state.clone())
    }

    async fn apply_operation(&self, operation: &Op) -> Result<ApplyOutcome> {
        self.take_failure("applyOperation")?;
        let kind = serde_json::to_value(operation)
            .ok()
            .and_then(|value| value["type"].as_str().map(str::to_owned))
            .unwrap_or_default();
        self.applied.lock().unwrap().push(kind);
        let next = state::apply(&self.snapshot(), operation, now_ms()).map_err(|error| {
            Error::BridgeCallFailed {
                method: "applyOperation",
                message: error.to_string(),
            }
        })?;
        if matches!(operation, Op::PlaybackSeek { .. }) && !self.hold_stall.load(Ordering::SeqCst) {
            self.stalled.store(false, Ordering::SeqCst);
        }
        match operation {
            Op::PlaybackSetPlaying { .. } | Op::PlaybackSeek { .. } => {
                *self.state.lock().unwrap() = next;
                Ok(ApplyOutcome::default())
            }
            _ => self.load(next),
        }
    }

    fn subscribe(&self) -> broadcast::Receiver<BridgeEvent> {
        self.events.subscribe()
    }

    async fn prefetch(&self, entries: Vec<QueueEntry>) -> Result<ApplyOutcome> {
        self.prefetched
            .lock()
            .unwrap()
            .push(entries.iter().map(|e| e.entry_id.clone()).collect());
        while self.hold_prefetch.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let missing = self.missing_titles.lock().unwrap().clone();
        Ok(ApplyOutcome {
            unavailable_entry_ids: entries
                .into_iter()
                .filter(|e| missing.contains(&e.track.title))
                .map(|e| e.entry_id)
                .collect(),
        })
    }

    async fn prepare_for_session(&self) -> Result<serde_json::Value> {
        self.session_settings
            .lock()
            .unwrap()
            .push("prepare".to_owned());
        if self.autoplay.load(Ordering::SeqCst) {
            return Ok(serde_json::json!({ "shuffle": true, "autoPlay": true }));
        }
        Ok(serde_json::json!({ "shuffle": true }))
    }

    async fn restore_after_session(&self, previous: &serde_json::Value) -> Result<()> {
        self.session_settings
            .lock()
            .unwrap()
            .push(format!("restore {previous}"));
        Ok(())
    }

    async fn interruption(&self) -> Result<Option<Interruption>> {
        let reason = self.interrupted_by.lock().unwrap().clone();
        Ok(reason.map(|reason| Interruption {
            active: true,
            reason,
        }))
    }

    async fn set_autoplay(&self, enabled: bool) -> Result<()> {
        self.autoplay_set.lock().unwrap().push(enabled);
        // The app reports its own change back, as the adapters do.
        let _ = self
            .events
            .send(BridgeEvent::Autoplay(AutoplayChange { enabled }));
        Ok(())
    }

    async fn recommend(&self, entry: QueueEntry) -> Result<Vec<TrackDescriptor>> {
        self.recommended_for.lock().unwrap().push(entry.entry_id);
        // Like the apps' radios: never the song itself.
        Ok(self
            .recommendations
            .lock()
            .unwrap()
            .iter()
            .filter(|track| track.title != entry.track.title)
            .cloned()
            .collect())
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn config(server: &TestServer, client_id: &str) -> SessionClientConfig {
    let mut config = SessionClientConfig::new(&server.url, client_id, format!("User {client_id}"));
    config.request_timeout = Duration::from_secs(2);
    config.reconnect = ReconnectPolicy {
        initial_delay: Duration::from_millis(50),
        max_delay: Duration::from_millis(200),
    };
    config
}

async fn eventually(what: &str, check: impl Fn() -> bool) {
    let result = timeout(WAIT, async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(result.is_ok(), "timed out waiting until {what}");
}

async fn sync_is(runtime: &SessionRuntime, expected: SyncState) {
    eventually(&format!("sync is {expected:?}"), || {
        runtime.status().sync == expected
    })
    .await;
}

struct Session {
    server: TestServer,
    a: SessionRuntime,
    a_provider: Arc<FakeProvider>,
    b: SessionRuntime,
    b_provider: Arc<FakeProvider>,
}

/// A creates from `[s1, s2, s3]`; B joins with a provider missing `b_missing`.
async fn session(b_missing: &[&str]) -> Session {
    let server = TestServer::start().await;
    let a_provider = FakeProvider::new(&["s1", "s2", "s3"]);
    let a = SessionRuntime::create(a_provider.clone(), config(&server, "a"))
        .await
        .expect("create");
    let b_provider = FakeProvider::new(&["x1"]);
    for id in b_missing {
        b_provider.missing(id);
    }
    let b = SessionRuntime::join(
        b_provider.clone(),
        config(&server, "b"),
        a.credentials().clone(),
    )
    .await
    .expect("join");
    Session {
        server,
        a,
        a_provider,
        b,
        b_provider,
    }
}

fn advance(target: &str) -> Op {
    Op::PlaybackAdvance {
        target_entry_id: target.to_owned(),
        position_ms: 0,
        is_playing: true,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn joining_applies_the_session_and_changes_flow_both_ways() {
    let s = session(&[]).await;
    assert_eq!(s.b_provider.ids(), ["s1", "s2", "s3"]);
    assert_eq!(s.b.status().sync, SyncState::Synced);
    assert_eq!(
        s.a_provider.loads(),
        0,
        "the creator's provider is the seed, not reloaded"
    );

    s.a_provider
        .local(Op::PlaybackSetPlaying { is_playing: false });
    eventually("B paused", || !s.b_provider.playing()).await;

    s.b_provider.local(Op::QueueRemove {
        entry_id: "s3".to_owned(),
    });
    eventually("A removed s3", || s.a_provider.ids() == ["s1", "s2"]).await;

    s.a_provider.local(advance("s2"));
    eventually("B advanced", || {
        s.b_provider.current().as_deref() == Some("s2")
    })
    .await;

    let session_id = s.a.credentials().code.clone();
    eventually("both at the server's sequence", || {
        let sequence = s.server.sequence(&session_id);
        s.a.status().sequence == sequence && s.b.status().sequence == sequence
    })
    .await;
    assert_eq!(
        s.server
            .session_state(&session_id)
            .current_entry_id
            .as_deref(),
        Some("s2")
    );
    assert_eq!(
        s.a_provider.loads(),
        1,
        "A's own changes are not applied back to A"
    );
}

#[tokio::test]
async fn others_changes_are_reported_by_name_and_own_ones_are_not() {
    let s = session(&[]).await;
    let mut a_seen = s.a.activity();
    let mut b_seen = s.b.activity();

    s.a_provider
        .local(Op::PlaybackSetPlaying { is_playing: false });
    let seen = timeout(WAIT, b_seen.recv())
        .await
        .expect("B hears")
        .expect("open");
    assert_eq!(
        seen,
        Activity::Paused {
            by: Some("User a".to_owned())
        }
    );
    eventually("B paused", || !s.b_provider.playing()).await;
    assert!(a_seen.try_recv().is_err(), "A's own pause isn't news to A");
}

#[tokio::test]
async fn joins_and_leaves_are_reported_but_not_who_was_already_there() {
    let server = TestServer::start().await;
    let a_provider = FakeProvider::new(&["s1"]);
    let a = SessionRuntime::create(a_provider.clone(), config(&server, "a"))
        .await
        .expect("create");
    let mut a_seen = a.activity();
    let b = SessionRuntime::join(
        FakeProvider::new(&["x1"]),
        config(&server, "b"),
        a.credentials().clone(),
    )
    .await
    .expect("join");
    let mut b_seen = b.activity();
    let joined = timeout(WAIT, a_seen.recv())
        .await
        .expect("A hears")
        .expect("open");
    assert_eq!(
        joined,
        Activity::Joined {
            name: "User b".to_owned()
        }
    );

    b.leave().await.expect("leave");
    let left = timeout(WAIT, a_seen.recv())
        .await
        .expect("A hears")
        .expect("open");
    assert_eq!(
        left,
        Activity::Left {
            name: "User b".to_owned()
        }
    );
    assert!(
        !matches!(b_seen.try_recv(), Ok(Activity::Joined { .. })),
        "B isn't told A joined: A was already there"
    );
}

#[tokio::test]
async fn local_echoes_of_the_session_state_are_not_published() {
    let s = session(&[]).await;
    let session_id = s.a.credentials().code.clone();
    // Already playing: reporting "playing" again changes nothing.
    s.a_provider
        .emit(Op::PlaybackSetPlaying { is_playing: true });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(s.server.sequence(&session_id), 0);
}

#[tokio::test]
async fn missing_upcoming_songs_are_reported_and_shown_to_others() {
    let s = session(&["s2"]).await;
    assert_eq!(s.b_provider.ids(), ["s1", "s3"]);

    eventually("A sees B's warning for s2", || {
        s.a.status()
            .warnings
            .iter()
            .any(|w| w.entry_id == "s2" && w.missing_for == ["User b"] && w.songs_ahead == 1)
    })
    .await;
}

#[tokio::test]
async fn waits_on_a_missing_song_and_rejoins_at_the_next() {
    let s = session(&["s2"]).await;
    let mut notices = s.b.notices();

    s.a_provider.local(advance("s2"));
    sync_is(&s.b, SyncState::WaitingForNextSong).await;
    assert!(
        !s.b_provider.playing(),
        "B pauses instead of playing something else"
    );
    let notice = timeout(WAIT, notices.recv())
        .await
        .expect("notice")
        .expect("open");
    assert_eq!(
        notice,
        Notice::SongUnavailable {
            title: "Song s2".to_owned()
        }
    );
    eventually("A sees B waiting", || {
        s.a.status()
            .participants
            .iter()
            .any(|p| p.client_id == "b" && p.status == ParticipantStatus::WaitingForNextSong)
    })
    .await;

    s.a_provider.local(advance("s3"));
    sync_is(&s.b, SyncState::Synced).await;
    assert_eq!(s.b_provider.current().as_deref(), Some("s3"));
}

#[tokio::test]
async fn local_song_end_does_not_skip_a_song_others_can_play() {
    let s = session(&["s2"]).await;

    // B's provider has no s2, so at the end of s1 it jumps straight to s3.
    s.b_provider.local(advance("s3"));

    eventually("A plays s2", || {
        s.a_provider.current().as_deref() == Some("s2")
    })
    .await;
    sync_is(&s.b, SyncState::WaitingForNextSong).await;
}

#[tokio::test]
async fn local_queue_edits_keep_songs_this_provider_lacks() {
    let s = session(&["s2"]).await;

    // B's provider shows [s1, s3]; the user adds a song at the end.
    s.b_provider.local(Op::QueueReplace {
        entries: vec![entry("s1"), entry("s3"), entry("n1")],
        current_entry_id: Some("s1".to_owned()),
        playback: None,
    });
    eventually("A has the new song and still s2", || {
        s.a_provider.ids() == ["s1", "s2", "s3", "n1"]
    })
    .await;
}

#[tokio::test]
async fn starting_a_new_list_drops_songs_this_provider_lacks() {
    let s = session(&["s2"]).await;

    // B starts a playlist in its music app: none of the session's songs.
    s.b_provider.local(Op::QueueReplace {
        entries: vec![entry("p1"), entry("p2"), entry("p3")],
        current_entry_id: Some("p1".to_owned()),
        playback: None,
    });
    eventually("A plays the playlist without s2 in front", || {
        s.a_provider.ids() == ["p1", "p2", "p3"]
    })
    .await;
}

#[tokio::test]
async fn song_nobody_listening_can_play_is_skipped() {
    let s = session(&["s2"]).await;
    // Only B is listening now, and B can't play s2.
    s.a.step_out().await.expect("step out");
    sync_is(&s.a, SyncState::SteppedOut).await;

    s.b_provider.local(advance("s3"));

    // B publishes the advance to s2; the server skips it to s3 at once.
    eventually("B plays s3", || {
        s.b.status().sync == SyncState::Synced && s.b_provider.current().as_deref() == Some("s3")
    })
    .await;
    assert_eq!(
        s.a_provider.current().as_deref(),
        Some("s1"),
        "stepped out: A is untouched"
    );
}

#[tokio::test]
async fn stepping_out_stops_following_until_resync() {
    let s = session(&[]).await;
    s.b.step_out().await.expect("step out");
    sync_is(&s.b, SyncState::SteppedOut).await;
    eventually("A sees B stepped out", || {
        s.a.status()
            .participants
            .iter()
            .any(|p| p.client_id == "b" && p.status == ParticipantStatus::Detached)
    })
    .await;

    // B's own changes stay local while stepped out.
    s.b_provider.local(Op::QueueRemove {
        entry_id: "s3".to_owned(),
    });
    s.a_provider
        .local(Op::PlaybackSetPlaying { is_playing: false });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(s.b_provider.playing(), "not following");
    assert_eq!(s.a_provider.ids(), ["s1", "s2", "s3"], "not publishing");

    s.b.resync().await.expect("resync");
    sync_is(&s.b, SyncState::Synced).await;
    assert!(!s.b_provider.playing());
    assert_eq!(s.b_provider.ids(), ["s1", "s2", "s3"]);
}

#[tokio::test]
async fn an_interruption_steps_out_and_rejoins_when_it_is_over() {
    let s = session(&[]).await;
    s.b_provider.interruption(true);
    sync_is(&s.b, SyncState::SteppedOut).await;

    // The session goes on without B.
    s.a_provider
        .local(Op::PlaybackSetPlaying { is_playing: false });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        s.b_provider.playing(),
        "not following during the interruption"
    );

    s.b_provider.interruption(false);
    sync_is(&s.b, SyncState::Synced).await;
    assert!(!s.b_provider.playing(), "caught up afterwards");
}

#[tokio::test]
async fn joining_during_an_interruption_waits_for_its_end() {
    // Seen live (2026-12-30): SoundCloud left and rejoined during an
    // advertisement. It had been reported to the session before, so the new
    // one took the song it held for the wrong one and kept loading again.
    let s = session(&[]).await;
    s.b_provider.interruption(true);
    sync_is(&s.b, SyncState::SteppedOut).await;
    s.b.leave().await.expect("leave");

    let b = SessionRuntime::join(
        s.b_provider.clone(),
        config(&s.server, "b2"),
        s.a.credentials().clone(),
    )
    .await
    .expect("join");
    sync_is(&b, SyncState::SteppedOut).await;

    s.a_provider
        .local(Op::PlaybackSetPlaying { is_playing: false });
    s.b_provider.interruption(false);
    sync_is(&b, SyncState::Synced).await;
    assert!(!s.b_provider.playing(), "caught up afterwards");
}

#[tokio::test]
async fn a_resync_during_an_interruption_still_waits_for_its_end() {
    let s = session(&[]).await;
    s.b_provider.interruption(true);
    sync_is(&s.b, SyncState::SteppedOut).await;

    let loads = s.b_provider.loads();
    s.b.resync().await.expect("resync");
    // Matching already, it needn't load; either way it is out again.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(s.b.status().sync, SyncState::SteppedOut);
    assert!(s.b_provider.loads() <= loads + 1);

    s.b_provider.interruption(false);
    sync_is(&s.b, SyncState::Synced).await;
}

#[tokio::test]
async fn queue_changes_during_an_interruption_reach_the_session() {
    // Seen live (2026-12-23): a song started on a free SoundCloud account
    // begins with an advertisement; it never reached the others.
    let s = session(&[]).await;
    s.b_provider.interruption(true);
    sync_is(&s.b, SyncState::SteppedOut).await;

    s.b_provider
        .local(Op::PlaybackSetPlaying { is_playing: false });
    s.b_provider.local(Op::QueueRemove {
        entry_id: "s3".to_owned(),
    });
    eventually("A has the change", || s.a_provider.ids() == ["s1", "s2"]).await;
    assert!(
        s.a_provider.playing(),
        "the advertisement's pause stays local"
    );
    assert_eq!(s.b.status().sync, SyncState::SteppedOut);

    s.b_provider.interruption(false);
    sync_is(&s.b, SyncState::Synced).await;
    assert_eq!(s.b_provider.ids(), ["s1", "s2"], "the change is kept");
}

#[tokio::test]
async fn songs_only_a_listener_in_an_advertisement_has_are_not_skipped() {
    // Seen live (2026-12-23): the host's advertisement left only a listener
    // without the next seven songs, and the session dropped them all.
    let s = session(&["s2"]).await;
    s.a_provider.interruption(true);
    sync_is(&s.a, SyncState::SteppedOut).await;
    s.a.edit_queue(QueueEdit::Remove {
        entry_id: "s1".to_owned(),
    })
    .await
    .expect("remove");
    sync_is(&s.b, SyncState::WaitingForNextSong).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(status_ids(&s.b), ["s2", "s3"], "A will be back for it");

    s.a_provider.interruption(false);
    sync_is(&s.a, SyncState::Synced).await;
    assert_eq!(s.a_provider.ids(), ["s2", "s3"]);
}

#[tokio::test]
async fn only_an_advertisement_counts_as_coming_back() {
    let s = session(&[]).await;
    let a_is = |status| status_of(&s.b, "a") == Some(status);

    s.a_provider.interruption(true);
    eventually("an advertisement: back soon", || {
        a_is(ParticipantStatus::Resyncing)
    })
    .await;
    // Stepping out during it is the user's own choice.
    s.a.step_out().await.expect("step out");
    eventually("their choice", || a_is(ParticipantStatus::Detached)).await;

    // Following again, it still has to wait for the advertisement.
    s.a.resync().await.expect("resync");
    eventually("back soon again", || a_is(ParticipantStatus::Resyncing)).await;
    s.a_provider.interruption(false);
    eventually("back", || a_is(ParticipantStatus::Synced)).await;
    // Without a subscription, previews may never be over.
    s.a_provider.interruption_by("preview", true);
    eventually("previews", || a_is(ParticipantStatus::Detached)).await;
}

#[tokio::test]
async fn changes_stay_local_for_someone_who_stepped_out_during_an_interruption() {
    let s = session(&[]).await;
    s.b_provider.interruption(true);
    sync_is(&s.b, SyncState::SteppedOut).await;
    s.b.step_out().await.expect("step out");
    tokio::time::sleep(Duration::from_millis(100)).await;

    s.b_provider.local(Op::QueueRemove {
        entry_id: "s3".to_owned(),
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(s.a_provider.ids(), ["s1", "s2", "s3"]);
}

#[tokio::test]
async fn an_interruption_does_not_rejoin_someone_who_stepped_out() {
    let s = session(&[]).await;
    s.b.step_out().await.expect("step out");
    sync_is(&s.b, SyncState::SteppedOut).await;

    s.b_provider.interruption(true);
    s.b_provider.interruption(false);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(s.b.status().sync, SyncState::SteppedOut);
}

#[tokio::test]
async fn a_change_the_provider_fails_to_apply_resyncs_it() {
    // Seen live (2026-12-10): one failed change left both listeners out of
    // sync until they pressed Resync, which worked the first time.
    let s = session(&[]).await;
    s.b_provider.fail_next.store(1, Ordering::SeqCst);

    s.a_provider.local(Op::QueueRemove {
        entry_id: "s3".to_owned(),
    });
    eventually("B has the change", || s.b_provider.ids() == ["s1", "s2"]).await;
    sync_is(&s.b, SyncState::Synced).await;
}

#[tokio::test]
async fn provider_failure_stops_following_until_resync() {
    let s = session(&[]).await;
    // The change, and the resync after it.
    s.b_provider.fail_next.store(2, Ordering::SeqCst);

    s.a_provider
        .local(Op::PlaybackSetPlaying { is_playing: false });
    sync_is(&s.b, SyncState::Error).await;

    s.a_provider.local(Op::QueueRemove {
        entry_id: "s3".to_owned(),
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        s.b_provider.ids(),
        ["s1", "s2", "s3"],
        "later changes are not applied"
    );

    s.b.resync().await.expect("resync");
    sync_is(&s.b, SyncState::Synced).await;
    assert_eq!(s.b_provider.ids(), ["s1", "s2"]);
    assert!(!s.b_provider.playing());
}

#[tokio::test]
async fn reconnecting_resyncs_and_keeps_stepped_out() {
    let s = session(&[]).await;
    s.b.step_out().await.expect("step out");
    sync_is(&s.b, SyncState::SteppedOut).await;

    s.server.kill_connections();
    sync_is(&s.a, SyncState::Reconnecting).await;
    sync_is(&s.a, SyncState::Synced).await;
    sync_is(&s.b, SyncState::SteppedOut).await;

    s.a_provider
        .local(Op::PlaybackSetPlaying { is_playing: false });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        s.b_provider.playing(),
        "still stepped out after reconnecting"
    );
}

#[tokio::test]
async fn leaving_ends_the_runtime_but_not_the_provider() {
    let s = session(&[]).await;
    let status = s.b.watch_status();
    s.b.leave().await.expect("leave");
    assert_eq!(status.borrow().sync, SyncState::Ended);
    eventually("A sees B gone", || s.a.status().participants.len() == 1).await;
    // The provider is still usable by whoever owns it.
    assert!(s.b_provider.get_state().await.is_ok());
}

#[tokio::test]
async fn index_changes_are_translated_for_a_provider_missing_songs() {
    let s = session(&["s2"]).await; // B has [s1, s3]

    // Session [s1, s2, s3]: insert n1 at 3, which is position 2 for B.
    s.a_provider.local(Op::QueueInsert {
        entry: entry("n1"),
        index: 3,
    });
    eventually("B has n1 at the end", || {
        s.b_provider.ids() == ["s1", "s3", "n1"]
    })
    .await;

    // Session [s1, s2, s3, n1]: move n1 to 1, which is position 1 for B.
    s.a_provider.local(Op::QueueMove {
        entry_id: "n1".to_owned(),
        to_index: 1,
    });
    eventually("B moved n1 forward", || {
        s.b_provider.ids() == ["s1", "n1", "s3"]
    })
    .await;

    let applied = s.b_provider.applied.lock().unwrap().clone();
    assert_eq!(
        applied,
        ["queue.insert", "queue.move"],
        "no queue replacement (it restarts the song)"
    );
}

#[tokio::test]
async fn echoes_from_a_provider_missing_songs_are_recognised() {
    let s = session(&["s2"]).await; // B has [s1, s3]
    let session_id = s.a.credentials().code.clone();
    let sequence = s.server.sequence(&session_id);

    // B's provider reports its own queue, which lacks s2: that is the
    // session's queue, not an edit.
    s.b_provider.emit(Op::QueueReplace {
        entries: vec![entry("s1"), entry("s3")],
        current_entry_id: Some("s1".to_owned()),
        playback: None,
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        s.server.sequence(&session_id),
        sequence,
        "nothing was published"
    );
    assert_eq!(s.a_provider.ids(), ["s1", "s2", "s3"]);
}

fn status_ids(runtime: &SessionRuntime) -> Vec<String> {
    runtime
        .status()
        .queue
        .into_iter()
        .map(|item| item.entry_id)
        .collect()
}

#[tokio::test]
async fn queue_edits_from_the_ui_reach_everyone_including_this_provider() {
    let s = session(&[]).await;
    s.b.edit_queue(QueueEdit::Move {
        entry_id: "s3".to_owned(),
        to_index: 1,
    })
    .await
    .expect("move");
    // Applied before edit_queue returns.
    assert_eq!(status_ids(&s.b), ["s1", "s3", "s2"]);
    eventually("B's provider moved it", || {
        s.b_provider.ids() == ["s1", "s3", "s2"]
    })
    .await;
    eventually("A's provider moved it", || {
        s.a_provider.ids() == ["s1", "s3", "s2"]
    })
    .await;
    assert_eq!(*s.b_provider.applied.lock().unwrap(), ["queue.move"]);

    s.a.edit_queue(QueueEdit::Remove {
        entry_id: "s2".to_owned(),
    })
    .await
    .expect("remove");
    eventually("both removed it", || {
        s.a_provider.ids() == ["s1", "s3"] && s.b_provider.ids() == ["s1", "s3"]
    })
    .await;
    // The providers' echoes of these edits are not published again.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(s.server.sequence(&s.a.credentials().code), 2);
}

#[tokio::test]
async fn songs_can_be_edited_while_stepped_out_or_missing_here() {
    let s = session(&["s2"]).await; // B has [s1, s3]
    assert!(!s.b.status().queue[1].playable_here);
    s.b.step_out().await.expect("step out");
    sync_is(&s.b, SyncState::SteppedOut).await;

    // B can't play s2 and isn't following, but can still remove it.
    s.b.edit_queue(QueueEdit::Remove {
        entry_id: "s2".to_owned(),
    })
    .await
    .expect("remove");
    assert_eq!(status_ids(&s.b), ["s1", "s3"]);
    eventually("A removed it", || s.a_provider.ids() == ["s1", "s3"]).await;
    assert!(
        s.b_provider.applied.lock().unwrap().is_empty(),
        "a stepped-out provider is left alone"
    );
}

#[tokio::test]
async fn an_edit_the_session_refuses_is_reported() {
    let s = session(&[]).await;
    let error =
        s.b.edit_queue(QueueEdit::Remove {
            entry_id: "gone".to_owned(),
        })
        .await
        .expect_err("unknown entry");
    assert!(
        matches!(error, Error::EditRejected { .. }),
        "unexpected {error}"
    );
    assert_eq!(status_ids(&s.b), ["s1", "s2", "s3"]);
}

fn settings_log(provider: &FakeProvider) -> Vec<String> {
    provider.session_settings.lock().unwrap().clone()
}

#[tokio::test]
async fn provider_settings_are_switched_off_for_a_session_and_restored_after() {
    let s = session(&[]).await;
    assert_eq!(settings_log(&s.a_provider), ["prepare"]);
    assert_eq!(settings_log(&s.b_provider), ["prepare"]);

    // Leaving restores what prepare returned.
    s.b.leave().await.expect("leave");
    assert_eq!(
        settings_log(&s.b_provider),
        ["prepare", r#"restore {"shuffle":true}"#]
    );

    // So does closing Attune without leaving (the handle is dropped).
    drop(s.a);
    eventually("A restored after being dropped", || {
        settings_log(&s.a_provider).len() == 2
    })
    .await;
}

#[tokio::test]
async fn a_failed_join_restores_the_settings_it_changed() {
    let server = TestServer::start().await;
    let provider = FakeProvider::new(&["s1"]);
    let code = attune_core::network::JoinCredentials::from_code("ZZZZ").expect("code");
    SessionRuntime::join(provider.clone(), config(&server, "b"), code)
        .await
        .err()
        .expect("no such session");
    assert_eq!(
        settings_log(&provider),
        ["prepare", r#"restore {"shuffle":true}"#]
    );
}

#[tokio::test]
async fn a_new_song_resumed_part_way_is_published_at_its_position() {
    // Spotify resumes an album or playlist where it was left; the session
    // starts a new current song at 0 unless it is told otherwise.
    let s = session(&[]).await;
    let session_id = s.a.credentials().code.clone();
    let mut resumed = music(&["n1", "n2"]);
    resumed.playback.position_ms = 48_000;
    resumed.playback.position_captured_at_ms = now_ms();
    *s.a_provider.state.lock().unwrap() = resumed.clone();
    s.a_provider.emit(Op::QueueReplace {
        entries: resumed.queue.clone(),
        current_entry_id: Some("n1".to_owned()),
        playback: None,
    });

    let near = |position: u64| position.abs_diff(48_000) < 5_000;
    eventually("the session has the resumed position", || {
        let state = s.server.session_state(&session_id);
        state.current_entry_id.as_deref() == Some("n1")
            && near(state::position_at(&state, now_ms()))
    })
    .await;
    eventually("B plays n1 where A is", || {
        let state = s.b_provider.snapshot();
        state.current_entry_id.as_deref() == Some("n1")
            && near(state::position_at(&state, now_ms()))
    })
    .await;
}

#[tokio::test]
async fn a_provider_in_an_empty_session_shares_what_it_starts() {
    // A joins an empty session with songs of its own; its later changes
    // refer to them. Each was refused and resynced to the empty session,
    // which paused A (verified live with Spotify).
    let server = TestServer::start().await;
    let host = FakeProvider::new(&[]);
    let host_runtime = SessionRuntime::create(host.clone(), config(&server, "host"))
        .await
        .expect("create");
    let a_provider = FakeProvider::new(&["s1", "s2"]);
    a_provider.state.lock().unwrap().playback.is_playing = false;
    let a = SessionRuntime::join(
        a_provider.clone(),
        config(&server, "a"),
        host_runtime.credentials().clone(),
    )
    .await
    .expect("join");
    let session_id = a.credentials().code.clone();

    // A starts a playlist: its queue changes and it reports an insert.
    let mut playlist = music(&["p1", "p2", "p3"]);
    playlist.playback.position_ms = 30_000;
    playlist.playback.position_captured_at_ms = now_ms();
    *a_provider.state.lock().unwrap() = playlist.clone();
    a_provider.emit(Op::QueueInsert {
        entry: entry("p2"),
        index: 1,
    });
    a_provider.emit(Op::QueueInsert {
        entry: entry("p3"),
        index: 2,
    });

    eventually("the session has A's playlist where A is", || {
        let state = server.session_state(&session_id);
        let ids: Vec<&str> = state.queue.iter().map(|e| e.entry_id.as_str()).collect();
        ids == ["p1", "p2", "p3"]
            && state.playback.is_playing
            && state::position_at(&state, now_ms()).abs_diff(30_000) < 5_000
    })
    .await;
    eventually("the host follows", || host.ids() == ["p1", "p2", "p3"]).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(a.status().sync, SyncState::Synced, "no resync");
    assert!(a_provider.playing(), "A was not paused");
}

#[tokio::test]
async fn a_long_new_list_loads_in_two_steps_and_changes_dont_wait() {
    // Looking up 80 songs took 6-15 s live, and every change waited for it.
    let s = session(&["n15"]).await;
    let session_id = s.a.credentials().code.clone();
    s.b_provider.hold_prefetch.store(true, Ordering::SeqCst);
    let ids: Vec<String> = (1..=20).map(|n| format!("n{n}")).collect();
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let list = music(&id_refs);
    *s.a_provider.state.lock().unwrap() = list.clone();
    s.a_provider.emit(Op::QueueReplace {
        entries: list.queue.clone(),
        current_entry_id: Some("n1".to_owned()),
        playback: None,
    });

    // The current song and the next eight first; the rest in the background.
    eventually("B loaded the head of the list", || {
        s.b_provider.ids() == id_refs[..9]
    })
    .await;
    eventually("B looks the rest up", || {
        s.b_provider.prefetched.lock().unwrap().len() == 1
    })
    .await;
    assert_eq!(s.b_provider.prefetched.lock().unwrap()[0], ids[9..]);
    assert_eq!(s.b.status().sync, SyncState::Synced);

    // Changes reach B meanwhile, the lookups still running.
    s.a_provider
        .local(Op::PlaybackSetPlaying { is_playing: false });
    eventually("B paused while the rest is looked up", || {
        !s.b_provider.playing()
    })
    .await;
    s.a_provider.local(Op::QueueInsert {
        entry: entry("x"),
        index: 2,
    });
    eventually("B queued the insert where B's queue has room", || {
        s.b_provider.ids().get(2).map(String::as_str) == Some("x")
    })
    .await;

    // Then the rest is added, without the song B can't find.
    s.b_provider.hold_prefetch.store(false, Ordering::SeqCst);
    let mut expected: Vec<String> = ids.clone();
    expected.insert(2, "x".to_owned());
    expected.retain(|id| id != "n15");
    eventually("B has the whole list", || s.b_provider.ids() == expected).await;
    eventually("the missing song is reported", || {
        s.b.status().warnings.iter().any(|w| w.entry_id == "n15")
    })
    .await;
    assert_eq!(s.b_provider.current().as_deref(), Some("n1"));
    assert!(
        !s.b_provider.playing(),
        "adding the rest didn't restart playback"
    );
    assert_eq!(s.server.session_state(&session_id).queue.len(), 21);
}

#[tokio::test]
async fn skipping_to_a_song_still_being_looked_up_loads_it() {
    let s = session(&[]).await;
    s.b_provider.hold_prefetch.store(true, Ordering::SeqCst);
    let ids: Vec<String> = (1..=20).map(|n| format!("n{n}")).collect();
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let list = music(&id_refs);
    *s.a_provider.state.lock().unwrap() = list.clone();
    s.a_provider.emit(Op::QueueReplace {
        entries: list.queue.clone(),
        current_entry_id: Some("n1".to_owned()),
        playback: None,
    });
    eventually("B loaded the head of the list", || {
        s.b_provider.ids() == id_refs[..9]
    })
    .await;

    // A skips to the 15th song, which B hasn't loaded yet.
    s.a_provider.local(Op::PlaybackSelect {
        entry_id: "n15".to_owned(),
        position_ms: 5_000,
        is_playing: true,
    });
    eventually("B plays n15", || {
        s.b_provider.current().as_deref() == Some("n15")
    })
    .await;
    assert_eq!(
        s.b.status().sync,
        SyncState::Synced,
        "no song counted as missing"
    );
    s.b_provider.hold_prefetch.store(false, Ordering::SeqCst);
    eventually("B has the rest of the list after n15", || {
        s.b_provider.ids() == id_refs[14..]
    })
    .await;
}

#[tokio::test]
async fn covers_come_from_this_computers_app_and_the_session_otherwise() {
    let server = TestServer::start().await;
    let a_provider = FakeProvider::new(&["s1", "s2", "s3"]);
    a_provider.covers_from("a.example");
    let a = SessionRuntime::create(a_provider.clone(), config(&server, "a"))
        .await
        .expect("create");
    let b_provider = FakeProvider::new(&["x1"]);
    b_provider.covers_from("b.example");
    b_provider.missing("s3");
    let b = SessionRuntime::join(
        b_provider.clone(),
        config(&server, "b"),
        a.credentials().clone(),
    )
    .await
    .expect("join");

    let covers = |runtime: &SessionRuntime| -> Vec<Option<String>> {
        runtime
            .status()
            .queue
            .into_iter()
            .map(|item| item.track.cover_url)
            .collect()
    };
    let cover = |host: &str, id: &str| Some(format!("https://{host}/{id}"));
    eventually("B shows its own covers", || {
        covers(&b)
            == [
                cover("b.example", "s1"),
                cover("b.example", "s2"),
                // B's app doesn't have it: the session's (A's) cover.
                cover("a.example", "s3"),
            ]
    })
    .await;
    assert_eq!(
        covers(&a),
        [
            cover("a.example", "s1"),
            cover("a.example", "s2"),
            cover("a.example", "s3")
        ]
    );
    // The session itself keeps the cover of the provider that queued it.
    let session_id = a.credentials().code.clone();
    assert_eq!(
        server.session_state(&session_id).queue[0].track.cover_url,
        cover("a.example", "s1")
    );

    // A song B adds: B sees its own art, A the session's (B's) until its
    // app has the song, then its own.
    let mut added = entry("s4");
    added.track.cover_url = cover("b.example", "s4");
    b_provider.local(Op::QueueInsert {
        entry: added,
        index: 2,
    }); // B lacks s3
    let cover_of = |runtime: &SessionRuntime, id: &str| {
        runtime
            .status()
            .queue
            .into_iter()
            .find(|item| item.entry_id == id)
            .and_then(|item| item.track.cover_url)
    };
    eventually("A has s4 with its own cover", || {
        cover_of(&a, "s4") == cover("a.example", "s4")
    })
    .await;
    eventually("B shows its own cover for s4", || {
        cover_of(&b, "s4") == cover("b.example", "s4")
    })
    .await;
}

// ---------------------------------------------------------------------------
// The host's rule, and repeat
// ---------------------------------------------------------------------------

/// A hosts from `a_music` without letting others change what's playing
/// (when `locked`); B joins.
async fn hosted_session(a_music: SessionMusicState, locked: bool) -> Session {
    let server = TestServer::start().await;
    let a_provider = FakeProvider::new(&[]);
    *a_provider.state.lock().unwrap() = a_music;
    let mut a_config = config(&server, "a");
    a_config.others_can_control = !locked;
    let a = SessionRuntime::create(a_provider.clone(), a_config)
        .await
        .expect("create");
    let b_provider = FakeProvider::new(&["x1"]);
    let b = SessionRuntime::join(
        b_provider.clone(),
        config(&server, "b"),
        a.credentials().clone(),
    )
    .await
    .expect("join");
    eventually("B knows A hosts", || {
        b.status().host_client_id.as_deref() == Some("a")
    })
    .await;
    Session {
        server,
        a,
        a_provider,
        b,
        b_provider,
    }
}

/// Playing near the end of s1 (of 200 s).
fn near_the_end(ids: &[&str]) -> SessionMusicState {
    let mut music = music(ids);
    music.playback.position_ms = 198_000;
    music
}

#[tokio::test]
async fn a_listeners_change_is_undone_here_when_the_host_doesnt_allow_it() {
    let s = hosted_session(music(&["s1", "s2", "s3"]), true).await;
    let session_id = s.a.credentials().code.clone();
    sync_is(&s.b, SyncState::Synced).await;
    let mut notices = s.b.notices();

    s.b_provider
        .local(Op::PlaybackSetPlaying { is_playing: false });

    eventually("B plays again", || s.b_provider.playing()).await;
    let notice = timeout(WAIT, notices.recv())
        .await
        .expect("a notice")
        .expect("notice");
    assert!(
        matches!(notice, Notice::NotAllowed { ref host } if host == "User a"),
        "{notice:?}"
    );
    // Never sent: the session didn't change.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(s.server.sequence(&session_id), 0);
    assert!(s.a_provider.playing());
}

#[tokio::test]
async fn a_song_ending_moves_everyone_on_even_when_locked() {
    let s = hosted_session(near_the_end(&["s1", "s2", "s3"]), true).await;
    sync_is(&s.b, SyncState::Synced).await;

    s.b_provider.local(advance("s2"));

    eventually("A plays s2", || {
        s.a_provider.current().as_deref() == Some("s2")
    })
    .await;
}

#[tokio::test]
async fn repeat_one_restarts_the_song_instead_of_moving_on() {
    let s = hosted_session(near_the_end(&["s1", "s2", "s3"]), false).await;
    sync_is(&s.b, SyncState::Synced).await;
    s.a.edit_queue(QueueEdit::Repeat(RepeatMode::One))
        .await
        .expect("repeat");
    eventually("B sees repeat", || s.b.status().repeat == RepeatMode::One).await;

    // A's music app reaches the end of s1 and moves on by itself.
    s.a_provider.local(advance("s2"));

    eventually("A is back on s1", || {
        s.a_provider.current().as_deref() == Some("s1")
    })
    .await;
    eventually("the session restarted s1", || {
        let status = s.b.status();
        status.queue.first().map(|item| item.entry_id.as_str()) == Some("s1")
            && status.playback.position_ms < 5_000
    })
    .await;
}

#[tokio::test]
async fn a_repeated_song_that_ends_in_two_apps_at_once_starts_over_once() {
    let s = hosted_session(near_the_end(&["s1", "s2", "s3"]), false).await;
    sync_is(&s.b, SyncState::Synced).await;
    s.a.edit_queue(QueueEdit::Repeat(RepeatMode::One))
        .await
        .expect("repeat");
    eventually("B sees repeat", || s.b.status().repeat == RepeatMode::One).await;
    s.a_provider.local(advance("s2"));
    eventually("the session restarted s1", || {
        s.b.status().playback.position_ms < 5_000
            && s.b.status().sync == SyncState::Synced
            && s.b_provider.snapshot().playback.position_ms < 5_000
    })
    .await;

    // B's app had reached the end too; its report's turn comes only now,
    // with the song loaded again.
    let _ = s
        .b_provider
        .events
        .send(BridgeEvent::Operation(advance("s2")));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(s.a_provider.current().as_deref(), Some("s1"));
    assert_eq!(s.b_provider.current().as_deref(), Some("s1"));

    // A real Next right after is one.
    s.b_provider.local(advance("s2"));
    eventually("A follows B's Next", || {
        s.a_provider.current().as_deref() == Some("s2")
    })
    .await;
}

#[tokio::test]
async fn a_repeat_press_in_the_music_app_turns_the_sessions_repeat_on_and_off() {
    let s = hosted_session(music(&["s1", "s2"]), false).await;
    sync_is(&s.b, SyncState::Synced).await;
    let press = || Op::PlaybackSetRepeat {
        mode: RepeatMode::One,
    };

    s.b_provider.emit(press());
    eventually("repeat is on", || s.a.status().repeat == RepeatMode::One).await;
    s.b_provider.emit(press());
    eventually("repeat is off", || s.a.status().repeat == RepeatMode::Off).await;
}

async fn eventually_within(limit: Duration, what: &str, check: impl Fn() -> bool) {
    let result = timeout(limit, async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(result.is_ok(), "timed out waiting until {what}");
}

fn status_of(runtime: &SessionRuntime, client_id: &str) -> Option<ParticipantStatus> {
    runtime
        .status()
        .participants
        .into_iter()
        .find(|p| p.client_id == client_id)
        .map(|p| p.status)
}

#[tokio::test]
async fn a_listener_that_falls_behind_shows_it_and_catches_up_once_it_plays_on() {
    let s = session(&[]).await;
    let session_id = s.a.credentials().code.clone();
    let sequence = s.server.sequence(&session_id);
    assert_eq!(s.b.status().behind_ms, None);

    // A slow connection: B's player buffers while the session plays on.
    s.b_provider.stall();
    let limit = Duration::from_secs(15);
    eventually_within(limit, "B shows it is behind", || {
        s.b.status().behind_ms.is_some_and(|ms| ms >= 2_000)
    })
    .await;
    assert_eq!(
        s.b.status().sync,
        SyncState::Synced,
        "B still follows the session"
    );
    eventually_within(limit, "A sees B catching up", || {
        status_of(&s.a, "b") == Some(ParticipantStatus::Resyncing)
    })
    .await;
    // Seeking a player that is still stuck changes nothing.
    assert_eq!(s.b_provider.seeks(), 0);

    s.b_provider.recover();
    eventually_within(limit, "B is back in step", || {
        s.b.status().behind_ms.is_none()
    })
    .await;
    assert_eq!(s.b_provider.seeks(), 1, "caught up with one seek");
    assert!(
        s.b_provider.position().abs_diff(s.a_provider.position()) <= 1_500,
        "B plays where A does: {} vs {}",
        s.b_provider.position(),
        s.a_provider.position()
    );
    eventually_within(limit, "A sees B in sync", || {
        status_of(&s.a, "b") == Some(ParticipantStatus::Synced)
    })
    .await;
    // Catching up is B's own business: nothing was published.
    assert_eq!(s.server.sequence(&session_id), sequence);
    assert!(s.a_provider.applied.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_provider_left_on_another_song_gets_the_sessions_back() {
    // Seen live (2026-12-10): TIDAL played songs of its own for minutes,
    // shown in sync.
    let s = session(&[]).await;
    *s.b_provider.state.lock().unwrap() = music(&["o1", "o2"]);
    let limit = Duration::from_secs(15);
    eventually_within(limit, "B has the session's songs", || {
        s.b_provider.ids() == ["s1", "s2", "s3"]
    })
    .await;
    assert_eq!(s.b.status().sync, SyncState::Synced);
    assert!(s.a_provider.applied.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_change_confirmed_too_late_does_not_make_its_sender_deaf() {
    let s = session(&[]).await;
    s.server.hold("a");
    s.a_provider
        .local(Op::PlaybackSetPlaying { is_playing: false });
    eventually("B paused", || !s.b_provider.playing()).await;
    // Longer than A waits for its confirmation.
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    s.server.release("a");

    s.b_provider.local(advance("s2"));
    eventually_within(Duration::from_secs(4), "A follows B", || {
        s.a_provider.ids() == ["s2", "s3"] && s.a_provider.playing()
    })
    .await;
}

#[tokio::test]
async fn a_session_state_that_did_not_arrive_is_asked_for_again() {
    // Seen live (2026-12-30): the server came back on the same connection,
    // and the client that had asked meanwhile stayed at "Error".
    let s = session(&[]).await;
    s.server.hold("b");
    s.b.resync().await.unwrap();
    eventually_within(Duration::from_secs(5), "B gives up", || {
        s.b.status().sync == SyncState::Error
    })
    .await;
    s.server.release("b");
    eventually_within(Duration::from_secs(12), "B is back", || {
        s.b.status().sync == SyncState::Synced
    })
    .await;
}

#[tokio::test]
async fn a_provider_that_failed_to_load_the_session_is_tried_again() {
    // Seen live (2026-12-30): Spotify didn't show the new queue in time and
    // stayed at "Error" until someone pressed Resync.
    let s = session(&[]).await;
    s.b_provider.fail_next.store(2, Ordering::SeqCst);
    s.a_provider
        .local(Op::PlaybackSetPlaying { is_playing: false });
    sync_is(&s.b, SyncState::Error).await;
    s.a_provider.local(advance("s2"));

    eventually_within(Duration::from_secs(10), "B is back", || {
        s.b.status().sync == SyncState::Synced
            && s.b_provider.ids() == ["s2", "s3"]
            && s.b_provider.playing()
    })
    .await;
}

#[tokio::test]
async fn a_provider_that_slips_to_another_song_twice_gets_the_sessions_back() {
    let s = session(&[]).await;
    let mut slips = 0;
    while slips < 2 {
        *s.b_provider.state.lock().unwrap() = music(&["s2", "s3"]);
        slips += 1;
        // The second time at once, before the first counts as settled.
        eventually_within(Duration::from_secs(12), "B has the session's song", || {
            s.b_provider.ids() == ["s1", "s2", "s3"]
        })
        .await;
    }
}

#[tokio::test]
async fn a_provider_that_plays_in_a_paused_session_is_paused() {
    // Seen live (2026-12-30): play pressed in Spotify while a pause was
    // still being applied there was lost, and it alone played on.
    let s = session(&[]).await;
    s.a_provider
        .local(Op::PlaybackSetPlaying { is_playing: false });
    eventually("B paused", || !s.b_provider.playing()).await;
    s.b_provider.state.lock().unwrap().playback.is_playing = true;
    eventually_within(Duration::from_secs(10), "B is paused again", || {
        !s.b_provider.playing()
    })
    .await;
    assert!(!s.a_provider.playing());
    assert_eq!(s.b.status().sync, SyncState::Synced);
}

#[tokio::test]
async fn a_provider_left_on_another_song_while_paused_gets_the_sessions_back() {
    // Seen live (2026-12-30): a Next lost to someone's pause left Spotify,
    // then Deezer, on the next song for as long as the session was paused.
    let s = session(&[]).await;
    s.a_provider
        .local(Op::PlaybackSetPlaying { is_playing: false });
    eventually("B paused", || !s.b_provider.playing()).await;
    let limit = Duration::from_secs(15);
    // Twice on the same song: each time it is put right.
    for _ in 0..2 {
        let mut elsewhere = music(&["s2", "s3"]);
        elsewhere.playback.is_playing = false;
        *s.b_provider.state.lock().unwrap() = elsewhere;
        eventually_within(limit, "B has the session's songs", || {
            s.b_provider.ids() == ["s1", "s2", "s3"]
        })
        .await;
        assert!(!s.b_provider.playing());
        // In step for a while.
        tokio::time::sleep(Duration::from_secs(7)).await;
    }
    assert_eq!(s.b.status().sync, SyncState::Synced);
}

#[tokio::test]
async fn moving_a_song_to_where_it_is_reaches_nobody() {
    let s = session(&[]).await;
    let code = s.a.credentials().code.clone();
    let sequence = s.server.sequence(&code);
    s.a_provider.emit(Op::QueueMove {
        entry_id: "s1".to_owned(),
        to_index: 0,
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(s.server.sequence(&code), sequence);
    assert!(s.b_provider.applied.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_provider_that_stops_by_itself_is_started_again() {
    // Seen live: a hidden TIDAL's start of the next song timed out without
    // a word; it stayed paused, shown in sync, until the song after.
    let s = session(&[]).await;
    {
        let mut state = s.b_provider.state.lock().unwrap();
        *state = state::at_time(&state, now_ms());
        state.playback.is_playing = false;
    }
    let limit = Duration::from_secs(15);
    eventually_within(limit, "B plays again", || s.b_provider.playing()).await;
    assert!(
        s.b_provider.position().abs_diff(s.a_provider.position()) <= 1_500,
        "B plays where A does: {} vs {}",
        s.b_provider.position(),
        s.a_provider.position()
    );
    // Starting it again is B's own business.
    assert!(s.a_provider.applied.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_song_added_past_the_end_of_the_sessions_queue_goes_at_its_end() {
    // Spotify's queue can run on past the session's (more of its playlist);
    // a song it adds there was refused, and B resynced.
    let s = session(&[]).await;
    s.b_provider.emit(Op::QueueInsert {
        entry: entry("s9"),
        index: 7,
    });
    eventually("everyone has s9 at the end", || {
        s.a_provider.ids() == ["s1", "s2", "s3", "s9"]
            && status_ids(&s.b).last().map(String::as_str) == Some("s9")
    })
    .await;
    assert_eq!(s.b.status().sync, SyncState::Synced);
}

#[tokio::test]
async fn a_pause_puts_everyone_where_the_session_paused() {
    // Seen live: a pause stopped each app wherever its player was, and
    // every pause and play added to the gap between them.
    let s = session(&[]).await;
    // B's player falls a second behind, not enough to count as drift.
    s.b_provider.stall();
    tokio::time::sleep(Duration::from_millis(1_000)).await;
    s.b_provider.recover();
    assert!(s.a_provider.position() >= s.b_provider.position() + 800);

    s.a_provider
        .local(Op::PlaybackSetPlaying { is_playing: false });
    eventually("B paused where the session did", || {
        !s.b_provider.playing() && s.b_provider.position().abs_diff(s.a_provider.position()) <= 250
    })
    .await;
    assert_eq!(s.b_provider.seeks(), 1);
}

#[tokio::test]
async fn a_paused_session_is_never_behind() {
    let s = session(&[]).await;
    s.a_provider
        .local(Op::PlaybackSetPlaying { is_playing: false });
    eventually("B paused", || !s.b_provider.playing()).await;
    s.b_provider.stall();
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(s.b.status().behind_ms, None);
    assert_eq!(s.b_provider.seeks(), 0);
}

#[tokio::test]
async fn songs_one_listener_found_reach_the_next_on_the_same_service() {
    let server = TestServer::start().await;
    let a_provider = FakeProvider::new(&["s1", "s2", "s3"]);
    a_provider.as_service("Tidal");
    let a = SessionRuntime::create(a_provider.clone(), config(&server, "a"))
        .await
        .expect("create");
    let session_id = a.credentials().code.clone();

    // B, on Spotify, finds the songs itself and tells the others.
    let b_provider = FakeProvider::new(&["x1"]);
    b_provider.as_service("Spotify");
    let _b = SessionRuntime::join(
        b_provider.clone(),
        config(&server, "b"),
        a.credentials().clone(),
    )
    .await
    .expect("join b");
    assert!(
        b_provider.given_ids.lock().unwrap().is_empty(),
        "nobody had found them yet"
    );
    eventually("B reported what it found", || {
        server
            .received("b")
            .iter()
            .any(|m| matches!(m, attune_core::protocol::ClientMessage::ReportFound { tracks } if tracks.len() == 3))
    })
    .await;

    // C, on Spotify too, gets B's IDs with the songs: no lookups.
    let c_provider = FakeProvider::new(&["y1"]);
    c_provider.as_service("Spotify");
    let _c = SessionRuntime::join(
        c_provider.clone(),
        config(&server, "c"),
        a.credentials().clone(),
    )
    .await
    .expect("join c");
    let mut given = c_provider.given_ids.lock().unwrap().clone();
    given.sort();
    assert_eq!(
        given,
        [
            ("s1", "Spotify:s1"),
            ("s2", "Spotify:s2"),
            ("s3", "Spotify:s3")
        ]
        .map(|(e, id)| (e.to_owned(), id.to_owned()))
    );
    // The session's songs stay as A queued them.
    let state = server.session_state(&session_id);
    assert!(
        state
            .queue
            .iter()
            .all(|e| e.track.provider.as_deref() == Some("Tidal"))
    );
}

// ---------------------------------------------------------------------------
// Autoplay
// ---------------------------------------------------------------------------

/// A hosts `[s1, s2]` with autoplay as given; B joins with its own.
async fn autoplay_session(
    a_autoplay: Option<&[&str]>,
    b_autoplay: Option<&[&str]>,
) -> (
    TestServer,
    SessionRuntime,
    Arc<FakeProvider>,
    SessionRuntime,
    Arc<FakeProvider>,
) {
    let server = TestServer::start().await;
    let a_provider = FakeProvider::new(&["s1", "s2"]);
    if let Some(titles) = a_autoplay {
        a_provider.autoplays(titles);
    }
    let a = SessionRuntime::create(a_provider.clone(), config(&server, "a"))
        .await
        .expect("create");
    let b_provider = FakeProvider::new(&["x1"]);
    if let Some(titles) = b_autoplay {
        b_provider.autoplays(titles);
    }
    let b = SessionRuntime::join(
        b_provider.clone(),
        config(&server, "b"),
        a.credentials().clone(),
    )
    .await
    .expect("join");
    eventually("A knows it hosts", || {
        a.status().host_client_id.as_deref() == Some("a")
    })
    .await;
    (server, a, a_provider, b, b_provider)
}

#[tokio::test]
async fn the_hosts_autoplay_adds_a_song_once_the_last_one_starts() {
    let (_server, _a, a_provider, _b, b_provider) =
        autoplay_session(Some(&["r1", "r2"]), None).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        a_provider.recommended_for().is_empty(),
        "a song still follows: nothing to ask yet"
    );

    a_provider.local(advance("s2"));
    eventually("everyone has the host's pick after the last song", || {
        a_provider.titles() == ["Song s2", "Song r1"]
            && b_provider.titles() == ["Song s2", "Song r1"]
    })
    .await;
    assert_eq!(
        a_provider.recommended_for(),
        ["s2"],
        "asked once, about the last song"
    );
    let added = b_provider.snapshot().queue[1].track.clone();
    assert_eq!(
        added.provider_track_id.as_deref(),
        Some("fake:r1"),
        "the host's app's ID comes along for the same service"
    );

    // It ends like any queued song: everyone moves on, and the next is
    // asked for in turn.
    let r1 = a_provider.ids()[1].clone();
    a_provider.local(advance(&r1));
    eventually("the one after that is added too", || {
        b_provider.titles() == ["Song r1", "Song r2"]
    })
    .await;
    assert_eq!(
        a_provider.recommended_for(),
        ["s2"],
        "the same radio list plays on, as in the app"
    );
}

#[tokio::test]
async fn a_song_autoplay_added_is_not_reported_but_a_queued_one_is() {
    let (_server, _a, a_provider, b, b_provider) = autoplay_session(Some(&["r1"]), None).await;
    let mut b_seen = b.activity();
    a_provider.local(advance("s2"));
    eventually("the host's pick is up next", || {
        b_provider.titles() == ["Song s2", "Song r1"]
    })
    .await;
    a_provider.local(Op::QueueInsert {
        entry: entry("s3"),
        index: 2,
    });

    let mut added = Vec::new();
    while added.is_empty() {
        let seen = timeout(WAIT, b_seen.recv())
            .await
            .expect("B hears")
            .expect("open");
        if let Activity::Added { title, .. } = seen {
            added.push(title);
        }
    }
    assert_eq!(added, ["Song s3"], "only what someone queued");
}

#[tokio::test]
async fn a_guests_autoplay_does_not_count() {
    let (_server, _a, a_provider, _b, b_provider) = autoplay_session(None, Some(&["r1"])).await;
    a_provider.local(advance("s2"));
    eventually("B on the last song", || {
        b_provider.current().as_deref() == Some("s2")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        b_provider.recommended_for().is_empty(),
        "only the host's app is asked"
    );
    assert_eq!(b_provider.titles(), ["Song s2"]);
    assert_eq!(a_provider.titles(), ["Song s2"]);
}

#[tokio::test]
async fn the_host_switching_autoplay_in_the_app_takes_effect_at_once() {
    let (_server, a, a_provider, _b, b_provider) =
        autoplay_session(Some(&["r1", "r2"]), None).await;
    assert!(a.status().autoplay, "read from the app");
    a_provider.local(advance("s2"));
    eventually("the host's pick is up next", || {
        b_provider.titles() == ["Song s2", "Song r1"]
    })
    .await;

    // Off in the music app: the song autoplay added leaves the queue.
    a_provider.press_autoplay(false);
    eventually("the added song is gone for everyone", || {
        b_provider.titles() == ["Song s2"] && a_provider.titles() == ["Song s2"]
    })
    .await;
    assert!(!a.status().autoplay);

    // On again: the last song's radio is asked for anew.
    a_provider.press_autoplay(true);
    eventually("added again", || {
        b_provider.titles() == ["Song s2", "Song r1"]
    })
    .await;
    assert_eq!(a_provider.recommended_for(), ["s2", "s2"]);

    // Attune never wrote the setting, so there's nothing of it to put back:
    // the adapters' restore leaves autoplay alone.
    a.leave().await.expect("leave");
    assert_eq!(
        settings_log(&a_provider),
        ["prepare", r#"restore {"autoPlay":true,"shuffle":true}"#]
    );
}

#[tokio::test]
async fn switching_autoplay_in_attune_switches_the_apps_own() {
    let (_server, a, a_provider, _b, b_provider) =
        autoplay_session(Some(&["r1", "r2"]), None).await;
    a_provider.local(advance("s2"));
    eventually("the host's pick is up next", || {
        b_provider.titles() == ["Song s2", "Song r1"]
    })
    .await;
    assert!(
        a_provider.autoplay_set.lock().unwrap().is_empty(),
        "nothing changed without a click"
    );

    a.set_autoplay(false).await.expect("autoplay off");
    assert!(!a.status().autoplay);
    eventually("the added song is gone", || {
        b_provider.titles() == ["Song s2"]
    })
    .await;

    a.set_autoplay(true).await.expect("autoplay on");
    eventually("added again", || {
        b_provider.titles() == ["Song s2", "Song r1"]
    })
    .await;
    assert_eq!(*a_provider.autoplay_set.lock().unwrap(), [false, true]);
    assert_eq!(
        a_provider.recommended_for(),
        ["s2", "s2"],
        "the echo asks nothing more"
    );
}

#[tokio::test]
async fn a_listeners_own_autoplay_song_gives_way_to_the_sessions_ended_song() {
    let (server, a, a_provider, b, b_provider) = autoplay_session(None, Some(&["r1"])).await;
    let session_id = a.credentials().code.clone();
    assert!(b.status().autoplay, "the listener's setting is read");
    a_provider.local(advance("s2"));
    eventually("B on the last song", || {
        b_provider.current().as_deref() == Some("s2")
    })
    .await;
    a_provider.local(Op::PlaybackSeek {
        entry_id: "s2".to_owned(),
        position_ms: 199_000,
    });
    tokio::time::sleep(Duration::from_millis(1_500)).await;

    // B's app plays a song of its own once the last one ends.
    b_provider.own_autoplay();
    eventually("B is back on the session's song, paused", || {
        b_provider.current().as_deref() == Some("s2") && !b_provider.playing()
    })
    .await;
    eventually("the session is paused at its end", || {
        !server.session_state(&session_id).playback.is_playing
    })
    .await;
    assert!(
        b_provider.recommended_for().is_empty(),
        "only the host's app is asked"
    );
    assert_eq!(server.session_state(&session_id).queue.len(), 1);
}

#[tokio::test]
async fn autoplay_waits_while_the_last_song_repeats() {
    let (_server, a, a_provider, _b, b_provider) = autoplay_session(Some(&["r1"]), None).await;
    a.edit_queue(QueueEdit::Repeat(RepeatMode::One))
        .await
        .expect("repeat");
    a_provider.local(advance("s2"));
    eventually("B on the last song", || {
        b_provider.current().as_deref() == Some("s2")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        a_provider.recommended_for().is_empty(),
        "a repeated song never ends"
    );

    a.edit_queue(QueueEdit::Repeat(RepeatMode::Off))
        .await
        .expect("repeat off");
    eventually("added once repeat is off", || {
        b_provider.titles() == ["Song s2", "Song r1"]
    })
    .await;
}

#[tokio::test]
async fn a_session_that_already_ran_out_moves_on_to_the_autoplay_song() {
    // The host starts hosting with the last song over: paused at its end,
    // as the apps leave it when the queue runs out.
    let server = TestServer::start().await;
    let a_provider = FakeProvider::new(&["s1"]);
    a_provider.autoplays(&["r1"]);
    {
        let mut state = a_provider.state.lock().unwrap();
        state.playback.is_playing = false;
        state.playback.position_ms = 199_000;
    }
    let a = SessionRuntime::create(a_provider.clone(), config(&server, "a"))
        .await
        .expect("create");
    eventually("moved on to the added song, playing", || {
        a_provider.titles() == ["Song r1"] && a_provider.playing()
    })
    .await;
    let session_id = a.credentials().code.clone();
    let state = server.session_state(&session_id);
    assert_eq!(state.queue.len(), 1);
    assert!(state.playback.is_playing);
}

#[tokio::test]
async fn a_song_only_a_quiet_listener_can_play_is_moved_past_once_it_is_over() {
    // Seen live (2026-12-09): the host was the only one who could play the
    // song and stopped following; the others waited until someone removed
    // it. Here A, the host, has the song but never moves on.
    let server = TestServer::start().await;
    let a_provider = FakeProvider::new(&[]);
    let mut over = music(&["s2", "s3"]);
    over.playback.position_ms = 204_000; // of 200 s
    *a_provider.state.lock().unwrap() = over;
    let mut a_config = config(&server, "a");
    a_config.others_can_control = false;
    let a = SessionRuntime::create(a_provider.clone(), a_config)
        .await
        .expect("create");
    let b_provider = FakeProvider::new(&["x1"]);
    b_provider.missing("s2");
    let b = SessionRuntime::join(
        b_provider.clone(),
        config(&server, "b"),
        a.credentials().clone(),
    )
    .await
    .expect("join");

    sync_is(&b, SyncState::WaitingForNextSong).await;
    // Its end gets a moment first: those who can play it move on then.
    eventually_within(Duration::from_secs(10), "B moves everyone on to s3", || {
        a_provider.current().as_deref() == Some("s3")
    })
    .await;
    sync_is(&b, SyncState::Synced).await;
    assert_eq!(b_provider.current().as_deref(), Some("s3"));
}

#[tokio::test]
async fn a_song_only_others_can_play_is_waited_out_while_it_lasts() {
    let s = session(&["s2"]).await;
    let session_id = s.a.credentials().code.clone();
    s.a_provider.local(advance("s2"));
    sync_is(&s.b, SyncState::WaitingForNextSong).await;
    let sequence = s.server.sequence(&session_id);

    // s2 has 200 s to go: B doesn't move anyone on.
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    assert_eq!(s.server.sequence(&session_id), sequence);
    assert_eq!(s.a_provider.current().as_deref(), Some("s2"));
}

#[tokio::test]
async fn the_host_removes_a_listener() {
    let s = hosted_session(music(&["s1", "s2"]), false).await;
    eventually("A may remove others", || s.a.status().can_remove).await;
    assert!(!s.b.status().can_remove);
    let mut notices = s.b.notices();

    s.a.remove_participant("b".to_owned())
        .await
        .expect("remove");
    eventually("B's session ended", || {
        s.b.status().sync == SyncState::Ended
    })
    .await;
    let ended = async {
        loop {
            if let Notice::Ended { reason } = notices.recv().await.expect("a notice") {
                return reason;
            }
        }
    };
    assert_eq!(timeout(WAIT, ended).await.expect("in time"), "removed");
    eventually("A is alone", || s.a.status().participants.len() == 1).await;
}
