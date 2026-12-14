//! One-click AI account sign-in and local CLI credential auto-detection.
//!
//! lucent never runs its own OAuth client. "Se connecter avec …" opens the provider's official
//! CLI login (`claude auth login`, `codex login`, `gemini`) in a console; the browser flow writes
//! the CLI's credential file, which lucent watches and then reads:
//!
//! * Claude Code: `%USERPROFILE%\.claude\.credentials.json` (`claudeAiOauth.accessToken`). When the
//!   access token is expired it is refreshed with the stored `refreshToken` exactly as Claude Code
//!   does, and the rotated tokens are written back atomically so Claude Code keeps working.
//! * Codex CLI: `%USERPROFILE%\.codex\auth.json` (`tokens.access_token`).
//! * Gemini CLI: `%USERPROFILE%\.gemini\oauth_creds.json` (`access_token`).
//! * Antigravity CLI (`agy login`): credentials in the OS keyring, never read by lucent; `agy login --status`
//!   says whether it is signed in and `agy usage --json` prints the quota.
//!
//! Tokens stay in their files (owned by the CLIs) and in this process; only metrics leave it.
//!
//! Every AI usage provider is one [`AiProvider`] in [`AI_PROVIDERS`]: adding one = a descriptor, its icon in the
//! dock's `brand.rs`, a catalog row and its strings (see the `antigravity` entry).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use chrono::Utc;
use once_cell::sync::Lazy;
use serde::Serialize;
use serde_json::{Value, json};

use crate::host::HostRef;
use crate::storage::secrets;
use crate::win32::apps_enum;

/// Claude Code's public OAuth client (from the CLI itself) and token endpoint.
const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const CLAUDE_TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
/// Refresh this long before the access token actually expires.
const EXPIRY_SKEW_MS: i64 = 60_000;
/// How long a launched CLI login is watched for new credentials.
const LOGIN_WATCH: Duration = Duration::from_secs(10 * 60);

/// An AI usage provider: identity, how its official CLI signs in, and where its usage comes from.
pub struct AiProvider {
    pub id: &'static str,
    /// Display name (tile, flyout, alerts).
    pub name: &'static str,
    /// One-click sign-in through the provider's official CLI; None = keys pasted in Settings › Accounts only.
    pub login: Option<Login>,
    /// Secrets a user can paste instead of signing in (Settings › Accounts).
    pub manual_secrets: &'static [&'static str],
    pub usage: Usage,
}

pub struct Login {
    /// Executables looked up on PATH and the per-user install dirs.
    pub exe: &'static [&'static str],
    /// Arguments of the sign-in command ("" = it signs in on first launch).
    pub args: &'static str,
    /// Official npm package run through npx when the CLI is not installed.
    pub npm: Option<&'static str>,
    pub creds: Creds,
    /// Plan hint shown next to « Connecté »: JSON pointer in the credential file and a prefix.
    pub detail: Option<(&'static str, &'static str)>,
}

pub enum Creds {
    /// A JSON file under %USERPROFILE%; signed in once any of the pointers holds a non-empty string.
    File { path: &'static str, signed_in: &'static [&'static str] },
    /// Kept in the OS keyring by the CLI: signed in when it exits 0 with these arguments.
    CliStatus(&'static [&'static str]),
}

pub enum Usage {
    /// The provider's own flow in `api_poller` (token refresh, project lookup, pasted keys…).
    Builtin,
    /// The official CLI prints its usage as JSON: run it with `args`, turn stdout into `{ provider, plan, tiers }`.
    CliJson { args: &'static [&'static str], parse: fn(&Value) -> Result<Value, String> },
}

