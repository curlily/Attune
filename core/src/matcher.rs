//! Matching Attune track descriptors against Apple Music catalog results
//! returned by Cider's search proxy.
//!
//! The rules follow Attune's shared song matcher (`adapters/matcher.js`):
//! versions such as live or remix recordings never match the original, and
//! candidates are scored on title, artists and duration.

use std::collections::BTreeSet;

use attune_protocol::TrackDescriptor;

const MAX_LENGTH_DIFFERENCE_MS: u64 = 4_000;
const ACCEPT_SCORE: f64 = 60.0;
const CONFIDENT_SCORE: f64 = 85.0;

fn is_version_word(word: &str) -> bool {
    matches!(
        word,
        "remix"
            | "mix"
            | "live"
            | "acoustic"
            | "instrumental"
            | "karaoke"
            | "cover"
            | "sped"
            | "slowed"
            | "reverb"
            | "nightcore"
            | "8d"
            | "demo"
            | "piano"
            | "orchestral"
            | "rework"
            | "vip"
            | "bootleg"
            | "mashup"
            | "tribute"
            | "originally"
            | "extended"
            | "remake"
            | "rerecorded"
            | "unplugged"
            | "session"
            | "sessions"
            | "edit"
            | "version"
            | "stripped"
            | "cappella"
            | "acapella"
            | "dub"
            | "flip"
    )
}

fn normalize_words(value: &str) -> Vec<String> {
    let mut text = String::new();
    for ch in value.chars() {
        if ch == '&' {
            text.push_str(" and ");
        } else if ch == '\'' || ch == '\u{2019}' || ch == '\u{2018}' || ch == '`' {
            // apostrophes join words
        } else if ch.is_alphanumeric() {
            text.extend(ch.to_lowercase());
        } else {
            text.push(' ');
        }
    }
    text.split_whitespace().map(str::to_owned).collect()
}

fn is_neutral(words: &[String]) -> bool {
    let joined = words.join(" ");
    if joined.is_empty() {
        return true;
    }
    let parts: Vec<&str> = joined.split(' ').collect();
    if parts.len() == 1 && (parts[0].len() == 4 && parts[0].chars().all(|c| c.is_ascii_digit())) {
        return true;
    }
    matches!(
        joined.as_str(),
        "radio edit"
            | "single version"
            | "single edit"
            | "album version"
            | "original mix"
            | "original version"
            | "mono"
            | "stereo"
            | "explicit"
            | "clean"
            | "deluxe"
            | "deluxe edition"
            | "bonus track"
    ) || joined.starts_with("remaster")
        || joined.ends_with(" remastered")
        || joined.contains(" remaster ")
        || joined.contains(" remastered")
}

fn is_part(words: &[String]) -> bool {
    let Some(first) = words.first().map(String::as_str) else {
        return false;
    };
    matches!(
        first,
        "part" | "pt" | "vol" | "volume" | "chapter" | "no" | "number"
    ) && words.len() <= 3
        && words[1..]
            .iter()
            .all(|word| word.chars().all(|c| c.is_ascii_digit()) || is_roman(word))
}

fn is_roman(word: &str) -> bool {
    matches!(word, "i" | "ii" | "iii" | "iv" | "v" | "vi")
}

fn part_number(word: &str) -> Option<&'static str> {
    match word {
        "i" => Some("1"),
        "ii" => Some("2"),
        "iii" => Some("3"),
        "iv" => Some("4"),
        "v" => Some("5"),
        "vi" => Some("6"),
        _ => None,
    }
}

fn title_words(words: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(words.len());
    for (index, word) in words.iter().enumerate() {
        let previous = if index > 0 {
            words[index - 1].as_str()
        } else {
            ""
        };
        if matches!(
            previous,
            "part" | "volume" | "chapter" | "number" | "vol" | "pt" | "no"
        ) {
            if let Some(number) = part_number(word) {
                out.push(number.to_owned());
                continue;
            }
        }
        match word.as_str() {
            "pt" => out.push("part".to_owned()),
            "vol" => out.push("volume".to_owned()),
            "no" => out.push("number".to_owned()),
            other => out.push(other.to_owned()),
        }
    }
    out
}

#[derive(Debug, Default)]
struct ParsedTitle {
    name: Vec<String>,
    versions: BTreeSet<String>,
    subtitles: Vec<Vec<String>>,
}

fn classify_group(group: &str, parsed: &mut ParsedTitle) {
    let words = normalize_words(group);
    if words.is_empty() {
        return;
    }
    let joined = words.join(" ");
    if joined.starts_with("feat ")
        || joined.starts_with("ft ")
        || joined.starts_with("featuring ")
        || joined.starts_with("with ")
    {
        return;
    }
    let video_tags = [
        "official video",
        "official music video",
        "music video",
        "video clip",
        "lyric video",
        "lyrics",
        "visualizer",
        "visualiser",
        "audio",
        "video",
        "mv",
        "hd",
        "4k",
        "official",
        "official audio",
        "hd version",
        "4k version",
    ];
    if video_tags.contains(&joined.as_str()) {
        return;
    }
    if is_neutral(&words) {
        return;
    }
    if is_part(&words) {
        parsed.name.extend(title_words(&words));
        return;
    }
    if words.iter().any(|word| is_version_word(word)) {
        for word in words {
            if is_version_word(&word) {
                parsed.versions.insert(word);
            }
        }
        return;
    }
    parsed.subtitles.push(words);
}

