//! Synced lyrics for the playing track from LRCLIB (lrclib.net: free, no account, no key). Only asked while the user
//! turned « Afficher les paroles » on: the request carries the track's artist, title, album and duration, nothing else.

use std::time::Duration;

/// One timed line: milliseconds from the start of the track, and its text (empty = an instrumental gap).
pub type Line = (i64, String);

/// The synced lyrics of a track, or an empty list when LRCLIB has none (or only plain, untimed lyrics).
pub async fn fetch(artist: &str, title: &str, album: &str, duration_s: i64) -> Result<Vec<Line>, String> {
    fetch_for("", artist, title, album, duration_s.saturating_mul(1000)).await
}

/// Fetches synced lyrics for the active `source` player (`sourceApp` AUMID), checking Spotifast's local lyrics cache
/// first and retrying LRCLIB with cleaned artist/title strings when raw metadata misses.
pub async fn fetch_for(source: &str, artist: &str, title: &str, album: &str, duration_ms: i64) -> Result<Vec<Line>, String> {
    let from_spotifast = super::spotifast::is_spotifast_aumid(source);
    if from_spotifast {
        if let Some(cached) = super::spotifast::cached_lyrics(None, artist, title, album, duration_ms) {
            return Ok(cached);
        }
    }

    let duration_s = if duration_ms > 0 { (duration_ms + 500) / 1000 } else { 0 };
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(12))
        .user_agent(concat!("LucentObsidian/", env!("CARGO_PKG_VERSION"), " (Windows)"))
        .build()
        .map_err(|e| e.to_string())?;

    let mut lrclib_err = None;
    match search_lrclib(&client, artist, title, album, duration_s).await {
        Ok(lines) if !lines.is_empty() => return Ok(lines),
        Ok(_) => {}
        Err(e) => lrclib_err = Some(e),
    }

    let cleaned_artist = super::spotifast::clean_artist(artist);
    let cleaned_title = super::spotifast::clean_title(title);
    if cleaned_artist != artist.trim() || cleaned_title != title.trim() {
        match search_lrclib(&client, &cleaned_artist, &cleaned_title, album, duration_s).await {
            Ok(lines) if !lines.is_empty() => return Ok(lines),
            Ok(_) => {}
            Err(e) if lrclib_err.is_none() => lrclib_err = Some(e),
            Err(_) => {}
        }
    }

    if from_spotifast {
        // Spotifast fetches Spotify/LRCLIB asynchronously on track start; check once more after the network round-trip.
        if let Some(cached) = super::spotifast::cached_lyrics(None, artist, title, album, duration_ms) {
            return Ok(cached);
        }
        tokio::time::sleep(Duration::from_millis(750)).await;
        if let Some(cached) = super::spotifast::cached_lyrics(None, artist, title, album, duration_ms) {
            return Ok(cached);
        }
    }

    match lrclib_err {
        Some(e) => Err(e),
        None => Ok(Vec::new()),
    }
}

async fn search_lrclib(client: &reqwest::Client, artist: &str, title: &str, album: &str, duration_s: i64) -> Result<Vec<Line>, String> {
    // Search, not the exact `/api/get`: players report album names and durations LRCLIB rarely matches exactly.
    let q = [("artist_name", artist), ("track_name", title)];
    let res = client.get("https://lrclib.net/api/search").query(&q).send().await.map_err(|e| e.to_string())?;
    let v: serde_json::Value = res.error_for_status().map_err(|e| e.to_string())?.json().await.map_err(|e| e.to_string())?;
    let hits = v.as_array().map_or(&[][..], Vec::as_slice);
    Ok(pick(hits, album, duration_s).map(parse_lrc).unwrap_or_default())
}

/// The synced lyrics of the best hit: the closest duration (within 5 s when the player gave one), the same album
/// breaking ties.
fn pick<'a>(hits: &'a [serde_json::Value], album: &str, duration_s: i64) -> Option<&'a str> {
    hits.iter()
        .filter_map(|h| {
            let lrc = h.get("syncedLyrics")?.as_str().filter(|s| !s.trim().is_empty())?;
            let d = h.get("duration").and_then(|d| d.as_f64()).map_or(i64::MAX / 4, |d| (d.round() as i64 - duration_s).abs());
            if duration_s > 0 && d > 5 {
                return None;
            }
            let other_album = !album.is_empty() && h.get("albumName").and_then(|a| a.as_str()).is_none_or(|a| !a.eq_ignore_ascii_case(album));
            Some(((if duration_s > 0 { d } else { 0 }, other_album), lrc))
        })
        .min_by_key(|(k, _)| *k)
        .map(|(_, lrc)| lrc)
}

