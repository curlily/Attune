//! Authoritative per-session logic, without I/O.
//!
//! The relay server owns one [`SessionCoordinator`] per session and feeds it
//! messages together with the current server time. The coordinator returns the
//! messages to send ([`Outbound`]); delivering them is the caller's job. This
//! keeps all sequencing and acceptance rules testable without sockets.
//!
//! # Acceptance rules
//!
//! 1. Operations that change nothing ([`state::is_noop`]) are acked with
//!    `applied: false` and get no sequence, e.g. every client reporting the
//!    same song-end advance.
//! 2. Only `queue.replace` is checked for staleness: it is rejected if the
//!    queue changed after its `baseSequence`. Pauses and seeks by others never
//!    invalidate it.
//! 3. Everything else is validated against the current state
//!    ([`state::apply`]); if it still makes sense it is accepted.
//!
//! Accepted operations are acked to the sender and broadcast to everyone
//! else, so the sender never receives its own operation back.
//!
//! # Songs nobody can play
//!
//! Participants report which queue entries their provider could not find
//! (`participant.setUnavailable`). *Listeners* are participants who haven't
//! stepped out, including ones briefly disconnected. If there is at least one
//! listener and none of them can play the current entry, the coordinator
//! issues its own `playback.advance` to the next entry someone can play (or
//! pauses if there is none). Server-issued operations go to everyone with
//! `originClientId: null`. The check runs after every change that could
//! matter: queue changes, reports, status changes, and participants leaving.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::{
    PROTOCOL_VERSION, memory,
    messages::{
        ClientHello, ClientMessage, CreateSession, ErrorCode, FEATURE_FOUND_TRACKS,
        FEATURE_REMOVAL, FoundTrack, JoinSession, MAX_DISPLAY_NAME_CHARS, MAX_FEATURES,
        MAX_FOUND_PROVIDER_LEN, MAX_FOUND_TRACK_ID_LEN, MAX_FOUND_TRACKS_PER_MESSAGE, MAX_ID_LEN,
        MAX_PROVIDER_LABEL_CHARS, OperationRequest, Participant, ParticipantStatus, RejectCode,
        ServerMessage, SessionControl,
    },
    model::{QueueEntry, RepeatMode, SessionMusicState, SessionOperation, SessionSnapshot},
    state,
};

/// Who a message is for. `All` and `AllExcept` mean all *connected*
/// participants; the caller resolves them to sockets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recipient {
    Client(String),
    AllExcept(String),
    All,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outbound {
    pub to: Recipient,
    pub message: ServerMessage,
}

impl Outbound {
    fn to_client(client_id: &str, message: ServerMessage) -> Self {
        Self {
            to: Recipient::Client(client_id.to_owned()),
            message,
        }
    }
}

/// A failed `session.create` / `session.join`. The connection stays unbound.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct HandshakeError {
    pub code: ErrorCode,
    pub message: String,
}

impl HandshakeError {
    fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn into_message(self) -> ServerMessage {
        ServerMessage::Error {
            code: self.code,
            message: self.message,
        }
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID_LEN && !id.chars().any(char::is_control)
}

fn clean_label(value: &str, max_chars: usize) -> Option<String> {
    let value = value.trim();
    let ok = !value.is_empty()
        && value.chars().count() <= max_chars
        && !value.chars().any(char::is_control);
    ok.then(|| value.to_owned())
}

/// Check the protocol version and normalize identity fields (trimmed names,
/// empty provider label becomes `None`).
pub fn validate_hello(hello: &ClientHello) -> Result<ClientHello, HandshakeError> {
    if hello.protocol_version != PROTOCOL_VERSION {
        return Err(HandshakeError::new(
            ErrorCode::UnsupportedVersion,
            format!(
                "protocol version {} is not supported; this server speaks {PROTOCOL_VERSION}",
                hello.protocol_version
            ),
        ));
    }
    if !valid_id(&hello.client_id) {
        return Err(HandshakeError::new(
            ErrorCode::InvalidIdentity,
            "invalid client id",
        ));
    }
    let display_name =
        clean_label(&hello.display_name, MAX_DISPLAY_NAME_CHARS).ok_or_else(|| {
            HandshakeError::new(
                ErrorCode::InvalidIdentity,
                format!("display name must be 1-{MAX_DISPLAY_NAME_CHARS} characters"),
            )
        })?;
    let provider = match hello.provider.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(label) => Some(clean_label(label, MAX_PROVIDER_LABEL_CHARS).ok_or_else(|| {
            HandshakeError::new(ErrorCode::InvalidIdentity, "invalid provider label")
        })?),
    };
    if hello.features.len() > MAX_FEATURES {
        return Err(HandshakeError::new(
            ErrorCode::InvalidIdentity,
            "too many features",
        ));
    }
    // Only the ones this server knows; the reply lists them back.
    let mut features: Vec<String> = hello
        .features
        .iter()
        .filter(|feature| [FEATURE_FOUND_TRACKS, FEATURE_REMOVAL].contains(&feature.as_str()))
        .cloned()
        .collect();
    features.dedup();
    Ok(ClientHello {
        protocol_version: hello.protocol_version,
        client_id: hello.client_id.clone(),
        display_name,
        provider,
        features,
    })
}

