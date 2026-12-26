//! Tailscale status and live actions.
//!
//! Installation and persistent configuration happen in the setup runner so
//! they run with the root filesystem writable and survive the read-only
//! reboot. These endpoints report `tailscale status --json`, start the
//! browser sign-in flow (with or without a staged one-time auth key), and
//! disconnect or sign out without a restart.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;

use crate::router::AppState;

static CONNECTING: AtomicBool = AtomicBool::new(false);
static ACTION_ERROR: Mutex<Option<String>> = Mutex::new(None);

fn set_action_error(message: Option<String>) {
    if let Ok(mut slot) = ACTION_ERROR.lock() {
        *slot = message;
    }
}

fn action_error() -> Option<String> {
    ACTION_ERROR.lock().ok().and_then(|slot| slot.clone())
}

fn load_settings() -> Result<sentryusb_config::TailscaleSettings, String> {
    let config_path = sentryusb_config::find_config_path();
    let (active, _) = sentryusb_config::parse_file(config_path)
        .map_err(|e| format!("could not read configuration: {e}"))?;
    let settings = sentryusb_config::validate_tailscale_settings(&active)
        .map_err(|e| format!("Tailscale settings are invalid: {e}"))?;
    if !settings.enabled {
        return Err("Enable Tailscale and apply the settings first".into());
    }
    Ok(settings)
}

/// GET /api/tailscale/status
pub async fn get_status() -> (StatusCode, Json<serde_json::Value>) {
    let status = sentryusb_setup::tailscale::check_status().await;
    let mut value = serde_json::to_value(status).unwrap_or_default();
    value["connecting"] = CONNECTING.load(Ordering::SeqCst).into();
    value["action_error"] = serde_json::json!(action_error());
    (StatusCode::OK, Json(value))
}

/// POST /api/tailscale/connect
///
/// If a one-time enrollment key was staged by the last settings save, it is
/// consumed now; otherwise the browser sign-in flow starts and the status
/// endpoint exposes its `auth_url` once tailscaled has one.
pub async fn connect(State(s): State<AppState>) -> (StatusCode, Json<serde_json::Value>) {
    let settings = match load_settings() {
        Ok(settings) => settings,
        Err(error) => return crate::json_error(StatusCode::BAD_REQUEST, &error),
    };
    if !sentryusb_setup::tailscale::installed() {
        return crate::json_error(
            StatusCode::BAD_REQUEST,
            "Tailscale is not installed yet. Apply the Tailscale settings first.",
        );
    }
    if CONNECTING.swap(true, Ordering::SeqCst) {
        return crate::json_error(StatusCode::CONFLICT, "Tailscale is already connecting");
    }
    set_action_error(None);
    let hub = s.hub.clone();
    tokio::spawn(async move {
        let result = async {
            if let Some(key) = sentryusb_setup::tailscale::take_enrollment_key() {
                sentryusb_setup::tailscale::up_with_auth_key(
                    &settings,
                    &key,
                    Duration::from_secs(75),
                )
                .await
                .map(|_| "Tailscale joined the tailnet.".to_string())
                .map_err(|error| format!("Tailscale could not join the tailnet: {error}"))
            } else {
                sentryusb_setup::tailscale::begin_browser_login().await?;
                Ok("Tailscale sign-in started.".to_string())
            }
        }
        .await;
        match &result {
            Ok(_) => set_action_error(None),
            Err(error) => {
                tracing::warn!("[tailscale] {error}");
                set_action_error(Some(error.clone()));
            }
        }
        CONNECTING.store(false, Ordering::SeqCst);
        hub.broadcast(
            "tailscale_status",
            serde_json::json!({
                "status": if result.is_ok() { "ok" } else { "error" },
                "error": result.err(),
            }),
        );
    });
    crate::json_response(
        StatusCode::ACCEPTED,
        serde_json::json!({"status": "started"}),
    )
}

async fn run_action(args: &[&str], action: &str) -> (StatusCode, Json<serde_json::Value>) {
    if !sentryusb_setup::tailscale::installed() {
        return crate::json_error(StatusCode::BAD_REQUEST, "Tailscale is not installed");
    }
    match sentryusb_shell::run_with_timeout(Duration::from_secs(15), "tailscale", args).await {
        Ok(_) => {
            set_action_error(None);
            crate::json_response(StatusCode::OK, serde_json::json!({"status": action}))
        }
        Err(error) => {
            let message = format!("Tailscale {action} failed: {error}");
            set_action_error(Some(message.clone()));
            crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, &message)
        }
    }
}

/// POST /api/tailscale/disconnect
pub async fn disconnect(State(s): State<AppState>) -> (StatusCode, Json<serde_json::Value>) {
    let response = run_action(&["down"], "disconnect").await;
    s.hub.broadcast(
        "tailscale_status",
        serde_json::json!({"status": "disconnected"}),
    );
    response
}

/// POST /api/tailscale/logout
pub async fn logout(State(s): State<AppState>) -> (StatusCode, Json<serde_json::Value>) {
    let response = run_action(&["logout"], "sign out").await;
    sentryusb_setup::tailscale::clear_enrollment_key();
    s.hub.broadcast(
        "tailscale_status",
        serde_json::json!({"status": "logged_out"}),
    );
    response
}

/// POST /api/tailscale/clear-key — discard a staged one-time key without
/// connecting (used after a failed enrollment attempt).
pub async fn clear_key() -> (StatusCode, Json<serde_json::Value>) {
    sentryusb_setup::tailscale::clear_enrollment_key();
    set_action_error(None);
    crate::json_response(StatusCode::OK, serde_json::json!({"status": "cleared"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_error_round_trips() {
        set_action_error(Some("boom".into()));
        assert_eq!(action_error().as_deref(), Some("boom"));
        set_action_error(None);
        assert_eq!(action_error(), None);
    }
}
