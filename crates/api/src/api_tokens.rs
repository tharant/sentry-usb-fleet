//! Long-lived API tokens for scripts and iOS Shortcuts.
//!
//! A token is 32 random bytes shown once as `sut_<64 hex>`. Only its SHA-256
//! is stored, in `/root/.sentryusb/api-tokens.json`, the directory that is
//! bind-mounted from `/mutable/.sentryusb` so it survives the read-only root.
//! The file is created on the first token, so an upgraded install without it
//! simply has no tokens.
//!
//! Tokens are scoped: `auth_middleware` accepts a bearer only on the
//! allowlist in [`bearer_may_use`]. Managing tokens needs a web UI session
//! cookie, so a token can never mint or revoke tokens.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::auth::AuthState;

/// Where tokens live on a Pi. Bind-mounted from /mutable (readonly.rs).
pub const API_TOKENS_PATH: &str = "/root/.sentryusb/api-tokens.json";

const TOKEN_PREFIX: &str = "sut_";
const MAX_NAME_CHARS: usize = 64;
/// lastUsedAt is written to disk at most this often per token, so a busy
/// Shortcut doesn't turn every request into a file write.
const LAST_USED_PERSIST_SECS: i64 = 60 * 60;

/// One stored token. Only the SHA-256 of the token is kept.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenRecord {
    id: String,
    name: String,
    hash: String,
    created_at: i64,
    last_used_at: Option<i64>,
}

impl TokenRecord {
    fn summary(&self) -> TokenSummary {
        TokenSummary {
            id: self.id.clone(),
            name: self.name.clone(),
            created_at: self.created_at,
            last_used_at: self.last_used_at,
        }
    }
}

/// A token's public view. The hash never leaves the store.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenSummary {
    pub id: String,
    pub name: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

/// The result of creating a token: the only time the plaintext exists.
#[derive(Debug)]
pub struct CreatedToken {
    pub summary: TokenSummary,
    pub token: String,
}

#[derive(Debug)]
pub enum CreateError {
    InvalidName,
    Storage(String),
}

#[derive(Default)]
struct StoreState {
    records: Vec<TokenRecord>,
    /// lastUsedAt as last written to disk, per token id.
    persisted_last_used: HashMap<String, Option<i64>>,
    /// Set when the token file exists but couldn't be read or parsed.
    /// Writing would replace tokens we couldn't load, so writes refuse.
    load_error: Option<String>,
}

pub struct TokenStore {
    path: Option<PathBuf>,
    state: Mutex<StoreState>,
}

impl TokenStore {
    /// A store that holds nothing and can't persist (login disabled, tests).
    pub fn empty() -> Self {
        TokenStore {
            path: None,
            state: Mutex::new(StoreState::default()),
        }
    }