fn lists(hello: &ClientHello, feature: &str) -> bool {
    hello.features.iter().any(|f| f == feature)
}

/// Compare secrets without an early exit on the first differing byte.
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0u8, |acc, (l, r)| acc | (l ^ r))
            == 0
}

/// How far into a repeated song a restart may be reported (clients notice
/// the song ended a little late).
const RESTART_SLACK_MS: u64 = 3_000;

#[derive(Debug)]
pub struct SessionCoordinator {
    session_id: String,
    /// Each participant's rejoin secret, by client ID. Never logged.
    rejoin_secrets: HashMap<String, String>,
    max_participants: usize,
    /// Client ID of the host, whose rule below counts.
    host: String,
    /// The host's "Allow others to change what's playing".
    others_can_control: bool,
    sequence: u64,
    /// Sequence of the last accepted operation that changed queue structure.
    last_queue_change_seq: u64,
    state: SessionMusicState,
    updated_at_ms: u64,
    /// In join order.
    participants: Vec<Participant>,
    /// Clients that understand `tracks.found`.
    found_clients: HashSet<String>,
    /// Clients that understand being removed.
    removal_clients: HashSet<String>,
    /// Client IDs the host removed: they can't join again, whoever hosts.
    removed: HashSet<String>,
    /// Each queue entry's song as listeners' services found it.
    found: HashMap<String, FoundIds>,
}

/// One entry's song on each service that found it, and its ISRC if
/// someone's service had one.
#[derive(Debug, Default)]
struct FoundIds {
    ids: BTreeMap<String, String>,
    isrc: Option<String>,
}

/// A `BTreeMap` sets aside room for 11 entries at a time.
const FOUND_NODE_BYTES: usize = 11 * size_of::<(String, String)>();

impl FoundIds {
    fn approx_bytes(&self) -> usize {
        let ids: usize = self
            .ids
            .iter()
            .map(|(provider, id)| provider.capacity() + id.capacity())
            .sum();
        // Its nodes are at least about half full.
        self.ids.len().div_ceil(5) * FOUND_NODE_BYTES + ids + memory::text(&self.isrc)
    }
}

fn token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && !value.chars().any(|c| c.is_control() || c.is_whitespace())
}

impl SessionCoordinator {
    /// Create a session. `session_id` (the join code) and the creator's
    /// `rejoin_secret` are generated by the caller (the server owns the
    /// randomness).
    pub fn create(
        session_id: String,
        rejoin_secret: String,
        request: CreateSession,
        max_participants: usize,
        now_ms: u64,
    ) -> Result<(Self, Vec<Outbound>), HandshakeError> {
        let hello = validate_hello(&request.hello)?;
        state::validate_state(&request.initial_state)
            .map_err(|error| HandshakeError::new(ErrorCode::InvalidState, error.to_string()))?;

        // Keep the creator's reported position but restamp it with the server
        // clock; client clocks are not comparable with each other.
        let mut initial_state = request.initial_state;
        initial_state.playback.position_captured_at_ms = now_ms;

        let creator_id = hello.client_id.clone();
        let others_can_control = request.others_can_control.unwrap_or(true);
        let mut coordinator = Self {
            host: creator_id.clone(),
            others_can_control,
            session_id,
            rejoin_secrets: HashMap::from([(hello.client_id.clone(), rejoin_secret.clone())]),
            max_participants: max_participants.max(1),
            sequence: 0,
            last_queue_change_seq: 0,
            state: initial_state,
            updated_at_ms: now_ms,
            participants: Vec::new(),
            found_clients: HashSet::new(),
            removal_clients: HashSet::new(),
            removed: HashSet::new(),
            found: HashMap::new(),
        };
        coordinator.note_features(&hello);
        coordinator
            .participants
            .push(participant(hello, ParticipantStatus::Synced));

        let outbound = vec![
            Outbound::to_client(
                &creator_id,
                ServerMessage::Created {
                    session_id: coordinator.session_id.clone(),
                    rejoin_secret,
                    snapshot: coordinator.snapshot(now_ms),
                    features: coordinator.features_of(&creator_id),
                },
            ),
            coordinator.participants_update(),
        ];
        Ok((coordinator, outbound))
    }