pub const AI_PROVIDERS: &[AiProvider] = &[
    AiProvider {
        id: "claude",
        name: "Claude",
        login: Some(Login {
            exe: &["claude.exe", "claude.cmd"],
            args: "auth login",
            npm: Some("@anthropic-ai/claude-code"),
            creds: Creds::File { path: ".claude\\.credentials.json", signed_in: &["/claudeAiOauth/refreshToken", "/claudeAiOauth/accessToken"] },
            detail: Some(("/claudeAiOauth/subscriptionType", "Claude ")),
        }),
        manual_secrets: &["claude_oauth_token", "claude_session_key"],
        usage: Usage::Builtin,
    },
    AiProvider {
        id: "chatgpt",
        name: "ChatGPT",
        login: Some(Login {
            exe: &["codex.exe", "codex.cmd"],
            args: "login",
            npm: Some("@openai/codex"),
            creds: Creds::File { path: ".codex\\auth.json", signed_in: &["/tokens/access_token"] },
            detail: Some(("/auth_mode", "")),
        }),
        manual_secrets: &["chatgpt_access_token"],
        usage: Usage::Builtin,
    },
    AiProvider {
        id: "gemini",
        name: "Gemini",
        login: Some(Login {
            exe: &["gemini.exe", "gemini.cmd"],
            // The Gemini CLI signs in on first launch ("Login with Google").
            args: "",
            npm: Some("@google/gemini-cli"),
            creds: Creds::File { path: ".gemini\\oauth_creds.json", signed_in: &["/refresh_token", "/access_token"] },
            detail: None,
        }),
        manual_secrets: &["gemini_oauth_token"],
        usage: Usage::Builtin,
    },
    AiProvider {
        id: "antigravity",
        name: "Antigravity",
        login: Some(Login {
            exe: &["agy.exe", "agy.cmd"],
            args: "login",
            // Installed by Google's own script (antigravity.google/docs/cli), not npm.
            npm: None,
            creds: Creds::CliStatus(&["login", "--status"]),
            detail: None,
        }),
        manual_secrets: &[],
        // Documented in agy v1.5.22+ (antigravity.google/docs/cli/commands/usage); the internal language-server
        // RPCs and Google's cloud quota endpoints are off limits for third-party apps under Antigravity's terms.
        usage: Usage::CliJson { args: &["usage", "--json"], parse: parse_agy_usage },
    },
    AiProvider { id: "grok", name: "Grok", login: None, manual_secrets: &["xai_management_key"], usage: Usage::Builtin },
    AiProvider { id: "deepseek", name: "DeepSeek", login: None, manual_secrets: &["deepseek_api_key"], usage: Usage::Builtin },
    AiProvider { id: "glm", name: "GLM", login: None, manual_secrets: &["glm_api_key"], usage: Usage::Builtin },
];

pub fn ai(id: &str) -> Option<&'static AiProvider> {
    AI_PROVIDERS.iter().find(|p| p.id == id)
}

/// Serializes refreshes: two concurrent refreshes would burn the single-use refresh token.
static REFRESH_LOCK: Lazy<tokio::sync::Mutex<()>> = Lazy::new(|| tokio::sync::Mutex::new(()));

fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(PathBuf::from)
}

/// The CLI's credential file, for providers that keep one.
pub fn credentials_path(provider: &str) -> Option<PathBuf> {
    match ai(provider)?.login.as_ref()?.creds {
        Creds::File { path, .. } => home().map(|h| h.join(path)),
        Creds::CliStatus(_) => None,
    }
}

fn read_json(path: &PathBuf) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn str_at<'a>(v: &'a Value, pointer: &str) -> Option<&'a str> {
    v.pointer(pointer).and_then(|x| x.as_str()).filter(|s| !s.is_empty())
}

/// Write next to the original, then rename over it: a crash never leaves a half-written file.
fn write_atomic(path: &PathBuf, value: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.lucent-tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("could not replace {}: {e}", path.display())
    })
}

// ---------------------------------------------------------------------------------------------
// Claude Code credentials
// ---------------------------------------------------------------------------------------------

