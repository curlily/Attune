mod common;

use attune_protocol::{
    ClientMessage, CreateSession, ErrorCode, JoinSession, OperationRequest, PROTOCOL_VERSION,
    ParticipantStatus, RejectCode, RepeatMode, ServerMessage, SessionControl, SessionMusicState,
    SessionOperation as Op,
    coordinator::{Outbound, Recipient, SessionCoordinator},
    state,
};
use common::{entry, hello, ids, state};

const SESSION: &str = "KWPZ";
const SECRET_A: &str = "secret-of-a";
const T0: u64 = 1_000;

fn create_with(initial: SessionMusicState) -> (SessionCoordinator, Vec<Outbound>) {
    SessionCoordinator::create(
        SESSION.to_owned(),
        SECRET_A.to_owned(),
        CreateSession {
            hello: hello("a"),
            initial_state: initial,
            others_can_control: None,
        },
        8,
        T0,
    )
    .expect("create session")
}

fn create() -> SessionCoordinator {
    create_with(state(&["s1", "s2", "s3"], true, 0, 0)).0
}

fn secret(client: &str) -> String {
    format!("secret-of-{client}")
}

fn join_request(client: &str, rejoin_secret: Option<&str>) -> JoinSession {
    JoinSession {
        hello: hello(client),
        session_id: SESSION.to_owned(),
        rejoin_secret: rejoin_secret.map(str::to_owned),
    }
}

/// Join, or rejoin with the client's own secret.
fn join(session: &mut SessionCoordinator, client: &str) -> Vec<Outbound> {
    session
        .join(
            join_request(client, Some(&secret(client))),
            secret(client),
            T0,
        )
        .expect("join")
}

fn op(operation_id: &str, base_sequence: u64, operation: Op) -> ClientMessage {
    ClientMessage::Operation(OperationRequest {
        operation_id: operation_id.to_owned(),
        base_sequence,
        operation,
    })
}

fn pause() -> Op {
    Op::PlaybackSetPlaying { is_playing: false }
}

fn only_to<'a>(out: &'a [Outbound], client: &str) -> &'a ServerMessage {
    assert_eq!(out.len(), 1, "expected one message, got {out:?}");
    assert_eq!(out[0].to, Recipient::Client(client.to_owned()));
    &out[0].message
}

fn participants(out: &[Outbound]) -> Vec<(String, ParticipantStatus, bool)> {
    out.iter()
        .find_map(|o| match &o.message {
            ServerMessage::Participants { participants, .. } => {
                assert_eq!(o.to, Recipient::All);
                Some(
                    participants
                        .iter()
                        .map(|p| (p.client_id.clone(), p.status, p.connected))
                        .collect(),
                )
            }
            _ => None,
        })
        .expect("participants update")
}

// ---------------------------------------------------------------------------
// Create / join
// ---------------------------------------------------------------------------

