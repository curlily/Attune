//! Live check of the Limusic provider against a local sync server and a mock
//! Limusic desktop (see the Node script used while developing).
//!
//! Usage: cargo run -p attune-core --example limusic_live -- <ws url> <pair code file>

use std::time::Duration;

use attune_core::{
    limusic::{self, LimusicBridge},
    protocol::{QueueEntry, SessionOperation, TrackDescriptor},
};

fn direct_track(id: &str, title: &str) -> TrackDescriptor {
    TrackDescriptor {
        title: title.to_owned(),
        artists: vec!["Some Artist".to_owned()],
        isrc: None,
        album: None,
        duration_ms: Some(180_000),
        cover_url: None,
        provider: Some("YoutubeMusic".to_owned()),
        provider_track_id: Some(id.to_owned()),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let server = args
        .next()
        .unwrap_or_else(|| "ws://127.0.0.1:18080/ws".to_owned());
    let code_path = args.next().ok_or("pass the pair code file path")?;
    let code = loop {
        if let Ok(text) = std::fs::read_to_string(&code_path) {
            let code = text.trim().to_owned();
            if !code.is_empty() {
                break code;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let secret = limusic::pair_device(&server, &code).await?;
    println!("paired: secret length {}", secret.len());
    let bridge = LimusicBridge::initialise(server, secret, "attune-test-device").await?;
    let state = bridge.get_session_state().await?;
    println!(
        "initial: {} entries, titles {:?}, playing {}, pos {}ms",
        state.queue.len(),
        state
            .queue
            .iter()
            .map(|e| e.track.title.clone())
            .collect::<Vec<_>>(),
        state.playback.is_playing,
        state.playback.position_ms
    );
    assert_eq!(state.queue.len(), 2);
    assert_eq!(state.queue[0].track.title, "Song Two");
    assert_eq!(state.queue[1].track.title, "Song Three");

    // Direct YouTube IDs resolve without a search; a real catalog lookup works too.
    let entries = vec![
        QueueEntry {
            entry_id: "direct".to_owned(),
            track: direct_track("dQw4w9WgXcQ", "Never Gonna Give You Up"),
            added_by: None,
        },
        QueueEntry {
            entry_id: "search".to_owned(),
            track: TrackDescriptor {
                title: "Never Gonna Give You Up".to_owned(),
                artists: vec!["Rick Astley".to_owned()],
                isrc: None,
                album: None,
                duration_ms: None,
                cover_url: None,
                provider: None,
                provider_track_id: None,
            },
            added_by: None,
        },
        QueueEntry {
            entry_id: "bogus".to_owned(),
            track: TrackDescriptor {
                title: "zzzz qqqq not a real song xyzzy".to_owned(),
                artists: vec!["Nobody At All".to_owned()],
                isrc: None,
                album: None,
                duration_ms: None,
                cover_url: None,
                provider: None,
                provider_track_id: None,
            },
            added_by: None,
        },
    ];
    let prefetch = bridge.prefetch(&entries).await?;
    println!("prefetch unavailable: {:?}", prefetch.unavailable_entry_ids);
    assert_eq!(prefetch.unavailable_entry_ids, vec!["bogus".to_owned()]);

    // Insert a song at the end, then remove it.
    let inserted = bridge
        .apply_operation(&SessionOperation::QueueInsert {
            entry: QueueEntry {
                entry_id: "test-insert".to_owned(),
                track: direct_track("dQw4w9WgXcQ", "Never Gonna Give You Up"),
                added_by: None,
            },
            index: 2,
        })
        .await?;
    println!("insert: {:?}", inserted);
    let with_extra = bridge.get_session_state().await?;
    println!(
        "after insert: {} entries, titles {:?}",
        with_extra.queue.len(),
        with_extra
            .queue
            .iter()
            .map(|e| e.track.title.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(with_extra.queue.len(), 3);
    let removed = bridge
        .apply_operation(&SessionOperation::QueueRemove {
            entry_id: "test-insert".to_owned(),
        })
        .await?;
    println!("remove: {:?}", removed);
    let after_remove = bridge.get_session_state().await?;
    assert_eq!(after_remove.queue.len(), 2);

    // Seek, pause, resume.
    let current = after_remove.current_entry_id.clone().unwrap();
    bridge
        .apply_operation(&SessionOperation::PlaybackSeek {
            entry_id: current.clone(),
            position_ms: 30_000,
        })
        .await?;
    let at_30 = bridge.get_session_state().await?;
    println!(
        "seek 30s: pos {}ms, playing {}",
        at_30.playback.position_ms, at_30.playback.is_playing
    );
    assert!(at_30.playback.position_ms >= 30_000 && at_30.playback.position_ms < 33_500);
    bridge
        .apply_operation(&SessionOperation::PlaybackSetPlaying { is_playing: false })
        .await?;
    let paused = bridge.get_session_state().await?;
    println!(
        "pause: playing {}, pos {}ms",
        paused.playback.is_playing, paused.playback.position_ms
    );
    assert!(!paused.playback.is_playing);
    bridge
        .apply_operation(&SessionOperation::PlaybackSetPlaying { is_playing: true })
        .await?;
    let resumed = bridge.get_session_state().await?;
    assert!(resumed.playback.is_playing);

    // Advance to the next song.
    let next_id = resumed.queue[1].entry_id.clone();
    bridge
        .apply_operation(&SessionOperation::PlaybackAdvance {
            target_entry_id: next_id.clone(),
            position_ms: 0,
            is_playing: true,
        })
        .await?;
    let advanced = bridge.get_session_state().await?;
    println!(
        "advance: {} entries, first title {:?}, playing {}",
        advanced.queue.len(),
        advanced.queue.first().map(|e| e.track.title.clone()),
        advanced.playback.is_playing
    );
    assert_eq!(advanced.queue.len(), 1);
    assert_eq!(advanced.queue[0].track.title, "Song Three");
    assert_eq!(advanced.queue[0].entry_id, next_id);

    // Session settings switch off and restore repeat.
    let previous = bridge.prepare_for_session().await?;
    println!("prepared: {:?}", previous);
    bridge.restore_after_session(&previous).await?;
    println!("limusic live check passed");
    Ok(())
}