/// Usable access token from a parsed credentials file, if not (nearly) expired.
pub fn claude_valid_token(creds: &Value, now_ms: i64) -> Option<String> {
    let token = str_at(creds, "/claudeAiOauth/accessToken")?;
    let expires = creds.pointer("/claudeAiOauth/expiresAt").and_then(|v| v.as_i64()).unwrap_or(i64::MAX);
    (expires - EXPIRY_SKEW_MS > now_ms).then(|| token.to_string())
}

/// Merge a token-endpoint response into the credentials file, keeping every other field.
pub fn apply_claude_refresh(creds: &mut Value, response: &Value, now_ms: i64) -> Result<String, String> {
    let access = response.get("access_token").and_then(|v| v.as_str()).ok_or("token response has no access_token")?.to_string();
    let oauth = creds
        .get_mut("claudeAiOauth")
        .and_then(|o| o.as_object_mut())
        .ok_or("credentials file has no claudeAiOauth section")?;
    oauth.insert("accessToken".into(), json!(access));
    if let Some(refresh) = response.get("refresh_token").and_then(|v| v.as_str()) {
        oauth.insert("refreshToken".into(), json!(refresh));
    }
    if let Some(secs) = response.get("expires_in").and_then(|v| v.as_i64()) {
        oauth.insert("expiresAt".into(), json!(now_ms + secs * 1000));
    }
    Ok(access)
}

async fn refresh_claude(path: &PathBuf, client: &reqwest::Client, force: bool) -> Result<String, String> {
    let _guard = REFRESH_LOCK.lock().await;
    // Re-read under the lock: Claude Code (or a previous call) may have refreshed meanwhile.
    let mut creds = read_json(path).ok_or("Claude Code credentials are missing. Sign in again")?;
    let now = Utc::now().timestamp_millis();
    if !force {
        if let Some(token) = claude_valid_token(&creds, now) {
            return Ok(token);
        }
    }
    let refresh = str_at(&creds, "/claudeAiOauth/refreshToken").ok_or("Claude Code session expired. Use « Se connecter avec Claude »")?;
    let scopes = creds
        .pointer("/claudeAiOauth/scopes")
        .and_then(|s| s.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" "))
        .unwrap_or_else(|| "user:inference user:profile".into());
    let resp = client
        .post(CLAUDE_TOKEN_URL)
        .json(&json!({ "grant_type": "refresh_token", "refresh_token": refresh, "client_id": CLAUDE_CLIENT_ID, "scope": scopes }))
        .send()
        .await
        .map_err(|e| format!("network error: {e}"))?;
    let status = resp.status();
    let body: Value = resp.json().await.map_err(|e| format!("invalid token response: {e}"))?;
    if !status.is_success() {
        return Err(format!("Claude token refresh failed (HTTP {}). Use « Se connecter avec Claude »", status.as_u16()));
    }
    let token = apply_claude_refresh(&mut creds, &body, Utc::now().timestamp_millis())?;
    write_atomic(path, &creds)?;
    Ok(token)
}

/// Claude Code's OAuth access token, refreshed when expired. `Ok(None)` = not signed in.
pub async fn claude_cli_token(client: &reqwest::Client, force_refresh: bool) -> Result<Option<String>, String> {
    let Some(path) = credentials_path("claude") else { return Ok(None) };
    let Some(creds) = read_json(&path) else { return Ok(None) };
    if !force_refresh {
        if let Some(token) = claude_valid_token(&creds, Utc::now().timestamp_millis()) {
            return Ok(Some(token));
        }
    }
    refresh_claude(&path, client, force_refresh).await.map(Some)
}

// ---------------------------------------------------------------------------------------------
// Antigravity (agy usage --json)
// ---------------------------------------------------------------------------------------------

/// The first of `names` present (agy prints snake_case; camelCase is accepted too).
fn field<'a>(o: &'a Value, names: &[&str]) -> Option<&'a Value> {
    names.iter().find_map(|n| o.get(*n)).filter(|v| !v.is_null())
}

