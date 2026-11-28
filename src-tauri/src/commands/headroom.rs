//! Tauri commands for the Headroom sidecar.

use crate::headroom::config::HeadroomConfig;
use crate::headroom::process::{detect, HeadroomBinary, HeadroomStatus, SpawnOptions};
use serde::Serialize;
use tauri::Emitter;

const STATUS_EVENT: &str = "headroom-status-changed";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadroomInfo {
    pub status: HeadroomStatus,
    pub binary: Option<HeadroomBinary>,
    pub config: HeadroomConfig,
}

fn is_running(s: &HeadroomStatus) -> bool {
    matches!(s, HeadroomStatus::Running { .. } | HeadroomStatus::Starting)
}

async fn build_info(config: HeadroomConfig) -> HeadroomInfo {
    let process = crate::headroom::global().process();
    // An attached external instance may have exited since; re-probe so the state cannot stick.
    process.recheck_external().await;
    let binary = detect(&config).await;
    let mut status = process.status();
    if binary.is_none() && !matches!(status, HeadroomStatus::Running { .. }) {
        status = HeadroomStatus::NotInstalled;
    }
    HeadroomInfo {
        status,
        binary,
        config,
    }
}

#[tauri::command]
pub async fn headroom_info(
    state: tauri::State<'_, crate::AppState>,
) -> Result<HeadroomInfo, String> {
    let config = state.db.get_headroom_config().map_err(|e| e.to_string())?;
    Ok(build_info(config).await)
}

#[tauri::command]
pub async fn headroom_start(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
) -> Result<HeadroomStatus, String> {
    let config = state.db.get_headroom_config().map_err(|e| e.to_string())?;
    let Some(bin) = detect(&config).await else {
        return Ok(HeadroomStatus::NotInstalled);
    };
    let handle = app.clone();
    crate::headroom::global().reset_stats();
    let opts = SpawnOptions {
        env: config
            .spawn_env()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        extra_args: config.spawn_args().into_iter().map(String::from).collect(),
        fresh_session: config.fresh_dashboard_session,
    };
    let status = crate::headroom::global()
        .process()
        .start_with(&bin, config.port, opts, move |s| {
            let _ = handle.emit(STATUS_EVENT, s);
        })
        .await;
    Ok(status)
}

#[tauri::command]
pub async fn headroom_stop() -> Result<HeadroomStatus, String> {
    // Transitions emit through the on_change callback registered at start.
    Ok(crate::headroom::global().process().stop().await)
}

#[tauri::command]
pub async fn set_headroom_config(
    state: tauri::State<'_, crate::AppState>,
    config: HeadroomConfig,
) -> Result<HeadroomInfo, String> {
    if is_running(&crate::headroom::global().process().status()) {
        return Err("Stop Headroom before changing its settings".to_string());
    }
    state
        .db
        .set_headroom_config(&config)
        .map_err(|e| e.to_string())?;
    Ok(build_info(config).await)
}

#[tauri::command]
pub fn headroom_stats() -> crate::headroom::runtime::HeadroomStats {
    crate::headroom::global().stats()
}