    /// Join with the join code, or rejoin after a reconnect. A client ID that
    /// already has a seat must prove it with its rejoin secret, since client
    /// IDs are visible to everyone in the session. `new_secret` is used only
    /// for a new participant.
    pub fn join(
        &mut self,
        request: JoinSession,
        new_secret: String,
        now_ms: u64,
    ) -> Result<Vec<Outbound>, HandshakeError> {
        let hello = validate_hello(&request.hello)?;
        let invalid = || {
            HandshakeError::new(
                ErrorCode::InvalidCredentials,
                "unknown join code or invalid rejoin secret",
            )
        };
        if request.session_id != self.session_id {
            return Err(invalid());
        }

        let client_id = hello.client_id.clone();
        if self.removed.contains(&client_id) {
            return Err(if lists(&hello, FEATURE_REMOVAL) {
                HandshakeError::new(ErrorCode::Removed, "removed from this session by the host")
            } else {
                invalid()
            });
        }
        if self.is_member(&client_id) {
            let expected = self.rejoin_secrets.get(&client_id).map(String::as_bytes);
            let given = request.rejoin_secret.as_deref().map(str::as_bytes);
            let proven = matches!((expected, given), (Some(e), Some(g)) if constant_time_eq(e, g));
            if !proven {
                return Err(invalid());
            }
        }
        // After the checks above: a refused join changes nothing.
        self.note_features(&hello);
        match self.participant_mut(&client_id) {
            Some(existing) => {
                existing.display_name = hello.display_name;
                existing.provider = hello.provider;
                existing.connected = true;
                // A returning client that had stepped out stays stepped out
                // until it reports otherwise.
                if existing.status != ParticipantStatus::Detached {
                    existing.status = ParticipantStatus::Resyncing;
                }
            }
            None => {
                if self.participants.len() >= self.max_participants {
                    return Err(HandshakeError::new(
                        ErrorCode::SessionFull,
                        "session is full",
                    ));
                }
                self.participants
                    .push(participant(hello, ParticipantStatus::Resyncing));
                self.rejoin_secrets.insert(client_id.clone(), new_secret);
            }
        }

        let rejoin_secret = self.rejoin_secrets[&client_id].clone();
        // Everything found so far, with the snapshot it refers to.
        let found = if self.found_clients.contains(&client_id) {
            self.all_found()
        } else {
            Vec::new()
        };
        Ok(vec![
            Outbound::to_client(
                &client_id,
                ServerMessage::Joined {
                    snapshot: self.snapshot(now_ms),
                    rejoin_secret,
                    features: self.features_of(&client_id),
                    found,
                },
            ),
            self.participants_update(),
        ])
    }

