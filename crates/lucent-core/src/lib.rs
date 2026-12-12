//! Lucent's backend without any UI toolkit: Win32 / DXGI / storage / providers.
//!
//! Shared by the Tauri app (`src-tauri`, which keeps its window glue and `#[tauri::command]` wrappers) and the
//! native `lucent-obsidian` app. Modules keep the paths they had in `src-tauri` (`win32::os`, `storage::db`…), so
//! the Tauri crate re-exports them under the same names. Events leave through [`events::EventSink`].

pub mod automations;
pub mod diagnostics;
pub mod events;
pub mod graphics;
pub mod host;
pub mod i18n;
pub mod lru;
pub mod perf;
pub mod providers;
pub mod search;
pub mod storage;
pub mod updater;
pub mod win32;
