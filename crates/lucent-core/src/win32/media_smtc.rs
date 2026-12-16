//! Windows System Media Transport Controls (GlobalSystemMediaTransportControlsSessionManager).
//!
//! A dedicated MTA thread owns every WinRT object. Once per second it enumerates *all* media
//! sessions (`GetSessions()`), picks the one to show, emits `media:state` when anything changes,
//! and executes transport commands sent over a channel.
//!
//! Session choice: Windows' "current" session is frequently a background browser tab, so Liner
//! (tryliner.fun) wins over it when both play, or when neither does. A paused Liner never hides a
//! player that is playing (see `session_rank`).
//!
//! Liner is Electron/Chromium, which needs three kinds of resilience (see `win32/liner.rs`):
//! * metadata goes transiently empty during crossfades -> fall back to the player's window title,
//!   then to the last valid metadata, and keep the previous cover until the new one arrives;
//! * transport commands the renderer does not acknowledge within 250 ms (or reports as
//!   unsupported) are re-sent as hardware media keys through `SendInput`;
//! * a player with no SMTC session at all is still shown from its window title.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use once_cell::sync::OnceCell;
use serde::Serialize;
use crate::events::Sink;
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{
    CurrentSessionChangedEventArgs, GlobalSystemMediaTransportControlsSession,
    GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
    MediaPropertiesChangedEventArgs, PlaybackInfoChangedEventArgs, SessionsChangedEventArgs,
    TimelinePropertiesChangedEventArgs,
};
use windows::Storage::Streams::{DataReader, InputStreamOptions};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
    VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK,
};

use super::liner;

