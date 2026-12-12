//! « Notifications » widget: what Windows' notification center holds, through the public `UserNotificationListener`.
//! Windows asks for consent (Settings › Privacy › Notifications); refused, `Center::access` is false and nothing is read.
//! Kept in memory only, never logged.

use serde::Serialize;
use windows::UI::Notifications::Management::{UserNotificationListener, UserNotificationListenerAccessStatus as Access};
use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds, UserNotification};

use super::bluetooth::with_com;

/// The most recent ones, as many as a list is read for.
const MAX: usize = 50;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Note {
    pub id: u32,
    pub app: String,
    /// AppUserModelId: opens the app, and its icon key.
    pub aumid: String,
    pub title: String,
    pub body: String,
    /// Unix ms.
    pub at: i64,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Center {
    pub access: bool,
    pub notes: Vec<Note>,
}

/// WinRT `DateTime` (100 ns since 1601) -> Unix ms.
fn unix_ms(universal: i64) -> i64 {
    universal / 10_000 - 11_644_473_600_000
}

/// First line = title, the others = body, as the toast shows them.
fn split(mut texts: Vec<String>) -> (String, String) {
    texts.retain(|t| !t.trim().is_empty());
    if texts.is_empty() {
        return Default::default();
    }
    let title = texts.remove(0);
    (title, texts.join("\n"))
}

fn note(n: &UserNotification) -> windows::core::Result<Note> {
    let texts = (|| -> windows::core::Result<Vec<String>> {
        let binding = n.Notification()?.Visual()?.GetBinding(&KnownNotificationBindings::ToastGeneric()?)?;
        binding.GetTextElements()?.into_iter().map(|t| Ok(t.Text()?.to_string())).collect()
    })()
    .unwrap_or_default();
    let (title, body) = split(texts);
    // Some desktop apps have no app info: the notification is listed without a name or icon.
    let app = n.AppInfo().ok();
    let name = app.as_ref().and_then(|a| a.DisplayInfo().ok()?.DisplayName().ok()).map(|s| s.to_string()).unwrap_or_default();
    let aumid = app.and_then(|a| a.AppUserModelId().ok()).map(|s| s.to_string()).unwrap_or_default();
    Ok(Note { id: n.Id()?, app: name, aumid, title, body, at: unix_ms(n.CreationTime()?.UniversalTime) })
}

fn allowed(l: &UserNotificationListener) -> windows::core::Result<bool> {
    Ok(match l.GetAccessStatus()? {
        Access::Unspecified => l.RequestAccessAsync()?.join()? == Access::Allowed,
        s => s == Access::Allowed,
    })
}

/// Newest first.
pub fn list() -> Center {
    with_com(|| {
        let l = UserNotificationListener::Current()?;
        if !allowed(&l)? {
            return Ok(Center::default());
        }
        let mut notes: Vec<Note> = l.GetNotificationsAsync(NotificationKinds::Toast)?.join()?.into_iter().filter_map(|n| note(&n).ok()).filter(|n| !(n.title.is_empty() && n.app.is_empty())).collect();
        notes.sort_by_key(|n| std::cmp::Reverse((n.at, n.id)));
        notes.truncate(MAX);
        Ok(Center { access: true, notes })
    })
    .unwrap_or_default()
}

pub fn dismiss(id: u32) -> Result<(), String> {
    with_com(|| UserNotificationListener::Current()?.RemoveNotification(id))
}

pub fn clear() -> Result<(), String> {
    // `ClearNotifications()` fails with 0x80070490 («Element not found») on Windows 11 26300 even with
    // notification access granted, while `RemoveNotification` on the same listener works: remove them one by one.
    with_com(|| {
        let l = UserNotificationListener::Current()?;
        for n in l.GetNotificationsAsync(NotificationKinds::Toast)?.join()?.into_iter() {
            if let Ok(id) = n.Id() {
                let _ = l.RemoveNotification(id);
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toast_lines_and_times_are_read() {
        let s = |v: &[&str]| split(v.iter().map(|t| t.to_string()).collect());
        assert_eq!(s(&["Ann", "", "Hi", "there"]), ("Ann".into(), "Hi\nthere".into()));
        assert_eq!(s(&[" "]), (String::new(), String::new()));
        assert_eq!(unix_ms(116_444_736_000_000_000), 0);
    }

    /// Live: counts only, the content stays private.
    #[test]
    #[ignore]
    fn live_list() {
        let t = std::time::Instant::now();
        let c = list();
        println!("access {} · {} notifications · {:?}", c.access, c.notes.len(), t.elapsed());
    }
}