    /// Handle a message from a connection already bound to `client_id`.
    pub fn handle(
        &mut self,
        client_id: &str,
        message: ClientMessage,
        now_ms: u64,
    ) -> Vec<Outbound> {
        if !self.is_member(client_id) {
            return vec![error_to(
                client_id,
                ErrorCode::NotJoined,
                "not a member of this session",
            )];
        }

        match message {
            ClientMessage::Create(_) | ClientMessage::Join(_) | ClientMessage::Check { .. } => {
                vec![error_to(
                    client_id,
                    ErrorCode::AlreadyJoined,
                    "connection is already in a session",
                )]
            }
            ClientMessage::Operation(request) => self.handle_operation(client_id, request, now_ms),
            ClientMessage::ReportFound { tracks } => self.report_found(client_id, tracks),
            ClientMessage::SetStatus { status } => {
                let changed = self
                    .participant_mut(client_id)
                    .is_some_and(|p| std::mem::replace(&mut p.status, status) != status);
                if changed {
                    // Stepping out can leave nobody able to play the song.
                    self.after_change(now_ms, true)
                } else {
                    Vec::new()
                }
            }
            ClientMessage::SetUnavailable { entry_ids } => {
                self.set_unavailable(client_id, entry_ids, now_ms)
            }
            ClientMessage::SnapshotRequest { request_id } => {
                if !valid_id(&request_id) {
                    return vec![error_to(
                        client_id,
                        ErrorCode::InvalidMessage,
                        "invalid request id",
                    )];
                }
                vec![Outbound::to_client(
                    client_id,
                    ServerMessage::Snapshot {
                        request_id: Some(request_id),
                        snapshot: self.snapshot(now_ms),
                    },
                )]
            }
            ClientMessage::SetControl { others_can_control } => {
                if client_id != self.host {
                    return vec![error_to(
                        client_id,
                        ErrorCode::InvalidMessage,
                        "only the host decides who can change what's playing",
                    )];
                }
                if std::mem::replace(&mut self.others_can_control, others_can_control)
                    == others_can_control
                {
                    return Vec::new();
                }
                vec![self.participants_update()]
            }
            ClientMessage::Remove { client_id: target } => {
                self.remove_by_host(client_id, &target, now_ms)
            }
            ClientMessage::TimePing { client_time_ms } => vec![Outbound::to_client(
                client_id,
                ServerMessage::TimePong {
                    client_time_ms,
                    server_time_ms: now_ms,
                },
            )],
            ClientMessage::Leave => {
                self.participants.retain(|p| p.client_id != client_id);
                self.rejoin_secrets.remove(client_id);
                self.reassign_host();
                let mut outbound = vec![Outbound::to_client(client_id, ServerMessage::Left)];
                outbound.extend(self.after_change(now_ms, true));
                outbound
            }
        }
    }

    fn handle_operation(
        &mut self,
        client_id: &str,
        request: OperationRequest,
        now_ms: u64,
    ) -> Vec<Outbound> {
        let OperationRequest {
            operation_id,
            base_sequence,
            operation,
        } = request;

        if !valid_id(&operation_id) {
            return vec![error_to(
                client_id,
                ErrorCode::InvalidMessage,
                "invalid operation id",
            )];
        }
        if base_sequence > self.sequence {
            return vec![self.reject(
                client_id,
                operation_id,
                RejectCode::InvalidOperation,
                "baseSequence is ahead of the session".to_owned(),
            )];
        }

        let sender = self
            .participants
            .iter()
            .find(|p| p.client_id == client_id)
            .map(|p| p.display_name.clone());
        let operation = state::stamp_added_by(&self.state, operation, sender.as_deref());

        if state::is_noop(&self.state, &operation, now_ms) {
            return vec![Outbound::to_client(
                client_id,
                ServerMessage::OperationAck {
                    operation_id,
                    sequence: self.sequence,
                    applied: false,
                    accepted_at_ms: now_ms,
                },
            )];
        }

        if matches!(operation, SessionOperation::QueueReplace { .. })
            && base_sequence < self.last_queue_change_seq
        {
            return vec![self.reject(
                client_id,
                operation_id,
                RejectCode::StaleQueue,
                "the queue changed after this edit was made".to_owned(),
            )];
        }

        if !self.may_change(client_id, &operation, now_ms) {
            return vec![self.reject(
                client_id,
                operation_id,
                RejectCode::NotAllowed,
                "only the host can change what's playing".to_owned(),
            )];
        }

        let next = match state::apply(&self.state, &operation, now_ms) {
            Ok(next) => next,
            Err(error) => {
                return vec![self.reject(
                    client_id,
                    operation_id,
                    RejectCode::InvalidOperation,
                    error.to_string(),
                )];
            }
        };

        let changes_queue = operation.changes_queue();
        self.sequence += 1;
        if changes_queue {
            self.last_queue_change_seq = self.sequence;
        }
        self.state = next;
        self.updated_at_ms = now_ms;

        let mut outbound = vec![
            Outbound::to_client(
                client_id,
                ServerMessage::OperationAck {
                    operation_id,
                    sequence: self.sequence,
                    applied: true,
                    accepted_at_ms: now_ms,
                },
            ),
            Outbound {
                to: Recipient::AllExcept(client_id.to_owned()),
                message: ServerMessage::OperationAccepted {
                    sequence: self.sequence,
                    origin_client_id: Some(client_id.to_owned()),
                    operation,
                    accepted_at_ms: now_ms,
                },
            },
        ];
        if changes_queue {
            outbound.extend(self.after_change(now_ms, false));
        }
        outbound
    }

