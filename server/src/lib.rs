//! Attune session relay.
//!
//! The native WebSocket server around `attune_relay`, which holds the sessions
//! and makes every decision. This crate only accepts connections and passes
//! text back and forth. The public relay runs the same logic on Cloudflare
//! (`worker/`); this one is for local use and tests.
//!
//! Endpoints:
//! - `GET /ws`: WebSocket; the first message must be `session.create` or
//!   `session.join`.
//! - `GET /healthz`: returns `ok` (for tunnels and uptime monitors).

mod connection;

use std::{net::SocketAddr, sync::Arc};

use axum::{
    Router,
    extract::{ConnectInfo, State, WebSocketUpgrade},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    serve::ListenerExt,
};
use tokio::net::TcpListener;

use crate::connection::{Hub, OpenConnection};

pub use attune_relay::RelayConfig as ServerConfig;

/// The HTTP application. It needs the peer address, so serve it with
/// `into_make_service_with_connect_info::<SocketAddr>()`, as [`serve`] does.
pub fn app(config: ServerConfig) -> Router {
    let hub = Arc::new(Hub::new(config));
    hub.spawn_expiry();
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/ws", get(websocket))
        .with_state(hub)
}

/// Serve until `shutdown` completes.
pub async fn serve(
    listener: TcpListener,
    config: ServerConfig,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    // Session messages are small and latency-sensitive: without TCP_NODELAY,
    // Nagle's algorithm held broadcasts back by 25-55 ms (measured live).
    let listener = listener.tap_io(|stream| {
        if let Err(error) = stream.set_nodelay(true) {
            tracing::warn!(%error, "Could not disable Nagle's algorithm");
        }
    });
    axum::serve(
        listener,
        app(config).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
}

async fn websocket(
    upgrade: WebSocketUpgrade,
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Response {
    let max = hub.config().max_message_bytes;
    let Some(open) = OpenConnection::new(hub, peer.ip()) else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    upgrade
        .max_message_size(max)
        .max_frame_size(max)
        .on_upgrade(move |socket| connection::serve(socket, open))
}