    /// Load the store at `path`. A missing file is an empty store; nothing is
    /// written until the first token is created. An unreadable or malformed
    /// file also loads empty, but the store refuses to create tokens (500)
    /// until that file is fixed or removed, so it is never silently replaced.
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let loaded = match std::fs::read_to_string(&path) {
            Ok(data) => serde_json::from_str(&data).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.to_string()),
        };
        let (records, load_error): (Vec<TokenRecord>, _) = match loaded {
            Ok(records) => (records, None),
            Err(e) => {
                let message = format!(
                    "API token file {} is unreadable ({e}); fix or remove it to manage tokens",
                    path.display()
                );
                warn!("[auth] {}", message);
                (Vec::new(), Some(message))
            }
        };
        if !records.is_empty() {
            info!("[auth] Loaded {} API token(s)", records.len());
        }
        let persisted_last_used = records
            .iter()
            .map(|r| (r.id.clone(), r.last_used_at))
            .collect();
        TokenStore {
            path: Some(path),
            state: Mutex::new(StoreState {
                records,
                persisted_last_used,
                load_error,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, StoreState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn list(&self) -> Vec<TokenSummary> {
        self.lock()
            .records
            .iter()
            .map(TokenRecord::summary)
            .collect()
    }

    /// Create a token named `name` (trimmed, 1–64 characters). The token is
    /// only returned once it is on disk, so it always survives a reboot.
    pub fn create(&self, name: &str, now: i64) -> Result<CreatedToken, CreateError> {
        let name = name.trim();
        let chars = name.chars().count();
        if chars == 0 || chars > MAX_NAME_CHARS {
            return Err(CreateError::InvalidName);
        }

        let rng = SystemRandom::new();
        let mut secret = [0u8; 32];
        rng.fill(&mut secret)
            .map_err(|_| CreateError::Storage("crypto random failed".into()))?;
        let token = format!("{TOKEN_PREFIX}{}", hex::encode(secret));

        let mut state = self.lock();
        if let Some(e) = &state.load_error {
            return Err(CreateError::Storage(e.clone()));
        }
        let id = loop {
            let mut raw = [0u8; 4];
            rng.fill(&mut raw)
                .map_err(|_| CreateError::Storage("crypto random failed".into()))?;
            let id = hex::encode(raw);
            if !state.records.iter().any(|r| r.id == id) {
                break id;
            }
        };
        let record = TokenRecord {
            id,
            name: name.to_string(),
            hash: hash_token(&token),
            created_at: now,
            last_used_at: None,
        };

        let mut records = state.records.clone();
        records.push(record.clone());
        self.write(&records).map_err(CreateError::Storage)?;
        state.persisted_last_used.insert(record.id.clone(), None);
        state.records = records;
        Ok(CreatedToken {
            summary: record.summary(),
            token,
        })
    }

    /// Revoke token `id`. `Ok(false)` when it doesn't exist. The token stays
    /// valid if the file can't be written, so memory and disk never disagree.
    pub fn revoke(&self, id: &str) -> std::io::Result<bool> {
        let mut state = self.lock();
        if !state.records.iter().any(|r| r.id == id) {
            return Ok(false);
        }
        let records: Vec<TokenRecord> = state
            .records
            .iter()
            .filter(|r| r.id != id)
            .cloned()
            .collect();
        self.write(&records).map_err(std::io::Error::other)?;
        state.records = records;
        state.persisted_last_used.remove(id);
        Ok(true)
    }

    /// True when `token` hashes to a stored token. Records the use in memory
    /// and writes it out at most once an hour per token, even when the write
    /// fails.
    pub fn verify(&self, token: &str, now: i64) -> bool {
        if !is_well_formed(token) {
            return false;
        }
        let presented = hash_token(token);
        let mut state = self.lock();
        // Compare against every hash without stopping early.
        let mut matched = None;
        for (i, record) in state.records.iter().enumerate() {
            if crate::auth::constant_time_eq(presented.as_bytes(), record.hash.as_bytes()) {
                matched = Some(i);
            }
        }
        let Some(i) = matched else {
            return false;
        };

        state.records[i].last_used_at = Some(now);
        let id = state.records[i].id.clone();
        let due = match state.persisted_last_used.get(&id).copied().flatten() {
            Some(written) => now - written >= LAST_USED_PERSIST_SECS,
            None => true,
        };
        if due {
            match self.write(&state.records) {
                Ok(()) => {
                    state.persisted_last_used.insert(id, Some(now));
                }
                Err(e) => {
                    // Record the attempt too, so a broken file is retried at
                    // most hourly rather than on every request.
                    state.persisted_last_used.insert(id, Some(now));
                    warn!("[auth] could not record API token use: {}", e);
                }
            }
        }
        true
    }

    /// Atomically replace the token file (tmp + 0600 + rename).
    fn write(&self, records: &[TokenRecord]) -> Result<(), String> {
        let Some(path) = &self.path else {
            return Err("no token file configured".into());
        };
        let data = serde_json::to_vec_pretty(records).map_err(|e| e.to_string())?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let mut tmp = path.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let result = (|| {
            use std::io::Write;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&tmp)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            }
            file.write_all(&data)?;
            file.sync_all()?;
            std::fs::rename(&tmp, path)
        })();
        if let Err(e) = result {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("write {}: {e}", path.display()));
        }
        Ok(())
    }
}

fn hash_token(token: &str) -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, token.as_bytes()).as_ref())
}

