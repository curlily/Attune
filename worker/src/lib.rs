//! Attune's public relay on Cloudflare.
//!
//! The same endpoints as `attune-server`: `GET /ws` and `GET /healthz`. Every
//! WebSocket goes to one Durable Object, a single instance that Cloudflare
//! keeps in memory while anyone is connected, so `attune_relay` can hold the
//! sessions just as it does in the native server.
//!
//! The sockets use `accept()` and not the hibernation API on purpose:
//! hibernating drops the object's memory, and with it every session. One
//! object running all day stays within the free plan.

use std::{cell::RefCell, net::IpAddr, rc::Rc, time::Duration};

use attune_relay::{Connection, Relay, RelayConfig};
use futures_util::{
    StreamExt,
    future::{Either, select},
    pin_mut,
};
use tracing::level_filters::LevelFilter;
use wasm_bindgen_futures::spawn_local;
use worker::{
    Context, Date, Delay, DurableObject, Env, EventStream, Request, Response, Result, State,
    WebSocket, WebSocketPair, WebsocketEvent, console_log, durable_object, event, wasm_bindgen,
};

/// WebSocket close code for a message over the size limit.
const TOO_BIG: u16 = 1009;
const NORMAL: u16 = 1000;
/// Added to the grace period, so it is over when the timer fires.
const EXPIRY_MARGIN: Duration = Duration::from_millis(50);

#[event(fetch)]
async fn fetch(request: Request, env: Env, _context: Context) -> Result<Response> {
    match request.path().as_str() {
        "/healthz" => Response::ok("ok"),
        "/ws" => {
            let upgrade = request.headers().get("Upgrade")?;
            if !upgrade.is_some_and(|value| value.eq_ignore_ascii_case("websocket")) {
                return Response::error("expected a WebSocket", 426);
            }
            env.durable_object("RELAY")?
                .get_by_name("relay")?
                .fetch_with_request(request)
                .await
        }
        _ => Response::error("not found", 404),
    }
}

#[durable_object]
pub struct RelayObject {
    relay: Rc<RefCell<Relay<Socket>>>,
}

impl DurableObject for RelayObject {
    fn new(_state: State, env: Env) -> Self {
        log_to_console();
        let config = RelayConfig::from_vars(|name| env.var(name).ok().map(|var| var.to_string()))
            .unwrap_or_else(|error| {
                tracing::error!(%error, "Bad setting; using the defaults");
                RelayConfig::default()
            });
        Self {
            relay: Rc::new(RefCell::new(Relay::new(config))),
        }
    }

    async fn fetch(&self, request: Request) -> Result<Response> {
        // Set by Cloudflare; clients can't choose it.
        let ip = request
            .headers()
            .get("CF-Connecting-IP")?
            .and_then(|ip| ip.parse().ok())
            .unwrap_or(IpAddr::from([0, 0, 0, 0]));
        if !self.relay.borrow_mut().connect(ip, now_ms()) {
            return Response::error("too many requests", 429);
        }
        let open = OpenConnection {
            relay: self.relay.clone(),
            ip,
        };
        let WebSocketPair { client, server } = WebSocketPair::new()?;
        server.accept()?;
        spawn_local(serve(server, open));
        Response::from_websocket(client)
    }
}

/// The relay's side of a socket. Closes it when the relay lets go of it.
struct Socket(WebSocket);

impl Connection for Socket {
    fn send(&self, text: &str) -> bool {
        self.0.send_with_str(text).is_ok()
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = self.0.close(Some(NORMAL), Some(""));
    }
}

/// Counts towards its address's connections until dropped.
struct OpenConnection {
    relay: Rc<RefCell<Relay<Socket>>>,
    ip: IpAddr,
}

impl Drop for OpenConnection {
    fn drop(&mut self) {
        self.relay.borrow_mut().closed(self.ip);
    }
}

fn now_ms() -> u64 {
    Date::now().as_millis()
}

/// One connection, from its first message until it closes.
async fn serve(socket: WebSocket, open: OpenConnection) {
    let relay = open.relay.clone();
    let Ok(mut events) = socket.events() else {
        return;
    };
    let (max_bytes, handshake_timeout, grace) = {
        let relay = relay.borrow();
        let config = relay.config();
        (
            config.max_message_bytes,
            config.handshake_timeout,
            config.reconnect_grace,
        )
    };

    let first = {
        let first = next_text(&socket, &mut events, max_bytes);
        let timer = Delay::from(handshake_timeout);
        pin_mut!(first);
        match select(first, timer).await {
            Either::Left((text, _)) => text,
            Either::Right(_) => None,
        }
    };
    let Some(first) = first else {
        let _ = socket.close(Some(NORMAL), Some(""));
        return;
    };
    let seat = relay
        .borrow_mut()
        .open(&first, Socket(socket.clone()), open.ip, now_ms());
    let Some(seat) = seat else { return };

    while let Some(text) = next_text(&socket, &mut events, max_bytes).await {
        if !relay.borrow_mut().message(&seat, &text, now_ms()) {
            break;
        }
    }
    relay.borrow_mut().disconnected(&seat, now_ms());
    drop((events, open));

    Delay::from(grace + EXPIRY_MARGIN).await;
    relay.borrow_mut().expire(now_ms());
}

/// The next message; `None` once the socket is closed. Nobody sends binary
/// ones; they come as empty text, which is refused but counts.
async fn next_text(
    socket: &WebSocket,
    events: &mut EventStream<'_>,
    max_bytes: usize,
) -> Option<String> {
    match events.next().await? {
        Ok(WebsocketEvent::Message(message)) => {
            let text = message.text().unwrap_or_default();
            if text.len() > max_bytes {
                let _ = socket.close(Some(TOO_BIG), Some("message too big"));
                return None;
            }
            Some(text)
        }
        Ok(WebsocketEvent::Close(_)) | Err(_) => None,
    }
}

/// Send `tracing` lines to the Workers log. There is no clock to format
/// times with here, and Cloudflare adds them anyway.
fn log_to_console() {
    struct Console;
    impl std::io::Write for Console {
        fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
            console_log!("{}", String::from_utf8_lossy(line).trim_end());
            Ok(line.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    // Fails if this instance already set it up, which is fine.
    let _ = tracing_subscriber::fmt()
        .with_max_level(LevelFilter::INFO)
        .with_ansi(false)
        .without_time()
        .with_writer(|| Console)
        .try_init();
}
