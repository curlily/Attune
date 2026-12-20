//! One WebSocket connection: passes its text to the relay and back.

use std::{
    net::IpAddr,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use attune_relay::{Connection, Relay, RelayConfig};
use axum::extract::ws::{Message, WebSocket};
use futures_util::{
    SinkExt, StreamExt,
    stream::{SplitSink, SplitStream},
};
use tokio::{
    sync::mpsc,
    time::{interval, timeout},
};

/// Messages waiting to be written to one client. Far more than a healthy
/// client ever has in flight; a full queue means it can't keep up.
const OUTGOING_CAPACITY: usize = 256;
/// For the last messages to a client that may not be reading.
const CLOSING_TIMEOUT: Duration = Duration::from_secs(5);
const EXPIRY_CHECK_INTERVAL: Duration = Duration::from_millis(250);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

struct Outgoing(mpsc::Sender<String>);

impl Connection for Outgoing {
    fn send(&self, text: &str) -> bool {
        self.0.try_send(text.to_owned()).is_ok()
    }
}

/// The relay, shared by every connection. The lock is never held across I/O.
pub(crate) struct Hub {
    config: RelayConfig,
    relay: Mutex<Relay<Outgoing>>,
}

impl Hub {
    pub fn new(config: RelayConfig) -> Self {
        Self {
            relay: Mutex::new(Relay::new(config.clone())),
            config,
        }
    }

    pub fn config(&self) -> &RelayConfig {
        &self.config
    }

    fn relay(&self) -> MutexGuard<'_, Relay<Outgoing>> {
        // A poisoned lock only means another task panicked; one broken
        // session shouldn't take the others down.
        self.relay
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Free seats whose grace period is over, for as long as the hub exists.
    pub fn spawn_expiry(self: &Arc<Self>) {
        let hub = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut tick = interval(EXPIRY_CHECK_INTERVAL);
            loop {
                tick.tick().await;
                let Some(hub) = hub.upgrade() else { return };
                hub.relay().expire(now_ms());
            }
        });
    }
}

/// Counts towards its address's connections until dropped.
pub(crate) struct OpenConnection {
    hub: Arc<Hub>,
    ip: IpAddr,
}

impl OpenConnection {
    /// `None` if the address floods the relay.
    pub fn new(hub: Arc<Hub>, ip: IpAddr) -> Option<Self> {
        let accepted = hub.relay().connect(ip, now_ms());
        accepted.then_some(Self { hub, ip })
    }
}

impl Drop for OpenConnection {
    fn drop(&mut self) {
        self.hub.relay().closed(self.ip);
    }
}

pub(crate) async fn serve(socket: WebSocket, open: OpenConnection) {
    let hub = &open.hub;
    let (sink, mut stream) = socket.split();
    let first = timeout(hub.config().handshake_timeout, next_text(&mut stream)).await;
    let Ok(Some(first)) = first else { return };

    let (outgoing, queue) = mpsc::channel(OUTGOING_CAPACITY);
    let seat = hub
        .relay()
        .open(first.as_str(), Outgoing(outgoing), open.ip, now_ms());
    // Ends once the relay drops this connection: refused, left, replaced by
    // a rejoin, or too slow.
    let mut writer = tokio::spawn(write(sink, queue));
    let Some(seat) = seat else {
        let _ = writer.await;
        return;
    };

    loop {
        tokio::select! {
            text = next_text(&mut stream) => match text {
                Some(text) => {
                    if !hub.relay().message(&seat, text.as_str(), now_ms()) {
                        // Let go of; the writer sends what's left and closes.
                        let _ = timeout(CLOSING_TIMEOUT, &mut writer).await;
                        break;
                    }
                }
                None => break,
            },
            _ = &mut writer => break,
        }
    }
    hub.relay().disconnected(&seat, now_ms());
    writer.abort();
}

async fn write(mut sink: SplitSink<WebSocket, Message>, mut queue: mpsc::Receiver<String>) {
    while let Some(text) = queue.recv().await {
        if sink.send(Message::Text(text.into())).await.is_err() {
            return;
        }
    }
    let _ = sink.close().await;
}

/// The next message; `None` once the socket is closed. Nobody sends binary
/// ones; they come as empty text, which is refused but counts.
async fn next_text(stream: &mut SplitStream<WebSocket>) -> Option<axum::extract::ws::Utf8Bytes> {
    loop {
        match stream.next().await? {
            Ok(Message::Text(text)) => return Some(text),
            Ok(Message::Binary(_)) => return Some("".into()),
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => {} // ping (answered automatically), pong
        }
    }
}
