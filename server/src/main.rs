//! `attune-server` executable.
//!
//! Configuration (environment variable, or the flag where noted):
//! - `ATTUNE_BIND` / `--bind <addr>`: listen address, default `127.0.0.1:8787`.
//!   Behind Cloudflare Tunnel or another reverse proxy, keep it on loopback.
//! - `ATTUNE_MAX_PARTICIPANTS` (default 16)
//! - `ATTUNE_RECONNECT_GRACE_SECS` (default 60)
//! - `ATTUNE_JOIN_ATTEMPTS_PER_MINUTE` (default 10): failed joins allowed per
//!   IP address. Behind a reverse proxy every client shares the proxy's
//!   address, so raise it there.
//! - `ATTUNE_MAX_CONNECTIONS_PER_ADDRESS` (default 50): 0 turns the flood
//!   limits per IP address off. Loopback never has them.
//! - `ATTUNE_MAX_SESSION_MEMORY_MB` (default 48): about how much memory all
//!   sessions may take; one address's sessions get a quarter of it.
//! - `RUST_LOG` for log filtering, default `info`.

use std::{env, error::Error, process::ExitCode};

use attune_server::{ServerConfig, serve};
use tokio::net::TcpListener;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

const DEFAULT_BIND: &str = "127.0.0.1:8787";

fn bind_address() -> Result<String, String> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.as_slice() {
        [] => Ok(env::var("ATTUNE_BIND").unwrap_or_else(|_| DEFAULT_BIND.to_owned())),
        [flag, address] if flag == "--bind" => Ok(address.clone()),
        [flag] if flag == "-h" || flag == "--help" => {
            println!(
                "Usage: attune-server [--bind <addr>]\nSee the README for environment variables."
            );
            std::process::exit(0);
        }
        _ => Err("usage: attune-server [--bind <addr>]".to_owned()),
    }
}

async fn run() -> Result<(), Box<dyn Error>> {
    let bind = bind_address()?;
    let config = ServerConfig::from_vars(|name| env::var(name).ok())?;
    let listener = TcpListener::bind(&bind).await?;
    info!(
        address = %listener.local_addr()?,
        max_participants = config.max_participants,
        "Attune relay listening (WebSocket endpoint: /ws)"
    );
    serve(listener, config, async {
        let _ = tokio::signal::ctrl_c().await;
        info!("Shutting down");
    })
    .await?;
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            error!(%error, "attune-server failed");
            ExitCode::FAILURE
        }
    }
}
