//! Windows jump lists (right click on a taskbar button): the tasks and lists an app registers (« New private window »,
//! « Most visited ») and the files it opened last. Windows keeps the registered ones in
//! `Recent\CustomDestinations\<hash of the app's AUMID>.customDestinations-ms`; the files come from
//! `IApplicationDocumentLists`. Read only.

use std::path::Path;

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistStream, IStream, STREAM_SEEK_CUR};
use windows::Win32::UI::Shell::Common::IObjectArray;
use windows::Win32::UI::Shell::PropertiesSystem::{GPS_DEFAULT, IPropertyStore, SHGetPropertyStoreFromParsingName};
use windows::Win32::UI::Shell::{ADLT_RECENT, ApplicationDocumentLists, IApplicationDocumentLists, IShellItem, IShellLinkW, SHCreateMemStream, SHLoadIndirectString, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY, ShellLink};
use windows::core::{GUID, Interface, PCWSTR};

use super::apps_enum::{self, APPS_FOLDER_PREFIX};
use super::{from_wide, wide};

/// One row: what it is called and what it runs. `recent`: a file, opened with the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub title: String,
    pub file: String,
    pub args: String,
    pub recent: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// A list the app named itself.
    Named(String),
    /// Files it opened last.
    Recent,
    Tasks,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub kind: Kind,
    pub items: Vec<Item>,
}

/// The file name Windows gives an app's list: CRC-64 of its upper case AUMID in UTF-16.
fn file_stem(aumid: &str) -> String {
    const POLY: u64 = 0x92C6_4265_D321_39A4;
    let mut crc = u64::MAX;
    for unit in aumid.to_uppercase().encode_utf16() {
        for byte in unit.to_le_bytes() {
            crc ^= byte as u64;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ POLY } else { crc >> 1 };
            }
        }
    }
    format!("{crc:x}")
}

/// `C:\Windows\System32\Taskmgr.exe` -> `{1AC14E77-…}\Taskmgr.exe`: the AUMID Windows makes up for a program that sets none.
fn implicit_aumid(exe: &str) -> String {
    let folders = [
        ("SystemRoot", r"\System32", "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}"),
        ("SystemRoot", "", "{F38BF404-1D43-42F2-9305-67DE0B28FC23}"),
        ("ProgramW6432", "", "{6D809377-6AF0-444B-8957-A3773F02200E}"),
        ("ProgramFiles(x86)", "", "{7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E}"),
    ];
    for (var, sub, guid) in folders {
        let Ok(root) = std::env::var(var) else { continue };
        let root = format!(r"{root}{sub}\");
        if exe.get(..root.len()).is_some_and(|p| p.eq_ignore_ascii_case(&root)) {
            return format!(r"{guid}\{}", &exe[root.len()..]);
        }
    }
    exe.to_string()
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let out = self.bytes.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(out)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
}

const FOOTER: u32 = 0xBABF_FBAB;

/// What one category is, and how many entries follow (None after a known list: Windows fills it itself).
fn category(r: &mut Reader) -> Option<(Kind, u32)> {
    match r.u32()? {
        0 => {
            let chars = u16::from_le_bytes(r.take(2)?.try_into().ok()?) as usize;
            let name: Vec<u16> = r.take(chars * 2)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            Some((Kind::Named(String::from_utf16_lossy(&name)), r.u32()?))
        }
        1 => {
            r.u32()?;
            Some((Kind::Recent, 0))
        }
        2 => Some((Kind::Tasks, r.u32()?)),
        _ => None,
    }
}

/// A whole list file. `link`: reads one shell link at the start of the bytes and says how long it is.
fn parse(bytes: &[u8], mut link: impl FnMut(&[u8]) -> Option<(Option<Item>, usize)>) -> Vec<Group> {
    const SHELL_LINK: [u8; 16] = [0x01, 0x14, 0x02, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46];
    let mut r = Reader { bytes, at: 0 };
    let mut out = Vec::new();
    let (Some(2), Some(count), Some(_)) = (r.u32(), r.u32(), r.u32()) else { return out };
    for _ in 0..count.min(16) {
        let Some((kind, entries)) = category(&mut r) else { break };
        let mut group = Group { kind, items: Vec::new() };
        for _ in 0..entries {
            // Anything but a shell link: its length is unknown, nothing after it can be read.
            let item = (r.take(16) == Some(&SHELL_LINK)).then(|| link(&bytes[r.at..])).flatten();
            let Some((item, len)) = item else {
                out.push(group);
                return out;
            };
            r.at += len;
            group.items.extend(item);
        }
        out.push(group);
        if r.u32() != Some(FOOTER) {
            break;
        }
    }
    out
}

const TITLE: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9), pid: 2 };
const LINK_ARGUMENTS: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x436f2667_14e2_4feb_b30a_146c53b5b674), pid: 100 };
const APP_ID: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 5 };

