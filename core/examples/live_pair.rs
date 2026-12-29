//! Live session with several providers, e.g. all four in one jam.
//!
//!     cargo run -p attune-core --example live_pair -- daemon ws://127.0.0.1:8787/ws [<host> <guest>...]
//!
//! Providers are `spotify`, `youtube`, `apple` and `tidal` (default: spotify youtube).
//! Attaches to every client, creates a session on the host through
//! `SessionRuntime` (the app's code path) and joins it from each guest.
//! Every operation either provider publishes and every status change is
//! logged with a timestamp. Commands from another shell:
//!
//!     cargo run -p attune-core --example live_pair -- state
//!     cargo run -p attune-core --example live_pair -- log
//!     cargo run -p attune-core --example live_pair -- eval <provider> <js>
//!     cargo run -p attune-core --example live_pair -- stepout <provider>
//!     cargo run -p attune-core --example live_pair -- resync <provider>
//!     cargo run -p attune-core --example live_pair -- status
//!     cargo run -p attune-core --example live_pair -- compare
//!     cargo run -p attune-core --example live_pair -- control <provider> on|off
//!     cargo run -p attune-core --example live_pair -- repeat <provider> one|off
//!     cargo run -p attune-core --example live_pair -- remove <provider> <queue index>
//!     cargo run -p attune-core --example live_pair -- leave <provider>
//!     cargo run -p attune-core --example live_pair -- rejoin <provider>
//!     cargo run -p attune-core --example live_pair -- move <provider> <from> <to>
//!     cargo run -p attune-core --example live_pair -- playnow <provider> <index>
//!     cargo run -p attune-core --example live_pair -- exists [code]
//!     cargo run -p attune-core --example live_pair -- quit
//!
//! `log` returns (and clears) what happened since the last call.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use attune_core::{
    bridge_controller::{BridgeController, BridgeEvent},
    network::{JoinCredentials, SessionClient, SessionClientConfig, new_client_id},
    protocol::RepeatMode,
    protocol::SessionMusicState,
    providers,
    session::{QueueEdit, SessionRuntime},
    structs::ProviderConfig,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

const CONTROL: &str = "127.0.0.1:9334";

type Log = Arc<Mutex<Vec<String>>>;
type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn push(log: &Log, line: String) {
    eprintln!("{line}");
    if let Ok(mut log) = log.lock() {
        log.push(line);
    }
}

fn summary(state: &SessionMusicState) -> String {
    let mut out = format!(
        "playing={} position={}ms current={:?}\n",
        state.playback.is_playing, state.playback.position_ms, state.current_entry_id
    );
    for (index, entry) in state.queue.iter().enumerate() {
        out.push_str(&format!(
            "  [{index}] {} | {} — {} | album={:?} duration={:?}\n",
            &entry.entry_id[..8.min(entry.entry_id.len())],
            entry.track.title,
            entry.track.artists.join(", "),
            entry.track.album,
            entry.track.duration_ms,
        ));
    }
    out
}

fn watch_bridge(name: &'static str, controller: &BridgeController, log: Log) {
    let mut receiver = controller.subscribe();
    tokio::spawn(async move {
        loop {
            match receiver.recv().await {
                Ok(BridgeEvent::Operation(operation)) => {
                    let text = serde_json::to_string(&operation).unwrap_or_default();
                    push(
                        &log,
                        format!("{} {name} op {}", now_ms(), &text[..text.len().min(600)]),
                    );
                }
                Ok(BridgeEvent::Error(error)) => {
                    push(&log, format!("{} {name} error {error}", now_ms()));
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    push(&log, format!("{name} lagged {n}"));
                }
                Err(_) => break,
            }
        }
    });
}

fn watch_runtime(name: &'static str, runtime: &SessionRuntime, log: Log) {
    let mut status = runtime.watch_status();
    let status_log = log.clone();
    tokio::spawn(async move {
        let mut last = String::new();
        while status.changed().await.is_ok() {
            let current = status.borrow().clone();
            let text = format!(
                "sync={:?} warnings={:?}",
                current.sync,
                current
                    .warnings
                    .iter()
                    .map(|w| format!("{} missing for {:?}", w.title, w.missing_for))
                    .collect::<Vec<_>>()
            );
            if text != last {
                push(&status_log, format!("{} {name} status {text}", now_ms()));
                last = text;
            }
        }
    });
    let mut notices = runtime.notices();
    tokio::spawn(async move {
        while let Ok(notice) = notices.recv().await {
            push(&log, format!("{} {name} notice {notice:?}", now_ms()));
        }
    });
}