/// `agy usage --json` as `{ provider, plan, tiers }`. The report wraps the quota as
/// `{ status: "SUCCESS", command: { name: "usage", data: { groups } } }` (a bare `{ groups }` is read too). Each group
/// (Gemini models, Claude and GPT models) has buckets with the fraction left: a five-hour and a weekly limit.
pub fn parse_agy_usage(v: &Value) -> Result<Value, String> {
    if let Some(status) = v.get("status").and_then(|s| s.as_str()).filter(|s| *s != "SUCCESS") {
        return Err(format!("agy usage answered {status}"));
    }
    let data = match v.get("command") {
        Some(c) if c.get("name").and_then(|n| n.as_str()) == Some("usage") => c.get("data").ok_or("agy usage printed no data")?,
        Some(_) => return Err("agy printed another command's report".into()),
        None => v,
    };
    let groups = data.get("groups").and_then(|g| g.as_array()).ok_or("agy usage printed no quota groups")?;
    let mut tiers = Vec::new();
    for g in groups {
        let name = field(g, &["display_name", "displayName", "name"]).and_then(|n| n.as_str()).unwrap_or("").to_ascii_lowercase();
        let family = if name.contains("gemini") {
            "Gemini"
        } else if name.contains("claude") || name.contains("gpt") {
            "Claude/GPT"
        } else {
            "Quota"
        };
        for b in field(g, &["buckets"]).and_then(|b| b.as_array()).into_iter().flatten() {
            if field(b, &["disabled"]).and_then(|d| d.as_bool()) == Some(true) {
                continue;
            }
            let Some(id) = field(b, &["bucket_id", "bucketId", "id"]).and_then(|i| i.as_str()).filter(|i| !i.trim().is_empty()) else { continue };
            let fraction = |o: &Value| field(o, &["remaining_fraction", "remainingFraction"]).and_then(|f| f.as_f64());
            // `remaining` may be a proto oneof: { case: "remainingFraction", value }.
            let left = fraction(b).or_else(|| {
                let r = field(b, &["remaining"])?;
                fraction(r).or_else(|| (r.get("case")?.as_str()? == "remainingFraction").then(|| r.get("value")?.as_f64()).flatten())
            });
            // A count-based limit has no fraction to draw.
            let Some(left) = left else { continue };
            let window = field(b, &["window"]).and_then(|w| w.as_str()).unwrap_or("").to_ascii_lowercase();
            let (span, secs) = if window.contains("week") || window == "7d" {
                ("7d", Some(7.0 * 86400.0))
            } else if window.starts_with('5') || window.contains("five") {
                ("5h", Some(5.0 * 3600.0))
            } else {
                (field(b, &["display_name", "displayName", "name"]).and_then(|n| n.as_str()).unwrap_or(id), None)
            };
            let resets = field(b, &["reset_time", "resetTime"]).and_then(|t| t.as_str()).filter(|t| chrono::DateTime::parse_from_rfc3339(t).is_ok());
            tiers.push(json!({
                "key": id,
                "label": format!("{family} {span}"),
                "percent": ((1.0 - left.clamp(0.0, 1.0)) * 100.0),
                "resetsAt": resets,
                "windowSeconds": secs,
            }));
        }
    }
    if tiers.is_empty() {
        return Err("agy usage reported no quota (a Gemini API-key sign-in has none)".into());
    }
    Ok(json!({ "provider": "Antigravity", "plan": Value::Null, "tiers": tiers }))
}

// ---------------------------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountStatus {
    pub provider: String,
    pub connected: bool,
    /// "cli" (local CLI credentials), "manual" (a pasted secret) or "none".
    pub source: &'static str,
    pub cli_installed: bool,
    /// Plan / account hint shown next to « Connecté » (never a token).
    pub detail: Option<String>,
}

