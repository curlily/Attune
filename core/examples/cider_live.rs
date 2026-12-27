//! Live check of the Cider bridge against a running Cider.
//!
//! Usage: cargo run -p attune-core --example cider_live -- <path to saved
//! /api/v2/auth/request response JSON>
//!
//! Only changes the queue by appending one song and removing it again;
//! everything else is read-only.

use std::time::Duration;

use attune_core::{
    cider::CiderBridge,
    protocol::{PROTOCOL_VERSION, QueueEntry, SessionOperation, SessionSnapshot, TrackDescriptor},
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("pass the saved auth response JSON path")?;
    let outer: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let inner: serde_json::Value =
        serde_json::from_str(outer["body"].as_str().ok_or("missing body string")?)?;
    let token = inner["data"]["token"]
        .as_str()
        .ok_or("missing token")?
        .to_owned();

    let bridge = CiderBridge::initialise("http://127.0.0.1:10767", token).await?;
    let state = bridge.get_session_state().await?;
    println!(
        "initial: {} entries, current {:?}, playing {}, pos {}ms",
        state.queue.len(),
        state.current_entry_id,
        state.playback.is_playing,
        state.playback.position_ms
    );

    // A snapshot that matches what Cider plays must not touch it.
    let snapshot = SessionSnapshot {
        protocol_version: PROTOCOL_VERSION,
        session_id: "live-check".to_owned(),
        revision: 1,
        updated_at_ms: 0,
        state: state.clone(),
    };
    let outcome = bridge.apply_snapshot(&snapshot).await?;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let after = bridge.get_session_state().await?;
    println!(
        "matching snapshot: {:?}, same ids={}, pos {}ms, playing {}",
        outcome,
        state
            .queue
            .iter()
            .map(|entry| &entry.entry_id)
            .eq(after.queue.iter().map(|entry| &entry.entry_id)),
        after.playback.position_ms,
        after.playback.is_playing
    );

    // Look up a song on the catalog; an unknown one is reported unavailable.
    let rick = TrackDescriptor {
        title: "Never Gonna Give You Up".to_owned(),
        artists: vec!["Rick Astley".to_owned()],
        isrc: None,
        album: None,
        duration_ms: None,
        cover_url: None,
        provider: None,
        provider_track_id: None,
    };
    let bogus = TrackDescriptor {
        title: "zzzz qqqq not a real song xyzzy".to_owned(),
        artists: vec!["Nobody At All".to_owned()],
        ..rick.clone()
    };
    let entries = vec![
        QueueEntry {
            entry_id: "found".to_owned(),
            track: rick.clone(),
            added_by: None,
        },
        QueueEntry {
            entry_id: "missing".to_owned(),
            track: bogus,
            added_by: None,
        },
    ];
    let prefetch = bridge.prefetch(&entries).await?;
    println!("prefetch unavailable: {:?}", prefetch.unavailable_entry_ids);

    // Append the found song and remove it again.
    let inserted = bridge
        .apply_operation(&SessionOperation::QueueInsert {
            entry: QueueEntry {
                entry_id: "live-test-entry".to_owned(),
                track: rick,
                added_by: None,
            },
            index: state.queue.len(),
        })
        .await?;
    println!("insert: outcome {:?}", inserted);
    let with_extra = bridge.get_session_state().await?;
    println!(
        "after insert: {} entries (was {}), current unchanged={}",
        with_extra.queue.len(),
        state.queue.len(),
        with_extra.current_entry_id == state.current_entry_id
    );
    let removed = bridge
        .apply_operation(&SessionOperation::QueueRemove {
            entry_id: "live-test-entry".to_owned(),
        })
        .await?;
    println!("remove: outcome {:?}", removed);
    let restored = bridge.get_session_state().await?;
    println!("after remove: {} entries", restored.queue.len());

    // Seek while paused and come back.
    let current = restored.current_entry_id.clone().unwrap_or_default();
    bridge
        .apply_operation(&SessionOperation::PlaybackSeek {
            entry_id: current.clone(),
            position_ms: 65_000,
        })
        .await?;
    let at_65 = bridge.get_session_state().await?;
    println!(
        "seek 65s: pos {}ms, playing {}",
        at_65.playback.position_ms, at_65.playback.is_playing
    );
    bridge
        .apply_operation(&SessionOperation::PlaybackSeek {
            entry_id: current,
            position_ms: state.playback.position_ms,
        })
        .await?;
    let back = bridge.get_session_state().await?;
    println!(
        "seek back: pos {}ms (wanted {}), playing {}",
        back.playback.position_ms, state.playback.position_ms, back.playback.is_playing
    );
    Ok(())
}
