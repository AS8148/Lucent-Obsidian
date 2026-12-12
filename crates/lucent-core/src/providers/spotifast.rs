//! Spotifast (`crmne/spotifast`) local lyrics cache reader and query normalization.
//!
//! Spotifast caches synced lyrics in `%LOCALAPPDATA%\paolino\spotifast\cache\lyrics\` under both
//! SHA-1 query keys (`{artist}|{title}|{album}|{duration_ms}`) and Spotify track IDs
//! (`spotify-v2-{id}.json` / `spotify-{id}.json`, resolved here via `data\history.json`).

use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::lyrics::Line;

#[derive(Deserialize)]
struct CacheEntry {
    found: Option<CachedLyrics>,
}

#[derive(Deserialize)]
struct CachedLyrics {
    #[serde(default)]
    lines: Vec<CachedLine>,
    #[serde(default)]
    synced: bool,
    #[serde(default)]
    instrumental: bool,
}

#[derive(Deserialize)]
struct CachedLine {
    at_ms: Option<u32>,
    text: String,
}

#[derive(Deserialize)]
struct HistoryEntry {
    track: HistoryTrack,
}

#[derive(Deserialize)]
struct HistoryTrack {
    id: Option<String>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    duration_ms: u32,
    #[serde(default)]
    artists: Vec<NamedField>,
    #[serde(default)]
    album: Option<NamedField>,
}

#[derive(Deserialize)]
struct NamedField {
    #[serde(default)]
    name: String,
}

/// Returns `true` when the SMTC `sourceApp` AUMID identifies Spotifast.
pub fn is_spotifast_aumid(aumid: &str) -> bool {
    aumid.to_ascii_lowercase().contains("spotifast")
}

/// Default per-user Spotifast data root on Windows (`%LOCALAPPDATA%\paolino\spotifast`).
pub fn default_root() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join("paolino").join("spotifast"))
}

/// Reads synced lyrics from Spotifast's local cache when available for the given track metadata.
pub fn cached_lyrics(
    root: Option<&Path>,
    artist: &str,
    title: &str,
    album: &str,
    duration_ms: i64,
) -> Option<Vec<Line>> {
    let owned_root;
    let root = match root {
        Some(path) => path,
        None => {
            owned_root = default_root()?;
            &owned_root
        }
    };
    let lyrics_dir = root.join("cache").join("lyrics");
    if !lyrics_dir.is_dir() {
        return None;
    }

    let dur = u32::try_from(duration_ms.max(0)).ok();
    if let Some(duration_ms) = dur {
        for cand_artist in artist_candidates(artist) {
            let key = cache_key(&cand_artist, title, album, duration_ms);
            if let Some(lines) = read_cache_file(&lyrics_dir.join(format!("{key}.json"))) {
                return Some(lines);
            }
        }
    }

    if let Some(track_id) = find_history_track_id(&root.join("data").join("history.json"), artist, title, album, dur) {
        for prefix in ["spotify-v2-", "spotify-"] {
            if let Some(lines) = read_cache_file(&lyrics_dir.join(format!("{prefix}{track_id}.json"))) {
                return Some(lines);
            }
        }
    }

    None
}

/// Primary artist cleaned of multi-artist SMTC joins (`"A, B"`), semicolons and `feat.` tags.
pub fn clean_artist(artist: &str) -> String {
    let stripped = strip_featuring(artist.trim());
    let first = stripped
        .split(';')
        .next()
        .unwrap_or_default()
        .split(", ")
        .next()
        .unwrap_or_default()
        .trim();
    if first.is_empty() {
        artist.trim().to_string()
    } else {
        first.to_string()
    }
}

/// Track title stripped of bracketed release noise (`(Remastered 2011)`, ` - Live`, `feat.`).
pub fn clean_title(title: &str) -> String {
    const BRACKET_NOISE: &[&str] = &[
        "remaster",
        "remastered",
        "remix",
        "live",
        "acoustic",
        "version",
        "edit",
        "mix",
        "mono",
        "stereo",
        "deluxe",
        "bonus",
        "expanded",
        "explicit",
        "anniversary",
        "feat",
        "featuring",
        "with",
    ];
    const SUFFIX_NOISE: &[&str] = &[
        "remaster",
        "remastered",
        "radio edit",
        "single version",
        "album version",
        "live",
        "mono",
        "stereo",
        "rerecorded",
        "re-recorded",
    ];

    let trimmed = title.trim();
    let mut cleaned = String::with_capacity(trimmed.len());
    let mut rest = trimmed;
    while let Some(open) = rest.find(['(', '[']) {
        let closer = if rest[open..].starts_with('(') { ')' } else { ']' };
        let Some(close) = rest[open..].find(closer) else {
            break;
        };
        let inner = &rest[open + 1..open + close];
        if BRACKET_NOISE.iter().any(|word| has_phrase(inner, word)) {
            cleaned.push_str(rest[..open].trim_end());
        } else {
            cleaned.push_str(&rest[..open + close + 1]);
        }
        rest = &rest[open + close + 1..];
    }
    cleaned.push_str(rest);
    let mut cleaned = cleaned.trim().to_string();

    let mut cut = None;
    for (index, _) in cleaned.match_indices(" - ") {
        let tail = &cleaned[index + 3..];
        let year_version = tail
            .split_whitespace()
            .next()
            .is_some_and(|word| word.len() == 4 && word.chars().all(|c| c.is_ascii_digit()))
            && has_phrase(tail, "version");
        if SUFFIX_NOISE.iter().any(|phrase| has_phrase(tail, phrase)) || year_version {
            cut = Some(index);
            break;
        }
    }
    if let Some(index) = cut {
        cleaned.truncate(index);
    }

    let cleaned = strip_featuring(cleaned.trim());
    if cleaned.is_empty() {
        trimmed.to_string()
    } else {
        cleaned
    }
}

