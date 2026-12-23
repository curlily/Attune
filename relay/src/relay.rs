//! Every running session, and who is connected to it.

use std::{
    collections::{HashMap, VecDeque},
    net::IpAddr,
};

use attune_protocol::{
    ClientMessage, CreateSession, ErrorCode, JOIN_CODE_ALPHABET, JOIN_CODE_LEN, JoinSession,
    ServerMessage,
    coordinator::{Outbound, Recipient, SessionCoordinator},
    normalize_join_code,
};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::{
    RelayConfig,
    limiter::{AddressLimiter, JoinLimiter, ParticipantLimiter},
};

/// Beyond this many sessions, free join codes get hard to find.
const MAX_SESSIONS: usize = JOIN_CODE_ALPHABET.len().pow(JOIN_CODE_LEN as u32) / 2;

/// The write side of one WebSocket. The relay drops it to say the connection
/// is finished; the socket must then close, once what was sent is out.
pub trait Connection {
    /// Queue one message. `false` if the client is gone or can't keep up.
    fn send(&self, text: &str) -> bool;
}

/// A connection's place in a session, after a successful create/join.
#[derive(Debug, Clone)]
pub struct Seat {
    code: String,
    client_id: String,
    connection_id: u64,
    ip: IpAddr,
}

struct Connected<C> {
    id: u64,
    connection: C,
}

struct Session<C> {
    /// Who created it, as the limits per address count it; `None` if they
    /// don't apply.
    source: Option<IpAddr>,
    /// About how much memory it takes, as of the last message.
    bytes: usize,
    /// For log lines only (never the join code).
    log_id: String,
    coordinator: SessionCoordinator,
    /// Current connection of each connected participant.
    connections: HashMap<String, Connected<C>>,
    /// When each disconnected participant's connection was lost.
    disconnected_since: HashMap<String, u64>,
    /// What each participant may still send.
    limiters: HashMap<String, ParticipantLimiter>,
}

pub struct Relay<C> {
    config: RelayConfig,
    /// By join code.
    sessions: HashMap<String, Session<C>>,
    limiter: JoinLimiter,
    addresses: AddressLimiter,
    last_connection_id: u64,
}

/// A refused create/join: the connection back, and what to tell it (boxed:
/// `ServerMessage` is large).
type Refused<C> = Box<(C, ServerMessage)>;

fn error_message(code: ErrorCode, message: &str) -> ServerMessage {
    ServerMessage::Error {
        code,
        message: message.to_owned(),
    }
}

fn flooding() -> ServerMessage {
    error_message(
        ErrorCode::RateLimited,
        "too many messages; try again in a minute",
    )
}

/// Serialize and send; `false` if the connection should be dropped.
fn send(connection: &impl Connection, message: &ServerMessage) -> bool {
    match serde_json::to_string(message) {
        Ok(text) => connection.send(&text),
        Err(_) => true,
    }
}

/// A rejoin secret: 244 random bits from two v4 UUIDs, as hex.
fn new_secret() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

/// A random join code. Bytes are drawn from v4 UUIDs and kept only below
/// the largest multiple of the alphabet size, so every letter is equally
/// likely.
fn random_code() -> String {
    let limit = (256 / JOIN_CODE_ALPHABET.len() * JOIN_CODE_ALPHABET.len()) as u8;
    let mut code = String::with_capacity(JOIN_CODE_LEN);
    while code.len() < JOIN_CODE_LEN {
        for byte in Uuid::new_v4().into_bytes() {
            if byte < limit && code.len() < JOIN_CODE_LEN {
                code.push(char::from(
                    JOIN_CODE_ALPHABET[usize::from(byte) % JOIN_CODE_ALPHABET.len()],
                ));
            }
        }
    }
    code
}

/// Short ID for log lines, so join codes don't end up in logs.
fn log_id() -> String {
    Uuid::new_v4().simple().to_string()[..8].to_owned()
}

impl<C: Connection> Relay<C> {
    pub fn new(config: RelayConfig) -> Self {
        Self {
            limiter: JoinLimiter::new(config.join_attempts_per_minute),
            addresses: AddressLimiter::new(config.max_connections_per_address),
            config,
            sessions: HashMap::new(),
            last_connection_id: 0,
        }
    }

    pub fn config(&self) -> &RelayConfig {
        &self.config
    }

    /// Whether to accept a new connection from `ip`; `false` if it floods the
    /// relay. Call [`Relay::closed`] once an accepted one ends.
    pub fn connect(&mut self, ip: IpAddr, now_ms: u64) -> bool {
        self.addresses.connect(ip, now_ms)
    }