/// How long Liner's renderer gets to acknowledge a transport command before media keys are sent.
const ACK_TIMEOUT: Duration = Duration::from_millis(250);
const ACK_POLL: Duration = Duration::from_millis(25);
/// How long the previous metadata / cover stay on screen while a crossfade reports nothing.
const CROSSFADE_HOLD: Duration = Duration::from_secs(6);
/// Chromium may publish the new title before the new cover: keep re-reading for this long.
const COVER_REFRESH: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaCommand {
    TogglePlayPause,
    Pause,
    Play,
    Next,
    Previous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Status {
    Playing,
    Paused,
    Stopped,
    Closed,
    Opened,
    Changing,
    #[default]
    Unknown,
}

impl Status {
    fn from_winrt(status: PlaybackStatus) -> Status {
        match status {
            PlaybackStatus::Playing => Status::Playing,
            PlaybackStatus::Paused => Status::Paused,
            PlaybackStatus::Stopped => Status::Stopped,
            PlaybackStatus::Closed => Status::Closed,
            PlaybackStatus::Opened => Status::Opened,
            PlaybackStatus::Changing => Status::Changing,
            _ => Status::Unknown,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Status::Playing => "Playing",
            Status::Paused => "Paused",
            Status::Stopped => "Stopped",
            Status::Closed => "Closed",
            Status::Opened => "Opened",
            Status::Changing => "Changing",
            Status::Unknown => "Unknown",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MediaState {
    pub available: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// "Playing" | "Paused" | "Stopped" | "Closed" | "Opened" | "Changing" | "Unknown"
    pub status: String,
    pub source_app: String,
    /// The source is the Liner desktop player (drives the badge and artwork click).
    pub is_liner: bool,
    pub thumbnail: Option<String>,
    pub can_next: bool,
    pub can_previous: bool,
    /// Seek bar: track length and position at `position_at` (Unix ms); 0 when the player reports no timeline.
    pub duration_ms: i64,
    pub position_ms: i64,
    pub position_at: i64,
    pub can_seek: bool,
}

struct Request {
    command: MediaCommand,
    reply: Sender<Result<(), String>>,
}

enum Msg {
    Command(Request),
    Wake,
}

static SENDER: OnceCell<parking_lot::Mutex<Sender<Msg>>> = OnceCell::new();
static LATEST: OnceCell<parking_lot::Mutex<MediaState>> = OnceCell::new();

pub fn latest() -> MediaState {
    LATEST.get().map(|m| m.lock().clone()).unwrap_or_default()
}

pub fn send(command: MediaCommand) -> Result<(), String> {
    let sender = SENDER.get().ok_or("media service not running")?.lock().clone();
    let (tx, rx) = mpsc::channel();
    sender.send(Msg::Command(Request { command, reply: tx })).map_err(|e| e.to_string())?;
    rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "media command timed out".to_string())?
}

// ---------------------------------------------------------------------------------------------
// Pure decision logic (unit tested)
// ---------------------------------------------------------------------------------------------

/// Lower is better. What plays comes before what is paused; Liner first within each.
pub fn session_rank(aumid: &str, status: Status) -> u8 {
    match (liner::is_liner_aumid(aumid), status) {
        (true, Status::Playing) => 0,
        (false, Status::Playing) => 1,
        (true, Status::Paused) => 2,
        (false, Status::Paused) => 3,
        (true, _) => 4,
        (false, _) => 5,
    }
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub aumid: String,
    pub status: Status,
    /// This is the session Windows itself reports as current (tie-breaker within a rank).
    pub is_current: bool,
    /// It names a track. A player without one would leave the widget empty, so it comes after those that do.
    pub titled: bool,
}

/// Index of the session to present, or `None` when there are no sessions.
pub fn pick_session(candidates: &[Candidate]) -> Option<usize> {
    candidates
        .iter()
        .enumerate()
        .min_by_key(|(index, c)| (!c.titled, session_rank(&c.aumid, c.status), !c.is_current, *index))
        .map(|(index, _)| index)
}

/// What can be observed about a session before / after a transport command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Observed {
    pub status: Status,
    pub track: String,
    pub position: i64,
    pub updated: i64,
}

/// Did the player visibly react to `command`?
pub fn acknowledged(command: MediaCommand, before: &Observed, after: &Observed) -> bool {
    match command {
        MediaCommand::TogglePlayPause => after.status != before.status,
        MediaCommand::Pause => after.status != Status::Playing,
        MediaCommand::Play => after.status == Status::Playing,
        MediaCommand::Next | MediaCommand::Previous => after != before,
    }
}

/// Should the hardware media key be dispatched as a fallback?
///
/// `capable`: the session advertises the control. `accepted`: `Try…Async` returned true.
/// `acked`: the state change was observed within the timeout. `status`: playback status now.
/// The play/pause key is a toggle, so it is only sent when it moves towards the requested state.
pub fn needs_media_key(command: MediaCommand, capable: bool, accepted: bool, acked: bool, status: Status) -> bool {
    if capable && accepted && acked {
        return false;
    }
    match command {
        MediaCommand::Pause => status == Status::Playing,
        MediaCommand::Play => status != Status::Playing,
        MediaCommand::TogglePlayPause | MediaCommand::Next | MediaCommand::Previous => true,
    }
}

pub fn media_key_for(command: MediaCommand) -> VIRTUAL_KEY {
    match command {
        MediaCommand::TogglePlayPause | MediaCommand::Pause | MediaCommand::Play => VK_MEDIA_PLAY_PAUSE,
        MediaCommand::Next => VK_MEDIA_NEXT_TRACK,
        MediaCommand::Previous => VK_MEDIA_PREV_TRACK,
    }
}

/// Metadata to show for a Liner session: the session's own when it has a title, else the window
/// title, else the last valid metadata while it is still fresh.
pub fn resolve_metadata(
    session: (&str, &str, &str),
    window: Option<(String, String)>,
    held: Option<(&str, &str, &str)>,
) -> (String, String, String) {
    let (title, artist, album) = session;
    if !title.trim().is_empty() {
        return (title.to_string(), artist.to_string(), album.to_string());
    }
    if let Some((track, window_artist)) = window {
        let artist = if window_artist.is_empty() { artist.to_string() } else { window_artist };
        return (track, artist, album.to_string());
    }
    match held {
        Some((t, a, al)) => (t.to_string(), a.to_string(), al.to_string()),
        None => (String::new(), artist.to_string(), album.to_string()),
    }
}

// ---------------------------------------------------------------------------------------------
// WinRT plumbing
// ---------------------------------------------------------------------------------------------

fn send_media_key(key: VIRTUAL_KEY) -> Result<(), String> {
    let input = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: key, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    };
    let inputs = [input(KEYEVENTF_EXTENDEDKEY), input(KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP)];
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize == inputs.len() { Ok(()) } else { Err("the media key could not be sent".into()) }
}

fn session_status(session: &GlobalSystemMediaTransportControlsSession) -> Status {
    session
        .GetPlaybackInfo()
        .and_then(|info| info.PlaybackStatus())
        .map(Status::from_winrt)
        .unwrap_or_default()
}

pub fn session_aumid(session: &GlobalSystemMediaTransportControlsSession) -> String {
    session.SourceAppUserModelId().map(|s| s.to_string()).unwrap_or_default()
}

fn observe(session: &GlobalSystemMediaTransportControlsSession) -> Observed {
    let track = session
        .TryGetMediaPropertiesAsync()
        .and_then(|op| op.join())
        .map(|p| format!("{}|{}", p.Title().map(|s| s.to_string()).unwrap_or_default(), p.Artist().map(|s| s.to_string()).unwrap_or_default()))
        .unwrap_or_default();
    let timeline = session.GetTimelineProperties().ok();
    Observed {
        status: session_status(session),
        track,
        position: timeline.as_ref().and_then(|t| t.Position().ok()).map(|p| p.Duration).unwrap_or(0),
        updated: timeline.as_ref().and_then(|t| t.LastUpdatedTime().ok()).map(|t| t.UniversalTime).unwrap_or(0),
    }
}

fn session_title(session: &GlobalSystemMediaTransportControlsSession) -> windows::core::Result<String> {
    Ok(session.TryGetMediaPropertiesAsync()?.join()?.Title()?.to_string())
}

/// What Windows lists, for the diagnostic file: the app, its state and whether it names a track (never the title).
pub fn players() -> serde_json::Value {
    let read = || -> windows::core::Result<Vec<serde_json::Value>> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let list = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()?.join()?.GetSessions()?;
        (0..list.Size()?)
            .map(|i| {
                let s = list.GetAt(i)?;
                let title = match session_title(&s) {
                    Ok(t) if t.trim().is_empty() => "empty".to_string(),
                    Ok(_) => "yes".to_string(),
                    Err(e) => format!("error {:#X}", e.code().0),
                };
                Ok(serde_json::json!({ "app": session_aumid(&s), "status": session_status(&s).name(), "title": title }))
            })
            .collect()
    };
    match std::thread::spawn(move || read().map_err(|e| e.code().0)).join() {
        Ok(Ok(list)) => list.into(),
        Ok(Err(code)) => format!("error {code:#X}").into(),
        Err(_) => "error".into(),
    }
}