fn parse_title(title: &str, artists: &[String]) -> ParsedTitle {
    let mut parsed = ParsedTitle::default();
    let mut text = title.to_owned();
    let mut groups = Vec::new();
    // Bracketed parts, innermost first.
    loop {
        let mut next = String::new();
        let mut depth = 0usize;
        let mut inner = String::new();
        let mut changed = false;
        for ch in text.chars() {
            if matches!(ch, '(' | '[' | '{') {
                depth += 1;
                if depth == 1 {
                    inner.clear();
                    changed = true;
                    continue;
                }
            } else if matches!(ch, ')' | ']' | '}') && depth > 0 {
                depth -= 1;
                if depth == 0 {
                    groups.push(std::mem::take(&mut inner));
                    next.push(' ');
                    continue;
                }
            }
            if depth > 0 {
                inner.push(ch);
            } else {
                next.push(ch);
            }
        }
        if !changed {
            break;
        }
        text = next;
    }

    // "Song - 2013 Remaster", "Artist - Song".
    let dashed: Vec<String> = text
        .split(" - ")
        .flat_map(|part| part.split(" \u{2013} ").flat_map(|p| p.split(" \u{2014} ")))
        .map(|part| part.trim().to_owned())
        .filter(|part| !part.is_empty())
        .collect();
    let mut base = dashed.first().cloned().unwrap_or_default();
    let mut rest = dashed.iter().skip(1).cloned().collect::<Vec<_>>();
    if !rest.is_empty() {
        let first_words = normalize_words(&base);
        let first_joined = first_words.join(" ");
        let artist_match = artists
            .iter()
            .map(|artist| normalize_words(artist).join(" "))
            .any(|artist| artist == first_joined && !artist.is_empty());
        if artist_match {
            base = rest.remove(0);
        }
    }
    groups.extend(rest);

    // "Starboy ft. Daft Punk" outside brackets.
    let ft_lower = base.to_lowercase();
    if let Some(at) = [" feat. ", " feat ", " ft. ", " ft ", " featuring "]
        .iter()
        .filter_map(|marker| ft_lower.find(marker))
        .min()
    {
        base = base[..at].to_owned();
    }
    // "| Official Video".
    if let Some(at) = base.find("|") {
        base = base[..at].to_owned();
    }

    for group in groups {
        classify_group(&group, &mut parsed);
    }
    let mut name = normalize_words(&base);
    name.extend(std::mem::take(&mut parsed.name));
    parsed.name = title_words(&name);
    parsed
}

fn similarity(a: &[String], b: &[String]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let mut rest: Vec<&String> = b.iter().collect();
    let mut common = 0usize;
    for word in a {
        if let Some(at) = rest.iter().position(|candidate| *candidate == word) {
            common += 1;
            rest.remove(at);
        }
    }
    (2.0 * common as f64) / (a.len() + b.len()) as f64
}

fn artist_words(artists: &[String]) -> Vec<String> {
    artists
        .iter()
        .flat_map(|artist| normalize_words(artist))
        .collect()
}

/// Score a candidate for a wanted song, or `None` when it is plainly a
/// different song or recording.
pub fn score(wanted: &TrackDescriptor, candidate: &TrackDescriptor) -> Option<f64> {
    if let (Some(isrc), Some(candidate_isrc)) = (&wanted.isrc, &candidate.isrc) {
        if isrc.eq_ignore_ascii_case(candidate_isrc) {
            return Some(1000.0);
        }
    }
    let wanted_title = parse_title(&wanted.title, &wanted.artists);
    let candidate_title = parse_title(&candidate.title, &candidate.artists);

    if (!wanted_title.versions.is_empty() || !candidate_title.versions.is_empty())
        && wanted_title.versions != candidate_title.versions
    {
        return None;
    }

    let title_similarity = if wanted_title.name.is_empty() || candidate_title.name.is_empty() {
        let left = normalize_words(&wanted.title).join(" ");
        let right = normalize_words(&candidate.title).join(" ");
        if !left.is_empty() && left == right {
            1.0
        } else {
            0.0
        }
    } else {
        similarity(&wanted_title.name, &candidate_title.name)
    };
    if title_similarity < 0.65 {
        return None;
    }

    let wanted_artists = artist_words(&wanted.artists);
    let candidate_artists = artist_words(&candidate.artists);
    let artist_similarity = if wanted_artists.is_empty() || candidate_artists.is_empty() {
        0.75
    } else {
        let similarity = similarity(&wanted_artists, &candidate_artists);
        if similarity < 0.35 {
            return None;
        }
        similarity
    };

    let duration_bonus = match (wanted.duration_ms, candidate.duration_ms) {
        (Some(wanted_ms), Some(candidate_ms)) if wanted_ms > 0 && candidate_ms > 0 => {
            let difference = wanted_ms.abs_diff(candidate_ms);
            if difference > MAX_LENGTH_DIFFERENCE_MS {
                return None;
            }
            10.0 * (1.0 - difference as f64 / MAX_LENGTH_DIFFERENCE_MS as f64)
        }
        _ => 5.0,
    };

    Some(title_similarity * 65.0 + artist_similarity * 25.0 + duration_bonus)
}

