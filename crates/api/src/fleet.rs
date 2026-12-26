//! Optional outbound link to the SentryUSB-Fleet service.
//!
//! The Pi is an edge device: it keeps capturing/archiving and only sends
//! best-effort heartbeats to `FLEET_URL` when `FLEET_ENABLED=true` and a
//! per-Pi token exists in a 0600 file under `/root/.sentryusb` (bind-mounted
//! from `/mutable`). A failure never blocks archive, boot, or USB gadget.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Deserialize;

use crate::router::AppState;

pub const FLEET_ENABLED_KEY: &str = "FLEET_ENABLED";
pub const FLEET_URL_KEY: &str = "FLEET_URL";
pub const FLEET_TOKEN_FILE_KEY: &str = "FLEET_TOKEN_FILE";
pub const PI_ID_KEY: &str = "PI_ID";
pub const DEFAULT_TOKEN_FILE: &str = "/root/.sentryusb/fleet-token";

#[derive(Debug, Clone, Default)]
struct AgentState {
    last_heartbeat_at: Option<i64>,
    last_error: Option<String>,
    last_status: Option<serde_json::Value>,
}

fn agent_state() -> &'static Mutex<AgentState> {
    static STATE: OnceLock<Mutex<AgentState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(AgentState::default()))
}

fn with_state<R>(f: impl FnOnce(&mut AgentState) -> R) -> R {
    let mut guard = agent_state().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

pub fn load_config() -> HashMap<String, String> {
    sentryusb_config::parse_file(sentryusb_config::find_config_path())
        .map(|(active, _)| active)
        .unwrap_or_default()
}

pub fn config_bool(config: &HashMap<String, String>, key: &str, default: bool) -> bool {
    match config.get(key).map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("true" | "yes" | "1" | "on") => true,
        Some("false" | "no" | "0" | "off") => false,
        _ => default,
    }
}

pub fn fleet_enabled(config: &HashMap<String, String>) -> bool {
    config_bool(config, FLEET_ENABLED_KEY, false)
}

pub fn fleet_url(config: &HashMap<String, String>) -> Option<String> {
    config
        .get(FLEET_URL_KEY)
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
}

pub fn token_path(config: &HashMap<String, String>) -> PathBuf {
    config
        .get(FLEET_TOKEN_FILE_KEY)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_TOKEN_FILE))
}

/// Stable Pi identity: configured `PI_ID`, else a hash of `/etc/machine-id`
/// (or hostname when the machine id is unavailable).
pub fn pi_id(config: &HashMap<String, String>) -> String {
    if let Some(configured) = config.get(PI_ID_KEY).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        return configured.to_string();
    }
    let seed = std::fs::read_to_string("/etc/machine-id")
        .or_else(|_| std::fs::read_to_string("/var/lib/dbus/machine-id"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "sentryusb".to_string());
    let digest = ring::digest::digest(&ring::digest::SHA256, seed.as_bytes());
    format!("pi-{}", &hex::encode(digest.as_ref())[..12])
}

fn hostname(config: &HashMap<String, String>) -> String {
    config
        .get("SENTRYUSB_HOSTNAME")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "sentryusb".to_string())
}