pub fn sessions(manager: &GlobalSystemMediaTransportControlsSessionManager) -> Vec<GlobalSystemMediaTransportControlsSession> {
    let mut sessions: Vec<GlobalSystemMediaTransportControlsSession> = Vec::new();
    if let Ok(list) = manager.GetSessions() {
        let count = list.Size().unwrap_or(0);
        for i in 0..count {
            if let Ok(session) = list.GetAt(i) {
                sessions.push(session);
            }
        }
    }
    // GetSessions can momentarily lag behind GetCurrentSession; never lose the current one.
    if sessions.is_empty() {
        sessions.extend(manager.GetCurrentSession().ok());
    }
    sessions
}

fn choose_session(manager: &GlobalSystemMediaTransportControlsSessionManager) -> Option<(GlobalSystemMediaTransportControlsSession, String)> {
    let current = manager.GetCurrentSession().ok().map(|s| session_aumid(&s));
    let mut sessions = sessions(manager);
    let several = sessions.len() > 1;
    let candidates: Vec<Candidate> = sessions
        .iter()
        .map(|s| {
            let aumid = session_aumid(s);
            let is_current = current.as_deref() == Some(aumid.as_str());
            // Liner's title goes empty during crossfades and has its own fallback; a lone player has no rival.
            let titled = !several || liner::is_liner_aumid(&aumid) || session_title(s).is_ok_and(|t| !t.trim().is_empty());
            Candidate { status: session_status(s), is_current, titled, aumid }
        })
        .collect();
    let index = pick_session(&candidates)?;
    let aumid = candidates[index].aumid.clone();
    Some((sessions.swap_remove(index), aumid))
}

fn read_thumbnail(session: &GlobalSystemMediaTransportControlsSession) -> Option<String> {
    let props = session.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
    let reference = props.Thumbnail().ok()?;
    let stream = reference.OpenReadAsync().ok()?.join().ok()?;
    let content_type = stream.ContentType().map(|c| c.to_string()).unwrap_or_default();
    let size = stream.Size().unwrap_or(0);
    if size > MAX_COVER_BYTES as u64 {
        return None;
    }
    let input = stream.GetInputStreamAt(0).ok()?;
    let reader = DataReader::CreateDataReader(&input).ok()?;
    let mut bytes = Vec::new();
    if size > 0 {
        reader.SetInputStreamOptions(InputStreamOptions::ReadAhead).ok()?;
        let loaded = reader.LoadAsync(size as u32).ok()?.join().ok()?;
        bytes.resize(loaded as usize, 0);
        reader.ReadBytes(&mut bytes).ok()?;
    } else {
        // Some players publish their cover as a stream of unknown length (Size() = 0), which used to be dropped: the
        // likely reason Dotify's art showed in Windows' controls but not here (#22). Read it in chunks until it ends.
        reader.SetInputStreamOptions(InputStreamOptions::Partial).ok()?;
        loop {
            let n = reader.LoadAsync(64 * 1024).ok()?.join().ok()? as usize;
            if n == 0 {
                break;
            }
            let start = bytes.len();
            bytes.resize(start + n, 0);
            reader.ReadBytes(&mut bytes[start..]).ok()?;
            if bytes.len() > MAX_COVER_BYTES {
                return None;
            }
        }
    }
    if bytes.is_empty() {
        return None;
    }
    // Unknown bytes keep the old default: WebView2 sniffs the real type of an <img> data URL anyway.
    let mime = image_mime(&bytes)
        .map(str::to_string)
        .or_else(|| content_type.starts_with("image/").then_some(content_type))
        .unwrap_or_else(|| "image/png".to_string());
    Some(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
}

/// Largest cover read from a media session.
const MAX_COVER_BYTES: usize = 8 * 1024 * 1024;

/// Image type from the first bytes: players often leave the stream's content type empty or wrong.
pub fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xFF, 0xD8, 0xFF, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        [b'B', b'M', ..] => Some("image/bmp"),
        _ => None,
    }
}