/// One participant: its provider and its session runtime.
struct Member {
    name: &'static str,
    bridge: Arc<BridgeController>,
    runtime: SessionRuntime,
}

struct Pair {
    members: Vec<Member>,
    /// Providers whose member left, kept for `join`.
    left: Vec<(&'static str, Arc<BridgeController>)>,
    url: String,
    credentials: JoinCredentials,
    log: Log,
}

impl Pair {
    fn member(&self, name: &str) -> Result<&Member, String> {
        self.members
            .iter()
            .find(|member| member.name == name)
            .ok_or_else(|| format!("unknown provider {name:?}"))
    }
}

fn provider(name: &str) -> Outcome<(&'static str, ProviderConfig)> {
    Ok(match name {
        "spotify" => ("spotify", providers::spotify()?),
        "youtube" => ("youtube", providers::youtube_music()?),
        "apple" => ("apple", providers::apple_music()?),
        "tidal" => ("tidal", providers::tidal()?),
        "soundcloud" | "sc" => ("soundcloud", providers::soundcloud()?),
        "deezer" => ("deezer", providers::deezer()?),
        other => return Err(format!("unknown provider {other:?}").into()),
    })
}

async fn run_command(pair: &mut Pair, line: &str) -> (String, bool) {
    let (command, argument) = line.split_once(' ').unwrap_or((line, ""));
    let result: Result<String, String> = async {
        match command {
            "state" => {
                let mut out = String::new();
                for member in &pair.members {
                    let state = member
                        .bridge
                        .get_session_state()
                        .await
                        .map_err(|e| format!("{e:?}"))?;
                    out.push_str(&format!(
                        "{} {}\n",
                        member.name.to_uppercase(),
                        summary(&state)
                    ));
                }
                Ok(out)
            }
            "log" => {
                let drained: Vec<String> =
                    std::mem::take(&mut *pair.log.lock().map_err(|_| "lock")?);
                Ok(if drained.is_empty() {
                    "(nothing)\n".to_owned()
                } else {
                    drained.join("\n") + "\n"
                })
            }
            "eval" => {
                let (target, expression) =
                    argument.split_once(' ').ok_or("eval <provider> <js>")?;
                let value = pair
                    .member(target)?
                    .bridge
                    .eval_value(expression)
                    .await
                    .map_err(|e| format!("{e:?}"))?;
                Ok(format!(
                    "{}\n",
                    value
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "undefined".to_owned())
                ))
            }
            "stepout" => {
                pair.member(argument)?
                    .runtime
                    .step_out()
                    .await
                    .map_err(|e| format!("{e:?}"))?;
                Ok(format!("{argument} stepped out\n"))
            }
            "resync" => {
                pair.member(argument)?
                    .runtime
                    .resync()
                    .await
                    .map_err(|e| format!("{e:?}"))?;
                Ok(format!("{argument} rejoining\n"))
            }
            "status" => {
                let mut out = String::new();
                for member in &pair.members {
                    let status = member.runtime.status();
                    let me = status.client_id.clone();
                    let elapsed = if status.playback.is_playing {
                        now_ms().saturating_sub(status.playback.position_captured_at_ms)
                    } else {
                        0
                    };
                    out.push_str(&format!(
                        "{} sync={:?} host={} othersCanControl={} repeat={:?} playing={} position={}ms\n",
                        member.name.to_uppercase(),
                        status.sync,
                        status.host_client_id.as_deref() == Some(me.as_str()),
                        status.others_can_control,
                        status.repeat,
                        status.playback.is_playing,
                        status.playback.position_ms + elapsed,
                    ));
                    for (index, item) in status.queue.iter().enumerate().take(12) {
                        out.push_str(&format!(
                            "  [{index}] {}{}\n",
                            item.track.title,
                            if item.playable_here { "" } else { "  (not here)" }
                        ));
                    }
                }
                Ok(out)
            }
            // Does every provider play what the session plays?
            "compare" => {
                let mut out = String::new();
                let reference = pair.members[0].runtime.status();
                let session_ids: Vec<&str> = reference
                    .queue
                    .iter()
                    .map(|item| item.entry_id.as_str())
                    .collect();
                let session_position = reference.playback.position_ms
                    + if reference.playback.is_playing {
                        now_ms().saturating_sub(reference.playback.position_captured_at_ms)
                    } else {
                        0
                    };
                out.push_str(&format!(
                    "SESSION playing={} position={}ms current={:?} queue={}\n",
                    reference.playback.is_playing,
                    session_position,
                    reference.queue.first().map(|item| item.track.title.as_str()),
                    session_ids.len(),
                ));
                let mut all_ok = true;
                for member in &pair.members {
                    let state = member
                        .bridge
                        .get_session_state()
                        .await
                        .map_err(|e| format!("{e:?}"))?;
                    let status = member.runtime.status();
                    let position = state.playback.position_ms
                        + if state.playback.is_playing {
                            now_ms().saturating_sub(state.playback.position_captured_at_ms)
                        } else {
                            0
                        };
                    let ids: Vec<&str> = state.queue.iter().map(|e| e.entry_id.as_str()).collect();
                    let expected: Vec<&str> = status
                        .queue
                        .iter()
                        .filter(|item| item.playable_here)
                        .map(|item| item.entry_id.as_str())
                        .collect();
                    let mut problems = Vec::new();
                    if state.current_entry_id.as_deref() != reference.queue.first().map(|i| i.entry_id.as_str()) {
                        problems.push("current differs".to_owned());
                    }
                    if state.playback.is_playing != reference.playback.is_playing {
                        problems.push(format!("playing={}", state.playback.is_playing));
                    }
                    let drift = position as i64 - session_position as i64;
                    if drift.abs() > 2_500 {
                        problems.push(format!("position off by {drift}ms"));
                    }
                    if ids != expected {
                        problems.push(format!("queue {} entries, expected {}", ids.len(), expected.len()));
                    }
                    if status.sync != reference.sync && status.sync != attune_core::session::SyncState::Synced {
                        problems.push(format!("sync={:?}", status.sync));
                    }
                    all_ok &= problems.is_empty();
                    out.push_str(&format!(
                        "{} {} drift={}ms {}\n",
                        member.name.to_uppercase(),
                        if problems.is_empty() { "OK" } else { "MISMATCH" },
                        drift,
                        problems.join(", "),
                    ));
                }
                out.push_str(if all_ok { "ALL OK\n" } else { "NOT IN STEP\n" });
                Ok(out)
            }
            "control" => {
                let (target, value) = argument.split_once(' ').ok_or("control <provider> on|off")?;
                pair.member(target)?
                    .runtime
                    .set_others_can_control(value == "on")
                    .await
                    .map_err(|e| format!("{e:?}"))?;
                Ok(format!("{target}: others can control = {}\n", value == "on"))
            }
            "repeat" => {
                let (target, value) = argument.split_once(' ').ok_or("repeat <provider> one|off")?;
                let mode = if value == "one" { RepeatMode::One } else { RepeatMode::Off };
                pair.member(target)?
                    .runtime
                    .edit_queue(QueueEdit::Repeat(mode))
                    .await
                    .map_err(|e| format!("{e:?}"))?;
                Ok(format!("{target}: repeat {mode:?}\n"))
            }
            "remove" => {
                let (target, index) = argument.split_once(' ').ok_or("remove <provider> <index>")?;
                let member = pair.member(target)?;
                let index: usize = index.parse().map_err(|_| "index")?;
                let entry_id = member
                    .runtime
                    .status()
                    .queue
                    .get(index)
                    .map(|item| item.entry_id.clone())
                    .ok_or("no such entry")?;
                member
                    .runtime
                    .edit_queue(QueueEdit::Remove { entry_id })
                    .await
                    .map_err(|e| format!("{e:?}"))?;
                Ok(format!("{target}: removed [{index}]\n"))
            }
            "move" => {
                let mut parts = argument.split(' ');
                let (Some(target), Some(from), Some(to)) = (parts.next(), parts.next(), parts.next()) else {
                    return Err("move <provider> <from> <to>".to_owned());
                };
                let member = pair.member(target)?;
                let from: usize = from.parse().map_err(|_| "from")?;
                let to_index: usize = to.parse().map_err(|_| "to")?;
                let entry_id = member
                    .runtime
                    .status()
                    .queue
                    .get(from)
                    .map(|item| item.entry_id.clone())
                    .ok_or("no such entry")?;
                member
                    .runtime
                    .edit_queue(QueueEdit::Move { entry_id, to_index })
                    .await
                    .map_err(|e| format!("{e:?}"))?;
                Ok(format!("{target}: moved [{from}] to [{to_index}]
"))
            }
            // As the app's "Play now": move it next, remove the current song.
            "playnow" => {
                let (target, index) = argument.split_once(' ').ok_or("playnow <provider> <index>")?;
                let member = pair.member(target)?;
                let index: usize = index.parse().map_err(|_| "index")?;
                let queue = member.runtime.status().queue;
                let entry_id = queue.get(index).map(|item| item.entry_id.clone()).ok_or("no such entry")?;
                let current = queue.first().map(|item| item.entry_id.clone()).ok_or("empty")?;
                if index == 0 {
                    return Ok("already current
".to_owned());
                }
                if index > 1 {
                    member
                        .runtime
                        .edit_queue(QueueEdit::Move { entry_id, to_index: 1 })
                        .await
                        .map_err(|e| format!("{e:?}"))?;
                }
                member
                    .runtime
                    .edit_queue(QueueEdit::Remove { entry_id: current })
                    .await
                    .map_err(|e| format!("{e:?}"))?;
                Ok(format!("{target}: playing [{index}] now
"))
            }
            // Is the session (or another code) still on the server?
            "exists" => {
                let code = if argument.is_empty() { pair.credentials.code.clone() } else { argument.to_uppercase() };
                let config = SessionClientConfig::new(pair.url.clone(), new_client_id(), "Check");
                let found = SessionClient::exists(&config, &code).await.map_err(|e| format!("{e:?}"))?;
                Ok(format!("{code}: {found:?}
"))
            }
            // Join again from a provider that left.
            "rejoin" => {
                let index = pair
                    .left
                    .iter()
                    .position(|(name, _)| *name == argument)
                    .ok_or_else(|| format!("{argument:?} hasn't left"))?;
                let (name, bridge) = pair.left.remove(index);
                let mut config = SessionClientConfig::new(pair.url.clone(), new_client_id(), format!("Live {name}"));
                config.provider = Some(name.to_owned());
                let started = now_ms();
                let runtime = SessionRuntime::join(bridge.clone(), config, pair.credentials.clone())
                    .await
                    .map_err(|e| format!("{e:?}"))?;
                watch_runtime(name, &runtime, pair.log.clone());
                pair.members.push(Member { name, bridge, runtime });
                Ok(format!("{name} joined in {} ms
", now_ms() - started))
            }
            // Leave the session, as the app's Leave does.
            "leave" => {
                let index = pair
                    .members
                    .iter()
                    .position(|member| member.name == argument)
                    .ok_or_else(|| format!("unknown provider {argument:?}"))?;
                let member = pair.members.remove(index);
                pair.left.push((member.name, member.bridge.clone()));
                member.runtime.leave().await.map_err(|e| format!("{e:?}"))?;
                Ok(format!("{argument} left\n"))
            }
            "quit" => Ok("bye\n".to_owned()),
            other => Err(format!("unknown command {other:?}")),
        }
    }
    .await;
    (
        result.unwrap_or_else(|e| format!("ERROR: {e}\n")),
        command == "quit",
    )
}

async fn daemon(url: &str, host: &str, guests: &[String]) -> Outcome<()> {
    let log: Log = Arc::default();
    let (host_name, host_config) = provider(host)?;
    eprintln!("[pair] attaching to {host_name} ...");
    let host_bridge = Arc::new(BridgeController::initialise(host_config).await?);
    watch_bridge(host_name, &host_bridge, log.clone());

    eprintln!("[pair] creating the session on {host_name} ...");
    let mut config =
        SessionClientConfig::new(url.to_owned(), new_client_id(), format!("Live {host_name}"));
    config.provider = Some(host_name.to_owned());
    let host_runtime = SessionRuntime::create(host_bridge.clone(), config).await?;
    watch_runtime(host_name, &host_runtime, log.clone());

    let credentials = host_runtime.credentials().clone();
    let mut members = vec![Member {
        name: host_name,
        bridge: host_bridge,
        runtime: host_runtime,
    }];
    for guest in guests {
        let (guest_name, guest_config) = provider(guest)?;
        eprintln!("[pair] attaching to {guest_name} ...");
        let guest_bridge = Arc::new(BridgeController::initialise(guest_config).await?);
        watch_bridge(guest_name, &guest_bridge, log.clone());
        eprintln!("[pair] joining from {guest_name} ...");
        let joined_at = now_ms();
        let mut config = SessionClientConfig::new(
            url.to_owned(),
            new_client_id(),
            format!("Live {guest_name}"),
        );
        config.provider = Some(guest_name.to_owned());
        let guest_runtime =
            SessionRuntime::join(guest_bridge.clone(), config, credentials.clone()).await?;
        watch_runtime(guest_name, &guest_runtime, log.clone());
        eprintln!("[pair] {guest_name} joined in {} ms", now_ms() - joined_at);
        members.push(Member {
            name: guest_name,
            bridge: guest_bridge,
            runtime: guest_runtime,
        });
    }
    eprintln!(
        "[pair] all in session {}; control port {CONTROL}",
        members[0].runtime.status().session_id
    );
    serve(Pair {
        members,
        left: Vec::new(),
        url: url.to_owned(),
        credentials,
        log,
    })
    .await
}

/// Join an existing session from one provider, e.g. to watch a real jam.
async fn join(url: &str, guest: &str, code: &str) -> Outcome<()> {
    let log: Log = Arc::default();
    let (guest_name, guest_config) = provider(guest)?;
    eprintln!("[pair] attaching to {guest_name} ...");
    let guest_bridge = Arc::new(BridgeController::initialise(guest_config).await?);
    watch_bridge(guest_name, &guest_bridge, log.clone());
    eprintln!("[pair] joining {code} from {guest_name} ...");
    let joined_at = now_ms();
    let mut config = SessionClientConfig::new(
        url.to_owned(),
        new_client_id(),
        format!("Debug {guest_name}"),
    );
    config.provider = Some(guest_name.to_owned());
    let credentials = JoinCredentials {
        code: code.to_uppercase(),
        rejoin_secret: None,
    };
    let runtime = SessionRuntime::join(guest_bridge.clone(), config, credentials).await?;
    watch_runtime(guest_name, &runtime, log.clone());
    eprintln!(
        "[pair] in session {} (join took {} ms); control port {CONTROL}",
        runtime.status().session_id,
        now_ms() - joined_at
    );
    let pair = Pair {
        members: vec![Member {
            name: guest_name,
            bridge: guest_bridge,
            runtime,
        }],
        left: Vec::new(),
        url: url.to_owned(),
        credentials: JoinCredentials {
            code: code.to_uppercase(),
            rejoin_secret: None,
        },
        log,
    };
    serve(pair).await
}

async fn serve(mut pair: Pair) -> Outcome<()> {
    let listener = TcpListener::bind(CONTROL).await?;
    loop {
        let (stream, _) = listener.accept().await?;
        let (read, mut write) = stream.into_split();
        let mut line = String::new();
        BufReader::new(read).read_line(&mut line).await?;
        let (response, quit) = run_command(&mut pair, line.trim()).await;
        write.write_all(response.as_bytes()).await?;
        write.shutdown().await?;
        if quit {
            break;
        }
    }
    for member in pair.members.into_iter().rev() {
        let _ = tokio::time::timeout(Duration::from_secs(5), member.runtime.leave()).await;
    }
    Ok(())
}

async fn send(command: &str) -> Outcome<()> {
    let mut stream = TcpStream::connect(CONTROL).await?;
    stream.write_all(format!("{command}\n").as_bytes()).await?;
    let mut response = String::new();
    stream.read_to_string(&mut response).await?;
    print!("{response}");
    Ok(())
}

#[tokio::main]
async fn main() -> Outcome<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let tracing = || {
        tracing_subscriber::fmt()
            .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| {
                "attune_core::session=debug,attune_core=info,warn,chromiumoxide::handler=error"
                    .into()
            }))
            .with_writer(std::io::stderr)
            .init()
    };
    if args.first().map(String::as_str) == Some("join") {
        let [_, url, guest, code] = &args[..] else {
            return Err("usage: live_pair join <ws-url> <provider> <code>".into());
        };
        tracing();
        return join(url, guest, code).await;
    }
    if args.first().map(String::as_str) == Some("daemon") {
        let defaults = ["youtube".to_owned()];
        let (url, host, guests) = match &args[1..] {
            [url] => (url.as_str(), "spotify", &defaults[..]),
            [url, host, guests @ ..] if !guests.is_empty() => (url.as_str(), host.as_str(), guests),
            _ => return Err("usage: live_pair daemon <ws-url> [<host> <guest>...]".into()),
        };
        tracing();
        return daemon(url, host, guests).await;
    }
    if args.is_empty() {
        return Err(
            "usage: live_pair daemon <ws-url> [<host> <guest>] | live_pair <command> [argument]"
                .into(),
        );
    }
    send(&args.join(" ")).await
}