fn board_model() -> String {
    std::fs::read_to_string("/sys/firmware/devicetree/base/model")
        .ok()
        .map(|s| s.replace('\0', "").trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

fn uptime_seconds() -> Option<u64> {
    let raw = std::fs::read_to_string("/proc/uptime").ok()?;
    raw.split_whitespace().next()?.parse::<f64>().ok().map(|v| v as u64)
}

fn read_token(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn write_token(path: &Path, token: &str) -> anyhow::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(token.trim().as_bytes())?;
        let _ = file.sync_all();
    }
    std::fs::rename(&tmp, path)?;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    Ok(())
}

fn persist_fleet_url(url: &str) {
    let path = sentryusb_config::find_config_path().to_string();
    let Ok((mut active, _commented)) = sentryusb_config::parse_file(&path) else {
        return;
    };
    active.insert(FLEET_ENABLED_KEY.to_string(), "true".to_string());
    active.insert(FLEET_URL_KEY.to_string(), url.trim_end_matches('/').to_string());
    let _rw = sentryusb_config::rootfs::WritableRoot::acquire();
    if let Err(error) = sentryusb_config::write_file(&path, &active) {
        tracing::warn!("[fleet] could not persist FLEET_URL: {error:#}");
    }
}

fn info_json() -> serde_json::Value {
    let config = load_config();
    let token_file = token_path(&config);
    let enrolled = read_token(&token_file).is_some();
    let (last_heartbeat_at, last_error, last_status) = with_state(|s| {
        (s.last_heartbeat_at, s.last_error.clone(), s.last_status.clone())
    });
    serde_json::json!({
        "pi_id": pi_id(&config),
        "hostname": hostname(&config),
        "board": board_model(),
        "version": crate::update::read_current_version(),
        "timezone": config.get("TIME_ZONE").cloned(),
        "fleet_enabled": fleet_enabled(&config),
        "fleet_url": fleet_url(&config),
        "enrolled": enrolled,
        "last_heartbeat_at": last_heartbeat_at,
        "last_error": last_error,
        "last_status": last_status,
    })
}

/// GET /api/fleet/info and /api/fleet/status
pub async fn get_info(State(_s): State<AppState>) -> (StatusCode, Json<serde_json::Value>) {
    (StatusCode::OK, Json(info_json()))
}

#[derive(Deserialize)]
pub struct EnrollRequest {
    /// One-time code created by the fleet service for this Pi.
    code: String,
    /// Optional service base URL override (e.g. https://fleet.lab.tharant.net).
    #[serde(default)]
    service_url: Option<String>,
}

/// POST /api/fleet/enroll
///
/// Exchanges a one-time code for a per-Pi edge token and stores the token in
/// a 0600 file (never in sentryusb.conf or logs).
pub async fn enroll(
    State(_s): State<AppState>,
    Json(body): Json<EnrollRequest>,
) -> (StatusCode, Json<serde_json::Value>) {
    let config = load_config();
    let url = body
        .service_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches('/').to_string())
        .or_else(|| fleet_url(&config));
    let Some(url) = url else {
        return crate::json_error(StatusCode::BAD_REQUEST, "Set FLEET_URL or pass service_url to enroll");
    };
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return crate::json_error(StatusCode::BAD_REQUEST, "service_url must start with http:// or https://");
    }
    let code = body.code.trim();
    if code.is_empty() {
        return crate::json_error(StatusCode::BAD_REQUEST, "An enrollment code is required");
    }
    let id = pi_id(&config);
    let payload = serde_json::json!({
        "code": code,
        "display_name": hostname(&config),
        "version": crate::update::read_current_version(),
        "board": board_model(),
        "timezone": config.get("TIME_ZONE").cloned(),
    });
    let response = crate::http_client()
        .post(format!("{url}/v1/edge/enroll"))
        .timeout(Duration::from_secs(15))
        .json(&payload)
        .send()
        .await;
    let response = match response {
        Ok(response) => response,
        Err(error) => {
            return crate::json_error(StatusCode::BAD_GATEWAY, &format!("Could not reach the fleet service: {error}"));
        }
    };
    let status = response.status();
    let body: serde_json::Value = response.json().await.unwrap_or(serde_json::Value::Null);
    if !status.is_success() {
        let message = body
            .get("error")
            .and_then(|e| e.get("message").and_then(|m| m.as_str()).or_else(|| e.as_str()))
            .unwrap_or("Enrollment was refused");
        return crate::json_error(StatusCode::BAD_GATEWAY, message);
    }
    let Some(token) = body.get("token").and_then(|t| t.as_str()).filter(|t| !t.is_empty()) else {
        return crate::json_error(StatusCode::BAD_GATEWAY, "The fleet service returned no token");
    };
    let token_file = token_path(&config);
    if let Err(error) = write_token(&token_file, token) {
        return crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, &format!("Could not store the fleet token: {error}"));
    }
    persist_fleet_url(&url);
    with_state(|s| {
        s.last_error = None;
        s.last_heartbeat_at = None;
    });
    tracing::info!("[fleet] enrolled Pi {id} with {url}");
    (StatusCode::OK, Json(serde_json::json!({
        "ok": true,
        "pi_id": id,
        "fleet_url": url,
        "enrolled": true,
    })))
}