struct Cover {
    source: String,
    key: String,
    data: Option<String>,
    /// Re-read until this instant even when `data` is set (title often precedes the cover).
    refresh_until: Instant,
    /// Previous track's cover, shown until the new one arrives or the hold expires.
    carried: Option<(String, Instant)>,
}

struct HeldMetadata {
    source: String,
    title: String,
    artist: String,
    album: String,
    at: Instant,
}

#[derive(Default)]
struct Poller {
    cover: Option<Cover>,
    held: Option<HeldMetadata>,
    idle_polls: u32,
    windowed: Option<MediaState>,
}

impl Poller {
    /// A running Liner that exposes no media session at all: show what its window title says.
    fn window_only_state(&mut self) -> MediaState {
        // Enumerating windows every second for players that are not running would be wasteful.
        self.idle_polls = self.idle_polls.wrapping_add(1);
        if self.idle_polls % 3 == 1 {
            self.windowed = liner::window_metadata().filter(|(_, artist)| !artist.is_empty()).map(|(title, artist)| MediaState {
                available: true,
                title,
                artist,
                status: Status::Unknown.name().to_string(),
                source_app: "Liner.exe".into(),
                is_liner: true,
                can_next: true,
                can_previous: true,
                ..Default::default()
            });
        }
        self.windowed.clone().unwrap_or_default()
    }

    fn cover_for(&mut self, session: &GlobalSystemMediaTransportControlsSession, state: &MediaState) -> Option<String> {
        let now = Instant::now();
        let key = format!("{}|{}|{}|{}", state.source_app, state.title, state.artist, state.album);
        let same_track = self.cover.as_ref().is_some_and(|c| c.key == key);
        if !same_track {
            let previous = self.cover.take();
            // Crossfade: keep the outgoing cover on screen until the incoming one is published.
            let carried = previous
                .filter(|p| state.is_liner && p.source == state.source_app)
                .and_then(|p| p.data.or(p.carried.filter(|(_, until)| *until > now).map(|(data, _)| data)))
                .map(|data| (data, now + CROSSFADE_HOLD));
            self.cover = Some(Cover { source: state.source_app.clone(), key, data: None, refresh_until: now + COVER_REFRESH, carried });
        }
        let cover = self.cover.as_mut()?;
        if cover.data.is_none() || now < cover.refresh_until {
            if let Some(fresh) = read_thumbnail(session) {
                // A cover identical to the carried one is the outgoing track's: not "arrived" yet.
                let stale = cover.carried.as_ref().is_some_and(|(old, _)| *old == fresh) && now < cover.refresh_until;
                if !stale {
                    cover.data = Some(fresh);
                    cover.carried = None;
                }
            }
        }
        cover.data.clone().or_else(|| cover.carried.as_ref().filter(|(_, until)| *until > now).map(|(data, _)| data.clone()))
    }

    fn snapshot(&mut self, manager: &GlobalSystemMediaTransportControlsSessionManager) -> MediaState {
        let Some((session, aumid)) = choose_session(manager) else {
            self.cover = None;
            return self.window_only_state();
        };
        self.idle_polls = 0;
        self.windowed = None;

        let mut state = MediaState { available: true, is_liner: liner::is_liner_aumid(&aumid), source_app: aumid, ..Default::default() };
        if let Ok(props) = session.TryGetMediaPropertiesAsync().and_then(|op| op.join()) {
            state.title = props.Title().map(|s| s.to_string()).unwrap_or_default();
            state.artist = props.Artist().map(|s| s.to_string()).unwrap_or_default();
            state.album = props.AlbumTitle().map(|s| s.to_string()).unwrap_or_default();
        }
        if let Ok(info) = session.GetPlaybackInfo() {
            if let Ok(status) = info.PlaybackStatus() {
                state.status = Status::from_winrt(status).name().to_string();
            }
            if let Ok(controls) = info.Controls() {
                state.can_next = controls.IsNextEnabled().unwrap_or(false);
                state.can_previous = controls.IsPreviousEnabled().unwrap_or(false);
                state.can_seek = controls.IsPlaybackPositionEnabled().unwrap_or(false);
            }
        }
        if let Ok(timeline) = session.GetTimelineProperties() {
            let start = timeline.StartTime().map(|t| t.Duration).unwrap_or(0);
            let end = timeline.EndTime().map(|t| t.Duration).unwrap_or(0);
            let position = timeline.Position().map(|t| t.Duration).unwrap_or(0);
            state.duration_ms = ((end - start) / 10_000).max(0);
            state.position_ms = ((position - start) / 10_000).clamp(0, state.duration_ms);
            state.position_at = timeline.LastUpdatedTime().map(|t| unix_ms(t.UniversalTime)).unwrap_or(0);
        }
        state.can_seek &= state.duration_ms > 0;

        if state.is_liner {
            // Media keys reach Liner even when its session does not advertise the controls.
            state.can_next = true;
            state.can_previous = true;
            if state.title.trim().is_empty() {
                let now = Instant::now();
                let held = self
                    .held
                    .as_ref()
                    .filter(|h| h.source == state.source_app && now.duration_since(h.at) < CROSSFADE_HOLD)
                    .map(|h| (h.title.as_str(), h.artist.as_str(), h.album.as_str()));
                let (title, artist, album) =
                    resolve_metadata((&state.title, &state.artist, &state.album), liner::window_metadata(), held);
                state.title = title;
                state.artist = artist;
                state.album = album;
            } else {
                self.held = Some(HeldMetadata {
                    source: state.source_app.clone(),
                    title: state.title.clone(),
                    artist: state.artist.clone(),
                    album: state.album.clone(),
                    at: Instant::now(),
                });
            }
        }

        state.thumbnail = self.cover_for(&session, &state);
        state
    }
}

