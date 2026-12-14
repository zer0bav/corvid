//! UI state that survives a restart: last page, sidebar, split sizes, History
//! layout and filter, appearance. Stored as `ui_state.json` in the data dir.
//!
//! Reads go through [`get`]; writes through [`update`], which saves the file
//! once changes have settled for a moment (debounced).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::{App, Global};
use serde::{Deserialize, Serialize};

use crate::theme::{Accent, Mode};

const FILE: &str = "ui_state.json";
const SAVE_DELAY: Duration = Duration::from_millis(700);

/// A table column as the user left it: key, width in px.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnLayout {
    pub key: String,
    pub width: f32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiState {
    /// `Page` debug name, e.g. "History".
    pub last_page: Option<String>,
    pub sidebar_collapsed: bool,
    /// Side-panel width (px) per split id.
    pub splits: BTreeMap<String, f32>,
    /// HTTP History columns in display order.
    pub history_columns: Vec<ColumnLayout>,
    /// HTTP History HTTPQL filter.
    pub history_filter: String,
    pub mode: Mode,
    pub accent: Accent,
}

struct Store {
    state: UiState,
    path: Option<PathBuf>,
    /// Bumped on every change; a pending save only writes if it is still current.
    generation: u64,
}

impl Global for Store {}

impl UiState {
    pub fn load(dir: &Path) -> UiState {
        std::fs::read(dir.join(FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!("{FILE}.tmp"));
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).unwrap_or_default())?;
        std::fs::rename(tmp, dir.join(FILE))
    }
}

/// Load the saved state from `dir` and install it. Call once at start-up.
pub fn init(dir: PathBuf, cx: &mut App) {
    let state = UiState::load(&dir);
    cx.set_global(Store {
        state,
        path: Some(dir),
        generation: 0,
    });
}

/// The current UI state (defaults when [`init`] was not called, e.g. in tests).
pub fn get(cx: &App) -> UiState {
    cx.try_global::<Store>()
        .map(|s| s.state.clone())
        .unwrap_or_default()
}

/// Read one value without cloning the whole state.
pub fn read<R>(cx: &App, f: impl FnOnce(&UiState) -> R) -> R {
    match cx.try_global::<Store>() {
        Some(s) => f(&s.state),
        None => f(&UiState::default()),
    }
}

/// Change the state and schedule a save. No-op writes do not touch the disk.
pub fn update(cx: &mut App, f: impl FnOnce(&mut UiState)) {
    if !cx.has_global::<Store>() {
        cx.set_global(Store {
            state: UiState::default(),
            path: None,
            generation: 0,
        });
    }
    let store = cx.global_mut::<Store>();
    let before = store.state.clone();
    f(&mut store.state);
    if store.state == before || store.path.is_none() {
        return;
    }
    store.generation += 1;
    let generation = store.generation;
    cx.spawn(async move |cx| {
        cx.background_executor().timer(SAVE_DELAY).await;
        cx.update(|cx| {
            let store = cx.global::<Store>();
            if store.generation != generation {
                return;
            }
            if let Some(dir) = store.path.clone() {
                if let Err(e) = store.state.save(&dir) {
                    tracing::warn!("could not save {FILE}: {e}");
                }
            }
        });
    })
    .detach();
}

/// The saved side width for split `id`, or `default`.
pub fn split(cx: &App, id: &str, default: f32) -> f32 {
    read(cx, |s| s.splits.get(id).copied())
        .filter(|w| w.is_finite() && *w >= 80.)
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_disk() {
        let dir = std::env::temp_dir().join(format!("corvid-ui-state-{}", std::process::id()));
        let mut s = UiState {
            last_page: Some("Replay".into()),
            sidebar_collapsed: true,
            history_filter: "req.method.eq:\"POST\"".into(),
            ..Default::default()
        };
        s.splits.insert("replay".into(), 300.);
        s.history_columns.push(ColumnLayout {
            key: "host".into(),
            width: 220.,
        });
        s.mode = Mode::Light;
        s.accent = Accent::Blue;
        s.save(&dir).unwrap();
        assert_eq!(UiState::load(&dir), s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_or_partial_file_gives_defaults() {
        let dir =
            std::env::temp_dir().join(format!("corvid-ui-state-missing-{}", std::process::id()));
        assert_eq!(UiState::load(&dir), UiState::default());
        let partial: UiState = serde_json::from_str(r#"{"sidebar_collapsed":true}"#).unwrap();
        assert!(partial.sidebar_collapsed);
        assert_eq!(partial.mode, Mode::Dark);
    }
}
