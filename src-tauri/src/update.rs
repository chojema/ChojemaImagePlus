//! In-app updates from the project's GitHub releases. Nothing is contacted until the page asks.

use serde::Serialize;
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_updater::{Update, UpdaterExt};

/// The update found by the last check, installed on request.
#[derive(Default)]
pub struct Pending(Mutex<Option<Update>>);

#[derive(Serialize)]
pub struct Available {
    version: String,
    notes: Option<String>,
    notes_ko: Option<String>,
}

#[tauri::command]
pub async fn update_check(app: AppHandle, pending: State<'_, Pending>) -> Result<Option<Available>, String> {
    let updater = app.updater_builder().timeout(Duration::from_secs(20)).build().map_err(|e| e.to_string())?;
    let found = updater.check().await.map_err(|e| e.to_string())?;
    let available = found.as_ref().map(|u| Available {
        version: u.version.clone(),
        notes: u.body.clone(),
        notes_ko: u.raw_json.get("notes_ko").and_then(|v| v.as_str()).map(String::from),
    });
    *pending.0.lock().unwrap() = found;
    Ok(available)
}

/// Downloads, verifies and installs the update found by `update_check`, then restarts the app.
#[tauri::command]
pub async fn update_install(app: AppHandle, pending: State<'_, Pending>) -> Result<(), String> {
    let mut update = pending.0.lock().unwrap().clone().ok_or("no_update")?;
    update.timeout = Some(Duration::from_secs(600));
    let (mut done, mut shown) = (0u64, 0u64);
    let progress = |chunk: usize, total: Option<u64>| {
        done += chunk as u64;
        let percent = total.filter(|t| *t > 0).map_or(0, |t| (done * 100 / t).min(100));
        if percent != shown {
            shown = percent;
            let _ = app.emit("update-progress", percent);
        }
    };
    // On Windows the installer takes over here: it closes the app and opens the new version.
    update.download_and_install(progress, || {}).await.map_err(|e| e.to_string())?;
    app.request_restart();
    Ok(())
}