/// WinRT `DateTime` (100 ns ticks since 1601) -> Unix milliseconds.
fn unix_ms(universal_time: i64) -> i64 {
    (universal_time - 116_444_736_000_000_000) / 10_000
}

/// Seek bar click: move the presented session to `position_ms`.
pub fn seek(position_ms: i64) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync().and_then(|op| op.join()).map_err(|e| e.to_string())?;
    let (session, _) = choose_session(&manager).ok_or("nothing is playing")?;
    let start = session.GetTimelineProperties().and_then(|t| t.StartTime()).map(|t| t.Duration).unwrap_or(0);
    let accepted = session
        .TryChangePlaybackPositionAsync(start + position_ms.max(0) * 10_000)
        .and_then(|op| op.join())
        .map_err(|e| e.to_string())?;
    if accepted { Ok(()) } else { Err("the media app does not support seeking".into()) }
}

/// Send a command only to this media session.
pub fn try_transport(session: &GlobalSystemMediaTransportControlsSession, command: MediaCommand) -> bool {
    match command {
        MediaCommand::TogglePlayPause => session.TryTogglePlayPauseAsync(),
        MediaCommand::Pause => session.TryPauseAsync(),
        MediaCommand::Play => session.TryPlayAsync(),
        MediaCommand::Next => session.TrySkipNextAsync(),
        MediaCommand::Previous => session.TrySkipPreviousAsync(),
    }
    .and_then(|op| op.join())
    .unwrap_or(false)
}

fn execute(manager: &GlobalSystemMediaTransportControlsSessionManager, command: MediaCommand) -> Result<(), String> {
    let Some((session, aumid)) = choose_session(manager) else {
        // No session: a running Liner still answers hardware media keys.
        if liner::windows().is_empty() {
            return Err("nothing is playing".into());
        }
        return send_media_key(media_key_for(command));
    };
    let is_liner = liner::is_liner_aumid(&aumid);
    let controls = session.GetPlaybackInfo().and_then(|info| info.Controls()).ok();
    let capable = controls
        .as_ref()
        .and_then(|c| match command {
            MediaCommand::TogglePlayPause => c.IsPlayPauseToggleEnabled(),
            MediaCommand::Pause => c.IsPauseEnabled(),
            MediaCommand::Play => c.IsPlayEnabled(),
            MediaCommand::Next => c.IsNextEnabled(),
            MediaCommand::Previous => c.IsPreviousEnabled(),
        }
        .ok())
        .unwrap_or(true);

    let before = if is_liner { observe(&session) } else { Observed::default() };
    // A capability reported as false is still attempted for other players (their flags are often
    // wrong); for Liner the media key is the more reliable path, so skip straight to it.
    let attempt = !is_liner || capable;
    let accepted = attempt && try_transport(&session, command);

    if !is_liner {
        return if accepted { Ok(()) } else { Err("the media app rejected the command".into()) };
    }

    let mut after = before.clone();
    let mut acked = false;
    if accepted {
        let deadline = Instant::now() + ACK_TIMEOUT;
        loop {
            after = observe(&session);
            acked = acknowledged(command, &before, &after);
            if acked || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(ACK_POLL);
        }
    }
    if needs_media_key(command, capable, accepted, acked, after.status) {
        send_media_key(media_key_for(command))?;
    }
    Ok(())
}

type WakeSink = Arc<parking_lot::Mutex<Sender<Msg>>>;

struct ManagerHooks {
    manager: GlobalSystemMediaTransportControlsSessionManager,
    sessions: Option<i64>,
    current: Option<i64>,
}

impl ManagerHooks {
    fn attach(manager: GlobalSystemMediaTransportControlsSessionManager, wake: &WakeSink) -> Self {
        let w1 = wake.clone();
        let sessions = manager
            .SessionsChanged(&TypedEventHandler::<GlobalSystemMediaTransportControlsSessionManager, SessionsChangedEventArgs>::new(move |_, _| {
                let _ = w1.lock().send(Msg::Wake);
                Ok(())
            }))
            .ok();
        let w2 = wake.clone();
        let current = manager
            .CurrentSessionChanged(&TypedEventHandler::<GlobalSystemMediaTransportControlsSessionManager, CurrentSessionChangedEventArgs>::new(move |_, _| {
                let _ = w2.lock().send(Msg::Wake);
                Ok(())
            }))
            .ok();
        Self { manager, sessions, current }
    }
}