    /// Store a participant's complete unavailable set (deduplicated and
    /// limited to entries currently in the queue).
    fn set_unavailable(
        &mut self,
        client_id: &str,
        entry_ids: Vec<String>,
        now_ms: u64,
    ) -> Vec<Outbound> {
        if entry_ids.len() > state::MAX_QUEUE_ENTRIES || !entry_ids.iter().all(|id| valid_id(id)) {
            return vec![error_to(
                client_id,
                ErrorCode::InvalidMessage,
                "invalid unavailable entry list",
            )];
        }
        let in_queue: HashSet<&str> = self
            .state
            .queue
            .iter()
            .map(|e| e.entry_id.as_str())
            .collect();
        let mut seen = HashSet::new();
        let reported: Vec<String> = entry_ids
            .into_iter()
            .filter(|id| in_queue.contains(id.as_str()) && seen.insert(id.clone()))
            .collect();

        let changed = self.participant_mut(client_id).is_some_and(|p| {
            std::mem::replace(&mut p.unavailable_entry_ids, reported) != p.unavailable_entry_ids
        });
        self.after_change(now_ms, changed)
    }

    /// Follow-up after anything that may affect who can play what: skip a
    /// current song nobody can play, drop reports for entries that left the
    /// queue, and publish the participant list if it changed.
    fn after_change(&mut self, now_ms: u64, participants_changed: bool) -> Vec<Outbound> {
        let mut outbound = self.skip_unplayable(now_ms);
        let pruned = self.prune_unavailable();
        if participants_changed || pruned {
            outbound.push(self.participants_update());
        }
        outbound
    }

    fn prune_unavailable(&mut self) -> bool {
        let in_queue: HashSet<&str> = self
            .state
            .queue
            .iter()
            .map(|e| e.entry_id.as_str())
            .collect();
        // Found songs are kept as long as their entries. Nobody is told:
        // clients drop them with the entries too.
        self.found.retain(|id, _| in_queue.contains(id.as_str()));
        let mut changed = false;
        for participant in &mut self.participants {
            let before = participant.unavailable_entry_ids.len();
            participant
                .unavailable_entry_ids
                .retain(|id| in_queue.contains(id.as_str()));
            changed |= participant.unavailable_entry_ids.len() != before;
        }
        changed
    }

    /// If no listener can play the current entry, advance to the next one
    /// someone can play, or pause when there is none.
    fn skip_unplayable(&mut self, now_ms: u64) -> Vec<Outbound> {
        let listeners: Vec<HashSet<&str>> = self
            .participants
            .iter()
            .filter(|p| p.status != ParticipantStatus::Detached)
            .map(|p| p.unavailable_entry_ids.iter().map(String::as_str).collect())
            .collect();
        if listeners.is_empty() {
            return Vec::new();
        }
        let unplayable =
            |entry_id: &str| listeners.iter().all(|missing| missing.contains(entry_id));

        let Some(current) = self.state.current_entry_id.as_deref() else {
            return Vec::new();
        };
        if !unplayable(current) {
            return Vec::new();
        }

        let next = self
            .state
            .queue
            .iter()
            .skip(1)
            .find(|entry| !unplayable(&entry.entry_id))
            .map(|entry| entry.entry_id.clone());
        let operation = match next {
            Some(target_entry_id) => SessionOperation::PlaybackAdvance {
                target_entry_id,
                position_ms: 0,
                is_playing: self.state.playback.is_playing,
            },
            None if self.state.playback.is_playing => {
                SessionOperation::PlaybackSetPlaying { is_playing: false }
            }
            None => return Vec::new(),
        };
        drop(listeners);

        let Ok(next_state) = state::apply(&self.state, &operation, now_ms) else {
            return Vec::new();
        };
        self.sequence += 1;
        if operation.changes_queue() {
            self.last_queue_change_seq = self.sequence;
        }
        self.state = next_state;
        self.updated_at_ms = now_ms;

        vec![Outbound {
            to: Recipient::All,
            message: ServerMessage::OperationAccepted {
                sequence: self.sequence,
                origin_client_id: None,
                operation,
                accepted_at_ms: now_ms,
            },
        }]
    }