fn artist_candidates(artist: &str) -> Vec<String> {
    let trimmed = artist.trim();
    let mut candidates = Vec::new();
    let mut push_unique = |s: &str| {
        let s = s.trim();
        if !s.is_empty() && !candidates.iter().any(|existing: &String| existing == s) {
            candidates.push(s.to_string());
        }
    };
    push_unique(trimmed);
    // Spotifast writes Query.artist from `artists.first()`, while SMTC joins artists with ", ".
    if let Some(first) = trimmed.split(", ").next() {
        push_unique(first);
    }
    if let Some(first) = trimmed.split(';').next() {
        push_unique(first);
    }
    push_unique(&clean_artist(trimmed));
    candidates
}

fn cache_key(artist: &str, title: &str, album: &str, duration_ms: u32) -> String {
    sha1_hex(format!("{artist}|{title}|{album}|{duration_ms}").as_bytes())
}

fn read_cache_file(path: &Path) -> Option<Vec<Line>> {
    let text = std::fs::read_to_string(path).ok()?;
    let entry: CacheEntry = serde_json::from_str(&text).ok()?;
    let found = entry.found?;
    if !found.synced || found.instrumental {
        return None;
    }
    let lines: Vec<Line> = found
        .lines
        .into_iter()
        .filter_map(|line| line.at_ms.map(|ms| (i64::from(ms), line.text)))
        .collect();
    (!lines.is_empty()).then_some(lines)
}

fn find_history_track_id(
    history_path: &Path,
    artist: &str,
    title: &str,
    album: &str,
    duration_ms: Option<u32>,
) -> Option<String> {
    let text = std::fs::read_to_string(history_path).ok()?;
    let entries: Vec<HistoryEntry> = serde_json::from_str(&text).ok()?;
    let wanted_title = title.trim();
    if wanted_title.is_empty() {
        return None;
    }
    let wanted_artist = clean_artist(artist);
    let wanted_album = album.trim();

    let mut best: Option<(u32, String)> = None;
    for entry in entries {
        let Some(id) = entry.track.id.filter(|id| !id.trim().is_empty()) else {
            continue;
        };
        if !entry.track.name.trim().eq_ignore_ascii_case(wanted_title) {
            continue;
        }
        let duration_diff = match duration_ms {
            Some(dur) if dur > 0 && entry.track.duration_ms > 0 => {
                let diff = entry.track.duration_ms.abs_diff(dur);
                if diff > 2500 {
                    continue;
                }
                diff
            }
            _ => 0,
        };
        let artist_ok = wanted_artist.is_empty()
            || entry.track.artists.iter().any(|a| {
                a.name.trim().eq_ignore_ascii_case(&wanted_artist)
                    || a.name.trim().eq_ignore_ascii_case(artist.trim())
            });
        let album_ok = wanted_album.is_empty()
            || entry
                .track
                .album
                .as_ref()
                .is_some_and(|a| a.name.trim().eq_ignore_ascii_case(wanted_album));
        if !artist_ok && !album_ok {
            continue;
        }
        if duration_diff == 0 && artist_ok {
            return Some(id);
        }
        if best.as_ref().is_none_or(|(best_diff, _)| duration_diff < *best_diff) {
            best = Some((duration_diff, id));
        }
    }
    best.map(|(_, id)| id)
}

fn has_phrase(text: &str, phrase: &str) -> bool {
    let words: Vec<String> = text
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '-')
        .filter(|word| !word.is_empty())
        .map(|word| word.trim_matches('-').to_string())
        .collect();
    let wanted: Vec<&str> = phrase.split(' ').collect();
    words
        .windows(wanted.len())
        .any(|window| window.iter().zip(&wanted).all(|(a, b)| a == b))
}