impl Drop for ManagerHooks {
    fn drop(&mut self) {
        if let Some(tok) = self.sessions {
            let _ = self.manager.RemoveSessionsChanged(tok);
        }
        if let Some(tok) = self.current {
            let _ = self.manager.RemoveCurrentSessionChanged(tok);
        }
    }
}

struct SessionHook {
    session: GlobalSystemMediaTransportControlsSession,
    playback: Option<i64>,
    props: Option<i64>,
    timeline: Option<i64>,
}

impl SessionHook {
    fn attach(session: GlobalSystemMediaTransportControlsSession, wake: &WakeSink) -> Self {
        let w1 = wake.clone();
        let playback = session
            .PlaybackInfoChanged(&TypedEventHandler::<GlobalSystemMediaTransportControlsSession, PlaybackInfoChangedEventArgs>::new(move |_, _| {
                let _ = w1.lock().send(Msg::Wake);
                Ok(())
            }))
            .ok();
        let w2 = wake.clone();
        let props = session
            .MediaPropertiesChanged(&TypedEventHandler::<GlobalSystemMediaTransportControlsSession, MediaPropertiesChangedEventArgs>::new(move |_, _| {
                let _ = w2.lock().send(Msg::Wake);
                Ok(())
            }))
            .ok();
        let w3 = wake.clone();
        let timeline = session
            .TimelinePropertiesChanged(&TypedEventHandler::<GlobalSystemMediaTransportControlsSession, TimelinePropertiesChangedEventArgs>::new(move |_, _| {
                let _ = w3.lock().send(Msg::Wake);
                Ok(())
            }))
            .ok();
        Self { session, playback, props, timeline }
    }
}

impl Drop for SessionHook {
    fn drop(&mut self) {
        if let Some(tok) = self.playback {
            let _ = self.session.RemovePlaybackInfoChanged(tok);
        }
        if let Some(tok) = self.props {
            let _ = self.session.RemoveMediaPropertiesChanged(tok);
        }
        if let Some(tok) = self.timeline {
            let _ = self.session.RemoveTimelinePropertiesChanged(tok);
        }
    }
}

fn sync_session_hooks(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
    hooks: &mut Vec<SessionHook>,
    wake: &WakeSink,
) {
    let mut live: Vec<GlobalSystemMediaTransportControlsSession> = Vec::new();
    if let Ok(list) = manager.GetSessions() {
        let count = list.Size().unwrap_or(0);
        for i in 0..count {
            if let Ok(s) = list.GetAt(i) {
                live.push(s);
            }
        }
    }
    if live.is_empty() {
        if let Ok(cur) = manager.GetCurrentSession() {
            live.push(cur);
        }
    }
    hooks.retain(|h| live.iter().any(|s| s == &h.session));
    for s in live {
        if !hooks.iter().any(|h| h.session == s) {
            hooks.push(SessionHook::attach(s, wake));
        }
    }
}