    fn reject(
        &self,
        client_id: &str,
        operation_id: String,
        code: RejectCode,
        message: String,
    ) -> Outbound {
        Outbound::to_client(
            client_id,
            ServerMessage::OperationRejected {
                operation_id,
                code,
                message,
                current_sequence: self.sequence,
            },
        )
    }

    /// Mark a participant's socket as gone (`false`) or back (`true`).
    /// Returns a participants update if anything changed.
    pub fn set_connected(&mut self, client_id: &str, connected: bool) -> Vec<Outbound> {
        let changed = self
            .participant_mut(client_id)
            .is_some_and(|p| std::mem::replace(&mut p.connected, connected) != connected);
        if changed {
            vec![self.participants_update()]
        } else {
            Vec::new()
        }
    }

    /// Remove a participant whose reconnect grace period expired.
    pub fn remove(&mut self, client_id: &str, now_ms: u64) -> Vec<Outbound> {
        let before = self.participants.len();
        self.participants.retain(|p| p.client_id != client_id);
        self.rejoin_secrets.remove(client_id);
        self.reassign_host();
        if self.participants.len() != before {
            self.after_change(now_ms, true)
        } else {
            Vec::new()
        }
    }

    /// Take `target` out for good, as asked by `client_id`. Someone who is
    /// already gone is no error: they may have left at the same moment.
    fn remove_by_host(&mut self, client_id: &str, target: &str, now_ms: u64) -> Vec<Outbound> {
        if client_id != self.host || target == client_id {
            return vec![error_to(
                client_id,
                ErrorCode::InvalidMessage,
                "only the host can remove someone, and not themselves",
            )];
        }
        if !self.is_member(target) {
            return Vec::new();
        }
        let message = if self.removal_clients.contains(target) {
            ServerMessage::Removed
        } else {
            ServerMessage::Left
        };
        self.removed.insert(target.to_owned());
        let mut outbound = vec![Outbound::to_client(target, message)];
        outbound.extend(self.remove(target, now_ms));
        outbound
    }

    fn note_features(&mut self, hello: &ClientHello) {
        for (feature, clients) in [
            (FEATURE_FOUND_TRACKS, &mut self.found_clients),
            (FEATURE_REMOVAL, &mut self.removal_clients),
        ] {
            if lists(hello, feature) {
                clients.insert(hello.client_id.clone());
            } else {
                clients.remove(&hello.client_id);
            }
        }
    }

    /// The features to list back to `client_id` in its handshake reply.
    fn features_of(&self, client_id: &str) -> Vec<String> {
        [
            (FEATURE_FOUND_TRACKS, &self.found_clients),
            (FEATURE_REMOVAL, &self.removal_clients),
        ]
        .into_iter()
        .filter(|(_, clients)| clients.contains(client_id))
        .map(|(feature, _)| feature.to_owned())
        .collect()
    }

    fn all_found(&self) -> Vec<FoundTrack> {
        let mut tracks: Vec<FoundTrack> = self
            .found
            .iter()
            .flat_map(|(entry_id, found)| {
                found.ids.iter().map(|(provider, id)| FoundTrack {
                    entry_id: entry_id.clone(),
                    provider: provider.clone(),
                    provider_track_id: id.clone(),
                    isrc: found.isrc.clone(),
                })
            })
            .collect();
        tracks.sort_by(|a, b| (&a.entry_id, &a.provider).cmp(&(&b.entry_id, &b.provider)));
        tracks
    }