fn strip_featuring(text: &str) -> String {
    let mut lower = String::with_capacity(text.len());
    let mut starts: Vec<usize> = Vec::with_capacity(text.len() + 1);
    for (at, ch) in text.char_indices() {
        for lowered in ch.to_lowercase() {
            for _ in 0..lowered.len_utf8() {
                starts.push(at);
            }
            lower.push(lowered);
        }
    }
    starts.push(text.len());

    let mut cut = None;
    for marker in ["featuring", "feat", "ft"] {
        let mut from = 0;
        while let Some(found) = lower[from..].find(marker) {
            let start = from + found;
            let end = start + marker.len();
            let before = lower[..start].trim_end_matches(['-', '(']).trim_end();
            let preceded = before.len() < start && !before.is_empty();
            let followed = lower[end..]
                .strip_prefix('.')
                .unwrap_or(&lower[end..])
                .starts_with(' ');
            if preceded && followed {
                let at = before.len();
                cut = Some(cut.map_or(at, |held: usize| held.min(at)));
                break;
            }
            from = end;
        }
    }
    match cut {
        Some(at) => text[..starts[at]].trim().to_string(),
        None => text.trim().to_string(),
    }
}

/// RFC 3174 SHA-1 digest formatted as 40 lowercase hex characters.
fn sha1_hex(input: &[u8]) -> String {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = input.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDCu32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    format!("{:08x}{:08x}{:08x}{:08x}{:08x}", h[0], h[1], h[2], h[3], h[4])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lucent-spotifast-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("cache").join("lyrics")).unwrap();
        std::fs::create_dir_all(dir.join("data")).unwrap();
        dir
    }

    #[test]
    fn sha1_matches_standard_vectors() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn reads_sha1_cached_lyrics_even_when_smtc_joins_artists() {
        let root = temp_root("sha1");
        let key = cache_key("The Purge", "PLANET CIRCUS", "TRIPPIN'", 186_847);
        std::fs::write(
            root.join("cache").join("lyrics").join(format!("{key}.json")),
            r#"{"found":{"lines":[{"at_ms":1200,"text":"First line"},{"at_ms":4500,"text":""}],"synced":true,"instrumental":false}}"#,
        )
        .unwrap();

        let lines = cached_lyrics(Some(&root), "The Purge, Adjuzt", "PLANET CIRCUS", "TRIPPIN'", 186_847);
        assert_eq!(lines, Some(vec![(1200, "First line".into()), (4500, String::new())]));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolves_spotify_v2_cache_via_history() {
        let root = temp_root("history");
        std::fs::write(
            root.join("data").join("history.json"),
            r#"[{"track":{"id":"3kmBBUhJCU91GchndjzIc8","name":"PLANET CIRCUS","duration_ms":186847,"artists":[{"name":"The Purge"},{"name":"Adjuzt"}],"album":{"name":"TRIPPIN'"}}}]"#,
        )
        .unwrap();
        std::fs::write(
            root.join("cache").join("lyrics").join("spotify-v2-3kmBBUhJCU91GchndjzIc8.json"),
            r#"{"found":{"lines":[{"at_ms":14450,"text":"Mm, yeah"}],"synced":true,"instrumental":false}}"#,
        )
        .unwrap();

        let lines = cached_lyrics(Some(&root), "The Purge, Adjuzt", "PLANET CIRCUS", "TRIPPIN'", 186_847);
        assert_eq!(lines, Some(vec![(14_450, "Mm, yeah".into())]));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn skips_unsynced_instrumental_and_null_entries() {
        let root = temp_root("unsynced");
        let null_key = cache_key("Artist", "Miss", "Album", 1000);
        let plain_key = cache_key("Artist", "Plain", "Album", 1000);
        let inst_key = cache_key("Artist", "Inst", "Album", 1000);
        std::fs::write(root.join("cache").join("lyrics").join(format!("{null_key}.json")), r#"{"found":null}"#).unwrap();
        std::fs::write(
            root.join("cache").join("lyrics").join(format!("{plain_key}.json")),
            r#"{"found":{"lines":[{"at_ms":null,"text":"No timing"}],"synced":false,"instrumental":false}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("cache").join("lyrics").join(format!("{inst_key}.json")),
            r#"{"found":{"lines":[{"at_ms":100,"text":"x"}],"synced":true,"instrumental":true}}"#,
        )
        .unwrap();

        assert_eq!(cached_lyrics(Some(&root), "Artist", "Miss", "Album", 1000), None);
        assert_eq!(cached_lyrics(Some(&root), "Artist", "Plain", "Album", 1000), None);
        assert_eq!(cached_lyrics(Some(&root), "Artist", "Inst", "Album", 1000), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cleans_titles_and_multi_artist_strings() {
        assert_eq!(clean_artist("The Purge, Adjuzt"), "The Purge");
        assert_eq!(clean_artist("TOOL;Tool"), "TOOL");
        assert_eq!(clean_artist("Lil Uzi Vert feat. BABYMETAL"), "Lil Uzi Vert");
        assert_eq!(clean_title("Heroes (2017 Remaster)"), "Heroes");
        assert_eq!(clean_title("Song - Radio Edit"), "Song");
    }
}
