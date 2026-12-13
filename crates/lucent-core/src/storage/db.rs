//! Local-first SQLite store at `%APPDATA%\lucent\lucent.db`.

use std::path::PathBuf;

use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

pub struct Db {
    conn: Mutex<Connection>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Todo {
    pub id: i64,
    pub list_id: String,
    pub text: String,
    pub done: bool,
    pub position: i64,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenTimeApp {
    pub app: String,
    pub domain: Option<String>,
    pub seconds: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenTimeDay {
    pub day: String,
    pub total_seconds: i64,
    pub hourly: Vec<i64>,
    pub top_apps: Vec<ScreenTimeApp>,
}

/// `%APPDATA%` folder name; lucent-obsidian sets its own (`set_data_folder`) so it never shares Lucent's settings.
/// The taskbar state, appbars and exit.log keep their shared `lucent` paths: both apps must agree on the original taskbar.
static FOLDER: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// Call first thing in `main`, before anything reads `data_dir`. On the first run the folder starts as a copy of
/// `%APPDATA%\lucent-optimized` (its former name), else `%APPDATA%\lucent` (settings, layout, pins, media), so the separate profile begins where Lucent was.
pub fn set_data_folder(name: &'static str) {
    if FOLDER.set(name).is_err() {
        return;
    }
    let base = appdata();
    let to = base.join(name);
    if to.exists() {
        return;
    }
    if let Some(from) = first_profile(&base) {
        let _ = copy_dir(&from, &to);
    }
}

/// The profile a new data folder starts from: the app's former name, else Lucent's.
fn first_profile(base: &std::path::Path) -> Option<PathBuf> {
    ["lucent-optimized", "lucent"].into_iter().map(|n| base.join(n)).find(|p| p.is_dir())
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_str(), Some("taskbar_state.json" | "exit.log" | "appbars.json")) {
            continue;
        }
        if entry.file_type()?.is_dir() {
            let _ = copy_dir(&entry.path(), &to.join(&name));
        } else {
            // One file held by another program (antivirus, an icon being read) must not cost the settings after it.
            let _ = std::fs::copy(entry.path(), to.join(&name));
        }
    }
    Ok(())
}

fn appdata() -> PathBuf {
    std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

pub fn data_dir() -> PathBuf {
    appdata().join(FOLDER.get().copied().unwrap_or("lucent"))
}

/// Former names, newest first: (`%APPDATA%` folder = db file stem, WebView2 identifier).
const LEGACY: [(&str, &str); 2] = [("wingloss", "com.wingloss.app"), ("winglass", "com.winglass.app")];

/// The newest former name that left a data folder in `appdata`: WinGloss, then WinGlass.
fn legacy_source(appdata: &std::path::Path) -> Option<(&'static str, &'static str)> {
    LEGACY.into_iter().find(|(name, _)| appdata.join(name).is_dir())
}

/// WinGloss / WinGlass -> Lucent, on the first Lucent start: copies `%APPDATA%\wingloss` (else `%APPDATA%\winglass`:
/// the db with settings, dock layout and pinned apps, image-frame and Start-button media, recipes, icon cache, taskbar
/// state) to `%APPDATA%\lucent`, and that same generation's WebView2 localStorage (widget state) to the new identifier's
/// profile. Runs before anything creates either target; never overwrites them. The old folders stay as a backup.
pub fn migrate_legacy_data() {
    let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) else { return };
    let Some((name, identifier)) = legacy_source(&appdata) else { return };
    if let Err(err) = migrate_dir(&appdata.join(name), &data_dir()) {
        eprintln!("[lucent] could not copy the {name} data: {err}");
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        let storage: PathBuf = ["EBWebView", "Default", "Local Storage"].iter().collect();
        if let Err(err) = migrate_dir(&local.join(identifier).join(&storage), &local.join("com.ayoubyone.lucent").join(&storage)) {
            eprintln!("[lucent] could not copy the {name} localStorage: {err}");
        }
    }
}

/// Copies `old` to `new` when `new` does not exist yet, renaming `wingloss.db` / `winglass.db` (and their WAL) to
/// `lucent.db`. The copy lands in a sibling folder first, so an interrupted run is redone rather than leaving half the data.
fn migrate_dir(old: &std::path::Path, new: &std::path::Path) -> std::io::Result<bool> {
    if new.exists() || !old.is_dir() {
        return Ok(false);
    }
    let partial = new.with_extension("migrating");
    let _ = std::fs::remove_dir_all(&partial);
    copy_tree(old, &partial)?;
    for (stem, _) in LEGACY {
        for suffix in ["", "-wal", "-shm"] {
            let (db, target) = (partial.join(format!("{stem}.db{suffix}")), partial.join(format!("lucent.db{suffix}")));
            if db.exists() && !target.exists() {
                std::fs::rename(db, target)?;
            }
        }
    }
    // Windows refuses to rename a folder while anything holds a file in it, typically the antivirus scanning the
    // fresh copy (seen live: "Access denied"). Retry for a few seconds, then copy into place rather than start empty.
    for _ in 0..20 {
        match std::fs::rename(&partial, new) {
            Ok(()) => return Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => std::thread::sleep(std::time::Duration::from_millis(250)),
            Err(err) => return Err(err),
        }
    }
    copy_tree(&partial, new)?;
    let _ = std::fs::remove_dir_all(&partial);
    Ok(true)
}

fn copy_tree(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

const SCHEMA: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
CREATE TABLE IF NOT EXISTS kv (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS notes (
    note_id    TEXT PRIMARY KEY,
    content    TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS todos (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    list_id    TEXT NOT NULL,
    text       TEXT NOT NULL,
    done       INTEGER NOT NULL DEFAULT 0,
    position   INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS todos_list ON todos(list_id, position);
CREATE TABLE IF NOT EXISTS screen_time (
    day     TEXT NOT NULL,
    hour    INTEGER NOT NULL,
    app     TEXT NOT NULL,
    domain  TEXT NOT NULL DEFAULT '',
    seconds INTEGER NOT NULL,
    PRIMARY KEY (day, hour, app, domain)
);
CREATE TABLE IF NOT EXISTS secrets (
    name       TEXT PRIMARY KEY,
    blob       TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
"#;

/// Copies every row a table scan can read into a fresh file, then swaps it in; the damaged file stays beside it as
/// `lucent.db.damaged-<time>`. Rows only the broken index still knew are lost (they were unreadable anyway).
// shortcut: a table whose scan itself fails midway is skipped whole; copy row by row if that is ever seen.
fn rebuild(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let fresh = path.with_extension("db.rebuild");
    let _ = std::fs::remove_file(&fresh);
    {
        let conn = Connection::open(&fresh)?;
        conn.execute_batch(SCHEMA)?;
        conn.execute("ATTACH ?1 AS old", params![path.to_string_lossy()])?;
        // `WHERE` turns off SQLite's bulk-copy shortcut, which would copy the broken index pages along.
        for table in ["kv", "notes", "todos", "screen_time", "secrets"] {
            if let Err(err) = conn.execute(&format!("INSERT OR IGNORE INTO main.{table} SELECT * FROM old.{table} NOT INDEXED WHERE true"), []) {
                eprintln!("[lucent] {table} could not be recovered: {err}");
            }
        }
        conn.execute_batch("DETACH old")?;
    }
    let with = |p: &std::path::Path, suffix: &str| {
        let mut s = p.as_os_str().to_owned();
        s.push(suffix);
        PathBuf::from(s)
    };
    let damaged = with(path, &format!(".damaged-{}", now_ts()));
    // The old WAL must leave with its db: replayed onto the fresh file it would corrupt it again.
    for suffix in ["-wal", "-shm"] {
        if with(path, suffix).exists() {
            std::fs::rename(with(path, suffix), with(&damaged, suffix))?;
        }
    }
    if let Err(err) = std::fs::rename(path, &damaged) {
        for suffix in ["-wal", "-shm"] {
            let _ = std::fs::rename(with(&damaged, suffix), with(path, suffix));
        }
        return Err(err.into());
    }
    std::fs::rename(&fresh, path)?;
    Ok(())
}

fn now_ts() -> i64 {
    chrono::Utc::now().timestamp()
}

impl Db {
    pub fn open() -> rusqlite::Result<Db> {
        let dir = data_dir();
        let _ = std::fs::create_dir_all(&dir);
        Self::open_file(&dir.join("lucent.db"))
    }

    /// A damaged file (seen live: a WinGlass db whose kv tree was out of order) could not be read or written by key,
    /// so settings silently never loaded nor saved. It is rebuilt from every row a table scan still reads.
    pub(crate) fn open_file(path: &std::path::Path) -> rusqlite::Result<Db> {
        let mut conn = Connection::open(path)?;
        let healthy = conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0)).is_ok_and(|s| s == "ok");
        if !healthy {
            drop(conn);
            if let Err(err) = rebuild(path) {
                eprintln!("[lucent] could not rebuild the damaged database: {err}");
            }
            conn = Connection::open(path)?;
        }
        conn.execute_batch(SCHEMA)?;
        Ok(Db { conn: Mutex::new(conn) })
    }

    // ---------- key/value ----------

    pub fn kv_get(&self, key: &str) -> Option<String> {
        let conn = self.conn.lock();
        conn.query_row("SELECT value FROM kv WHERE key = ?1", params![key], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }

    pub fn kv_set(&self, key: &str, value: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock();
        Self::write_kv(&conn, key, value)?;
        Ok(())
    }

    /// Store related values as one change, so a failed write cannot leave only part of a setup applied.
    pub fn kv_set_many(&self, entries: &[(&str, String)]) -> rusqlite::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        for (key, value) in entries {
            Self::write_kv(&tx, key, value)?;
        }
        tx.commit()
    }

    /// Reads all key/value entries whose key starts with `prefix` in lexicographic order.
    pub fn kv_prefix(&self, prefix: &str) -> Vec<(String, String)> {
        let conn = self.conn.lock();
        let pattern = format!("{prefix}%");
        let Ok(mut stmt) = conn.prepare("SELECT key, value FROM kv WHERE key LIKE ?1 ORDER BY key") else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map(params![pattern], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) else {
            return Vec::new();
        };
        rows.filter_map(Result::ok).collect()
    }

    /// Creates a self-contained SQLite backup snapshot at `dest` using `VACUUM INTO`.
    pub fn backup_to(&self, dest: &std::path::Path) -> rusqlite::Result<()> {
        if dest.exists() {
            let _ = std::fs::remove_file(dest);
        }
        if let Some(parent) = dest.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = self.conn.lock();
        conn.execute("VACUUM INTO ?1", params![dest.to_string_lossy().as_ref()])?;
        Ok(())
    }

    fn write_kv(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<usize> {
        conn.execute(
            "INSERT INTO kv(key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key, value, now_ts()],
        )
    }

    // ---------- notes ----------

    pub fn get_note(&self, note_id: &str) -> String {
        let conn = self.conn.lock();
        conn.query_row("SELECT content FROM notes WHERE note_id = ?1", params![note_id], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    pub fn save_note(&self, note_id: &str, content: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO notes(note_id, content, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(note_id) DO UPDATE SET content = excluded.content, updated_at = excluded.updated_at",
            params![note_id, content, now_ts()],
        )?;
        Ok(())
    }

    // ---------- todos ----------

    pub fn list_todos(&self, list_id: &str) -> rusqlite::Result<Vec<Todo>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, list_id, text, done, position, created_at FROM todos
             WHERE list_id = ?1 ORDER BY done ASC, position ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![list_id], |r| {
            Ok(Todo {
                id: r.get(0)?,
                list_id: r.get(1)?,
                text: r.get(2)?,
                done: r.get::<_, i64>(3)? != 0,
                position: r.get(4)?,
                created_at: r.get(5)?,
            })
        })?;
        rows.collect()
    }

    pub fn add_todo(&self, list_id: &str, text: &str) -> rusqlite::Result<i64> {
        let conn = self.conn.lock();
        let next: i64 = conn.query_row(
            "SELECT COALESCE(MAX(position), -1) + 1 FROM todos WHERE list_id = ?1",
            params![list_id],
            |r| r.get(0),
        )?;
        conn.execute(
            "INSERT INTO todos(list_id, text, done, position, created_at) VALUES (?1, ?2, 0, ?3, ?4)",
            params![list_id, text, next, now_ts()],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn set_todo_done(&self, id: i64, done: bool) -> rusqlite::Result<()> {
        let conn = self.conn.lock();
        conn.execute("UPDATE todos SET done = ?2 WHERE id = ?1", params![id, done as i64])?;
        Ok(())
    }

    pub fn delete_todo(&self, id: i64) -> rusqlite::Result<()> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM todos WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn clear_done_todos(&self, list_id: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM todos WHERE list_id = ?1 AND done = 1", params![list_id])?;
        Ok(())
    }

    // ---------- screen time ----------

    pub fn add_screen_time(&self, entries: &[(String, u32, String, String, i64)]) -> rusqlite::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO screen_time(day, hour, app, domain, seconds) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(day, hour, app, domain) DO UPDATE SET seconds = seconds + excluded.seconds",
            )?;
            for (day, hour, app, domain, secs) in entries {
                stmt.execute(params![day, hour, app, domain, secs])?;
            }
        }
        tx.commit()
    }

    pub fn screen_time_day(&self, day: &str) -> rusqlite::Result<ScreenTimeDay> {
        let conn = self.conn.lock();
        let mut hourly = vec![0i64; 24];
        {
            let mut stmt =
                conn.prepare("SELECT hour, SUM(seconds) FROM screen_time WHERE day = ?1 GROUP BY hour")?;
            let rows = stmt.query_map(params![day], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
            for row in rows {
                let (hour, secs) = row?;
                if (0..24).contains(&hour) {
                    hourly[hour as usize] = secs;
                }
            }
        }
        let mut stmt = conn.prepare(
            "SELECT app, domain, SUM(seconds) AS s FROM screen_time WHERE day = ?1
             GROUP BY app, domain ORDER BY s DESC LIMIT 8",
        )?;
        let top_apps = stmt
            .query_map(params![day], |r| {
                let domain: String = r.get(1)?;
                Ok(ScreenTimeApp {
                    app: r.get(0)?,
                    domain: if domain.is_empty() { None } else { Some(domain) },
                    seconds: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ScreenTimeDay {
            day: day.to_string(),
            total_seconds: hourly.iter().sum(),
            hourly,
            top_apps,
        })
    }

    pub fn prune_screen_time(&self, keep_days: i64) -> rusqlite::Result<()> {
        let cutoff = (chrono::Local::now() - chrono::Duration::days(keep_days)).format("%Y-%m-%d").to_string();
        let conn = self.conn.lock();
        conn.execute("DELETE FROM screen_time WHERE day < ?1", params![cutoff])?;
        Ok(())
    }

    // ---------- secrets (values are DPAPI blobs, base64) ----------

    pub fn put_secret_blob(&self, name: &str, blob_b64: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO secrets(name, blob, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(name) DO UPDATE SET blob = excluded.blob, updated_at = excluded.updated_at",
            params![name, blob_b64, now_ts()],
        )?;
        Ok(())
    }

    pub fn get_secret_blob(&self, name: &str) -> Option<String> {
        let conn = self.conn.lock();
        conn.query_row("SELECT blob FROM secrets WHERE name = ?1", params![name], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }

    pub fn delete_secret(&self, name: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM secrets WHERE name = ?1", params![name])?;
        Ok(())
    }

    pub fn secret_names(&self) -> rusqlite::Result<Vec<String>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT name FROM secrets ORDER BY name")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{Db, legacy_source, migrate_dir};

    #[test]
    fn a_failed_pin_order_write_rolls_back_the_pin_list() {
        let db = Db::open_file(std::path::Path::new(":memory:")).unwrap();
        db.kv_set("pinned_apps", "old pins").unwrap();
        db.conn.lock().execute_batch(
            "CREATE TRIGGER reject_settings BEFORE INSERT ON kv WHEN NEW.key = 'settings'
             BEGIN SELECT RAISE(ABORT, 'settings could not be written'); END;",
        ).unwrap();
        assert!(db.kv_set_many(&[("pinned_apps", "new pins".into()), ("settings", "new settings".into())]).is_err());
        assert_eq!(db.kv_get("pinned_apps").as_deref(), Some("old pins"));
        assert!(db.kv_get("settings").is_none());
    }

    #[test]
    fn a_damaged_db_is_rebuilt_and_keeps_its_readable_rows() {
        let root = std::env::temp_dir().join(format!("lucent-damaged-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("lucent.db");
        {
            let db = Db::open_file(&path).unwrap();
            db.kv_set("settings", "{\"theme\":\"black\"}").unwrap();
            db.kv_set("layout", "[]").unwrap();
            // Damage it: the kv key index now points at the notes index (empty), like the user's file.
            let conn = db.conn.lock();
            let notes_root: i64 = conn.query_row("SELECT rootpage FROM sqlite_master WHERE name = 'sqlite_autoindex_notes_1'", [], |r| r.get(0)).unwrap();
            conn.execute_batch(&format!("PRAGMA writable_schema = ON; UPDATE sqlite_master SET rootpage = {notes_root} WHERE name = 'sqlite_autoindex_kv_1'; PRAGMA writable_schema = OFF;")).unwrap();
        }
        let raw = rusqlite::Connection::open(&path).unwrap();
        assert!(raw.query_row("SELECT value FROM kv WHERE key = 'settings'", [], |r| r.get::<_, String>(0)).is_err(), "damaged: the key lookup misses");
        drop(raw);
        // Next start: quick_check fails, the file is rebuilt, the rows read and write by key again.
        let db = Db::open_file(&path).unwrap();
        assert_eq!(db.kv_get("settings").as_deref(), Some("{\"theme\":\"black\"}"));
        db.kv_set("settings", "{}").unwrap();
        assert_eq!(db.kv_get("layout").as_deref(), Some("[]"));
        assert!(std::fs::read_dir(&root).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with("lucent.db.damaged-")));
        drop(db);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_renamed_app_keeps_its_profile() {
        let base = std::env::temp_dir().join(format!("lucent-rename-{}", std::process::id()));
        assert_eq!(super::first_profile(&base), None);
        std::fs::create_dir_all(base.join("lucent")).unwrap();
        assert_eq!(super::first_profile(&base), Some(base.join("lucent")));
        std::fs::create_dir_all(base.join("lucent-optimized")).unwrap();
        assert_eq!(super::first_profile(&base), Some(base.join("lucent-optimized")));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn the_winglass_folder_is_copied_once_with_the_db_renamed() {
        let root = std::env::temp_dir().join(format!("lucent-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (old, new) = (root.join("winglass"), root.join("lucent"));
        std::fs::create_dir_all(old.join("widget_media")).unwrap();
        std::fs::write(old.join("winglass.db"), "db").unwrap();
        std::fs::write(old.join("winglass.db-wal"), "wal").unwrap();
        std::fs::write(old.join("widget_media").join("frame-1.gif"), "gif").unwrap();

        assert!(migrate_dir(&old, &new).unwrap());
        assert_eq!(std::fs::read_to_string(new.join("lucent.db")).unwrap(), "db");
        assert_eq!(std::fs::read_to_string(new.join("lucent.db-wal")).unwrap(), "wal");
        assert_eq!(std::fs::read_to_string(new.join("widget_media").join("frame-1.gif")).unwrap(), "gif");
        assert!(old.join("winglass.db").exists(), "the old folder stays as a backup");
        assert!(!root.join("lucent.migrating").exists());

        // Once Lucent has its own folder, the old one is never copied over it again.
        std::fs::write(old.join("winglass.db"), "newer").unwrap();
        assert!(!migrate_dir(&old, &new).unwrap());
        assert_eq!(std::fs::read_to_string(new.join("lucent.db")).unwrap(), "db");
        // Nothing to migrate on a fresh install.
        assert!(!migrate_dir(&root.join("missing"), &root.join("fresh")).unwrap());
        assert!(!root.join("fresh").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn wingloss_data_wins_over_winglass_and_its_db_is_renamed() {
        let root = std::env::temp_dir().join(format!("lucent-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(legacy_source(&root), None);
        std::fs::create_dir_all(root.join("winglass")).unwrap();
        assert_eq!(legacy_source(&root), Some(("winglass", "com.winglass.app")));
        std::fs::create_dir_all(root.join("wingloss")).unwrap();
        assert_eq!(legacy_source(&root), Some(("wingloss", "com.wingloss.app")));

        std::fs::write(root.join("wingloss").join("wingloss.db"), "db").unwrap();
        assert!(migrate_dir(&root.join("wingloss"), &root.join("lucent")).unwrap());
        assert_eq!(std::fs::read_to_string(root.join("lucent").join("lucent.db")).unwrap(), "db");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn kv_prefix_and_vacuum_backup_work() {
        let root = std::env::temp_dir().join(format!("lucent-backup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let db = Db::open_file(&root.join("lucent.db")).unwrap();
        db.kv_set("layout:screen1", "[1]").unwrap();
        db.kv_set("layout:screen2", "[2]").unwrap();
        db.kv_set("settings", "{}").unwrap();
        let found = db.kv_prefix("layout:");
        assert_eq!(found.len(), 2);
        let backup = root.join("lucent.db.backup-1");
        db.backup_to(&backup).unwrap();
        assert!(backup.exists());
        let restored = Db::open_file(&backup).unwrap();
        assert_eq!(restored.kv_get("layout:screen1").as_deref(), Some("[1]"));
        drop(restored);
        drop(db);
        let _ = std::fs::remove_dir_all(&root);
    }
}