#[test]
fn create_returns_invite_and_snapshot_at_sequence_zero() {
    let (session, out) = create_with(state(&["s1"], true, 4_000, 123_456_789));

    match &out[0] {
        Outbound {
            to: Recipient::Client(client),
            message:
                ServerMessage::Created {
                    session_id,
                    rejoin_secret,
                    snapshot,
                    ..
                },
        } => {
            assert_eq!(client, "a");
            assert_eq!(session_id, SESSION);
            assert_eq!(rejoin_secret, SECRET_A);
            assert_eq!(snapshot.revision, 0);
            assert_eq!(snapshot.protocol_version, PROTOCOL_VERSION);
            // Position kept, capture time restamped with the server clock.
            assert_eq!(snapshot.state.playback.position_ms, 4_000);
            assert_eq!(snapshot.state.playback.position_captured_at_ms, T0);
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(
        participants(&out),
        [("a".to_owned(), ParticipantStatus::Synced, true)]
    );
    assert_eq!(session.sequence(), 0);
}

#[test]
fn create_rejects_bad_version_identity_and_state() {
    let attempt = |hello, initial_state| {
        SessionCoordinator::create(
            SESSION.to_owned(),
            SECRET_A.to_owned(),
            CreateSession {
                hello,
                initial_state,
                others_can_control: None,
            },
            8,
            T0,
        )
        .map(|_| ())
        .map_err(|error| error.code)
    };

    let mut old = hello("a");
    old.protocol_version = PROTOCOL_VERSION - 1;
    assert_eq!(
        attempt(old, state(&[], false, 0, 0)),
        Err(ErrorCode::UnsupportedVersion)
    );

    let mut nameless = hello("a");
    nameless.display_name = "   ".to_owned();
    assert_eq!(
        attempt(nameless, state(&[], false, 0, 0)),
        Err(ErrorCode::InvalidIdentity)
    );

    let mut long_name = hello("a");
    long_name.display_name = "x".repeat(33);
    assert_eq!(
        attempt(long_name, state(&[], false, 0, 0)),
        Err(ErrorCode::InvalidIdentity)
    );

    let mut bad_state = state(&["s1"], false, 0, 0);
    bad_state.current_entry_id = None;
    assert_eq!(attempt(hello("a"), bad_state), Err(ErrorCode::InvalidState));
}

#[test]
fn display_name_is_trimmed_and_empty_provider_dropped() {
    let mut h = hello("a");
    h.display_name = "  Lily  ".to_owned();
    h.provider = Some(" ".to_owned());
    let (session, _) = SessionCoordinator::create(
        SESSION.to_owned(),
        SECRET_A.to_owned(),
        CreateSession {
            hello: h,
            initial_state: state(&[], false, 0, 0),
            others_can_control: None,
        },
        8,
        T0,
    )
    .expect("create");
    assert_eq!(session.participants()[0].display_name, "Lily");
    assert_eq!(session.participants()[0].provider, None);
}

#[test]
fn join_requires_the_matching_code() {
    let mut session = create();
    let mut other_session = join_request("b", None);
    other_session.session_id = "ABCD".to_owned();
    let error = session
        .join(other_session, secret("b"), T0)
        .expect_err("wrong session");
    assert_eq!(error.code, ErrorCode::InvalidCredentials);
    assert_eq!(session.participants().len(), 1);
}

#[test]
fn a_taken_seat_needs_its_rejoin_secret() {
    let mut session = create();
    join(&mut session, "b");
    session.set_connected("b", false);

    // Client IDs are visible to everyone, so knowing one isn't enough.
    for attempt in [None, Some("guess"), Some(SECRET_A)] {
        let error = session
            .join(join_request("b", attempt), "unused".to_owned(), T0)
            .expect_err("rejoin without the right secret");
        assert_eq!(error.code, ErrorCode::InvalidCredentials);
        assert!(!error.message.contains(&secret("b")));
    }
    assert!(!session.participants()[1].connected);

    let out = join(&mut session, "b");
    match &out[0].message {
        ServerMessage::Joined { rejoin_secret, .. } => assert_eq!(*rejoin_secret, secret("b")),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn new_participants_get_the_secret_the_server_chose() {
    let mut session = create();
    // A secret sent by a newcomer is ignored: the server picks it.
    let out = session
        .join(
            join_request("b", Some("mine")),
            "server-chosen".to_owned(),
            T0,
        )
        .expect("join");
    match &out[0].message {
        ServerMessage::Joined { rejoin_secret, .. } => assert_eq!(rejoin_secret, "server-chosen"),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn leaving_forgets_the_rejoin_secret() {
    let mut session = create();
    join(&mut session, "b");
    session.handle("b", ClientMessage::Leave, T0);

    // Joining again is a fresh join with a new secret.
    let out = session
        .join(
            join_request("b", Some(&secret("b"))),
            "fresh".to_owned(),
            T0,
        )
        .expect("join again");
    match &out[0].message {
        ServerMessage::Joined { rejoin_secret, .. } => assert_eq!(rejoin_secret, "fresh"),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn time_ping_is_answered_with_the_server_clock() {
    let mut session = create();
    let out = session.handle("a", ClientMessage::TimePing { client_time_ms: 42 }, T0 + 7);
    assert_eq!(
        *only_to(&out, "a"),
        ServerMessage::TimePong {
            client_time_ms: 42,
            server_time_ms: T0 + 7,
        }
    );
}

#[test]
fn join_codes_are_normalized() {
    use attune_protocol::normalize_join_code;
    assert_eq!(normalize_join_code(" kwpz "), Some("KWPZ".to_owned()));
    // Wrong length, look-alike letters, digits.
    for bad in ["KWP", "KWPZA", "KWPO", "KWP1", "KW Z", ""] {
        assert_eq!(normalize_join_code(bad), None, "{bad:?}");
    }
}

#[test]
fn join_returns_snapshot_and_announces_participant() {
    let mut session = create();
    let out = join(&mut session, "b");

    match &out[0] {
        Outbound {
            to: Recipient::Client(client),
            message: ServerMessage::Joined { snapshot, .. },
        } => {
            assert_eq!(client, "b");
            assert_eq!(snapshot.session_id, SESSION);
            assert_eq!(ids(&snapshot.state), ["s1", "s2", "s3"]);
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(
        participants(&out),
        [
            ("a".to_owned(), ParticipantStatus::Synced, true),
            ("b".to_owned(), ParticipantStatus::Resyncing, true),
        ]
    );
}

#[test]
fn rejoin_reuses_participant_and_keeps_detached() {
    let mut session = create();
    join(&mut session, "b");
    session.handle(
        "b",
        ClientMessage::SetStatus {
            status: ParticipantStatus::Detached,
        },
        T0,
    );
    session.set_connected("b", false);

    let out = join(&mut session, "b");
    assert_eq!(
        participants(&out)[1],
        ("b".to_owned(), ParticipantStatus::Detached, true)
    );
    assert_eq!(session.participants().len(), 2);
}

#[test]
fn session_full_rejects_new_members_but_not_rejoins() {
    let (mut session, _) = SessionCoordinator::create(
        SESSION.to_owned(),
        SECRET_A.to_owned(),
        CreateSession {
            hello: hello("a"),
            initial_state: state(&[], false, 0, 0),
            others_can_control: None,
        },
        2,
        T0,
    )
    .expect("create");
    join(&mut session, "b");
    let error = session
        .join(join_request("c", None), secret("c"), T0)
        .expect_err("full");
    assert_eq!(error.code, ErrorCode::SessionFull);
    join(&mut session, "b");
}

// ---------------------------------------------------------------------------
// Operations
// ---------------------------------------------------------------------------

#[test]
fn accepted_operation_is_acked_to_sender_and_broadcast_to_others() {
    let mut session = create();
    join(&mut session, "b");

    let out = session.handle("a", op("op-1", 0, pause()), T0 + 500);
    assert_eq!(
        out,
        [
            Outbound {
                to: Recipient::Client("a".to_owned()),
                message: ServerMessage::OperationAck {
                    operation_id: "op-1".to_owned(),
                    sequence: 1,
                    applied: true,
                    accepted_at_ms: T0 + 500,
                },
            },
            Outbound {
                to: Recipient::AllExcept("a".to_owned()),
                message: ServerMessage::OperationAccepted {
                    sequence: 1,
                    origin_client_id: Some("a".to_owned()),
                    operation: pause(),
                    accepted_at_ms: T0 + 500,
                },
            },
        ]
    );
    assert_eq!(session.sequence(), 1);
    assert_eq!(session.snapshot(T0 + 500).revision, 1);
    assert!(!session.state().playback.is_playing);
}

#[test]
fn noop_operation_is_acked_without_sequence_or_broadcast() {
    let mut session = create();
    let out = session.handle(
        "a",
        op("op-1", 0, Op::PlaybackSetPlaying { is_playing: true }),
        T0,
    );
    assert_eq!(
        only_to(&out, "a"),
        &ServerMessage::OperationAck {
            operation_id: "op-1".to_owned(),
            sequence: 0,
            applied: false,
            accepted_at_ms: T0,
        }
    );
    assert_eq!(session.sequence(), 0);
}

#[test]
fn simultaneous_song_end_advances_converge() {
    let mut session = create();
    join(&mut session, "b");
    join(&mut session, "c");
    let advance = Op::PlaybackAdvance {
        target_entry_id: "s2".to_owned(),
        position_ms: 0,
        is_playing: true,
    };

    let first = session.handle("a", op("a-1", 0, advance.clone()), T0);
    assert_eq!(first.len(), 2, "first advance is accepted and broadcast");

    for client in ["b", "c"] {
        let out = session.handle(client, op("late", 0, advance.clone()), T0 + 300);
        assert!(
            matches!(
                only_to(&out, client),
                ServerMessage::OperationAck {
                    applied: false,
                    sequence: 1,
                    ..
                }
            ),
            "{client}: {out:?}"
        );
    }
    assert_eq!(session.sequence(), 1);
}

#[test]
fn stale_queue_replace_is_rejected() {
    let mut session = create();
    join(&mut session, "b");
    session.handle(
        "b",
        op(
            "b-1",
            0,
            Op::QueueRemove {
                entry_id: "s3".to_owned(),
            },
        ),
        T0,
    );

    let replace = Op::QueueReplace {
        entries: vec![entry("s1"), entry("new")],
        current_entry_id: Some("s1".to_owned()),
        playback: None,
    };
    let out = session.handle("a", op("a-1", 0, replace), T0);
    assert_eq!(
        only_to(&out, "a"),
        &ServerMessage::OperationRejected {
            operation_id: "a-1".to_owned(),
            code: RejectCode::StaleQueue,
            message: "the queue changed after this edit was made".to_owned(),
            current_sequence: 1,
        }
    );
    assert_eq!(ids(session.state()), ["s1", "s2"]);
}

#[test]
fn playback_changes_by_others_do_not_make_queue_edits_stale() {
    let mut session = create();
    join(&mut session, "b");
    session.handle("b", op("b-1", 0, pause()), T0);
    session.handle(
        "b",
        op(
            "b-2",
            1,
            Op::PlaybackSeek {
                entry_id: "s1".to_owned(),
                position_ms: 60_000,
            },
        ),
        T0,
    );

    let replace = Op::QueueReplace {
        entries: vec![entry("s1"), entry("new")],
        current_entry_id: Some("s1".to_owned()),
        playback: None,
    };
    let out = session.handle("a", op("a-1", 0, replace), T0);
    assert!(matches!(
        out[0].message,
        ServerMessage::OperationAck {
            sequence: 3,
            applied: true,
            ..
        }
    ));
    assert_eq!(ids(session.state()), ["s1", "new"]);
    assert_eq!(
        session.state().playback.position_ms,
        60_000,
        "seek survived"
    );
}

#[test]
fn non_replace_queue_operations_are_validated_against_current_state() {
    let mut session = create();
    join(&mut session, "b");
    session.handle(
        "b",
        op(
            "b-1",
            0,
            Op::QueueRemove {
                entry_id: "s3".to_owned(),
            },
        ),
        T0,
    );

    // Based on sequence 0 but still valid: accepted.
    let out = session.handle(
        "a",
        op(
            "a-1",
            0,
            Op::QueueRemove {
                entry_id: "s2".to_owned(),
            },
        ),
        T0,
    );
    assert!(matches!(
        out[0].message,
        ServerMessage::OperationAck { applied: true, .. }
    ));

    // Refers to an entry that is gone: rejected as invalid, sequence unchanged.
    let out = session.handle(
        "a",
        op(
            "a-2",
            0,
            Op::QueueRemove {
                entry_id: "s3".to_owned(),
            },
        ),
        T0,
    );
    assert!(matches!(
        only_to(&out, "a"),
        ServerMessage::OperationRejected {
            code: RejectCode::InvalidOperation,
            current_sequence: 2,
            ..
        }
    ));
    assert_eq!(session.sequence(), 2);
}

#[test]
fn base_sequence_from_the_future_is_rejected() {
    let mut session = create();
    let out = session.handle("a", op("a-1", 5, pause()), T0);
    assert!(matches!(
        only_to(&out, "a"),
        ServerMessage::OperationRejected {
            code: RejectCode::InvalidOperation,
            ..
        }
    ));
}

#[test]
fn invalid_operation_id_is_an_error() {
    let mut session = create();
    let out = session.handle("a", op("", 0, pause()), T0);
    assert!(matches!(
        only_to(&out, "a"),
        ServerMessage::Error {
            code: ErrorCode::InvalidMessage,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// Membership and status
// ---------------------------------------------------------------------------

#[test]
fn non_members_and_repeated_handshakes_are_refused() {
    let mut session = create();
    let out = session.handle("stranger", op("x", 0, pause()), T0);
    assert!(matches!(
        only_to(&out, "stranger"),
        ServerMessage::Error {
            code: ErrorCode::NotJoined,
            ..
        }
    ));

    let out = session.handle(
        "a",
        ClientMessage::Join(join_request("a", Some(SECRET_A))),
        T0,
    );
    assert!(matches!(
        only_to(&out, "a"),
        ServerMessage::Error {
            code: ErrorCode::AlreadyJoined,
            ..
        }
    ));
}

#[test]
fn status_changes_are_broadcast_once() {
    let mut session = create();
    let set = |status| ClientMessage::SetStatus { status };

    let out = session.handle("a", set(ParticipantStatus::WaitingForNextSong), T0);
    assert_eq!(
        participants(&out),
        [("a".to_owned(), ParticipantStatus::WaitingForNextSong, true)]
    );
    assert!(
        session
            .handle("a", set(ParticipantStatus::WaitingForNextSong), T0)
            .is_empty()
    );
}

#[test]
fn connection_changes_and_removal_update_participants() {
    let mut session = create();
    join(&mut session, "b");

    let out = session.set_connected("b", false);
    assert_eq!(
        participants(&out)[1],
        ("b".to_owned(), ParticipantStatus::Resyncing, false)
    );
    assert!(session.set_connected("b", false).is_empty());

    let out = session.remove("b", T0);
    assert_eq!(participants(&out).len(), 1);
    assert!(session.remove("b", T0).is_empty());
}

#[test]
fn leave_confirms_and_removes_participant() {
    let mut session = create();
    join(&mut session, "b");
    let out = session.handle("b", ClientMessage::Leave, T0);
    assert_eq!(
        out[0],
        Outbound {
            to: Recipient::Client("b".to_owned()),
            message: ServerMessage::Left,
        }
    );
    assert_eq!(
        participants(&out),
        [("a".to_owned(), ParticipantStatus::Synced, true)]
    );
    assert!(!session.is_member("b"));
}

#[test]
fn snapshot_request_returns_extrapolated_state() {
    let mut session = create();
    let out = session.handle(
        "a",
        ClientMessage::SnapshotRequest {
            request_id: "r1".to_owned(),
        },
        T0 + 2_000,
    );
    match only_to(&out, "a") {
        ServerMessage::Snapshot {
            request_id,
            snapshot,
        } => {
            assert_eq!(request_id.as_deref(), Some("r1"));
            assert_eq!(snapshot.state.playback.position_ms, 2_000);
            assert_eq!(snapshot.state.playback.position_captured_at_ms, T0 + 2_000);
        }
        other => panic!("unexpected {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Client mirrors
// ---------------------------------------------------------------------------

/// Two clients follow the session by applying accepted operations with the
/// shared transition function; their mirrors must equal the server state.
#[test]
fn client_mirrors_match_server_state() {
    let mut session = create();
    let out = join(&mut session, "b");
    let mut mirror_b = match &out[0].message {
        ServerMessage::Joined { snapshot, .. } => snapshot.state.clone(),
        other => panic!("unexpected {other:?}"),
    };
    let mut mirror_a = session.snapshot(T0).state;
    let mut seq = [0_u64; 2];

    let script: Vec<(&str, Op)> = vec![
        (
            "a",
            Op::QueueInsert {
                entry: entry("n1"),
                index: 1,
            },
        ),
        ("b", pause()),
        (
            "b",
            Op::QueueMove {
                entry_id: "s3".to_owned(),
                to_index: 1,
            },
        ),
        (
            "a",
            Op::PlaybackAdvance {
                target_entry_id: "s3".to_owned(),
                position_ms: 0,
                is_playing: true,
            },
        ),
        (
            "a",
            Op::PlaybackSeek {
                entry_id: "s3".to_owned(),
                position_ms: 30_000,
            },
        ),
    ];

    for (step, (sender, operation)) in script.into_iter().enumerate() {
        let now = T0 + 1_000 * (step as u64 + 1);
        let sender_index = usize::from(sender == "b");
        let base = seq[sender_index];
        let out = session.handle(
            sender,
            op(&format!("{sender}-{step}"), base, operation.clone()),
            now,
        );

        for outbound in out {
            match (outbound.to, outbound.message) {
                (
                    Recipient::Client(to),
                    ServerMessage::OperationAck {
                        sequence,
                        applied: true,
                        accepted_at_ms,
                        ..
                    },
                ) => {
                    assert_eq!(to, sender);
                    // The sender already has the change locally; it mirrors it
                    // at the server's accept time instead of receiving it back.
                    let mirror = if sender == "a" {
                        &mut mirror_a
                    } else {
                        &mut mirror_b
                    };
                    // Who queued what travels in the operation, as clients
                    // stamp it before sending.
                    let name = session
                        .participants()
                        .iter()
                        .find(|p| p.client_id == sender)
                        .map(|p| p.display_name.clone());
                    let operation =
                        state::stamp_added_by(mirror, operation.clone(), name.as_deref());
                    *mirror =
                        state::apply(mirror, &operation, accepted_at_ms).expect("sender mirror");
                    seq[sender_index] = sequence;
                }
                (
                    Recipient::AllExcept(except),
                    ServerMessage::OperationAccepted {
                        sequence,
                        operation,
                        accepted_at_ms,
                        ..
                    },
                ) => {
                    assert_eq!(except, sender);
                    let (mirror, index) = if sender == "a" {
                        (&mut mirror_b, 1)
                    } else {
                        (&mut mirror_a, 0)
                    };
                    assert_eq!(sequence, seq[index] + 1, "no gap");
                    *mirror =
                        state::apply(mirror, &operation, accepted_at_ms).expect("receiver mirror");
                    seq[index] = sequence;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    assert_eq!(&mirror_a, session.state());
    assert_eq!(&mirror_b, session.state());
    assert_eq!(seq, [5, 5]);
    assert_eq!(ids(session.state()), ["s3", "n1", "s2"]);
}

// ---------------------------------------------------------------------------
// Song availability
// ---------------------------------------------------------------------------

fn report(session: &mut SessionCoordinator, client: &str, entries: &[&str]) -> Vec<Outbound> {
    session.handle(
        client,
        ClientMessage::SetUnavailable {
            entry_ids: entries.iter().map(|id| (*id).to_owned()).collect(),
        },
        T0,
    )
}

fn advance_to(target: &str) -> Op {
    Op::PlaybackAdvance {
        target_entry_id: target.to_owned(),
        position_ms: 0,
        is_playing: true,
    }
}

fn unavailable_of(out: &[Outbound], client: &str) -> Vec<String> {
    out.iter()
        .rev()
        .find_map(|o| match &o.message {
            ServerMessage::Participants { participants, .. } => participants
                .iter()
                .find(|p| p.client_id == client)
                .map(|p| p.unavailable_entry_ids.clone()),
            _ => None,
        })
        .expect("participants update")
}

/// The server-issued operation in `out`, if any.
fn server_operation(out: &[Outbound]) -> Option<(u64, Op)> {
    out.iter().find_map(|o| match &o.message {
        ServerMessage::OperationAccepted {
            sequence,
            origin_client_id: None,
            operation,
            ..
        } => {
            assert_eq!(o.to, Recipient::All, "server operations go to everyone");
            Some((*sequence, operation.clone()))
        }
        _ => None,
    })
}

#[test]
fn reports_are_deduplicated_limited_to_the_queue_and_broadcast_once() {
    let mut session = create();
    let out = report(&mut session, "a", &["s3", "gone", "s3", "s2"]);
    assert_eq!(unavailable_of(&out, "a"), ["s3", "s2"]);
    assert!(
        report(&mut session, "a", &["s3", "s2"]).is_empty(),
        "unchanged report"
    );

    // A full report replaces the previous one.
    let out = report(&mut session, "a", &["s2"]);
    assert_eq!(unavailable_of(&out, "a"), ["s2"]);
}

#[test]
fn invalid_reports_are_rejected() {
    let mut session = create();
    let out = report(&mut session, "a", &[&"x".repeat(65)]);
    assert!(matches!(
        only_to(&out, "a"),
        ServerMessage::Error {
            code: ErrorCode::InvalidMessage,
            ..
        }
    ));
}

#[test]
fn reports_are_pruned_when_entries_leave_the_queue() {
    let mut session = create();
    report(&mut session, "a", &["s3"]);
    let out = session.handle(
        "a",
        op(
            "a-1",
            0,
            Op::QueueRemove {
                entry_id: "s3".to_owned(),
            },
        ),
        T0,
    );
    assert!(unavailable_of(&out, "a").is_empty());
}

#[test]
fn song_nobody_can_play_is_skipped_when_it_becomes_current() {
    let mut session = create();
    join(&mut session, "b");
    report(&mut session, "a", &["s2"]);
    report(&mut session, "b", &["s2"]);

    let out = session.handle("a", op("a-1", 0, advance_to("s2")), T0);

    // Ack and broadcast of A's advance, then the server's own skip.
    assert!(matches!(
        out[0].message,
        ServerMessage::OperationAck { sequence: 1, .. }
    ));
    assert_eq!(server_operation(&out), Some((2, advance_to("s3"))));
    assert_eq!(session.state().current_entry_id.as_deref(), Some("s3"));
    assert_eq!(session.sequence(), 2);
    // The skipped entry left the queue, so the reports were pruned.
    assert!(unavailable_of(&out, "a").is_empty());
}

#[test]
fn song_is_kept_if_any_listener_can_play_it() {
    let mut session = create();
    join(&mut session, "b");
    report(&mut session, "a", &["s2"]);

    let out = session.handle("a", op("a-1", 0, advance_to("s2")), T0);
    assert_eq!(server_operation(&out), None);
    assert_eq!(session.state().current_entry_id.as_deref(), Some("s2"));
}

#[test]
fn participant_without_a_report_counts_as_able_to_play() {
    let mut session = create();
    join(&mut session, "b"); // never reports
    let out = report(&mut session, "a", &["s1"]);
    assert_eq!(server_operation(&out), None);
}

#[test]
fn reporting_the_current_song_skips_it_immediately() {
    let mut session = create();
    let out = report(&mut session, "a", &["s1"]);
    assert_eq!(server_operation(&out), Some((1, advance_to("s2"))));
}

#[test]
fn stepped_out_participants_do_not_keep_a_song_alive() {
    let mut session = create();
    join(&mut session, "b");
    session.handle(
        "b",
        ClientMessage::SetStatus {
            status: ParticipantStatus::Detached,
        },
        T0,
    );
    let out = report(&mut session, "a", &["s1"]);
    assert_eq!(server_operation(&out), Some((1, advance_to("s2"))));
}

#[test]
fn nothing_is_skipped_while_everyone_has_stepped_out() {
    let mut session = create();
    report(&mut session, "a", &["s2"]);
    session.handle(
        "a",
        ClientMessage::SetStatus {
            status: ParticipantStatus::Detached,
        },
        T0,
    );
    let out = report(&mut session, "a", &["s1", "s2"]);
    assert_eq!(server_operation(&out), None);
    assert_eq!(session.sequence(), 0);
}

#[test]
fn stepping_out_can_trigger_a_skip() {
    let mut session = create();
    join(&mut session, "b");
    report(&mut session, "a", &["s1"]); // B can still play s1
    let out = session.handle(
        "b",
        ClientMessage::SetStatus {
            status: ParticipantStatus::Detached,
        },
        T0,
    );
    assert_eq!(server_operation(&out), Some((1, advance_to("s2"))));
}

#[test]
fn briefly_disconnected_listeners_still_count() {
    let mut session = create();
    join(&mut session, "b");
    session.set_connected("b", false);
    let out = report(&mut session, "a", &["s1"]);
    assert_eq!(
        server_operation(&out),
        None,
        "B may come back within the grace period"
    );

    // Once B is removed, nobody left can play s1.
    let out = session.remove("b", T0);
    assert_eq!(server_operation(&out), Some((1, advance_to("s2"))));
}

#[test]
fn leaving_can_trigger_a_skip() {
    let mut session = create();
    join(&mut session, "b");
    report(&mut session, "a", &["s1"]);
    let out = session.handle("b", ClientMessage::Leave, T0);
    assert_eq!(server_operation(&out), Some((1, advance_to("s2"))));
}

#[test]
fn skip_jumps_over_every_unplayable_song_and_pauses_at_the_end() {
    let mut session = create();
    report(&mut session, "a", &["s2"]);
    // s1 unplayable too: skip straight past s2 to s3.
    let out = report(&mut session, "a", &["s1", "s2"]);
    assert_eq!(server_operation(&out), Some((1, advance_to("s3"))));
    assert_eq!(ids(session.state()), ["s3"]);

    // Nothing playable remains: pause instead of advancing.
    let out = report(&mut session, "a", &["s3"]);
    assert_eq!(server_operation(&out), Some((2, pause())));
    assert!(!session.state().playback.is_playing);
    // Already paused: no further server operations.
    assert_eq!(server_operation(&report(&mut session, "a", &["s3"])), None);
}

#[test]
fn queued_entries_carry_their_senders_name() {
    let mut session = create();
    join(&mut session, "b");

    // A claimed name is replaced by the sender's own.
    let mut claimed = entry("n1");
    claimed.added_by = Some("Someone else".to_owned());
    session.handle(
        "b",
        op(
            "b-1",
            0,
            Op::QueueInsert {
                entry: claimed,
                index: 1,
            },
        ),
        T0,
    );
    let added = |session: &SessionCoordinator, id: &str| {
        session
            .state()
            .queue
            .iter()
            .find(|e| e.entry_id == id)
            .and_then(|e| e.added_by.clone())
    };
    assert_eq!(added(&session, "n1").as_deref(), Some("User b"));

    // Republishing the queue doesn't take songs over.
    let mut entries = session.state().queue.clone();
    for entry in &mut entries {
        entry.added_by = Some("User a".to_owned());
    }
    let current_entry_id = session.state().current_entry_id.clone();
    session.handle(
        "a",
        op(
            "a-1",
            session.sequence(),
            Op::QueueReplace {
                entries,
                current_entry_id,
                playback: None,
            },
        ),
        T0 + 1,
    );
    assert_eq!(added(&session, "n1").as_deref(), Some("User b"));
}

// ---------------------------------------------------------------------------
// Host and "Allow others to change what's playing"
// ---------------------------------------------------------------------------

fn control(out: &[Outbound]) -> SessionControl {
    out.iter()
        .find_map(|o| match &o.message {
            ServerMessage::Participants { control, .. } => control.clone(),
            _ => None,
        })
        .expect("participants update with control")
}

fn rejection_code(out: &[Outbound], client: &str) -> Option<RejectCode> {
    match only_to(out, client) {
        ServerMessage::OperationRejected { code, .. } => Some(*code),
        _ => None,
    }
}

/// a hosts (and doesn't let others change what's playing); b joins.
fn locked_with_b() -> SessionCoordinator {
    let (mut session, out) = SessionCoordinator::create(
        SESSION.to_owned(),
        SECRET_A.to_owned(),
        CreateSession {
            hello: hello("a"),
            initial_state: state(&["s1", "s2", "s3"], true, 0, T0),
            others_can_control: Some(false),
        },
        8,
        T0,
    )
    .expect("create session");
    assert_eq!(
        control(&out),
        SessionControl {
            host_client_id: "a".to_owned(),
            others_can_control: false,
        }
    );
    join(&mut session, "b");
    session
}

#[test]
fn the_creator_hosts_and_others_may_control_by_default() {
    let (_, out) = create_with(state(&["s1"], true, 0, T0));
    assert_eq!(
        control(&out),
        SessionControl {
            host_client_id: "a".to_owned(),
            others_can_control: true,
        }
    );
}

#[test]
fn when_locked_only_the_host_changes_whats_playing() {
    let mut session = locked_with_b();
    let out = session.handle("b", op("b1", 0, pause()), T0 + 10);
    assert_eq!(rejection_code(&out, "b"), Some(RejectCode::NotAllowed));
    let out = session.handle(
        "b",
        op(
            "b2",
            0,
            Op::QueueRemove {
                entry_id: "s3".to_owned(),
            },
        ),
        T0 + 10,
    );
    assert_eq!(rejection_code(&out, "b"), Some(RejectCode::NotAllowed));
    assert_eq!(session.sequence(), 0);

    let out = session.handle("a", op("a1", 0, pause()), T0 + 10);
    assert!(matches!(
        only_to(&out[..1], "a"),
        ServerMessage::OperationAck { applied: true, .. }
    ));
}

#[test]
fn when_locked_anyone_may_move_on_at_the_end_of_a_song() {
    let mut session = locked_with_b();
    // Mid-song, "next" from b is a skip: refused.
    let out = session.handle("b", op("b1", 0, advance_to("s2")), T0 + 60_000);
    assert_eq!(rejection_code(&out, "b"), Some(RejectCode::NotAllowed));
    // At the end, it's the song finishing on its own: accepted.
    let end = T0 + common::DURATION_MS - 1_000;
    let out = session.handle("b", op("b2", 0, advance_to("s2")), end);
    assert!(matches!(
        only_to(&out[..1], "b"),
        ServerMessage::OperationAck { applied: true, .. }
    ));
}

#[test]
fn only_the_host_sets_the_rule() {
    let mut session = locked_with_b();
    let out = session.handle(
        "b",
        ClientMessage::SetControl {
            others_can_control: true,
        },
        T0,
    );
    assert!(matches!(
        only_to(&out, "b"),
        ServerMessage::Error {
            code: ErrorCode::InvalidMessage,
            ..
        }
    ));
    assert!(!session.control().others_can_control);

    let out = session.handle(
        "a",
        ClientMessage::SetControl {
            others_can_control: true,
        },
        T0,
    );
    assert!(control(&out).others_can_control);
    // Saying it again changes nothing and sends nothing.
    assert!(
        session
            .handle(
                "a",
                ClientMessage::SetControl {
                    others_can_control: true
                },
                T0
            )
            .is_empty()
    );
    let out = session.handle("b", op("b1", 0, pause()), T0 + 10);
    assert!(matches!(
        only_to(&out[..1], "b"),
        ServerMessage::OperationAck { applied: true, .. }
    ));
}

#[test]
fn when_the_host_leaves_the_longest_present_hosts_and_the_session_opens() {
    let mut session = locked_with_b();
    join(&mut session, "c");
    let out = session.handle("a", ClientMessage::Leave, T0);
    assert_eq!(
        control(&out),
        SessionControl {
            host_client_id: "b".to_owned(),
            others_can_control: true,
        }
    );

    // Same when the host's reconnect grace period runs out.
    let mut session = locked_with_b();
    let out = session.remove("a", T0);
    assert_eq!(control(&out).host_client_id, "b");
}

#[test]
fn repeat_is_session_state_and_restarting_at_the_end_is_allowed_when_locked() {
    let mut session = locked_with_b();
    let out = session.handle(
        "a",
        op(
            "a1",
            0,
            Op::PlaybackSetRepeat {
                mode: RepeatMode::One,
            },
        ),
        T0,
    );
    assert!(matches!(
        only_to(&out[..1], "a"),
        ServerMessage::OperationAck { applied: true, .. }
    ));
    assert_eq!(session.state().repeat, RepeatMode::One);
    // The same again changes nothing.
    let out = session.handle(
        "a",
        op(
            "a2",
            1,
            Op::PlaybackSetRepeat {
                mode: RepeatMode::One,
            },
        ),
        T0,
    );
    assert!(matches!(
        only_to(&out, "a"),
        ServerMessage::OperationAck { applied: false, .. }
    ));

    let restart = || {
        op(
            "b1",
            1,
            Op::PlaybackSeek {
                entry_id: "s1".to_owned(),
                position_ms: 0,
            },
        )
    };
    // Mid-song, jumping to the start is an ordinary seek: refused.
    let out = session.handle("b", restart(), T0 + 60_000);
    assert_eq!(rejection_code(&out, "b"), Some(RejectCode::NotAllowed));
    // At the end, it's the repeated song starting over: accepted.
    let out = session.handle("b", restart(), T0 + common::DURATION_MS - 500);
    assert!(matches!(
        only_to(&out[..1], "b"),
        ServerMessage::OperationAck { applied: true, .. }
    ));
    // Changing repeat is the host's call too.
    let out = session.handle(
        "b",
        op(
            "b2",
            2,
            Op::PlaybackSetRepeat {
                mode: RepeatMode::Off,
            },
        ),
        T0,
    );
    assert_eq!(rejection_code(&out, "b"), Some(RejectCode::NotAllowed));
}

// ---------------------------------------------------------------------------
// Songs listeners found (feature `foundTracks`)
// ---------------------------------------------------------------------------

/// The first message to `client` (create and join also send everyone the
/// participant list).
fn to_client<'a>(out: &'a [Outbound], client: &str) -> &'a ServerMessage {
    &out.iter()
        .find(|o| o.to == Recipient::Client(client.to_owned()))
        .unwrap_or_else(|| panic!("nothing to {client}: {out:?}"))
        .message
}

fn with_found_feature(client: &str) -> attune_protocol::ClientHello {
    let mut hello = hello(client);
    hello.features = vec![attune_protocol::FEATURE_FOUND_TRACKS.to_owned()];
    hello
}

/// "a" (who understands found tracks) created it; "b" understands it too,
/// "old" is an older client that doesn't.
fn found_session() -> SessionCoordinator {
    let (mut session, out) = SessionCoordinator::create(
        SESSION.to_owned(),
        SECRET_A.to_owned(),
        CreateSession {
            hello: with_found_feature("a"),
            initial_state: state(&["s1", "s2", "s3"], true, 0, 0),
            others_can_control: None,
        },
        8,
        T0,
    )
    .expect("create session");
    match to_client(&out, "a") {
        ServerMessage::Created { features, .. } => assert_eq!(features, &["foundTracks"]),
        other => panic!("unexpected {other:?}"),
    }
    let mut request = join_request("b", None);
    request.hello = with_found_feature("b");
    session.join(request, secret("b"), T0).expect("join b");
    session
        .join(join_request("old", None), secret("old"), T0)
        .expect("join old");
    session
}

fn found(entry: &str, provider: &str, id: &str, isrc: Option<&str>) -> attune_protocol::FoundTrack {
    attune_protocol::FoundTrack {
        entry_id: entry.to_owned(),
        provider: provider.to_owned(),
        provider_track_id: id.to_owned(),
        isrc: isrc.map(str::to_owned),
    }
}

#[test]
fn found_tracks_go_only_to_clients_that_understand_them() {
    let mut session = found_session();
    let sequence = session.sequence();
    let out = session.handle(
        "a",
        ClientMessage::ReportFound {
            tracks: vec![found(
                "s1",
                "Spotify",
                "spotify:track:1",
                Some("USQX91300108"),
            )],
        },
        T0,
    );
    // To "b" only: not back to "a", never to the older client.
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0].to, Recipient::Client("b".to_owned()));
    match &out[0].message {
        ServerMessage::FoundTracks { tracks } => {
            assert_eq!(
                tracks,
                &[found(
                    "s1",
                    "Spotify",
                    "spotify:track:1",
                    Some("USQX91300108")
                )]
            );
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(session.sequence(), sequence, "not a session change");
}

#[test]
fn the_first_id_found_for_a_service_is_kept() {
    let mut session = found_session();
    session.handle(
        "a",
        ClientMessage::ReportFound {
            tracks: vec![found("s2", "Tidal", "111", None)],
        },
        T0,
    );
    let out = session.handle(
        "b",
        ClientMessage::ReportFound {
            tracks: vec![
                found("s2", "Tidal", "222", None),      // a second opinion: ignored
                found("ghost", "Tidal", "333", None),   // not in the queue
                found("s3", "AppleMusic", "444", None), // new
            ],
        },
        T0,
    );
    let ServerMessage::FoundTracks { tracks } = to_client(&out, "a") else {
        panic!("unexpected {out:?}");
    };
    assert_eq!(tracks, &[found("s3", "AppleMusic", "444", None)]);
}

#[test]
fn a_joining_client_gets_everything_found_so_far() {
    let mut session = found_session();
    session.handle(
        "a",
        ClientMessage::ReportFound {
            tracks: vec![
                found("s1", "Spotify", "spotify:track:1", None),
                found("s2", "Tidal", "7", None),
            ],
        },
        T0,
    );
    let mut request = join_request("c", None);
    request.hello = with_found_feature("c");
    let out = session.join(request, secret("c"), T0).expect("join c");
    // With the snapshot, so loading it can use them.
    match to_client(&out, "c") {
        ServerMessage::Joined { found: tracks, .. } => assert_eq!(
            tracks,
            &[
                found("s1", "Spotify", "spotify:track:1", None),
                found("s2", "Tidal", "7", None)
            ]
        ),
        other => panic!("unexpected {other:?}"),
    }
    // An older client joining gets none of it.
    let out = session
        .join(join_request("old2", None), secret("old2"), T0)
        .expect("join old2");
    match to_client(&out, "old2") {
        ServerMessage::Joined {
            features, found, ..
        } => {
            assert!(features.is_empty());
            assert!(found.is_empty());
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn found_tracks_leave_with_their_entries() {
    let mut session = found_session();
    session.handle(
        "a",
        ClientMessage::ReportFound {
            tracks: vec![found("s2", "Tidal", "7", None)],
        },
        T0,
    );
    let out = session.handle(
        "a",
        op(
            "remove",
            session.sequence(),
            Op::QueueRemove {
                entry_id: "s2".to_owned(),
            },
        ),
        T0,
    );
    assert!(!out.is_empty());
    let mut request = join_request("c", None);
    request.hello = with_found_feature("c");
    let out = session.join(request, secret("c"), T0).expect("join c");
    match to_client(&out, "c") {
        ServerMessage::Joined { found, .. } => assert!(found.is_empty(), "{found:?}"),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn invalid_found_tracks_are_refused() {
    let mut session = found_session();
    for bad in [
        found("s1", "Spotify", "has space", None),
        found("s1", "", "x", None),
        found("s1", "Spotify", &"x".repeat(300), None),
    ] {
        let out = session.handle("a", ClientMessage::ReportFound { tracks: vec![bad] }, T0);
        assert!(
            matches!(
                to_client(&out, "a"),
                ServerMessage::Error {
                    code: ErrorCode::InvalidMessage,
                    ..
                }
            ),
            "{out:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Removing someone
// ---------------------------------------------------------------------------

fn remove(client: &str) -> ClientMessage {
    ClientMessage::Remove {
        client_id: client.to_owned(),
    }
}

fn join_understanding_removal(client: &str) -> attune_protocol::JoinSession {
    let mut request = join_request(client, None);
    request.hello.features = vec![attune_protocol::FEATURE_REMOVAL.to_owned()];
    request
}

#[test]
fn someone_the_host_removes_is_told_and_cant_come_back() {
    let mut session = locked_with_b();
    session
        .join(join_understanding_removal("c"), secret("c"), T0)
        .expect("join c");

    let out = session.handle("a", remove("c"), T0);
    assert_eq!(to_client(&out, "c"), &ServerMessage::Removed);
    assert!(!session.is_member("c"));
    assert!(session.is_member("b"));

    // Not by code, and not with the old seat's secret.
    let error = session
        .join(join_understanding_removal("c"), secret("c"), T0)
        .expect_err("blocked");
    assert_eq!(error.code, ErrorCode::Removed);
    let mut rejoin = join_understanding_removal("c");
    rejoin.rejoin_secret = Some(secret("c"));
    let error = session.join(rejoin, secret("c"), T0).expect_err("blocked");
    assert_eq!(error.code, ErrorCode::Removed);

    // Nor once someone else hosts. Others still can.
    session.handle("a", ClientMessage::Leave, T0);
    assert!(
        session
            .join(join_understanding_removal("c"), secret("c"), T0)
            .is_err()
    );
    join(&mut session, "d");
}

#[test]
fn an_older_client_is_removed_in_words_it_knows() {
    let mut session = locked_with_b();
    let out = session.handle("a", remove("b"), T0);
    assert_eq!(to_client(&out, "b"), &ServerMessage::Left);
    let error = session
        .join(join_request("b", None), secret("b"), T0)
        .expect_err("blocked");
    assert_eq!(error.code, ErrorCode::InvalidCredentials);
}

#[test]
fn only_the_host_removes_and_only_others() {
    let mut session = locked_with_b();
    join(&mut session, "c");
    for (from, target) in [("b", "c"), ("b", "a"), ("a", "a")] {
        let out = session.handle(from, remove(target), T0);
        assert!(matches!(
            only_to(&out, from),
            ServerMessage::Error {
                code: ErrorCode::InvalidMessage,
                ..
            }
        ));
        assert!(session.is_member(target));
    }
    // Someone who isn't there (any more) is no error, and isn't blocked.
    assert!(session.handle("a", remove("d"), T0).is_empty());
    join(&mut session, "d");
}
