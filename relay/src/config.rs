use std::{str::FromStr, time::Duration};

#[derive(Debug, Clone)]
pub struct RelayConfig {
    /// Participants per session, including disconnected ones in their grace period.
    pub max_participants: usize,
    /// How long a disconnected participant keeps its seat.
    pub reconnect_grace: Duration,
    /// Time allowed for the first (create/join) message.
    pub handshake_timeout: Duration,
    /// Largest accepted WebSocket message.
    pub max_message_bytes: usize,
    /// Failed join attempts allowed per address per minute (also the burst
    /// size). Join codes are short, so this is what stops guessing.
    pub join_attempts_per_minute: u32,
    /// Open connections allowed per address. 0 turns the per-address flood
    /// limits off, for a reverse proxy that gives everyone one address.
    pub max_connections_per_address: u32,
    /// About how much memory all sessions together may take. Past it the
    /// relay refuses new sessions and longer queues, instead of running out
    /// and losing every session.
    pub max_session_bytes: usize,
}

impl RelayConfig {
    /// The part of `max_session_bytes` for sessions created from one
    /// address, so nobody fills the relay alone.
    pub(crate) fn max_session_bytes_per_address(&self) -> usize {
        self.max_session_bytes / 4
    }
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            max_participants: 16,
            reconnect_grace: Duration::from_secs(60),
            handshake_timeout: Duration::from_secs(10),
            max_message_bytes: 1024 * 1024,
            join_attempts_per_minute: 10,
            max_connections_per_address: 50,
            // Cloudflare gives a Durable Object 128 MB, which the program,
            // the sockets and messages on their way need too.
            max_session_bytes: 48 * 1024 * 1024,
        }
    }
}

impl RelayConfig {
    /// The defaults, changed by the `ATTUNE_*` variables `lookup` finds.
    pub fn from_vars(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        fn number<T: FromStr>(name: &str, value: Option<String>) -> Result<Option<T>, String> {
            value
                .map(|value| {
                    value
                        .parse()
                        .map_err(|_| format!("{name} must be a number, got {value:?}"))
                })
                .transpose()
        }

        let mut config = Self::default();
        let name = "ATTUNE_MAX_PARTICIPANTS";
        if let Some(value) = number(name, lookup(name))? {
            config.max_participants = value;
        }
        let name = "ATTUNE_RECONNECT_GRACE_SECS";
        if let Some(seconds) = number(name, lookup(name))? {
            config.reconnect_grace = Duration::from_secs(seconds);
        }
        let name = "ATTUNE_JOIN_ATTEMPTS_PER_MINUTE";
        if let Some(value) = number(name, lookup(name))? {
            config.join_attempts_per_minute = value;
        }
        let name = "ATTUNE_MAX_CONNECTIONS_PER_ADDRESS";
        if let Some(value) = number(name, lookup(name))? {
            config.max_connections_per_address = value;
        }
        let name = "ATTUNE_MAX_SESSION_MEMORY_MB";
        if let Some(megabytes) = number::<usize>(name, lookup(name))? {
            config.max_session_bytes = megabytes.saturating_mul(1024 * 1024);
        }
        Ok(config)
    }
}