fn property(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    unsafe {
        let value = store.GetValue(key).ok()?;
        let text = PropVariantToStringAlloc(&value).ok()?;
        let out = text.to_string().ok();
        CoTaskMemFree(Some(text.0 as *const core::ffi::c_void));
        out.filter(|s| !s.is_empty())
    }
}

/// `@C:\Windows\System32\shell32.dll,-1234` -> its text.
fn plain(text: String) -> String {
    if !text.starts_with('@') {
        return text;
    }
    let mut buf = [0u16; 260];
    let source = wide(&text);
    match unsafe { SHLoadIndirectString(PCWSTR(source.as_ptr()), &mut buf, None) } {
        Ok(()) => from_wide(&buf),
        Err(_) => String::new(),
    }
}

/// The shell link at the start of `bytes` and its length. A separator or a link with no name gives no item.
fn read_link(bytes: &[u8]) -> Option<(Option<Item>, usize)> {
    unsafe {
        let stream: IStream = SHCreateMemStream(Some(bytes))?;
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistStream>().ok()?.Load(&stream).ok()?;
        let mut len = 0u64;
        stream.Seek(0, STREAM_SEEK_CUR, Some(&mut len)).ok()?;
        Some((link_item(&link), len as usize))
    }
}

fn link_item(link: &IShellLinkW) -> Option<Item> {
    let store: IPropertyStore = link.cast().ok()?;
    let title = plain(property(&store, &TITLE)?);
    let mut path = [0u16; 1024];
    let _ = unsafe { link.GetPath(&mut path, std::ptr::null_mut(), 0) };
    let mut file = from_wide(&path);
    if file.is_empty() {
        file = target_name(link)?;
    }
    let args = property(&store, &LINK_ARGUMENTS).unwrap_or_default();
    (!title.trim().is_empty()).then(|| Item { title: title.trim().to_string(), file, args, recent: false })
}

/// A link to something that is not a file (a Store app): its shell name.
fn target_name(link: &IShellLinkW) -> Option<String> {
    use windows::Win32::UI::Shell::{ILFree, SHCreateItemFromIDList, SIGDN_DESKTOPABSOLUTEPARSING};
    unsafe {
        let pidl = link.GetIDList().ok()?;
        if pidl.is_null() {
            return None;
        }
        let item = SHCreateItemFromIDList::<IShellItem>(pidl).ok();
        ILFree(Some(pidl));
        apps_enum::shell_display_name(&item?, SIGDN_DESKTOPABSOLUTEPARSING)
    }
}

/// The last files `aumid` opened (Windows' own setting for recent items empties it).
fn recent(aumid: &str, max: u32) -> Vec<Item> {
    let list = || unsafe {
        let lists: IApplicationDocumentLists = CoCreateInstance(&ApplicationDocumentLists, None, CLSCTX_INPROC_SERVER).ok()?;
        let id = wide(aumid);
        lists.SetAppID(PCWSTR(id.as_ptr())).ok()?;
        let array: IObjectArray = lists.GetList(ADLT_RECENT, max).ok()?;
        let count = array.GetCount().ok()?;
        Some((0..count).filter_map(|i| {
            if let Ok(item) = array.GetAt::<IShellItem>(i) {
                let title = apps_enum::shell_display_name(&item, SIGDN_NORMALDISPLAY)?;
                let file = apps_enum::shell_display_name(&item, SIGDN_FILESYSPATH)?;
                return Some(Item { title, file, args: String::new(), recent: true });
            }
            array.GetAt::<IShellLinkW>(i).ok().and_then(|l| link_item(&l))
        }).collect())
    };
    list().unwrap_or_default()
}