async fn heartbeat_once() {
    let config = load_config();
    if !fleet_enabled(&config) {
        return;
    }
    let Some(url) = fleet_url(&config) else { return };
    let token_file = token_path(&config);
    let Some(token) = read_token(&token_file) else {
        return;
    };
    let payload = serde_json::json!({
        "display_name": hostname(&config),
        "version": crate::update::read_current_version(),
        "board": board_model(),
        "timezone": config.get("TIME_ZONE").cloned(),
        "archive_status": if crate::drives_handler::is_archiving() { "archiving" } else { "attached" },
        "uptime_seconds": uptime_seconds(),
        "pi_id": pi_id(&config),
        "hostname": hostname(&config),
    });
    let result = crate::http_client()
        .post(format!("{url}/v1/edge/heartbeat"))
        .bearer_auth(&token)
        .timeout(Duration::from_secs(10))
        .json(&payload)
        .send()
        .await;
    match result {
        Ok(response) if response.status().is_success() => {
            let now = chrono::Utc::now().timestamp();
            let body = response.json::<serde_json::Value>().await.unwrap_or(serde_json::Value::Null);
            with_state(|s| {
                s.last_heartbeat_at = Some(now);
                s.last_error = None;
                s.last_status = Some(body);
            });
        }
        Ok(response) => {
            let code = response.status();
            let message = if code == StatusCode::UNAUTHORIZED {
                "Fleet token rejected — enroll this Pi again".to_string()
            } else {
                format!("Fleet service returned HTTP {code}")
            };
            with_state(|s| s.last_error = Some(message));
        }
        Err(error) => {
            with_state(|s| s.last_error = Some(format!("Could not reach the fleet service: {error}")));
        }
    }
}

/// Best-effort background heartbeat loop (every 60 s). Runs only when
/// FLEET_ENABLED and a token are present; failures never block the Pi.
pub fn spawn_agent() {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        tick.tick().await;
        loop {
            heartbeat_once().await;
            tick.tick().await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn pi_id_prefers_configured_value() {
        assert_eq!(pi_id(&cfg(&[(PI_ID_KEY, "pi-garage")])), "pi-garage");
        let derived = pi_id(&HashMap::new());
        assert!(derived.starts_with("pi-"));
        assert_eq!(derived.len(), 15);
        assert_eq!(derived, pi_id(&HashMap::new()), "derived id is stable");
    }

    #[test]
    fn config_helpers_trim_url_and_parse_bool() {
        let c = cfg(&[(FLEET_ENABLED_KEY, "true"), (FLEET_URL_KEY, " https://fleet.lab.tharant.net/ ")]);
        assert!(fleet_enabled(&c));
        assert_eq!(fleet_url(&c).as_deref(), Some("https://fleet.lab.tharant.net"));
        assert!(!fleet_enabled(&cfg(&[(FLEET_ENABLED_KEY, "false")])));
        assert_eq!(token_path(&cfg(&[])), PathBuf::from(DEFAULT_TOKEN_FILE));
        assert_eq!(token_path(&cfg(&[(FLEET_TOKEN_FILE_KEY, "/tmp/t")])), PathBuf::from("/tmp/t"));
    }

    #[test]
    fn token_file_is_written_with_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("fleet-token");
        write_token(&path, "fp_abc123").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "fp_abc123");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(read_token(&path).as_deref(), Some("fp_abc123"));
    }
}
