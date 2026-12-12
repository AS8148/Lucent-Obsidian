//! App-specific actions for window previews. WinRT and UI Automation stay off the dock's UI thread.

use std::sync::mpsc::{self, Sender};

use lucent_core::win32::{apps_enum::{self, AppEntry}, media_smtc::{self, MediaCommand}};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as MediaManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern, IUIAutomationTogglePattern,
    ToggleState_On, TreeScope_Descendants, UIA_ButtonControlTypeId, UIA_ControlTypePropertyId, UIA_InvokePatternId,
    UIA_IsEnabledPropertyId, UIA_NamePropertyId, UIA_TogglePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
use winit::{event_loop::EventLoopProxy, window::WindowId};

use crate::UserEvent;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Previous,
    Play,
    Pause,
    Next,
    Mute,
    Unmute,
    Deafen,
    Undeafen,
    Disconnect,
}

impl Action {
    fn transport(self) -> Option<MediaCommand> {
        Some(match self {
            Self::Previous => MediaCommand::Previous,
            Self::Play => MediaCommand::Play,
            Self::Pause => MediaCommand::Pause,
            Self::Next => MediaCommand::Next,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Previous => "common.previous",
            Self::Play => "common.play",
            Self::Pause => "common.pause",
            Self::Next => "common.next",
            Self::Mute => "preview.micOff",
            Self::Unmute => "preview.micOn",
            Self::Deafen => "preview.deafen",
            Self::Undeafen => "preview.undeafen",
            Self::Disconnect => "net.disconnect",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Media { app: String, package: Option<String>, exe: Option<String>, windows: Vec<i64> },
    Discord { windows: Vec<i64> },
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

fn discord_exe(path: &str) -> bool {
    matches!(file_name(path).to_ascii_lowercase().as_str(), "discord.exe" | "discordcanary.exe" | "discordptb.exe" | "discorddevelopment.exe")
}

impl Target {
    pub fn for_app(app: &AppEntry) -> Option<Self> {
        let mut windows: Vec<_> = app.windows.iter().map(|w| w.hwnd).collect();
        windows.sort_unstable();
        if app.exe_path.as_deref().is_some_and(discord_exe) {
            return Some(Self::Discord { windows });
        }
        let package = [app.launch_path.as_deref(), Some(app.icon_key.as_str())].into_iter().flatten()
            .find_map(|s| s.to_ascii_lowercase().strip_prefix("shell:appsfolder\\").map(str::to_owned));
        let exe = app.exe_path.as_deref().map(str::to_ascii_lowercase);
        (package.is_some() || exe.is_some()).then(|| Self::Media {
            app: app.id.clone(), package, exe, windows,
        })
    }
}

fn browser_exe(path: &str) -> bool {
    matches!(file_name(path), "chrome.exe" | "msedge.exe" | "firefox.exe" | "brave.exe" | "opera.exe" | "vivaldi.exe" | "arc.exe")
}

fn media_matches(source: &str, package: Option<&str>, exe: Option<&str>, window_ids: &[String]) -> bool {
    let source = source.to_ascii_lowercase();
    if package == Some(source.as_str()) {
        return true;
    }
    let Some(exe) = exe else { return false };
    let name = file_name(exe);
    if name == "spotify.exe" && source.starts_with("spotifyab.spotifymusic_zpdnekdrzrea0!") {
        return true;
    }
    // Chromium can expose unrelated tabs with a shared app ID. Match app-specific IDs above.
    !browser_exe(exe) && (source == exe || source == name || window_ids.iter().any(|id| id.eq_ignore_ascii_case(&source)))
}

fn media_session(manager: &MediaManager, package: Option<&str>, exe: Option<&str>, windows: &[i64]) -> Option<Session> {
    // Desktop apps can register an explicit Windows identity instead of using their executable name.
    let window_ids = exe.filter(|exe| !browser_exe(exe)).map_or_else(Vec::new, |exe| {
        windows.iter().filter_map(|&raw| {
            let hwnd = HWND(raw as isize as *mut _);
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            // The window might have closed since the preview was drawn. Check its current owner.
            apps_enum::process_image_path(pid).filter(|path| path.eq_ignore_ascii_case(exe))?;
            apps_enum::window_aumid(hwnd)
        }).collect()
    });
    let mut matching = media_smtc::sessions(manager).into_iter().filter(|s| media_matches(&media_smtc::session_aumid(s), package, exe, &window_ids));
    let session = matching.next()?;
    // A window preview cannot distinguish two sessions with the same app identity.
    matching.next().is_none().then_some(session)
}

fn media_actions(session: &Session) -> Vec<Action> {
    let Ok(info) = session.GetPlaybackInfo() else { return Vec::new() };
    let Ok(c) = info.Controls() else { return Vec::new() };
    let playing = info.PlaybackStatus().ok() == Some(Status::Playing);
    let toggle = c.IsPlayPauseToggleEnabled().unwrap_or(false);
    let previous = c.IsPreviousEnabled().unwrap_or(false).then_some(Action::Previous);
    let play = if playing {
        (toggle || c.IsPauseEnabled().unwrap_or(false)).then_some(Action::Pause)
    } else {
        (toggle || c.IsPlayEnabled().unwrap_or(false)).then_some(Action::Play)
    };
    let next = c.IsNextEnabled().unwrap_or(false).then_some(Action::Next);
    [previous, play, next].into_iter().flatten().collect()
}

enum DiscordButton {
    Toggle(IUIAutomationTogglePattern),
    Invoke(IUIAutomationInvokePattern),
}

fn discord_label(label: &str) -> Option<Action> {
    Some(match label.trim().to_lowercase().as_str() {
        "mute" | "stummschalten" => Action::Mute,
        "unmute" | "stummschaltung aufheben" => Action::Unmute,
        "deafen" | "taubschalten" => Action::Deafen,
        "undeafen" | "taubschaltung aufheben" => Action::Undeafen,
        "disconnect" | "verbindung trennen" | "anruf beenden" => Action::Disconnect,
        _ => return None,
    })
}

fn discord_buttons(uia: &IUIAutomation, raw: i64) -> windows::core::Result<Vec<(Action, DiscordButton)>> {
    let hwnd = HWND(raw as isize as *mut _);
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if !apps_enum::process_image_path(pid).is_some_and(|path| discord_exe(&path)) {
        return Ok(Vec::new());
    }
    unsafe {
        let root = uia.ElementFromHandle(hwnd)?;
        let condition = uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_ButtonControlTypeId.0))?;
        let cache = uia.CreateCacheRequest()?;
        cache.AddProperty(UIA_NamePropertyId)?;
        cache.AddProperty(UIA_IsEnabledPropertyId)?;
        let elements = root.FindAllBuildCache(TreeScope_Descendants, &condition, &cache)?;
        let mut toggles: Vec<(Action, IUIAutomationTogglePattern)> = Vec::new();
        let mut hangup: Option<IUIAutomationElement> = None;
        let mut connected = false;
        for i in 0..elements.Length()? {
            let el = elements.GetElement(i)?;
            let Ok(name) = el.CachedName() else { continue };
            let name = name.to_string();
            let name_lower = name.to_lowercase();
            if name_lower.ends_with("voice connected") || name_lower.ends_with("sprachchat verbunden") || name_lower.ends_with("sprachverbindung hergestellt") {
                connected = true;
            }
            if !el.CachedIsEnabled().is_ok_and(|enabled| enabled.as_bool()) {
                continue;
            }
            match discord_label(&name) {
                Some(Action::Disconnect) if connected && toggles.is_empty() && hangup.is_none() => hangup = Some(el),
                Some(action @ (Action::Mute | Action::Unmute | Action::Deafen | Action::Undeafen)) => {
                    // Participant menus and the duplicate call buttons do not expose this personal toggle pattern.
                    if let Ok(toggle) = el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
                        toggles.push((action, toggle));
                    }
                }
                _ => {}
            }
        }
        if !connected {
            return Ok(Vec::new());
        }
        let mut buttons = Vec::new();
        for (off, on) in [(Action::Mute, Action::Unmute), (Action::Deafen, Action::Undeafen)] {
            let mut candidates = toggles.iter().filter(|(action, _)| *action == off || *action == on);
            if let Some((action, toggle)) = candidates.next() {
                if candidates.next().is_none() {
                    let state = toggle.CurrentToggleState().ok();
                    let action = if *action == on || state == Some(ToggleState_On) { on } else { off };
                    buttons.push((action, DiscordButton::Toggle(toggle.clone())));
                }
            }
        }
        if buttons.len() == 2 {
            if let Some(invoke) = hangup.and_then(|el| el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId).ok()) {
                buttons.push((Action::Disconnect, DiscordButton::Invoke(invoke)));
            }
        }
        Ok(buttons)
    }
}