    pub fn closed(&mut self, ip: IpAddr) {
        self.addresses.closed(ip);
    }

    /// Handle a connection's first message, which must create, join or ask
    /// about a session. `None`: answered, and the connection is finished.
    pub fn open(&mut self, text: &str, connection: C, ip: IpAddr, now_ms: u64) -> Option<Seat> {
        if !self.addresses.message(ip, text.len(), now_ms) {
            send(&connection, &flooding());
            return None;
        }
        let (connection, message) = match serde_json::from_str::<ClientMessage>(text) {
            Ok(ClientMessage::Create(request)) => {
                match self.create(request, connection, ip, now_ms) {
                    Ok(seat) => return Some(seat),
                    Err(refused) => *refused,
                }
            }
            Ok(ClientMessage::Join(request)) => match self.join(request, connection, ip, now_ms) {
                Ok(seat) => return Some(seat),
                Err(refused) => *refused,
            },
            Ok(ClientMessage::Check { session_id }) => {
                (connection, self.check(&session_id, ip, now_ms))
            }
            Ok(_) => (
                connection,
                error_message(ErrorCode::NotJoined, "create or join a session first"),
            ),
            Err(_) => (
                connection,
                error_message(ErrorCode::InvalidMessage, "unparsable message"),
            ),
        };
        send(&connection, &message);
        None
    }

    fn create(
        &mut self,
        request: CreateSession,
        connection: C,
        ip: IpAddr,
        now_ms: u64,
    ) -> Result<Seat, Refused<C>> {
        if self.sessions.len() >= MAX_SESSIONS {
            let busy = error_message(ErrorCode::ServerBusy, "no join codes left");
            return Err(Box::new((connection, busy)));
        }
        // At least half the codes are free, so one turns up within a few
        // tries.
        let code = loop {
            let code = random_code();
            if !self.sessions.contains_key(&code) {
                break code;
            }
        };
        let client_id = request.hello.client_id.clone();
        let (coordinator, outbound) = match SessionCoordinator::create(
            code.clone(),
            new_secret(),
            request,
            self.config.max_participants,
            now_ms,
        ) {
            Ok(created) => created,
            Err(error) => return Err(Box::new((connection, error.into_message()))),
        };

        let source = self.addresses.limited(ip);
        let bytes = coordinator.approx_bytes();
        if !self.has_room(source, bytes) {
            warn!("Refusing a session: no memory left for it");
            let busy = error_message(ErrorCode::ServerBusy, "the server is full");
            return Err(Box::new((connection, busy)));
        }

        let mut session = Session {
            source,
            bytes,
            log_id: log_id(),
            coordinator,
            connections: HashMap::new(),
            disconnected_since: HashMap::new(),
            limiters: HashMap::new(),
        };
        info!(session = %session.log_id, %client_id, "Session created");
        let seat = self.seat(&code, &client_id, ip);
        session.connect(&seat, connection);
        session.route(outbound, now_ms);
        self.sessions.insert(code, session);
        Ok(seat)
    }

    /// Join by code. Failed attempts count against `ip`'s limit.
    fn join(
        &mut self,
        mut request: JoinSession,
        connection: C,
        ip: IpAddr,
        now_ms: u64,
    ) -> Result<Seat, Refused<C>> {
        if let Some(limited) = self.limited(ip, now_ms) {
            return Err(Box::new((connection, limited)));
        }
        let client_id = request.hello.client_id.clone();
        let session = normalize_join_code(&request.session_id).and_then(|code| {
            request.session_id = code;
            self.sessions.get_mut(&request.session_id)
        });
        let Some(session) = session else {
            self.limiter.failed(ip, now_ms);
            let invalid = error_message(
                ErrorCode::InvalidCredentials,
                "unknown join code or invalid rejoin secret",
            );
            return Err(Box::new((connection, invalid)));
        };

        if let Some(limiter) = session.limiters.get(&client_id)
            && !limiter.may_rejoin(now_ms)
        {
            return Err(Box::new((connection, flooding())));
        }

        let code = request.session_id.clone();
        let outbound = match session.coordinator.join(request, new_secret(), now_ms) {
            Ok(outbound) => outbound,
            Err(error) => {
                if error.code == ErrorCode::InvalidCredentials {
                    self.limiter.failed(ip, now_ms);
                }
                return Err(Box::new((connection, error.into_message())));
            }
        };
        let seat = self.seat(&code, &client_id, ip);
        if let Some(session) = self.sessions.get_mut(&code) {
            info!(session = %session.log_id, %client_id, "Participant joined");
            // A rejoin replaces the old connection, which closes it.
            session.connect(&seat, connection);
            session.route(outbound, now_ms);
        }
        Ok(seat)
    }