/// Pick the best candidate; returns the candidate and its score.
pub fn pick_best<'a>(
    wanted: &TrackDescriptor,
    candidates: &'a [TrackDescriptor],
) -> Option<(&'a TrackDescriptor, f64)> {
    let mut best: Option<(&TrackDescriptor, f64)> = None;
    for candidate in candidates {
        let Some(value) = score(wanted, candidate) else {
            continue;
        };
        if best.is_none_or(|(_, best_score)| value > best_score) {
            best = Some((candidate, value));
        }
    }
    best
}

/// Search terms to try, best first. A confident result on the first query
/// stops the search.
pub fn search_terms(wanted: &TrackDescriptor) -> Vec<String> {
    let artist = wanted
        .artists
        .first()
        .map(String::as_str)
        .unwrap_or_default()
        .trim();
    let title = wanted.title.trim();
    let mut terms = Vec::new();
    if !artist.is_empty() {
        terms.push(format!("{title} {artist}"));
    }
    let title_only = title.to_owned();
    if !title_only.is_empty() && terms.first().map(String::as_str) != Some(title_only.as_str()) {
        terms.push(title_only);
    }
    terms
}

pub fn is_confident(score: f64) -> bool {
    score >= CONFIDENT_SCORE
}

pub fn acceptable(score: f64) -> bool {
    score >= ACCEPT_SCORE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted(title: &str, artists: &[&str]) -> TrackDescriptor {
        TrackDescriptor {
            title: title.to_owned(),
            artists: artists.iter().map(|artist| (*artist).to_owned()).collect(),
            isrc: None,
            album: None,
            duration_ms: Some(200_000),
            cover_url: None,
            provider: None,
            provider_track_id: None,
        }
    }

    fn candidate(title: &str, artist: &str, duration_ms: u64) -> TrackDescriptor {
        TrackDescriptor {
            title: title.to_owned(),
            artists: vec![artist.to_owned()],
            isrc: None,
            album: None,
            duration_ms: Some(duration_ms),
            cover_url: None,
            provider: Some("YoutubeMusic".to_owned()),
            provider_track_id: Some("1".to_owned()),
        }
    }

    #[test]
    fn remaster_matches_original() {
        let score = score(
            &wanted("Hotel California", &["Eagles"]),
            &candidate("Hotel California (2013 Remaster)", "Eagles", 200_000),
        );
        assert!(score.is_some_and(|value| value > 90.0));
    }

    #[test]
    fn live_version_does_not_match_original() {
        assert!(
            score(
                &wanted("Hotel California", &["Eagles"]),
                &candidate("Hotel California - Live", "Eagles", 200_000),
            )
            .is_none()
        );
    }

    #[test]
    fn video_tag_is_ignored() {
        assert!(
            score(
                &wanted("Starboy", &["The Weeknd"]),
                &candidate(
                    "Starboy (Official Video) ft. Daft Punk",
                    "The Weeknd",
                    200_000
                ),
            )
            .is_some()
        );
    }

    #[test]
    fn different_song_is_rejected() {
        assert!(
            score(
                &wanted("Starboy", &["The Weeknd"]),
                &candidate("Blinding Lights", "The Weeknd", 200_000),
            )
            .is_none()
        );
    }

    #[test]
    fn different_artist_is_rejected() {
        assert!(
            score(
                &wanted("Hello", &["Adele"]),
                &candidate("Hello", "Lionel Richie", 200_000),
            )
            .is_none()
        );
    }

    #[test]
    fn part_two_is_not_part_one() {
        assert!(
            score(
                &wanted("Song", &["Artist"]),
                &candidate("Song, Pt. II", "Artist", 200_000),
            )
            .is_none()
        );
    }

    #[test]
    fn isrc_match_wins() {
        let mut wanted = wanted("Whatever", &["Someone"]);
        wanted.isrc = Some("USABC1234567".to_owned());
        let mut found = candidate("Another title", "Someone", 200_000);
        found.isrc = Some("usabc1234567".to_owned());
        assert_eq!(score(&wanted, &found), Some(1000.0));
    }

    #[test]
    fn duration_mismatch_is_rejected() {
        assert!(
            score(
                &wanted("Hello", &["Adele"]),
                &candidate("Hello", "Adele", 230_000),
            )
            .is_none()
        );
    }
}