/// Do the CLI credentials carry something that can authenticate (or be refreshed)? File-based CLIs only.
pub fn cli_signed_in(provider: &str, creds: &Value) -> bool {
    match ai(provider).and_then(|p| p.login.as_ref()).map(|l| &l.creds) {
        Some(Creds::File { signed_in, .. }) => signed_in.iter().any(|ptr| str_at(creds, ptr).is_some()),
        _ => false,
    }
}

/// Signed in through the CLI: its credential file, or its own status command for keyring CLIs. Blocking.
fn signed_in(provider: &str, creds: Option<&Value>) -> bool {
    match ai(provider).and_then(|p| p.login.as_ref()).map(|l| &l.creds) {
        Some(Creds::File { .. }) => creds.is_some_and(|c| cli_signed_in(provider, c)),
        Some(Creds::CliStatus(args)) => find_cli(provider).is_some_and(|exe| run_cli(&exe, args, CLI_STATUS_TIMEOUT).is_ok_and(|(ok, _)| ok)),
        None => false,
    }
}

const CLI_STATUS_TIMEOUT: Duration = Duration::from_secs(15);
/// Largest stdout accepted from a CLI.
const CLI_MAX_OUTPUT: usize = 1 << 20;

/// Run a provider CLI with no console window, stdin closed and a time limit. `(exit 0, stdout)`.
pub fn run_cli(exe: &Path, args: &[&str], timeout: Duration) -> Result<(bool, Vec<u8>), String> {
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let name = exe.file_name().map_or_else(|| exe.display().to_string(), |n| n.to_string_lossy().into_owned());
    let mut child = Command::new(exe)
        .args(args)
        // agy: never self-update from a background poll.
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("could not start {name}: {e}"))?;
    let mut out = child.stdout.take().ok_or("no stdout pipe")?;
    // Drained on its own thread so a chatty CLI never blocks on a full pipe.
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut out).take(CLI_MAX_OUTPUT as u64 + 1).read_to_end(&mut buf);
        buf
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{name} did not answer within {} s", timeout.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let buf = reader.join().unwrap_or_default();
    if buf.len() > CLI_MAX_OUTPUT {
        return Err(format!("{name} printed more than 1 MiB"));
    }
    Ok((status.success(), buf))
}

pub fn status(app: &HostRef, provider: &str) -> AccountStatus {
    let use_cli = app.settings().providers.use_local_cli_credentials;
    let creds = credentials_path(provider).and_then(|p| read_json(&p));
    let cli = use_cli && signed_in(provider, creds.as_ref());
    let names = secrets::names(app.db());
    let manual = ai(provider).is_some_and(|p| p.manual_secrets.iter().any(|k| names.iter().any(|n| n == k)));
    let detail = ai(provider)
        .and_then(|p| p.login.as_ref()?.detail)
        .zip(creds.as_ref())
        .and_then(|((ptr, prefix), c)| str_at(c, ptr).map(|s| format!("{prefix}{s}")));
    AccountStatus {
        provider: provider.to_string(),
        connected: cli || manual,
        source: if manual { "manual" } else if cli { "cli" } else { "none" },
        cli_installed: find_cli(provider).is_some(),
        detail: if cli { detail } else { None },
    }
}

// ---------------------------------------------------------------------------------------------
// Login
// ---------------------------------------------------------------------------------------------

/// Look for an executable on PATH (plus a couple of per-user install dirs).
fn which(names: &[&str]) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    if let Some(h) = home() {
        dirs.push(h.join(".local\\bin"));
    }
    if let Some(ad) = std::env::var_os("APPDATA") {
        dirs.push(PathBuf::from(ad).join("npm"));
    }
    // Google's Antigravity CLI installer puts agy here.
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        dirs.push(PathBuf::from(local).join("agy\\bin"));
    }
    dirs.iter().flat_map(|d| names.iter().map(move |n| d.join(n))).find(|p| p.is_file())
}