    /// Whether a session with `code` is running. An unknown code counts
    /// against `ip`'s join limit, as a failed join would.
    fn check(&mut self, code: &str, ip: IpAddr, now_ms: u64) -> ServerMessage {
        if let Some(limited) = self.limited(ip, now_ms) {
            return limited;
        }
        let exists =
            normalize_join_code(code).is_some_and(|code| self.sessions.contains_key(&code));
        if !exists {
            self.limiter.failed(ip, now_ms);
        }
        ServerMessage::Exists { exists }
    }

    /// Whether sessions may take `more` memory, for one created by `source`.
    fn has_room(&self, source: Option<IpAddr>, more: usize) -> bool {
        let (mut all, mut own) = (more, more);
        for session in self.sessions.values() {
            all += session.bytes;
            if session.source == source {
                own += session.bytes;
            }
        }
        all <= self.config.max_session_bytes
            && (source.is_none() || own <= self.config.max_session_bytes_per_address())
    }

    fn limited(&self, ip: IpAddr, now_ms: u64) -> Option<ServerMessage> {
        (!self.limiter.allows(ip, now_ms)).then(|| {
            error_message(
                ErrorCode::RateLimited,
                "too many failed join attempts; try again in a minute",
            )
        })
    }

    fn seat(&mut self, code: &str, client_id: &str, ip: IpAddr) -> Seat {
        self.last_connection_id += 1;
        Seat {
            code: code.to_owned(),
            client_id: client_id.to_owned(),
            connection_id: self.last_connection_id,
            ip,
        }
    }

    /// Handle a later message from a seated connection. `false` once the
    /// connection is finished, and nothing more should be read from it.
    pub fn message(&mut self, seat: &Seat, text: &str, now_ms: u64) -> bool {
        let address_allows = self.addresses.message(seat.ip, text.len(), now_ms);
        let Some(session) = self.sessions.get_mut(&seat.code) else {
            return false;
        };
        if session.current(seat).is_none() {
            debug!(client_id = %seat.client_id, "Ignoring a message from a replaced connection");
            return false;
        };
        let client_id = &seat.client_id;
        let participant_allows = session
            .limiters
            .entry(client_id.clone())
            .or_insert_with(|| ParticipantLimiter::new(now_ms))
            .message(text.len(), now_ms);
        if !(address_allows && participant_allows) {
            warn!(session = %session.log_id, %client_id, address_allows, "Dropping a connection that floods the relay");
            session.send_to(client_id, &flooding());
            let outbound = session.disconnect(client_id, now_ms);
            session.route(outbound, now_ms);
            return false;
        }
        let Ok(message) = serde_json::from_str::<ClientMessage>(text) else {
            // Never log the payload: it can contain listening data.
            debug!(session = %session.log_id, %client_id, "Unparsable message from client");
            let reply = error_message(ErrorCode::InvalidMessage, "unparsable message");
            session.send_to(client_id, &reply);
            return true;
        };
        let growth = session.coordinator.growth(client_id, &message);
        let source = session.source;
        let has_room = growth == 0 || self.has_room(source, growth);
        let Some(session) = self.sessions.get_mut(&seat.code) else {
            return false;
        };
        let outbound = if has_room {
            session.coordinator.handle(client_id, message, now_ms)
        } else {
            warn!(session = %session.log_id, %client_id, "Refusing a change: no memory left for it");
            session.coordinator.refuse(client_id, message)
        };
        session.bytes = session.coordinator.approx_bytes();
        session.route(outbound, now_ms);
        session.forget_former_members();
        if !session.coordinator.is_member(client_id) {
            info!(session = %session.log_id, %client_id, "Participant left");
            self.end_if_empty(&seat.code);
            return false;
        }
        true
    }

    /// A seated connection closed. Its participant keeps the seat for the
    /// grace period; call [`Relay::expire`] once that is over.
    pub fn disconnected(&mut self, seat: &Seat, now_ms: u64) {
        if let Some(session) = self.sessions.get_mut(&seat.code)
            && session.current(seat).is_some()
        {
            debug!(session = %session.log_id, client_id = %seat.client_id, "Participant disconnected");
            let outbound = session.disconnect(&seat.client_id, now_ms);
            session.route(outbound, now_ms);
        }
    }