/// `[mm:ss.xx] text` lines (several stamps on one line allowed), sorted by time; metadata tags (`[ar:…]`) skipped.
pub fn parse_lrc(src: &str) -> Vec<Line> {
    let mut out = Vec::new();
    for raw in src.lines() {
        let mut rest = raw.trim();
        let mut stamps = Vec::new();
        while let Some(body) = rest.strip_prefix('[') {
            let Some(end) = body.find(']') else { break };
            match stamp(&body[..end]) {
                Some(ms) => stamps.push(ms),
                None => break,
            }
            rest = &body[end + 1..];
        }
        let text = rest.trim().to_string();
        out.extend(stamps.into_iter().map(|ms| (ms, text.clone())));
    }
    out.sort_by_key(|l| l.0);
    out
}

fn stamp(s: &str) -> Option<i64> {
    let (m, sec) = s.split_once(':')?;
    let m: i64 = m.trim().parse().ok()?;
    let sec: f64 = sec.trim().parse().ok()?;
    (sec >= 0.0).then(|| m * 60_000 + (sec * 1000.0).round() as i64)
}

/// The line showing at `ms`: the last one started, None before the first.
pub fn current(lines: &[Line], ms: i64) -> Option<usize> {
    lines.partition_point(|l| l.0 <= ms).checked_sub(1)
}

/// How much of line `i` is lit at `ms`, 0..1 (the karaoke fill). LRCLIB times lines, not words, so nothing is
/// guessed inside a line: like Liner without word timing, a line lights up whole the moment it starts (any estimated
/// sweep drifts off the voice). A source with word stamps would fill word by word here.
pub fn sung(lines: &[Line], i: usize, ms: i64) -> f32 {
    lines.get(i).map_or(0.0, |l| if ms >= l.0 { 1.0 } else { 0.0 })
}

/// How far `ms` is through line `i`'s time on screen, 0..1 (up to the next line; 4 s for the last): what a line too
/// wide for its card scrolls with.
pub fn progress(lines: &[Line], i: usize, ms: i64) -> f32 {
    let Some(start) = lines.get(i).map(|l| l.0) else { return 0.0 };
    let end = lines.get(i + 1).map_or(start + 4000, |n| n.0);
    if end <= start {
        return 1.0;
    }
    ((ms - start) as f32 / (end - start) as f32).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_lights_up_whole_when_it_starts() {
        let lines = vec![(1000, "on est la".to_string()), (3000, "b".to_string())];
        assert_eq!(sung(&lines, 0, 999), 0.0);
        assert_eq!(sung(&lines, 0, 1000), 1.0);
        assert_eq!(sung(&lines, 5, 0), 0.0);
        assert_eq!(progress(&lines, 0, 2000), 0.5);
        assert_eq!(progress(&lines, 1, 5000), 0.5);
    }

    #[test]
    fn lrc_lines_are_timed_sorted_and_tags_skipped() {
        let lines = parse_lrc("[ar:Someone]\n[00:12.50] Second\n[00:01.00][01:00.00] Twice\n[00:05.20]\nno stamp");
        assert_eq!(lines, vec![(1000, "Twice".into()), (5200, String::new()), (12500, "Second".into()), (60000, "Twice".into())]);
    }

    #[test]
    fn the_closest_duration_with_synced_lyrics_wins() {
        let hits: Vec<serde_json::Value> = serde_json::from_str(
            r#"[{"duration":200,"syncedLyrics":"[00:01.00]far"},{"duration":181,"albumName":"X","syncedLyrics":"[00:01.00]near"},
                {"duration":180,"syncedLyrics":null},{"duration":179,"albumName":"Y","syncedLyrics":"[00:01.00]same"}]"#,
        )
        .unwrap();
        assert_eq!(pick(&hits, "Y", 180), Some("[00:01.00]same"));
        assert_eq!(pick(&hits, "", 150), None, "nothing within 5 s");
    }

    #[test]
    fn the_current_line_is_the_last_one_started() {
        let lines = parse_lrc("[00:01.00]a\n[00:05.00]b");
        assert_eq!(current(&lines, 500), None);
        assert_eq!(current(&lines, 1000), Some(0));
        assert_eq!(current(&lines, 4999), Some(0));
        assert_eq!(current(&lines, 9000), Some(1));
    }
}
