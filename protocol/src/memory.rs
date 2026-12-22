//! Roughly how much memory session data takes. The relay keeps every session
//! in memory, so this is what its limit counts.

use std::mem::size_of;

use crate::model::QueueEntry;

pub(crate) fn text(value: &Option<String>) -> usize {
    value.as_ref().map_or(0, String::capacity)
}

pub(crate) fn texts(values: &Vec<String>) -> usize {
    values.capacity() * size_of::<String>() + values.iter().map(String::capacity).sum::<usize>()
}

pub(crate) fn queue(entries: &Vec<QueueEntry>) -> usize {
    entries.capacity() * size_of::<QueueEntry>() + entries.iter().map(entry).sum::<usize>()
}

/// What `entry` points to, without the entry itself.
pub(crate) fn entry(entry: &QueueEntry) -> usize {
    let track = &entry.track;
    entry.entry_id.capacity()
        + text(&entry.added_by)
        + track.title.capacity()
        + texts(&track.artists)
        + [
            &track.isrc,
            &track.album,
            &track.cover_url,
            &track.provider,
            &track.provider_track_id,
        ]
        .into_iter()
        .map(text)
        .sum::<usize>()
}