    /// Songs `client_id`'s service found. Each service's first ID for an
    /// entry is kept (a later, different one is ignored), and an ISRC only
    /// fills in for an entry that came without one. What is new goes to
    /// the other clients that understand it.
    fn report_found(&mut self, client_id: &str, tracks: Vec<FoundTrack>) -> Vec<Outbound> {
        let valid = tracks.len() <= MAX_FOUND_TRACKS_PER_MESSAGE
            && tracks.iter().all(|track| {
                valid_id(&track.entry_id)
                    && token(&track.provider, MAX_FOUND_PROVIDER_LEN)
                    && token(&track.provider_track_id, MAX_FOUND_TRACK_ID_LEN)
                    && track
                        .isrc
                        .as_deref()
                        .is_none_or(|isrc| token(isrc, state::MAX_ISRC_LEN))
            });
        if !valid {
            return vec![error_to(
                client_id,
                ErrorCode::InvalidMessage,
                "invalid found tracks",
            )];
        }
        let mut new = Vec::new();
        for track in tracks {
            let Some(entry) = self
                .state
                .queue
                .iter()
                .find(|entry| entry.entry_id == track.entry_id)
            else {
                continue; // left the queue meanwhile
            };
            // The queuer's own ID came with the song already.
            if entry.track.provider.as_deref() == Some(track.provider.as_str()) {
                continue;
            }
            let has_isrc = entry.track.isrc.is_some();
            let found = self.found.entry(track.entry_id.clone()).or_default();
            let mut added = false;
            if !found.ids.contains_key(&track.provider) {
                found
                    .ids
                    .insert(track.provider.clone(), track.provider_track_id.clone());
                added = true;
            }
            if !has_isrc && found.isrc.is_none() && track.isrc.is_some() {
                found.isrc = track.isrc.clone();
                added = true;
            }
            if added {
                new.push(FoundTrack {
                    isrc: found.isrc.clone(),
                    provider_track_id: found.ids[&track.provider].clone(),
                    ..track
                });
            }
        }
        if new.is_empty() {
            return Vec::new();
        }
        let mut recipients: Vec<&String> = self
            .found_clients
            .iter()
            .filter(|id| id.as_str() != client_id)
            .collect();
        recipients.sort();
        recipients
            .into_iter()
            .map(|id| {
                Outbound::to_client(
                    id,
                    ServerMessage::FoundTracks {
                        tracks: new.clone(),
                    },
                )
            })
            .collect()
    }