/// AUMIDs `target` (a pin, an exe or an AppsFolder entry) may have registered its list under.
fn aumids(target: &str, exe: Option<&str>, window: Option<isize>) -> Vec<String> {
    let mut out = Vec::new();
    out.extend(window.and_then(|h| apps_enum::window_aumid(windows::Win32::Foundation::HWND(h as *mut core::ffi::c_void))));
    out.extend(target.strip_prefix(APPS_FOLDER_PREFIX).map(str::to_string));
    if Path::new(target).extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
        let file = wide(target);
        let store = unsafe { SHGetPropertyStoreFromParsingName::<_, _, IPropertyStore>(PCWSTR(file.as_ptr()), None, GPS_DEFAULT) };
        out.extend(store.ok().and_then(|s| property(&s, &APP_ID)));
    }
    out.extend(exe.map(implicit_aumid));
    let mut seen = std::collections::HashSet::new();
    out.retain(|id| seen.insert(id.to_lowercase()));
    out
}

/// Windows' own switch « Show recently opened items in Start, Jump Lists… »: off, only an app's tasks are shown.
fn shows_recent() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;
    let (mut on, mut size) = (1u32, 4u32);
    let read = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced"), w!("Start_TrackDocs"), RRF_RT_REG_DWORD, None, Some(&mut on as *mut u32 as *mut _), Some(&mut size))
    };
    read.is_err() || on != 0
}

/// The jump list of an app, as its taskbar button would show it. Empty when it has none. Blocking.
pub fn read(target: &str, exe: Option<&str>, window: Option<isize>) -> Vec<Group> {
    const RECENT: u32 = 6;
    let (target, exe) = (target.to_string(), exe.map(str::to_string));
    apps_enum::with_com(move || {
        let folder = std::env::var_os("APPDATA").map(|d| Path::new(&d).join(r"Microsoft\Windows\Recent\CustomDestinations"));
        let ids = aumids(&target, exe.as_deref(), window);
        let files = || ids.iter().map(|id| recent(id, RECENT)).find(|l| !l.is_empty()).unwrap_or_default();
        let custom = ids.iter().find_map(|id| std::fs::read(folder.as_ref()?.join(format!("{}.customDestinations-ms", file_stem(id)))).ok());
        let mut groups = match custom {
            Some(bytes) => parse(&bytes, read_link),
            None => vec![Group { kind: Kind::Recent, items: Vec::new() }],
        };
        if !shows_recent() {
            groups.retain(|g| g.kind == Kind::Tasks);
        }
        for g in groups.iter_mut().filter(|g| g.kind == Kind::Recent) {
            g.items = files();
        }
        groups.retain(|g| !g.items.is_empty());
        groups
    })
    .unwrap_or_default()
}