pub fn find_cli(provider: &str) -> Option<PathBuf> {
    which(ai(provider)?.login.as_ref()?.exe)
}

/// Command line run in the login console: the installed CLI, or its official npm package via npx.
pub fn login_command(provider: &str, cli: Option<&PathBuf>, has_npx: bool) -> Option<String> {
    let login = ai(provider)?.login.as_ref()?;
    let base = match cli {
        Some(path) => format!("\"{}\"", path.display()),
        None if has_npx => format!("npx -y {}", login.npm?),
        None => return None,
    };
    Some(if login.args.is_empty() { base } else { format!("{base} {}", login.args) })
}

fn modified(path: &PathBuf) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Open the provider's CLI login in a console; the returned future watches its credential file and emits
/// `account:connected` (and refreshes the provider) once new credentials land. Spawn it on a Tokio runtime.
pub fn start_login(app: &HostRef, provider: &str) -> Result<impl std::future::Future<Output = ()> + Send + 'static, String> {
    let p = ai(provider).filter(|p| p.login.is_some()).ok_or_else(|| format!("no sign-in flow for '{provider}'"))?;
    // None for a keyring CLI: watched through its status command instead of a file.
    let path = credentials_path(provider);
    if path.is_none() && matches!(p.login.as_ref().map(|l| &l.creds), Some(Creds::File { .. })) {
        return Err("USERPROFILE is not set".into());
    }
    let has_npx = which(&["npx.cmd", "npx.exe"]).is_some();
    let command = login_command(provider, find_cli(provider).as_ref(), has_npx)
        .ok_or("CLI introuvable : installez Node.js (npx) ou la CLI officielle du fournisseur")?;
    apps_enum::shell_open("cmd.exe", Some(&format!("/k title Lucent - {} & {command}", p.name)))?;

    let baseline = path.as_ref().and_then(modified);
    let app = app.clone();
    let provider = provider.to_string();
    Ok(async move {
        let started = std::time::Instant::now();
        while started.elapsed() < LOGIN_WATCH {
            tokio::time::sleep(Duration::from_secs(if path.is_some() { 2 } else { 4 })).await;
            if let Some(path) = &path {
                let now = modified(path);
                if now.is_none() || now == baseline {
                    continue;
                }
                let Some(creds) = read_json(path) else { continue };
                if !cli_signed_in(&provider, &creds) {
                    continue;
                }
            } else {
                let id = provider.clone();
                if !tokio::task::spawn_blocking(move || signed_in(&id, None)).await.unwrap_or(false) {
                    continue;
                }
            }
            enable_local_cli(&app);
            super::api_poller::refresh(&app, &provider).await;
            app.emit("account:connected", serde_json::to_value(status(&app, &provider)).unwrap_or_default());
            return;
        }
    })
}