    pub fn snapshot(&self, now_ms: u64) -> SessionSnapshot {
        SessionSnapshot {
            protocol_version: PROTOCOL_VERSION,
            session_id: self.session_id.clone(),
            revision: self.sequence,
            updated_at_ms: self.updated_at_ms,
            state: state::at_time(&self.state, now_ms),
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    pub fn state(&self) -> &SessionMusicState {
        &self.state
    }

    pub fn participants(&self) -> &[Participant] {
        &self.participants
    }

    pub fn is_member(&self, client_id: &str) -> bool {
        self.participants.iter().any(|p| p.client_id == client_id)
    }

    pub fn is_empty(&self) -> bool {
        self.participants.is_empty()
    }

    /// Roughly how much memory the session takes.
    pub fn approx_bytes(&self) -> usize {
        let participants: usize = self
            .participants
            .iter()
            .map(|p| {
                // Its client ID is also a key of the maps here and in the relay.
                size_of::<Participant>()
                    + 4 * (p.client_id.capacity() + size_of::<String>())
                    + p.display_name.capacity()
                    + memory::text(&p.provider)
                    + memory::texts(&p.unavailable_entry_ids)
            })
            .sum();
        let secrets: usize = self.rejoin_secrets.values().map(String::capacity).sum();
        let removed: usize = self
            .removed
            .iter()
            .map(|id| id.capacity() + size_of::<String>())
            .sum();
        let found: usize = self
            .found
            .iter()
            .map(|(id, found)| id.capacity() + found.approx_bytes())
            .sum();
        size_of::<Self>()
            + memory::queue(&self.state.queue)
            + participants
            + secrets
            + removed
            + self.found.capacity() * size_of::<(String, FoundIds)>()
            + found
    }

    /// Roughly how much memory `message` could add to the session, at most.
    /// 0 for everything that keeps it the same size or makes it smaller.
    pub fn growth(&self, client_id: &str, message: &ClientMessage) -> usize {
        match message {
            ClientMessage::Operation(request) => match &request.operation {
                SessionOperation::QueueReplace { entries, .. } => {
                    memory::queue(entries).saturating_sub(memory::queue(&self.state.queue))
                }
                SessionOperation::QueueInsert { entry, .. } => {
                    size_of::<QueueEntry>() + memory::entry(entry)
                }
                _ => 0,
            },
            ClientMessage::ReportFound { tracks } => tracks
                .iter()
                .map(|track| {
                    size_of::<(String, FoundIds)>()
                        + FOUND_NODE_BYTES
                        + track.entry_id.len()
                        + track.provider.len()
                        + track.provider_track_id.len()
                        + memory::text(&track.isrc)
                })
                .sum(),
            ClientMessage::SetUnavailable { entry_ids } => {
                let before = self
                    .participants
                    .iter()
                    .find(|p| p.client_id == client_id)
                    .map_or(0, |p| memory::texts(&p.unavailable_entry_ids));
                memory::texts(entry_ids).saturating_sub(before)
            }
            _ => 0,
        }
    }

    /// The answer to a message there is no memory for (see [`Self::growth`]).
    /// The sender's app then goes back to what the session has.
    pub fn refuse(&self, client_id: &str, message: ClientMessage) -> Vec<Outbound> {
        const FULL: &str = "the server is full";
        match message {
            ClientMessage::Operation(request) if valid_id(&request.operation_id) => {
                vec![self.reject(
                    client_id,
                    request.operation_id,
                    RejectCode::InvalidOperation,
                    FULL.to_owned(),
                )]
            }
            // Only saves others a search.
            ClientMessage::ReportFound { .. } => Vec::new(),
            _ => vec![error_to(client_id, ErrorCode::ServerBusy, FULL)],
        }
    }

    fn participant_mut(&mut self, client_id: &str) -> Option<&mut Participant> {
        self.participants
            .iter_mut()
            .find(|p| p.client_id == client_id)
    }

    fn participants_update(&self) -> Outbound {
        Outbound {
            to: Recipient::All,
            message: ServerMessage::Participants {
                participants: self.participants.clone(),
                control: Some(self.control()),
            },
        }
    }

    pub fn control(&self) -> SessionControl {
        SessionControl {
            host_client_id: self.host.clone(),
            others_can_control: self.others_can_control,
        }
    }

    /// Whether `client_id` may make this change. The host always may;
    /// others only if the host allows it, except to move on when the song
    /// has ended (every client reports that, and the first report wins).
    fn may_change(&self, client_id: &str, operation: &SessionOperation, now_ms: u64) -> bool {
        if client_id == self.host || self.others_can_control {
            return true;
        }
        let ends_song = match operation {
            SessionOperation::PlaybackAdvance { .. } => true,
            // Repeat one: the song starting over is how it ends.
            SessionOperation::PlaybackSeek { position_ms, .. } => {
                self.state.repeat == RepeatMode::One && *position_ms <= RESTART_SLACK_MS
            }
            _ => false,
        };
        ends_song && self.song_is_ending(now_ms)
    }

    /// The current song is playing within its last few seconds (or past).
    fn song_is_ending(&self, now_ms: u64) -> bool {
        const END_SLACK_MS: u64 = 5_000;
        let Some(duration) = self
            .state
            .queue
            .first()
            .and_then(|entry| entry.track.duration_ms)
        else {
            return false;
        };
        self.state.playback.is_playing
            && state::position_at(&self.state, now_ms) + END_SLACK_MS >= duration
    }

    /// After the host leaves, whoever has been here longest hosts, and the
    /// session opens up until their own setting arrives: the old host's
    /// rule shouldn't outlive them.
    fn reassign_host(&mut self) {
        if self.is_member(&self.host) {
            return;
        }
        if let Some(next) = self.participants.first() {
            self.host = next.client_id.clone();
            self.others_can_control = true;
        }
    }
}

fn participant(hello: ClientHello, status: ParticipantStatus) -> Participant {
    Participant {
        client_id: hello.client_id,
        display_name: hello.display_name,
        provider: hello.provider,
        status,
        connected: true,
        unavailable_entry_ids: Vec::new(),
    }
}

fn error_to(client_id: &str, code: ErrorCode, message: &str) -> Outbound {
    Outbound::to_client(
        client_id,
        ServerMessage::Error {
            code,
            message: message.to_owned(),
        },
    )
}
