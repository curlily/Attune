use serde::{Serialize, Serializer};

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error(transparent)]
    Core(#[from] attune_core::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("already in a session; leave it first")]
    SessionActive,
    #[error("not in a session")]
    NotInSession,
    #[error("{0}")]
    InvalidSetting(String),
    #[error("choose a display name first")]
    NoDisplayName,
    #[error("there is no saved session to rejoin")]
    NoSavedSession,
    #[error("could not change starting with Windows: {0}")]
    Autostart(String),
    #[error("updating failed: {0}")]
    Update(String),
    #[error("there is no update to install; check again")]
    NoUpdate,
}

/// Join an error and all of its sources: "outer: middle: root cause".
///
/// `#[error(transparent)]` forwards both Display and source() to the wrapped
/// error, so starting from `self` does not repeat the top-level message.
fn message_chain(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

/// What went wrong in plain words and, where there is one, the next step.
/// The technical cause is for the log.
fn plain(error: &AppError) -> String {
    let text = match error {
        AppError::Core(error) => return plain_core(error),
        // Written for the page already.
        AppError::InvalidSetting(message) => return message.clone(),
        AppError::Io(_) => "Attune couldn't read or write a file. Try again.",
        AppError::SessionActive => "You're already in a session. Leave it first.",
        AppError::NotInSession => "You're not in a session.",
        AppError::NoDisplayName => "Choose a name in Settings first.",
        AppError::NoSavedSession => "That session is no longer there to rejoin.",
        AppError::Autostart(_) => "Windows didn't let Attune change that.",
        AppError::Update(_) => {
            "The update didn't work. Check your internet connection and try again."
        }
        AppError::NoUpdate => "There's no update to install. Check again.",
    };
    text.to_owned()
}

fn plain_core(error: &attune_core::Error) -> String {
    use attune_core::{
        protocol::{ErrorCode, RejectCode},
        Error::*,
    };
    if let Some(message) = attune_core::cider::friendly_error(error) {
        return message;
    }
    if let Some(message) = attune_core::limusic::friendly_error(error) {
        return message;
    }
    let text = match error {
        NotConnected => "Connect your music app first.",
        AlreadyConnected => "A music app is already connected.",
        ProviderClosed { name } => return format!("{name} was closed. Connect it again."),
        LaunchFailed { .. } | InvalidExecutablePath { .. } | MissingEnv { .. } => {
            "Your music app didn't start. Open it yourself, then connect."
        }
        KillFailed { .. } | KillCommandFailed { .. } | ProcessStillRunning { .. } => {
            "Your music app couldn't be restarted. Close it yourself, then connect."
        }
        // Says what to do already.
        BrowserWindowUnavailable { .. } => return error.to_string(),
        Cdp { .. }
        | Http { .. }
        | TargetNotFound { .. }
        | Timeout { .. }
        | BridgeReported { .. }
        | BridgeCallFailed { .. }
        | InvalidBridgeResponse { .. }
        | UnsupportedBridgeVersion { .. }
        | EventChannelClosed => "Your music app didn't respond. Try again.",
        TrackUnavailable { .. } => "Your music app doesn't have this song.",
        CiderUnavailable { .. } | CiderApi { .. } => "Cider didn't respond. Try again.",
        LimusicUnavailable { .. } | LimusicPairing { .. } => "Limusic didn't respond. Try again.",
        InvalidServerUrl { .. } => "That isn't a server address. It starts with wss:// or ws://.",
        InvalidJoinCode => "A join code has four letters, like KWPZ.",
        WebSocket(_) | TransportClosed => {
            "Can't reach the Attune server. Check your internet connection and try again."
        }
        Tls(_) | NoRootCertificates => "A secure connection to the Attune server didn't work.",
        SessionClosed => "The session has ended.",
        Remote { code, .. } => match code {
            ErrorCode::InvalidCredentials => {
                "There's no session with that code. Check the letters and try again."
            }
            ErrorCode::RateLimited => "Too many tries. Try again in a minute.",
            ErrorCode::SessionFull => "That session is full.",
            ErrorCode::Removed => "You were removed from that session.",
            ErrorCode::ServerBusy => "The server is busy right now. Try again later.",
            ErrorCode::UnsupportedVersion => {
                "This version of Attune doesn't fit the server. Check for updates in Settings."
            }
            ErrorCode::InvalidIdentity => {
                "The server didn't accept your name. Change it in Settings."
            }
            ErrorCode::InvalidMessage
            | ErrorCode::NotJoined
            | ErrorCode::AlreadyJoined
            | ErrorCode::InvalidState => "The server didn't accept that. Try again.",
        },
        EditRejected { code, .. } => match code {
            RejectCode::NotAllowed => "Only the host can change what's playing.",
            RejectCode::StaleQueue | RejectCode::InvalidOperation => {
                "The queue changed at the same time. Try again."
            }
        },
        TooManyPendingRequests => "That was a lot at once. Try again in a moment.",
        MessageTooLarge { .. } => "This queue is too long for a session.",
        UnsupportedProtocolVersion { .. }
        | Json(_)
        | InvalidServerMessage(_)
        | ProtocolViolation { .. }
        | InvalidRemoteState(_) => {
            "Attune and the server didn't understand each other. Check for updates in Settings."
        }
    };
    text.to_owned()
}

/// Commands reject with a plain sentence. Only the page gets errors this
/// way, so this is also where the log notes what you were shown, with the
/// full cause.
impl Serialize for AppError {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let shown = plain(self);
        let cause = message_chain(self);
        tracing::warn!(target: "attune_lib::ui", %shown, %cause, "You were shown an error");
        s.serialize_str(&shown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_gets_plain_words_and_the_log_the_cause() {
        let error: AppError = attune_core::Error::KillFailed {
            exe: "TIDAL.exe".to_owned(),
            source: std::io::Error::other("access denied"),
        }
        .into();

        let value = serde_json::to_value(&error).expect("serialize error");

        assert_eq!(
            value,
            "Your music app couldn't be restarted. Close it yourself, then connect."
        );
        assert_eq!(
            message_chain(&error),
            "failed to run the process termination command for TIDAL.exe: access denied"
        );
    }

    #[test]
    fn being_offline_says_what_to_check() {
        let error: AppError = attune_core::Error::TransportClosed.into();
        let value = serde_json::to_value(&error).expect("serialize error");

        assert_eq!(
            value,
            "Can't reach the Attune server. Check your internet connection and try again."
        );
    }
}