/// Signing in through a CLI implies reading its credentials.
fn enable_local_cli(app: &HostRef) {
    let mut settings = app.settings();
    if settings.providers.use_local_cli_credentials {
        return;
    }
    settings.providers.use_local_cli_credentials = true;
    let _ = settings.save(app.db());
    app.set_settings(settings.clone());
    // The native docks and Settings listen on `settings`.
    app.emit("settings", serde_json::to_value(&settings).unwrap_or_default());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn creds(expires_at: i64) -> Value {
        json!({ "claudeAiOauth": {
            "accessToken": "old-access", "refreshToken": "old-refresh", "expiresAt": expires_at,
            "scopes": ["user:inference", "user:profile"], "subscriptionType": "max", "rateLimitTier": "default_claude_max_20x"
        }})
    }

    #[test]
    fn valid_tokens_are_used_until_shortly_before_expiry() {
        let now = 1_700_000_000_000;
        assert_eq!(claude_valid_token(&creds(now + 3_600_000), now).as_deref(), Some("old-access"));
        assert_eq!(claude_valid_token(&creds(now + 30_000), now), None, "inside the refresh skew");
        assert_eq!(claude_valid_token(&creds(now - 1), now), None);
        assert_eq!(claude_valid_token(&json!({}), now), None);
    }

    #[test]
    fn refresh_response_rotates_tokens_and_keeps_other_fields() {
        let now = 1_700_000_000_000;
        let mut c = creds(now - 1);
        let token = apply_claude_refresh(&mut c, &json!({ "access_token": "new-access", "refresh_token": "new-refresh", "expires_in": 28800 }), now).unwrap();
        assert_eq!(token, "new-access");
        assert_eq!(c.pointer("/claudeAiOauth/accessToken").unwrap(), "new-access");
        assert_eq!(c.pointer("/claudeAiOauth/refreshToken").unwrap(), "new-refresh");
        assert_eq!(c.pointer("/claudeAiOauth/expiresAt").unwrap().as_i64(), Some(now + 28_800_000));
        assert_eq!(c.pointer("/claudeAiOauth/subscriptionType").unwrap(), "max");
        assert_eq!(c.pointer("/claudeAiOauth/scopes/1").unwrap(), "user:profile");
        // A response without a rotated refresh token keeps the old one.
        let mut c2 = creds(now - 1);
        apply_claude_refresh(&mut c2, &json!({ "access_token": "a2", "expires_in": 60 }), now).unwrap();
        assert_eq!(c2.pointer("/claudeAiOauth/refreshToken").unwrap(), "old-refresh");
        assert!(apply_claude_refresh(&mut json!({}), &json!({ "access_token": "x" }), now).is_err());
        assert!(apply_claude_refresh(&mut creds(0), &json!({ "error": "invalid_grant" }), now).is_err());
    }

    #[test]
    fn atomic_write_replaces_the_file() {
        let dir = std::env::temp_dir().join(format!("lucent-accounts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".credentials.json");
        std::fs::write(&path, "{}").unwrap();
        write_atomic(&path, &creds(5)).unwrap();
        assert_eq!(read_json(&path).unwrap(), creds(5));
        assert!(!path.with_extension("json.lucent-tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sign_in_detection_per_cli_format() {
        assert!(cli_signed_in("claude", &creds(0)));
        assert!(cli_signed_in("chatgpt", &json!({ "tokens": { "access_token": "a" } })));
        assert!(!cli_signed_in("chatgpt", &json!({ "OPENAI_API_KEY": null })));
        assert!(cli_signed_in("gemini", &json!({ "refresh_token": "r" })));
        assert!(!cli_signed_in("gemini", &json!({ "access_token": "" })));
        assert!(!cli_signed_in("grok", &json!({ "access_token": "a" })));
    }

    #[test]
    fn login_commands_use_the_official_clis() {
        let exe = PathBuf::from(r"C:\Users\me\.local\bin\claude.exe");
        assert_eq!(login_command("claude", Some(&exe), false).unwrap(), r#""C:\Users\me\.local\bin\claude.exe" auth login"#);
        assert_eq!(login_command("chatgpt", None, true).unwrap(), "npx -y @openai/codex login");
        assert_eq!(login_command("gemini", None, true).unwrap(), "npx -y @google/gemini-cli");
        assert!(login_command("chatgpt", None, false).is_none());
        assert!(login_command("stripe", None, true).is_none());
        // agy has no npm package: installed CLI only. Key-only providers have no sign-in.
        let agy = PathBuf::from(r"C:\Users\me\AppData\Local\agy\bin\agy.exe");
        assert_eq!(login_command("antigravity", Some(&agy), false).unwrap(), r#""C:\Users\me\AppData\Local\agy\bin\agy.exe" login"#);
        assert!(login_command("antigravity", None, true).is_none());
        assert!(login_command("glm", None, true).is_none());
    }

    #[test]
    fn every_ai_provider_is_described_once() {
        let mut ids: Vec<_> = AI_PROVIDERS.iter().map(|p| p.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), AI_PROVIDERS.len());
        assert!(ai("antigravity").is_some_and(|p| matches!(p.usage, Usage::CliJson { .. })));
        assert!(credentials_path("antigravity").is_none(), "agy keeps its sign-in in the keyring");
        assert!(!cli_signed_in("antigravity", &json!({ "access_token": "a" })));
    }

    #[test]
    fn cli_runner_reads_stdout_and_stops_at_the_deadline() {
        let cmd = PathBuf::from(std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into()));
        // cmd.exe reads Rust's \" escapes literally, so the probe prints JSON without quotes.
        let (ok, out) = run_cli(&cmd, &["/c", "echo [1,2]"], Duration::from_secs(10)).unwrap();
        assert!(ok);
        assert_eq!(serde_json::from_slice::<Value>(&out).unwrap(), json!([1, 2]));
        assert!(!run_cli(&cmd, &["/c", "exit 3"], Duration::from_secs(10)).unwrap().0);
        let started = Instant::now();
        assert!(run_cli(&cmd, &["/c", "ping -n 6 127.0.0.1 >nul"], Duration::from_secs(1)).is_err());
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn agy_usage_report_becomes_tiers() {
        // Shape of `agy usage --json` (v1.5.22+), as read by CodexBar's parser tests.
        let report = json!({ "status": "SUCCESS", "command": { "name": "usage", "data": { "groups": [
            { "name": "Gemini Models", "buckets": [
                { "id": "gemini-weekly", "name": "Weekly Limit Remaining", "window": "weekly", "remaining_fraction": 0.86, "reset_time": "2026-09-17T18:40:27Z" },
                { "id": "gemini-5h", "window": "5h", "remaining_fraction": 0.95, "reset_time": "2026-09-13T03:48:04Z" },
            ]},
            { "displayName": "Claude and GPT models", "buckets": [
                { "bucketId": "3p-5h", "window": "5h", "remaining": { "case": "remainingFraction", "value": 0.25 }, "resetTime": "not a date" },
                { "id": "3p-off", "disabled": true, "remaining_fraction": 0.0 },
                { "id": "3p-count", "window": "weekly", "remaining": { "case": "remainingCount", "value": 12 } },
            ]},
        ]}}});
        let d = parse_agy_usage(&report).unwrap();
        let tiers = d["tiers"].as_array().unwrap();
        assert_eq!(tiers.len(), 3, "disabled and count-only buckets are skipped");
        assert_eq!((tiers[0]["key"].as_str(), tiers[0]["label"].as_str()), (Some("gemini-weekly"), Some("Gemini 7d")));
        assert!((tiers[0]["percent"].as_f64().unwrap() - 14.0).abs() < 1e-9);
        assert_eq!(tiers[0]["resetsAt"], "2026-09-17T18:40:27Z");
        assert_eq!(tiers[1]["windowSeconds"].as_f64(), Some(18000.0));
        assert_eq!(tiers[2]["label"], "Claude/GPT 5h");
        assert!((tiers[2]["percent"].as_f64().unwrap() - 75.0).abs() < 1e-9);
        assert!(tiers[2]["resetsAt"].is_null(), "an unreadable reset time is dropped");
        // A bare payload, a failed run and an empty answer.
        assert!(parse_agy_usage(&json!({ "groups": [{ "name": "Gemini", "buckets": [{ "id": "g", "remainingFraction": 1.0 }] }] })).is_ok());
        assert!(parse_agy_usage(&json!({ "status": "ERROR", "command": { "name": "usage", "data": {} } })).is_err());
        assert!(parse_agy_usage(&json!({ "status": "SUCCESS", "command": { "name": "login", "data": {} } })).is_err());
        assert!(parse_agy_usage(&json!({ "groups": [] })).is_err());
    }
}