pub struct Request {
    pub bar: WindowId,
    pub target: Target,
    pub action: Option<Action>,
}

pub fn start(proxy: EventLoopProxy<UserEvent>) -> Sender<Request> {
    let (tx, rx) = mpsc::channel::<Request>();
    let _ = std::thread::Builder::new().name("lucent-preview-actions".into()).spawn(move || {
        let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        let mut media = None;
        let mut uia = None;
        while let Ok(Request { bar, target, action }) = rx.recv() {
            let (actions, result) = match &target {
                Target::Media { package, exe, windows, .. } => {
                    if media.is_none() {
                        media = MediaManager::RequestAsync().and_then(|op| op.join()).ok();
                    }
                    let session = media.as_ref().and_then(|m| media_session(m, package.as_deref(), exe.as_deref(), windows));
                    let result = action.map(|a| {
                        session.as_ref().is_some_and(|s| a.transport().is_some_and(|cmd| {
                            let actions = media_actions(s);
                            actions.contains(&a) && (media_smtc::try_transport(s, cmd)
                                || (matches!(cmd, MediaCommand::Play | MediaCommand::Pause)
                                    && media_actions(s).contains(&a)
                                    && media_smtc::try_transport(s, MediaCommand::TogglePlayPause)))
                        }))
                    });
                    (session.as_ref().map(media_actions).unwrap_or_default(), result)
                }
                Target::Discord { windows } => {
                    if uia.is_none() {
                        uia = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }.ok();
                    }
                    let buttons = uia.as_ref().and_then(|uia| {
                        let mut calls = windows.iter().filter_map(|&hwnd| discord_buttons(uia, hwnd).ok().filter(|buttons| !buttons.is_empty()));
                        let buttons = calls.next()?;
                        calls.next().is_none().then_some(buttons)
                    }).unwrap_or_default();
                    let result = action.map(|a| {
                        buttons.iter().find(|(kind, _)| *kind == a).is_some_and(|(_, button)| unsafe {
                            match button {
                                DiscordButton::Toggle(toggle) => toggle.Toggle().is_ok(),
                                DiscordButton::Invoke(invoke) => invoke.Invoke().is_ok(),
                            }
                        })
                    });
                    (buttons.into_iter().map(|(action, _)| action).collect(), result)
                }
            };
            if proxy.send_event(UserEvent::PreviewActions { bar, target, actions, result }).is_err() {
                break;
            }
        }
        drop(uia);
        drop(media);
        if initialized {
            unsafe { CoUninitialize() };
        }
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spotify_sessions_match_without_targeting_the_current_browser_tab() {
        let spotify = r"c:\spotify\spotify.exe";
        assert!(media_matches("Spotify.exe", None, Some(spotify), &[]));
        assert!(media_matches("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify", None, Some(spotify), &[]));
        assert!(!media_matches(r"c:\other\spotify.exe", None, Some(spotify), &[]));
        assert!(!media_matches("chrome.exe", None, Some(r"c:\chrome.exe"), &[]));
        assert!(media_matches("MSEdge._crx_123", Some("msedge._crx_123"), Some(r"c:\msedge.exe"), &[]));
    }

    #[test]
    fn desktop_window_ids_allow_media_matching_without_adopting_browser_tabs() {
        let reported = "Vendor.DesktopPlayer";
        let ids = [reported.to_string()];
        assert!(media_matches(reported, None, Some(r"c:\player.exe"), &ids));
        assert!(!media_matches("Other.DesktopPlayer", None, Some(r"c:\player.exe"), &ids));
        assert!(!media_matches(reported, None, Some(r"c:\chrome.exe"), &ids));
    }

    #[test]
    #[ignore = "requires a running Spotify session and a Discord call; read-only"]
    fn reads_controls_from_running_apps() {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
        }
        let uia: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }.unwrap();
        let media = MediaManager::RequestAsync().and_then(|op| op.join()).unwrap();
        let mut discord = Vec::new();
        let mut spotify = Vec::new();
        for app in apps_enum::list_apps().into_iter().filter(|a| !a.windows.is_empty()) {
            match Target::for_app(&app) {
                Some(Target::Discord { windows }) => {
                    for hwnd in windows {
                        discord.extend(discord_buttons(&uia, hwnd).unwrap().into_iter().map(|(action, _)| action));
                    }
                }
                Some(Target::Media { package, exe, windows, .. }) if exe.as_deref().is_some_and(|path| file_name(path) == "spotify.exe") => {
                    spotify.extend(media_session(&media, package.as_deref(), exe.as_deref(), &windows).iter().flat_map(media_actions));
                }
                _ => {}
            }
        }
        drop(uia);
        drop(media);
        unsafe { CoUninitialize() };
        eprintln!("Discord actions: {discord:?}; Spotify actions: {spotify:?}");
        assert!(discord.contains(&Action::Disconnect));
        assert!(discord.contains(&Action::Mute) || discord.contains(&Action::Unmute));
        assert!(discord.contains(&Action::Deafen) || discord.contains(&Action::Undeafen));
        assert!(spotify.contains(&Action::Play) || spotify.contains(&Action::Pause));
    }
}