    /// Free the seats of participants whose grace period is over.
    pub fn expire(&mut self, now_ms: u64) {
        let grace_ms = self.config.reconnect_grace.as_millis() as u64;
        let mut changed = Vec::new();
        for (code, session) in &mut self.sessions {
            let expired: Vec<String> = session
                .disconnected_since
                .iter()
                .filter(|(_, since)| now_ms.saturating_sub(**since) >= grace_ms)
                .map(|(client_id, _)| client_id.clone())
                .collect();
            if expired.is_empty() {
                continue;
            }
            for client_id in expired {
                session.disconnected_since.remove(&client_id);
                session.limiters.remove(&client_id);
                info!(session = %session.log_id, %client_id, "Reconnect grace period expired");
                let outbound = session.coordinator.remove(&client_id, now_ms);
                session.route(outbound, now_ms);
            }
            changed.push(code.clone());
        }
        for code in changed {
            self.end_if_empty(&code);
        }
    }

    fn end_if_empty(&mut self, code: &str) {
        if let Some(session) = self.sessions.get(code)
            && session.coordinator.is_empty()
        {
            info!(session = %session.log_id, "Session ended");
            self.sessions.remove(code);
        }
    }
}

impl<C: Connection> Session<C> {
    fn connect(&mut self, seat: &Seat, connection: C) {
        self.disconnected_since.remove(&seat.client_id);
        self.connections.insert(
            seat.client_id.clone(),
            Connected {
                id: seat.connection_id,
                connection,
            },
        );
    }

    /// The seat's connection, unless a rejoin has replaced it.
    fn current(&self, seat: &Seat) -> Option<&Connected<C>> {
        self.connections
            .get(&seat.client_id)
            .filter(|connected| connected.id == seat.connection_id)
    }

    fn send_to(&self, client_id: &str, message: &ServerMessage) {
        if let Some(connected) = self.connections.get(client_id) {
            send(&connected.connection, message);
        }
    }

    /// Let go of everyone who left or was removed. They have been told
    /// already; dropping their connection closes it.
    fn forget_former_members(&mut self) {
        let coordinator = &self.coordinator;
        self.connections.retain(|id, _| coordinator.is_member(id));
        self.disconnected_since
            .retain(|id, _| coordinator.is_member(id));
        self.limiters.retain(|id, _| coordinator.is_member(id));
    }

    /// Let go of a participant's connection and start their grace period.
    fn disconnect(&mut self, client_id: &str, now_ms: u64) -> Vec<Outbound> {
        self.connections.remove(client_id);
        if !self.coordinator.is_member(client_id) {
            return Vec::new();
        }
        self.disconnected_since.insert(client_id.to_owned(), now_ms);
        self.coordinator.set_connected(client_id, false)
    }