fn run(app: Sink, rx: Receiver<Msg>, wake: WakeSink) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut manager: Option<GlobalSystemMediaTransportControlsSessionManager> = None;
    let mut _mgr_hooks: Option<ManagerHooks> = None;
    let mut session_hooks: Vec<SessionHook> = Vec::new();
    let mut last_sent: Option<MediaState> = None;
    let mut poller = Poller::default();
    let mut first = true;
    let mut quick_recheck = false;
    loop {
        if !first {
            let wait = Duration::from_millis(if quick_recheck { 120 } else { 1000 });
            quick_recheck = false;
            let mut handle = |msg: Msg| match msg {
                Msg::Command(request) => {
                    let result = match &manager {
                        Some(m) => execute(m, request.command),
                        None => Err("media service unavailable".into()),
                    };
                    if result.is_ok() {
                        quick_recheck = true;
                    }
                    let _ = request.reply.send(result);
                }
                Msg::Wake => {}
            };
            match rx.recv_timeout(wait) {
                Ok(msg) => {
                    handle(msg);
                    while let Ok(more) = rx.try_recv() {
                        handle(more);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        first = false;
        // Windows' media service restarted: the old manager only answers with errors.
        if manager.as_ref().is_some_and(|m| m.GetSessions().is_err()) {
            session_hooks.clear();
            _mgr_hooks = None;
            manager = None;
        }
        if manager.is_none() {
            manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync().and_then(|op| op.join()).ok();
            if let Some(m) = &manager {
                _mgr_hooks = Some(ManagerHooks::attach(m.clone(), &wake));
            }
        }
        if let Some(m) = &manager {
            sync_session_hooks(m, &mut session_hooks, &wake);
        }
        let state = match &manager {
            Some(m) => poller.snapshot(m),
            None => MediaState::default(),
        };
        if last_sent.as_ref() != Some(&state) {
            quick_recheck = false;
            if let Some(latest) = LATEST.get() {
                *latest.lock() = state.clone();
            }
            let mut state = state;
            // An unchanged cover (a data URL, often 50-300 KB) stays out of the event: every timeline or play / pause
            // update re-sent it to each webview, which parsed it on its main thread. `coverKept`: keep the one you have.
            let cover_kept = state.thumbnail.is_some() && last_sent.as_ref().is_some_and(|l| l.thumbnail == state.thumbnail);
            let cover = if cover_kept { state.thumbnail.take() } else { None };
            app.emit("media:state", serde_json::to_value(MediaEvent { state: &state, cover_kept }).unwrap_or_default());
            state.thumbnail = state.thumbnail.take().or(cover);
            last_sent = Some(state);
        }
    }
}

/// `media:state` payload: the state, its cover left out when `cover_kept`.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct MediaEvent<'a> {
    #[serde(flatten)]
    state: &'a MediaState,
    cover_kept: bool,
}

pub fn start(app: Sink) {
    let (tx, rx) = mpsc::channel::<Msg>();
    let wake = Arc::new(parking_lot::Mutex::new(tx.clone()));
    let _ = SENDER.set(parking_lot::Mutex::new(tx));
    let _ = LATEST.set(parking_lot::Mutex::new(MediaState::default()));
    if let Err(err) = std::thread::Builder::new()
        .name("lucent-media".into())
        .spawn(move || run(app, rx, wake))
    {
        super::exit_log(&format!("[lucent] spawn media thread failed: {err}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_type_comes_from_its_bytes() {
        assert_eq!(image_mime(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A]), Some("image/png"));
        assert_eq!(image_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(image_mime(b"RIFF\x10\x00\x00\x00WEBPVP8 "), Some("image/webp"));
        assert_eq!(image_mime(b"GIF89a"), Some("image/gif"));
        assert_eq!(image_mime(b"<svg"), None);
        assert_eq!(image_mime(&[]), None);
    }

    #[test]
    fn a_kept_cover_stays_out_of_the_media_event() {
        let state = MediaState { available: true, title: "Song".into(), ..Default::default() };
        let json = serde_json::to_value(MediaEvent { state: &state, cover_kept: true }).unwrap();
        assert_eq!(json["coverKept"], true);
        assert_eq!(json["title"], "Song");
        assert!(json["thumbnail"].is_null());
    }

    fn cand(aumid: &str, status: Status, is_current: bool) -> Candidate {
        Candidate { aumid: aumid.into(), status, is_current, titled: true }
    }

    #[test]
    fn playing_liner_beats_the_current_browser_tab() {
        let sessions = [cand("chrome.exe", Status::Playing, true), cand("Spotify.exe", Status::Playing, false), cand("Liner.exe", Status::Playing, false)];
        assert_eq!(pick_session(&sessions), Some(2));
    }

    #[test]
    fn paused_liner_yields_to_a_playing_player() {
        let sessions = [cand("com.liner.desktop", Status::Paused, true), cand("soundcloud-desktop.exe", Status::Playing, false)];
        assert_eq!(pick_session(&sessions), Some(1));
        let both_paused = [cand("soundcloud-desktop.exe", Status::Paused, true), cand("com.liner.desktop", Status::Paused, false)];
        assert_eq!(pick_session(&both_paused), Some(1));
    }

    #[test]
    fn playing_liner_beats_paused_liner() {
        let sessions = [cand("Liner", Status::Paused, true), cand("LINER.EXE", Status::Playing, false)];
        assert_eq!(pick_session(&sessions), Some(1));
    }

    #[test]
    fn stopped_liner_yields_to_active_players() {
        let sessions = [cand("Liner.exe", Status::Stopped, false), cand("Spotify.exe", Status::Paused, false), cand("vlc.exe", Status::Playing, false)];
        assert_eq!(pick_session(&sessions), Some(2));
        assert_eq!(pick_session(&sessions[..2]), Some(1));
        assert_eq!(pick_session(&sessions[..1]), Some(0));
    }

    #[test]
    fn without_liner_the_current_session_wins_ties() {
        let sessions = [cand("chrome.exe", Status::Playing, false), cand("Spotify.exe", Status::Playing, true)];
        assert_eq!(pick_session(&sessions), Some(1));
        let paused_current = [cand("chrome.exe", Status::Playing, false), cand("Spotify.exe", Status::Paused, true)];
        assert_eq!(pick_session(&paused_current), Some(0));
    }

    #[test]
    fn winrt_time_converts_to_unix_ms() {
        // 2026-01-01T00:00:00Z
        assert_eq!(unix_ms(134_116_992_000_000_000), 1_767_225_600_000);
    }

    #[test]
    fn a_player_without_a_title_never_hides_one_with_a_title() {
        let blank = Candidate { titled: false, ..cand("game.exe", Status::Playing, true) };
        assert_eq!(pick_session(&[blank.clone(), cand("soundcloud-desktop.exe", Status::Playing, false)]), Some(1));
        assert_eq!(pick_session(&[blank.clone(), cand("soundcloud-desktop.exe", Status::Paused, false)]), Some(1));
        assert_eq!(pick_session(&[blank]), Some(0));
    }

    /// `cargo test -p lucent-core live_players -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_players() {
        let list = players();
        println!("{list}");
        assert!(list.is_array());
    }

    #[test]
    fn no_sessions_picks_nothing() {
        assert_eq!(pick_session(&[]), None);
    }

    #[test]
    fn rank_order_is_playing_then_paused_liner_first() {
        let ranks = [
            session_rank("Liner.exe", Status::Playing),
            session_rank("Spotify.exe", Status::Playing),
            session_rank("Liner.exe", Status::Paused),
            session_rank("Spotify.exe", Status::Paused),
            session_rank("Liner.exe", Status::Changing),
            session_rank("Spotify.exe", Status::Closed),
        ];
        assert!(ranks.windows(2).all(|pair| pair[0] < pair[1]), "{ranks:?}");
    }

    fn obs(status: Status, track: &str, position: i64) -> Observed {
        Observed { status, track: track.into(), position, updated: position }
    }

    #[test]
    fn acknowledgement_tracks_the_requested_state() {
        let playing = obs(Status::Playing, "a|b", 10);
        let paused = obs(Status::Paused, "a|b", 10);
        assert!(acknowledged(MediaCommand::Pause, &playing, &paused));
        assert!(!acknowledged(MediaCommand::Pause, &playing, &playing));
        assert!(acknowledged(MediaCommand::Play, &paused, &playing));
        assert!(!acknowledged(MediaCommand::Play, &paused, &paused));
        assert!(acknowledged(MediaCommand::TogglePlayPause, &playing, &paused));
        assert!(!acknowledged(MediaCommand::TogglePlayPause, &paused, &paused));
        assert!(acknowledged(MediaCommand::Next, &playing, &obs(Status::Playing, "c|d", 10)));
        assert!(acknowledged(MediaCommand::Previous, &playing, &obs(Status::Playing, "a|b", 0)));
        assert!(!acknowledged(MediaCommand::Next, &playing, &playing));
    }

    #[test]
    fn media_key_fallback_fires_only_when_unacknowledged() {
        use MediaCommand::*;
        // Acknowledged by the renderer: never double-fire.
        for command in [TogglePlayPause, Pause, Play, Next, Previous] {
            assert!(!needs_media_key(command, true, true, true, Status::Playing));
        }
        // Accepted but ignored for 250 ms.
        assert!(needs_media_key(Pause, true, true, false, Status::Playing));
        assert!(needs_media_key(Next, true, true, false, Status::Playing));
        assert!(needs_media_key(TogglePlayPause, true, true, false, Status::Paused));
        // Capability false / rejected.
        assert!(needs_media_key(Previous, false, false, false, Status::Playing));
        assert!(needs_media_key(Play, true, false, false, Status::Paused));
        // The play/pause key toggles: never send it when already in the requested state.
        assert!(!needs_media_key(Pause, false, false, false, Status::Paused));
        assert!(!needs_media_key(Play, false, false, false, Status::Playing));
    }

    #[test]
    fn media_keys_map_to_commands() {
        assert_eq!(media_key_for(MediaCommand::TogglePlayPause), VK_MEDIA_PLAY_PAUSE);
        assert_eq!(media_key_for(MediaCommand::Pause), VK_MEDIA_PLAY_PAUSE);
        assert_eq!(media_key_for(MediaCommand::Play), VK_MEDIA_PLAY_PAUSE);
        assert_eq!(media_key_for(MediaCommand::Next), VK_MEDIA_NEXT_TRACK);
        assert_eq!(media_key_for(MediaCommand::Previous), VK_MEDIA_PREV_TRACK);
    }

    #[test]
    fn crossfade_metadata_falls_back_to_window_then_held() {
        let own = resolve_metadata(("Song", "Artist", "Album"), Some(("X".into(), "Y".into())), Some(("H", "I", "J")));
        assert_eq!(own, ("Song".into(), "Artist".into(), "Album".into()));

        let window = resolve_metadata(("", "", ""), Some(("Midnight City".into(), "M83".into())), Some(("H", "I", "J")));
        assert_eq!(window, ("Midnight City".into(), "M83".into(), String::new()));

        let window_no_artist = resolve_metadata(("  ", "Session Artist", ""), Some(("Intro".into(), String::new())), None);
        assert_eq!(window_no_artist, ("Intro".into(), "Session Artist".into(), String::new()));

        let held = resolve_metadata(("", "", ""), None, Some(("Held", "Artist", "Album")));
        assert_eq!(held, ("Held".into(), "Artist".into(), "Album".into()));

        let nothing = resolve_metadata(("", "", ""), None, None);
        assert_eq!(nothing.0, "");
    }
}