/// True for `sut_` followed by exactly 64 lowercase hex digits.
pub(crate) fn is_well_formed(token: &str) -> bool {
    token.strip_prefix(TOKEN_PREFIX).is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// Whether a request authenticated only by an API token may reach `path`.
///
/// Least privilege, since tokens cross the LAN over plain HTTP: tokens can
/// read status and trigger actions (including the Away Mode auto/manual and
/// Travel Mode toggles), but cannot change the rest of the configuration.
/// Allowed:
///
/// - `GET /api/status`
/// - lock chimes: `GET list`, `GET ble-shift-state`, `POST activate/{f}`,
///   `POST activate-ass/{f}`, `POST activate-by-name`, `POST clear-active`,
///   `POST clear-ass-active`, `POST randomize`, `POST randomize-on-connect`
/// - Away Mode: `POST enable`, `POST disable`, `DELETE /api/away-mode`,
///   `GET status`, `POST mode` (not `config`, which holds the home location)
/// - Travel Mode: `GET status`, `POST /api/travel-mode`
///
/// Everything else (uploads, deletes, volumes, random-config, the community
/// library, terminal, setup, files, system, updates, config, token
/// management) needs the web login.
pub(crate) fn bearer_may_use(method: &Method, path: &str) -> bool {
    let get = *method == Method::GET;
    let post = *method == Method::POST;
    // Routes match the raw path literally (percent-encoded chime names like
    // `Darth%20Vader.wav` are fine). Empty and dot segments are refused in
    // case anything in front of the router ever normalises paths.
    if path.contains("//")
        || path
            .split('/')
            .any(|segment| segment == "." || segment == "..")
    {
        return false;
    }
    if let Some(chime) = path.strip_prefix("/api/lockchime/") {
        let named = |prefix: &str| {
            chime
                .strip_prefix(prefix)
                .is_some_and(|file| !file.is_empty() && !file.contains('/'))
        };
        return match chime {
            "list" | "ble-shift-state" => get,
            "activate-by-name"
            | "clear-active"
            | "clear-ass-active"
            | "randomize"
            | "randomize-on-connect" => post,
            _ => post && (named("activate/") || named("activate-ass/")),
        };
    }
    // Read-only fleet/media routes: a companion app or service can inspect a
    // Pi and watch its drives/clips without the web login cookie. Tokens
    // never reach settings, system control, files, terminal, or updates.
    if get {
        if path.starts_with("/TeslaCam/") || path.starts_with("/fs/") {
            return true;
        }
        if matches!(
            path,
            "/api/status"
                | "/api/dashboard-snapshot"
                | "/api/status/storage"
                | "/api/profile"
                | "/api/system/version"
                | "/api/fleet/info"
                | "/api/fleet/status"
                | "/api/drives"
                | "/api/drives/routes"
                | "/api/drives/clip-ids"
                | "/api/drives/tags"
                | "/api/drives/status"
                | "/api/drives/stats"
                | "/api/drives/fsd-analytics"
                | "/api/drives/safety-analytics"
                | "/api/drives/migration-status"
                | "/api/clips"
                | "/api/clips/telemetry"
                | "/api/clips/freshness"
                | "/api/telemetry/tire-history"
                | "/api/charging"
                | "/api/charging/current"
                | "/api/charging/tags"
                | "/api/charging/home-sessions"
        ) {
            return true;
        }
        if let Some(rest) = path.strip_prefix("/api/drives/") {
            let parts: Vec<&str> = rest.split('/').collect();
            return match parts.as_slice() {
                [id] if !id.is_empty() => true,
                [id, "media" | "battery-series" | "temperature-series"] if !id.is_empty() => true,
                _ => false,
            };
        }
        if let Some(rest) = path.strip_prefix("/api/charging/") {
            return !rest.is_empty() && !rest.contains('/');
        }
    }
    match path {
        "/api/away-mode/status" | "/api/travel-mode/status" => get,
        "/api/away-mode/enable"
        | "/api/away-mode/disable"
        | "/api/away-mode/mode"
        | "/api/travel-mode" => post,
        "/api/away-mode" => *method == Method::DELETE,
        _ => false,
    }
}

fn json_error(status: StatusCode, message: &str) -> Response {
    (status, Json(serde_json::json!({ "error": message }))).into_response()
}

fn now_unix() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Token management needs a web UI session. Loopback and bearer tokens
/// don't count, so neither a local script nor a token can mint tokens.
fn require_session(auth: &AuthState, headers: &HeaderMap) -> Option<Response> {
    if crate::auth::session_from_headers(auth, headers) {
        None
    } else {
        Some(json_error(
            StatusCode::FORBIDDEN,
            "Sign in to the web UI to manage tokens",
        ))
    }
}

#[derive(Deserialize)]
pub struct CreateTokenRequest {
    name: String,
}

/// GET /api/auth/tokens
pub async fn list_tokens(State(auth): State<AuthState>, headers: HeaderMap) -> Response {
    if auth.auth_required() {
        if let Some(denied) = require_session(&auth, &headers) {
            return denied;
        }
    }
    Json(serde_json::json!({
        "authRequired": auth.auth_required(),
        "tokens": auth.tokens().list(),
    }))
    .into_response()
}

/// POST /api/auth/tokens
pub async fn create_token(
    State(auth): State<AuthState>,
    headers: HeaderMap,
    Json(req): Json<CreateTokenRequest>,
) -> Response {
    if !auth.auth_required() {
        return json_error(
            StatusCode::CONFLICT,
            "Set a web username and password first; without them the API is open and tokens aren't needed",
        );
    }
    if let Some(denied) = require_session(&auth, &headers) {
        return denied;
    }
    match auth.tokens().create(&req.name, now_unix()) {
        Ok(created) => {
            info!(
                "[auth] Created API token {} ({:?})",
                created.summary.id, created.summary.name
            );
            (
                StatusCode::CREATED,
                Json(serde_json::json!({
                    "id": created.summary.id,
                    "name": created.summary.name,
                    "createdAt": created.summary.created_at,
                    "token": created.token,
                })),
            )
                .into_response()
        }
        Err(CreateError::InvalidName) => json_error(
            StatusCode::BAD_REQUEST,
            "Token name must be 1 to 64 characters",
        ),
        Err(CreateError::Storage(e)) => {
            warn!("[auth] could not save API token: {}", e);
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not save the token",
            )
        }
    }
}