    /// Deliver coordinator output. A participant who can't keep up is
    /// dropped as disconnected (it can rejoin and resync) instead of letting
    /// memory grow.
    fn route(&mut self, outbound: Vec<Outbound>, now_ms: u64) {
        let mut queue: VecDeque<Outbound> = outbound.into();
        while let Some(Outbound { to, message }) = queue.pop_front() {
            let Ok(text) = serde_json::to_string(&message) else {
                continue;
            };
            let failed: Vec<String> = self
                .connections
                .iter()
                .filter(|(client_id, _)| match &to {
                    Recipient::Client(id) => *client_id == id,
                    Recipient::AllExcept(id) => *client_id != id,
                    Recipient::All => true,
                })
                .filter(|(_, connected)| !connected.connection.send(&text))
                .map(|(client_id, _)| client_id.clone())
                .collect();
            for client_id in failed {
                warn!(session = %self.log_id, %client_id, "Dropping a connection that cannot keep up");
                queue.extend(self.disconnect(&client_id, now_ms));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use serde_json::{Value, json};

    use super::*;

    /// Keeps what it was sent.
    #[derive(Clone, Default)]
    struct Client(Rc<RefCell<Vec<Value>>>);

    impl Connection for Client {
        fn send(&self, text: &str) -> bool {
            let message = serde_json::from_str(text).expect("JSON");
            self.0.borrow_mut().push(message);
            true
        }
    }

    impl Client {
        fn last(&self) -> Value {
            self.0.borrow().last().cloned().expect("a message")
        }
    }

    fn ip(text: &str) -> IpAddr {
        text.parse().expect("address")
    }

    /// `count` songs of about `size` bytes each.
    fn songs(count: usize, size: usize) -> Vec<Value> {
        (0..count)
            .map(|i| {
                let cover = format!("https://i.scdn.co/{}", "a".repeat(size));
                json!({ "entryId": format!("s{i}"), "track": { "title": "t", "coverUrl": cover } })
            })
            .collect()
    }

    fn create(
        relay: &mut Relay<Client>,
        from: IpAddr,
        queue: Vec<Value>,
    ) -> (Client, Option<Seat>) {
        let client = Client::default();
        let text = json!({
            "type": "session.create",
            "protocolVersion": attune_protocol::PROTOCOL_VERSION,
            "clientId": "a",
            "displayName": "a",
            "initialState": {
                "currentEntryId": queue.first().map(|entry| entry["entryId"].clone()),
                "queue": queue,
                "playback": { "isPlaying": false, "positionMs": 0, "positionCapturedAtMs": 0 },
            },
        });
        let seat = relay.open(&text.to_string(), client.clone(), from, 0);
        (client, seat)
    }

    fn relay(max_session_bytes: usize) -> Relay<Client> {
        Relay::new(RelayConfig {
            max_session_bytes,
            ..RelayConfig::default()
        })
    }

    fn used(relay: &Relay<Client>) -> usize {
        relay.sessions.values().map(|session| session.bytes).sum()
    }

    #[test]
    fn one_address_gets_a_quarter_of_the_memory_and_leaves_room_for_others() {
        const MAX: usize = 4 * 1024 * 1024;
        let mut relay = relay(MAX);
        let mut made = 0;
        let refused = loop {
            let (client, seat) = create(&mut relay, ip("203.0.113.7"), songs(100, 2000));
            // Leaving at once keeps the session for the grace period.
            let Some(seat) = seat else { break client };
            relay.disconnected(&seat, 0);
            made += 1;
        };
        assert_eq!(refused.last()["code"], "serverBusy");
        assert!(made >= 3, "{made}");
        assert!(used(&relay) <= MAX / 4);

        let (_, other) = create(&mut relay, ip("203.0.113.8"), songs(100, 2000));
        assert!(other.is_some());

        // Once they are over, there is room again.
        relay.expire(60_000);
        let (_, again) = create(&mut relay, ip("203.0.113.7"), songs(100, 2000));
        assert!(again.is_some());
    }

    #[test]
    fn all_addresses_together_stay_within_the_memory() {
        const MAX: usize = 1024 * 1024;
        let mut relay = relay(MAX);
        let made = (0..20)
            .filter(|i| {
                let from = ip(&format!("203.0.113.{i}"));
                create(&mut relay, from, songs(50, 2000)).1.is_some()
            })
            .count();
        assert!((5..20).contains(&made), "{made}");
        assert!(used(&relay) <= MAX);
    }

    #[test]
    fn a_full_relay_refuses_longer_queues_and_keeps_the_session_going() {
        let mut relay = relay(400 * 1024);
        let (client, seat) = create(&mut relay, ip("203.0.113.7"), songs(20, 2000));
        let seat = seat.expect("created");
        let replace = |relay: &mut Relay<Client>, queue: Vec<Value>| {
            let text = json!({
                "type": "session.operation",
                "operationId": "o",
                "baseSequence": relay.sessions[&seat.code].coordinator.sequence(),
                "operation": {
                    "type": "queue.replace",
                    "currentEntryId": queue[0]["entryId"],
                    "entries": queue,
                },
            });
            assert!(relay.message(&seat, &text.to_string(), 0));
            client.last()["type"].clone()
        };
        assert_eq!(replace(&mut relay, songs(200, 2000)), "operation.rejected");
        assert_eq!(replace(&mut relay, songs(10, 2000)), "operation.ack");
    }

    #[test]
    fn found_songs_count_too() {
        const MAX: usize = 400 * 1024;
        let mut relay = relay(MAX);
        let (_, seat) = create(&mut relay, ip("203.0.113.7"), songs(100, 10));
        let seat = seat.expect("created");
        for service in 0..100 {
            let tracks: Vec<Value> = (0..100)
                .map(|i| {
                    json!({
                        "entryId": format!("s{i}"),
                        "provider": format!("Service{service}"),
                        "providerTrackId": "1".repeat(200),
                    })
                })
                .collect();
            let text = json!({ "type": "tracks.found", "tracks": tracks }).to_string();
            assert!(relay.message(&seat, &text, 0));
        }
        assert!(used(&relay) <= MAX / 4);
    }

    #[test]
    fn a_first_message_counts_towards_its_addresss_limit() {
        let mut relay = relay(usize::MAX);
        let text = "x".repeat(900 * 1024);
        let answered = (0..1000)
            .take_while(|_| {
                let client = Client::default();
                relay.open(&text, client.clone(), ip("203.0.113.7"), 0);
                client.last()["code"] == "invalidMessage"
            })
            .count();
        // 3000 at once, and 29 for each of these.
        assert_eq!(answered, 103);
    }
}