/// Run a row, as a click on it in the taskbar's own list does. `target`: what the app's icon launches.
pub fn open(target: &str, item: &Item) -> Result<(), String> {
    if item.recent {
        return apps_enum::open_files_with(target, vec![item.file.clone()]).or_else(|_| apps_enum::shell_open(&item.file, None));
    }
    apps_enum::launch_with(target, &item.file, &item.args)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A list file: header, then categories already in bytes. Links are read by a stand-in: one byte of length, then text.
    fn file(categories: &[Vec<u8>]) -> Vec<u8> {
        let mut out: Vec<u8> = [2u32, categories.len() as u32, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
        for c in categories {
            out.extend(c);
            out.extend(FOOTER.to_le_bytes());
        }
        out
    }

    fn entries(names: &[&str]) -> Vec<u8> {
        let mut out = (names.len() as u32).to_le_bytes().to_vec();
        for n in names {
            out.extend([0x01, 0x14, 0x02, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
            out.push(n.len() as u8);
            out.extend(n.bytes());
        }
        out
    }

    fn stand_in(bytes: &[u8]) -> Option<(Option<Item>, usize)> {
        let len = *bytes.first()? as usize;
        let title = String::from_utf8(bytes.get(1..1 + len)?.to_vec()).ok()?;
        // « - » stands for a separator.
        Some(((title != "-").then(|| Item { title, file: "app.exe".into(), args: String::new(), recent: false }), 1 + len))
    }

    fn names(groups: &[Group]) -> Vec<(Kind, Vec<&str>)> {
        groups.iter().map(|g| (g.kind.clone(), g.items.iter().map(|i| i.title.as_str()).collect())).collect()
    }

    #[test]
    fn a_list_file_gives_its_lists_tasks_and_place_for_recent_files() {
        let named: Vec<u8> = [0u32.to_le_bytes().to_vec(), 4u16.to_le_bytes().to_vec(), "Most".encode_utf16().flat_map(u16::to_le_bytes).collect(), entries(&["Page"])].concat();
        let recent: Vec<u8> = [1u32, 2].iter().flat_map(|v| v.to_le_bytes()).collect();
        let tasks: Vec<u8> = [2u32.to_le_bytes().to_vec(), entries(&["New window", "-", "Private"])].concat();
        let whole = file(&[named, recent, tasks]);
        let expected = vec![(Kind::Named("Most".into()), vec!["Page"]), (Kind::Recent, vec![]), (Kind::Tasks, vec!["New window", "Private"])];
        assert_eq!(names(&parse(&whole, stand_in)), expected);
        // A file cut anywhere, or not a list at all, never panics and keeps what was whole.
        for end in 0..whole.len() {
            assert!(parse(&whole[..end], stand_in).len() <= 3);
        }
        assert!(parse(b"PK\x03\x04 something else entirely", stand_in).is_empty());
    }

    #[test]
    fn a_program_without_an_id_gets_the_one_windows_makes_up() {
        let root = std::env::var("SystemRoot").unwrap();
        assert_eq!(implicit_aumid(&format!(r"{root}\System32\Taskmgr.exe")), r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\Taskmgr.exe");
        assert_eq!(implicit_aumid(&format!(r"{root}\notepad.exe")), r"{F38BF404-1D43-42F2-9305-67DE0B28FC23}\notepad.exe");
        assert_eq!(implicit_aumid(r"D:\Tools\app.exe"), r"D:\Tools\app.exe");
    }

    #[test]
    fn list_files_are_named_after_the_app_id() {
        assert_eq!(file_stem("Chrome"), "5d696d521de238c3");
        assert_eq!(file_stem("microsoft.windows.explorer"), "f01b4d95cf55d32a");
    }

    /// Live: prints the lists of the apps open on this PC.
    #[test]
    #[ignore]
    fn live_jump_lists() {
        for w in apps_enum::enumerate_windows() {
            let target = w.aumid.as_ref().map_or(w.exe.clone(), |a| format!("{APPS_FOLDER_PREFIX}{a}"));
            println!("== {target}");
            for g in read(&target, Some(&w.exe), Some(w.hwnd.0 as isize)) {
                println!("  {:?}", g.kind);
                for i in g.items {
                    println!("    {} -> {} [{}]", i.title.chars().take(24).collect::<String>(), i.file, i.args.chars().take(60).collect::<String>());
                }
            }
        }
        for id in ["Chrome", "MSEdge", "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App", "Microsoft.VisualStudioCode", "Valve.Steam.Client"] {
            println!("== {id}");
            for g in read(&format!("{APPS_FOLDER_PREFIX}{id}"), None, None) {
                println!("  {:?} {}", g.kind, g.items.len());
                for i in g.items.iter().take(4) {
                    println!("    {} -> {} [{}]", i.title.chars().take(24).collect::<String>(), i.file, i.args.chars().take(60).collect::<String>());
                }
            }
        }
    }
}