/// DELETE /api/auth/tokens/{id}
pub async fn revoke_token(
    State(auth): State<AuthState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    // Intentional: without a web login the whole API is open, so stored
    // tokens can still be cleaned up without a session.
    if auth.auth_required() {
        if let Some(denied) = require_session(&auth, &headers) {
            return denied;
        }
    }
    match auth.tokens().revoke(&id) {
        Ok(true) => {
            info!("[auth] Revoked API token {}", id);
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => json_error(StatusCode::NOT_FOUND, "No such token"),
        Err(e) => {
            warn!("[auth] could not revoke API token {}: {}", id, e);
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not revoke the token",
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::extract::Request;
    use axum::routing::{delete, get, post};
    use tower::ServiceExt;

    const NOW: i64 = 1_764_800_000;

    fn store_in(dir: &tempfile::TempDir) -> (TokenStore, PathBuf) {
        let path = dir.path().join("api-tokens.json");
        (TokenStore::open(&path), path)
    }

    // ---- store ----

    #[test]
    fn token_verifies_by_hash_and_file_has_no_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        let (store, path) = store_in(&dir);
        let created = store.create("Shortcuts", NOW).unwrap();
        assert!(is_well_formed(&created.token), "{}", created.token);
        assert!(store.verify(&created.token, NOW));

        let file = std::fs::read_to_string(&path).unwrap();
        assert!(!file.contains(&created.token));
        assert!(!file.contains(created.token.trim_start_matches("sut_")));
        let digest = ring::digest::digest(&ring::digest::SHA256, created.token.as_bytes());
        assert!(file.contains(&hex::encode(digest.as_ref())));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // A fresh store reading the same file accepts the same token.
        let reopened = TokenStore::open(&path);
        assert!(reopened.verify(&created.token, NOW));
        let mut wrong = created.token.clone();
        wrong.pop();
        wrong.push(if created.token.ends_with('0') {
            '1'
        } else {
            '0'
        });
        assert!(!reopened.verify(&wrong, NOW));
    }

    #[test]
    fn list_shows_metadata_but_never_the_hash() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = store_in(&dir);
        let created = store.create("  Garage door  ", NOW).unwrap();
        assert_eq!(created.summary.name, "Garage door");
        assert_eq!(created.summary.id.len(), 8);
        let list = store.list();
        assert_eq!(list, vec![created.summary.clone()]);
        let json = serde_json::to_string(&list).unwrap();
        assert!(json.contains("\"createdAt\""));
        assert!(!json.contains("hash"));
    }

    #[test]
    fn names_must_be_1_to_64_characters() {
        let dir = tempfile::tempdir().unwrap();
        let (store, path) = store_in(&dir);
        assert!(matches!(
            store.create("   ", NOW),
            Err(CreateError::InvalidName)
        ));
        assert!(matches!(
            store.create(&"x".repeat(65), NOW),
            Err(CreateError::InvalidName)
        ));
        assert!(store.create(&"é".repeat(64), NOW).is_ok());
        assert_eq!(store.list().len(), 1);
        assert!(path.exists());
    }

    #[test]
    fn revoked_token_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let (store, path) = store_in(&dir);
        let keep = store.create("keep", NOW).unwrap();
        let gone = store.create("gone", NOW).unwrap();
        assert!(store.revoke(&gone.summary.id).unwrap());
        assert!(!store.verify(&gone.token, NOW));
        assert!(store.verify(&keep.token, NOW));
        assert!(
            !store.revoke(&gone.summary.id).unwrap(),
            "second revoke is unknown"
        );
        // Revocation is on disk, not just in memory.
        let reopened = TokenStore::open(&path);
        assert!(!reopened.verify(&gone.token, NOW));
        assert!(reopened.verify(&keep.token, NOW));
    }

    #[test]
    fn create_fails_when_the_file_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        // The parent is a regular file, so neither mkdir nor the write can work.
        let blocker = dir.path().join("not-a-dir");
        std::fs::write(&blocker, "").unwrap();
        let store = TokenStore::open(blocker.join("api-tokens.json"));
        assert!(matches!(
            store.create("x", NOW),
            Err(CreateError::Storage(_))
        ));
        assert!(
            store.list().is_empty(),
            "a token that can't survive a reboot is never handed out"
        );
        assert!(matches!(
            TokenStore::empty().create("x", NOW),
            Err(CreateError::Storage(_))
        ));
    }

    #[test]
    fn last_used_is_kept_in_memory_and_persisted_at_most_hourly() {
        let dir = tempfile::tempdir().unwrap();
        let (store, path) = store_in(&dir);
        let created = store.create("x", NOW).unwrap();
        let on_disk = || TokenStore::open(&path).list()[0].last_used_at;

        assert!(store.verify(&created.token, NOW + 10));
        assert_eq!(store.list()[0].last_used_at, Some(NOW + 10));
        assert_eq!(on_disk(), Some(NOW + 10), "first use is persisted");

        assert!(store.verify(&created.token, NOW + 20));
        assert_eq!(store.list()[0].last_used_at, Some(NOW + 20));
        assert_eq!(on_disk(), Some(NOW + 10), "no write within the hour");

        assert!(store.verify(&created.token, NOW + 10 + 3600));
        assert_eq!(on_disk(), Some(NOW + 10 + 3600));
    }

    #[test]
    fn failing_last_used_write_is_retried_at_most_hourly() {
        let dir = tempfile::tempdir().unwrap();
        let (store, path) = store_in(&dir);
        let created = store.create("x", NOW).unwrap();

        // Make the write fail: the target path is now a directory, so the
        // atomic rename cannot land. (Works even when the tests run as root.)
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(
            store.verify(&created.token, NOW + 10),
            "verification still succeeds"
        );

        // Clear the obstruction: a write is possible again, but the failed
        // attempt must hold it off for the rest of the hour.
        std::fs::remove_dir(&path).unwrap();
        assert!(store.verify(&created.token, NOW + 20));
        assert!(!path.exists(), "a failed write must not be retried at once");

        assert!(store.verify(&created.token, NOW + 10 + 3600));
        assert!(path.exists(), "the next hourly attempt writes the file");
        assert_eq!(
            TokenStore::open(&path).list()[0].last_used_at,
            Some(NOW + 10 + 3600)
        );
    }

    #[test]
    fn upgrade_from_previous_release_no_token_file() {
        let dir = tempfile::tempdir().unwrap();
        let (store, path) = store_in(&dir);
        assert!(store.list().is_empty());
        assert!(!store.verify(&format!("sut_{}", "a".repeat(64)), NOW));
        assert!(!path.exists(), "nothing is written until the first token");
        store.create("first", NOW).unwrap();
        assert!(path.exists());
    }

    #[test]
    fn unreadable_token_file_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("api-tokens.json");
        std::fs::write(&path, "{ not json").unwrap();
        let store = TokenStore::open(&path);
        assert!(store.list().is_empty());
        assert!(matches!(
            store.create("x", NOW),
            Err(CreateError::Storage(_))
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json");
    }

    #[test]
    fn token_format_is_strict() {
        let hex64 = "0123456789abcdef".repeat(4);
        assert!(is_well_formed(&format!("sut_{hex64}")));
        assert!(!is_well_formed(&format!("sut_{}", hex64.to_uppercase())));
        assert!(!is_well_formed(&format!("sut_{}", &hex64[1..])));
        assert!(!is_well_formed(&format!("sut_{hex64}0")));
        assert!(!is_well_formed(&format!("SUT_{hex64}")));
        assert!(!is_well_formed(&hex64));
        assert!(!is_well_formed(""));
    }

    #[test]
    fn allowlist_covers_read_only_fleet_media_chimes_and_actions() {
        let get = Method::GET;
        let post = Method::POST;
        for (method, path) in [
            (&get, "/api/status"),
            (&get, "/api/system/version"),
            (&get, "/api/drives"),
            (&get, "/api/drives/0"),
            (&get, "/api/drives/2025-01-15T12:30:45.000"),
            (&get, "/api/drives/0/media"),
            (&get, "/api/drives/0/battery-series"),
            (&get, "/api/clips"),
            (&get, "/api/clips/telemetry"),
            (&get, "/api/charging"),
            (&get, "/api/charging/0"),
            (&get, "/TeslaCam/SavedClips/event/front.mp4"),
            (&get, "/fs/Music/song.mp3"),
            (&get, "/api/lockchime/list"),
            (&get, "/api/lockchime/ble-shift-state"),
            (&post, "/api/lockchime/activate/Darth%20Vader.wav"),
            (&post, "/api/lockchime/activate-ass/Beep.wav"),
            (&post, "/api/lockchime/activate-by-name"),
            (&post, "/api/lockchime/clear-active"),
            (&post, "/api/lockchime/clear-ass-active"),
            (&post, "/api/lockchime/randomize"),
            (&post, "/api/lockchime/randomize-on-connect"),
            (&post, "/api/away-mode/enable"),
            (&post, "/api/away-mode/disable"),
            (&Method::DELETE, "/api/away-mode"),
            (&get, "/api/away-mode/status"),
            (&post, "/api/away-mode/mode"),
            (&get, "/api/travel-mode/status"),
            (&post, "/api/travel-mode"),
        ] {
            assert!(
                bearer_may_use(method, path),
                "{method} {path} should be allowed"
            );
        }
        for (method, path) in [
            (&get, "/api/terminal"),
            (&get, "/api/ws"),
            (&get, "/api/setup/config"),
            (&get, "/api/auth/tokens"),
            (&post, "/api/auth/tokens"),
            (&get, "/api/files/ls"),
            (&post, "/api/system/reboot"),
            (&post, "/api/update/install"),
            (&get, "/api/config"),
            (&post, "/api/system/backup"),
            (&post, "/api/lockchime/upload"),
            (&post, "/api/lockchime/community/upload"),
            (&post, "/api/lockchime/community/admin/validate"),
            (&get, "/api/lockchime/community/library"),
            (&get, "/api/lockchime/community/stream/abc"),
            (&post, "/api/lockchime/community/download/abc"),
            (&Method::PUT, "/api/lockchime/volume/Darth.wav"),
            (&get, "/api/lockchime/random-config"),
            (&Method::PUT, "/api/lockchime/random-config"),
            (&Method::DELETE, "/api/lockchime/Darth.wav"),
            (&get, "/api/lockchime/activate/Darth.wav"),
            (&post, "/api/lockchime/activate/"),
            (&post, "/api/lockchime/list"),
            (&get, "/api/away-mode/config"),
            (&Method::PUT, "/api/away-mode/config"),
            (&get, "/api/away-mode/enable"),
            (&post, "/api/lockchime/../terminal"),
            (&post, "/api/lockchime//x"),
            (&post, "/api/lockchime/./upload"),
            (&get, "/api/travel-modes"),
            (&get, "/api/away-modex"),
            (&post, "/api/drives/0/media"),
            (&get, "/api/drives/0/media/extra"),
            (&get, "/api/drives/data/download"),
            (&get, "/api/setup/config"),
            (&get, "/api/config"),
            (&get, "/api/files/download"),
            (&get, "/TeslaCam"),
        ] {
            assert!(
                !bearer_may_use(method, path),
                "{method} {path} should be denied"
            );
        }
    }

    // ---- middleware + handlers ----

    fn app(auth: &AuthState) -> axum::Router {
        axum::Router::new()
            .route("/api/status", get(|| async { "status" }))
            .route("/api/terminal", get(|| async { "terminal" }))
            .route("/api/files/ls", get(|| async { "files" }))
            .route("/api/lockchime/list", get(|| async { "chimes" }))
            .route("/api/lockchime/upload", post(|| async { "uploaded" }))
            .route("/api/auth/tokens", get(list_tokens).post(create_token))
            .route("/api/auth/tokens/{id}", delete(revoke_token))
            .layer(axum::middleware::from_fn_with_state(
                auth.clone(),
                crate::auth::auth_middleware,
            ))
            .with_state(auth.clone())
    }

    struct Call<'a> {
        method: Method,
        path: &'a str,
        bearer: Option<&'a str>,
        cookie: Option<String>,
        peer: &'a str,
        body: Option<&'a str>,
    }

    impl<'a> Call<'a> {
        fn new(method: Method, path: &'a str) -> Self {
            Call {
                method,
                path,
                bearer: None,
                cookie: None,
                peer: "192.168.4.2:5000",
                body: None,
            }
        }
    }

    async fn send(app: axum::Router, call: Call<'_>) -> (StatusCode, serde_json::Value) {
        let mut req = Request::builder().method(call.method).uri(call.path);
        if let Some(b) = call.bearer {
            req = req.header("authorization", b);
        }
        if let Some(c) = &call.cookie {
            req = req.header("cookie", c);
        }
        if call.body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let mut req = req
            .body(
                call.body
                    .map(|b| Body::from(b.to_string()))
                    .unwrap_or_else(Body::empty),
            )
            .unwrap();
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo::<std::net::SocketAddr>(
                call.peer.parse().unwrap(),
            ));
        let res = app.oneshot(req).await.unwrap();
        let status = res.status();
        let body = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap();
        let json = serde_json::from_slice(&body)
            .unwrap_or_else(|_| serde_json::Value::String(String::from_utf8_lossy(&body).into()));
        (status, json)
    }

    fn auth_with_store(dir: &tempfile::TempDir) -> AuthState {
        AuthState::for_tests_with_tokens(None, "admin", "secret", true, store_in(dir).0)
    }

    fn session_cookie(auth: &AuthState) -> String {
        format!("sentryusb_session={}", auth.create_session().unwrap())
    }

    #[tokio::test]
    async fn bearer_passes_middleware_when_auth_required() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_with_store(&dir);
        let created = auth.tokens().create("x", NOW).unwrap();
        let header = format!("Bearer {}", created.token);
        let mut call = Call::new(Method::GET, "/api/lockchime/list");
        call.bearer = Some(&header);
        assert_eq!(
            send(app(&auth), call).await,
            (StatusCode::OK, "chimes".into())
        );
        // Scheme is case-insensitive.
        let header = format!("bEaReR {}", created.token);
        let mut call = Call::new(Method::GET, "/api/lockchime/list");
        call.bearer = Some(&header);
        assert_eq!(send(app(&auth), call).await.0, StatusCode::OK);
        // Without anything, still 401.
        assert_eq!(
            send(app(&auth), Call::new(Method::GET, "/api/lockchime/list"))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn revoked_bearer_is_401() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_with_store(&dir);
        let created = auth.tokens().create("x", NOW).unwrap();
        auth.tokens().revoke(&created.summary.id).unwrap();
        let header = format!("Bearer {}", created.token);
        let mut call = Call::new(Method::GET, "/api/lockchime/list");
        call.bearer = Some(&header);
        assert_eq!(send(app(&auth), call).await.0, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn malformed_bearer_is_401_not_500() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_with_store(&dir);
        auth.tokens().create("x", NOW).unwrap();
        let unknown = format!("Bearer sut_{}", "f".repeat(64));
        for header in [
            "Bearer",
            "Bearer ",
            "Bearer sut_",
            "Bearer sut_zz",
            "Basic YWRtaW46c2VjcmV0",
            "sut_0000",
            &unknown,
        ] {
            let mut call = Call::new(Method::GET, "/api/lockchime/list");
            call.bearer = Some(header);
            let (status, body) = send(app(&auth), call).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{header:?} → {body}");
        }
    }

    #[tokio::test]
    async fn bearer_rejected_outside_allowlist() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_with_store(&dir);
        let created = auth.tokens().create("x", NOW).unwrap();
        let header = format!("Bearer {}", created.token);
        for (method, path) in [
            (Method::GET, "/api/terminal"),
            (Method::POST, "/api/lockchime/upload"),
        ] {
            let mut call = Call::new(method, path);
            call.bearer = Some(&header);
            let (status, body) = send(app(&auth), call).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
            assert_eq!(body["error"], "API tokens can't use this endpoint");
        }
    }

    #[tokio::test]
    async fn forbidden_route_does_not_count_as_use() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_with_store(&dir);
        let created = auth.tokens().create("x", NOW).unwrap();
        let header = format!("Bearer {}", created.token);
        let mut call = Call::new(Method::GET, "/api/terminal");
        call.bearer = Some(&header);
        assert_eq!(send(app(&auth), call).await.0, StatusCode::FORBIDDEN);
        assert_eq!(auth.tokens().list()[0].last_used_at, None);
    }

    #[tokio::test]
    async fn bearer_denied_on_files() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_with_store(&dir);
        let created = auth.tokens().create("x", NOW).unwrap();
        let header = format!("Bearer {}", created.token);
        let mut call = Call::new(Method::GET, "/api/files/ls");
        call.bearer = Some(&header);
        assert_eq!(send(app(&auth), call).await.0, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn bearer_cannot_create_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_with_store(&dir);
        let created = auth.tokens().create("x", NOW).unwrap();
        let header = format!("Bearer {}", created.token);
        let mut call = Call::new(Method::POST, "/api/auth/tokens");
        call.bearer = Some(&header);
        call.body = Some(r#"{"name":"minted"}"#);
        assert_eq!(send(app(&auth), call).await.0, StatusCode::FORBIDDEN);
        assert_eq!(auth.tokens().list().len(), 1);
    }

    #[tokio::test]
    async fn loopback_without_cookie_cannot_create_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_with_store(&dir);
        for (method, path, body) in [
            (Method::POST, "/api/auth/tokens", Some(r#"{"name":"x"}"#)),
            (Method::GET, "/api/auth/tokens", None),
            (Method::DELETE, "/api/auth/tokens/abcd1234", None),
        ] {
            let mut call = Call::new(method, path);
            call.peer = "127.0.0.1:5000";
            call.body = body;
            let (status, body) = send(app(&auth), call).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
            assert_eq!(body["error"], "Sign in to the web UI to manage tokens");
        }
        assert!(auth.tokens().list().is_empty());
    }

    #[tokio::test]
    async fn session_can_create_list_and_revoke() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_with_store(&dir);
        let cookie = session_cookie(&auth);

        let mut call = Call::new(Method::POST, "/api/auth/tokens");
        call.cookie = Some(cookie.clone());
        call.body = Some(r#"{"name":"Shortcuts"}"#);
        let (status, created) = send(app(&auth), call).await;
        assert_eq!(status, StatusCode::CREATED);
        let token = created["token"].as_str().unwrap().to_string();
        assert!(is_well_formed(&token));
        assert_eq!(created["name"], "Shortcuts");
        assert!(created["createdAt"].as_i64().is_some());
        let id = created["id"].as_str().unwrap().to_string();

        let mut call = Call::new(Method::GET, "/api/auth/tokens");
        call.cookie = Some(cookie.clone());
        let (status, list) = send(app(&auth), call).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["authRequired"], true);
        assert_eq!(list["tokens"][0]["id"], id.as_str());
        assert!(list["tokens"][0].get("hash").is_none());
        assert!(list["tokens"][0].get("token").is_none());

        let mut call = Call::new(Method::POST, "/api/auth/tokens");
        call.cookie = Some(cookie.clone());
        call.body = Some(r#"{"name":""}"#);
        assert_eq!(send(app(&auth), call).await.0, StatusCode::BAD_REQUEST);

        let path = format!("/api/auth/tokens/{id}");
        let mut call = Call::new(Method::DELETE, &path);
        call.cookie = Some(cookie.clone());
        assert_eq!(send(app(&auth), call).await.0, StatusCode::NO_CONTENT);
        let mut call = Call::new(Method::DELETE, &path);
        call.cookie = Some(cookie);
        assert_eq!(send(app(&auth), call).await.0, StatusCode::NOT_FOUND);
        assert!(!auth.tokens().verify(&token, NOW));
    }

    #[tokio::test]
    async fn create_returns_500_when_storage_fails() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("not-a-dir");
        std::fs::write(&blocker, "").unwrap();
        let auth =
            AuthState::for_tests_with_tokens(None, "admin", "secret", true, TokenStore::open(blocker.join("t.json")));
        let mut call = Call::new(Method::POST, "/api/auth/tokens");
        call.cookie = Some(session_cookie(&auth));
        call.body = Some(r#"{"name":"x"}"#);
        let (status, body) = send(app(&auth), call).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body.get("token").is_none());
    }

    #[tokio::test]
    async fn create_token_refused_when_login_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthState::for_tests_with_tokens(None, "", "", false, store_in(&dir).0);
        let mut call = Call::new(Method::POST, "/api/auth/tokens");
        call.body = Some(r#"{"name":"x"}"#);
        let (status, body) = send(app(&auth), call).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            body["error"],
            "Set a web username and password first; without them the API is open and tokens aren't needed"
        );
        let (status, list) = send(app(&auth), Call::new(Method::GET, "/api/auth/tokens")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["authRequired"], false);
        assert_eq!(list["tokens"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn upgrade_without_token_file_keeps_sessions_working() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_with_store(&dir);
        let path = dir.path().join("api-tokens.json");
        let mut call = Call::new(Method::GET, "/api/lockchime/list");
        let header = format!("Bearer sut_{}", "a".repeat(64));
        call.bearer = Some(&header);
        assert_eq!(send(app(&auth), call).await.0, StatusCode::UNAUTHORIZED);
        let mut call = Call::new(Method::GET, "/api/terminal");
        call.cookie = Some(session_cookie(&auth));
        assert_eq!(
            send(app(&auth), call).await,
            (StatusCode::OK, "terminal".into())
        );
        let mut call = Call::new(Method::GET, "/api/auth/tokens");
        call.cookie = Some(session_cookie(&auth));
        let (_, list) = send(app(&auth), call).await;
        assert_eq!(list["tokens"], serde_json::json!([]));
        assert!(!path.exists());
    }
}
