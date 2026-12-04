//! `GET`/`PUT /api/setup/rclone-s3`: the S3-compatible rclone remote the
//! setup wizard writes.
//!
//! The secret is written here, by Rust, into `rclone.conf` (mode 0600) and
//! nowhere else: it's never returned, logged, or put on a command line. The
//! PUT response carries only the two values that go into `sentryusb.conf`.
//! Like the rest of `/api/setup/*`, these routes are open until setup has
//! finished and need a session afterwards (`auth_middleware`).

use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use tracing::info;

use crate::router::AppState;

/// `/root/.config/rclone`; on a finished install a symlink into `/mutable`.
const RCLONE_CONF_DIR: &str = "/root/.config/rclone";

/// Serializes the read-modify-write of rclone.conf between requests.
static RCLONE_CONF_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Body of `PUT /api/setup/rclone-s3`.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct S3RemoteRequest {
    endpoint: String,
    #[serde(default)]
    region: String,
    bucket: String,
    #[serde(default)]
    prefix: Option<String>,
    access_key_id: String,
    /// Absent or empty keeps the secret already stored for the remote.
    #[serde(default)]
    secret_access_key: Option<String>,
    #[serde(default = "default_path_style")]
    path_style: bool,
}

impl std::fmt::Debug for S3RemoteRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3RemoteRequest")
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .field("access_key_id", &self.access_key_id)
            .field(
                "secret_access_key",
                &self.secret_access_key.as_ref().map(|_| "<redacted>"),
            )
            .field("path_style", &self.path_style)
            .finish()
    }
}

fn default_path_style() -> bool {
    true
}

/// The two values the wizard puts into `sentryusb.conf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct S3WriteOutcome {
    pub drive: String,
    pub path: String,
}

/// Why a PUT didn't write.
#[derive(Debug)]
pub(crate) enum S3WriteError {
    /// The request itself is wrong (bucket, endpoint, missing secret).
    Invalid(String),
    /// rclone.conf is encrypted; only `rclone config` can edit it.
    Encrypted,
    /// rclone.conf couldn't be read or written; nothing was changed.
    Io(String),
}

const ENCRYPTED_MESSAGE: &str = "rclone.conf is encrypted; edit it with rclone config";

impl S3WriteError {
    fn into_response(self) -> (StatusCode, Json<serde_json::Value>) {
        match self {
            S3WriteError::Invalid(msg) => crate::json_error(StatusCode::BAD_REQUEST, &msg),
            S3WriteError::Encrypted => crate::json_error(StatusCode::CONFLICT, ENCRYPTED_MESSAGE),
            S3WriteError::Io(msg) => crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, &msg),
        }
    }
}

/// Rejects a bucket that isn't a single name.
fn validate_bucket(bucket: &str) -> Result<(), String> {
    let bucket = bucket.trim();
    if bucket.is_empty() {
        return Err("bucket is required".into());
    }
    if bucket == "." || bucket == ".." || bucket.contains('/') {
        return Err("bucket must be a single name without '/'".into());
    }
    if bucket.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("bucket must not contain whitespace".into());
    }
    Ok(())
}

/// `bucket[/prefix]`, as `RCLONE_PATH` expects.
fn rclone_path_for(bucket: &str, prefix: Option<&str>) -> Result<String, String> {
    validate_bucket(bucket)?;
    let bucket = bucket.trim();
    let prefix = prefix.unwrap_or("").trim().trim_matches('/');
    if prefix.contains(['\n', '\r']) {
        return Err("path prefix must not contain a newline".into());
    }
    Ok(if prefix.is_empty() {
        bucket.to_string()
    } else {
        format!("{}/{}", bucket, prefix)
    })
}

/// Where rclone.conf lives behind `root_dir` (`/root/.config/rclone`).
///
/// A symlink (to `/mutable/configs/rclone` on a finished install) is
/// followed so the write lands on writable storage. A missing `root_dir`
/// is fine: the writer creates it, and setup later migrates it to
/// `/mutable`. A dangling link is an error rather than something to
/// replace, since it means `/mutable` isn't mounted.
pub(crate) fn resolve_rclone_conf(root_dir: &Path) -> std::io::Result<PathBuf> {
    match std::fs::symlink_metadata(root_dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(root_dir.join("rclone.conf")),
        Err(e) => Err(e),
        Ok(meta) if meta.file_type().is_symlink() || meta.is_dir() => {
            match std::fs::canonicalize(root_dir) {
                Ok(dir) if dir.is_dir() => Ok(dir.join("rclone.conf")),
                Ok(dir) => Err(std::io::Error::other(format!(
                    "{} points at {}, which isn't a directory",
                    root_dir.display(),
                    dir.display()
                ))),
                Err(_) => Err(std::io::Error::other(format!(
                    "{} points at a missing directory; is /mutable mounted?",
                    root_dir.display()
                ))),
            }
        }
        Ok(_) => Err(std::io::Error::other(format!(
            "{} isn't a directory",
            root_dir.display()
        ))),
    }
}

/// rclone.conf's text; `None` only when the file doesn't exist. Any other
/// failure (I/O, not UTF-8, a directory) is an error, so a caller never
/// mistakes an unreadable file for an empty one and overwrites it.
fn read_rclone_conf(path: &Path) -> std::io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Unique temp file + fsync + rename + directory fsync, mode 0600:
/// rclone.conf holds the S3 secret, and the Pi can lose power any time.
fn write_private_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".rclone.conf.{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)?;
        std::fs::File::open(dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Writes the wizard's S3 remote into `path`, returning the two config keys.
pub(crate) fn write_s3_remote_at(
    path: &Path,
    req: &S3RemoteRequest,
) -> Result<S3WriteOutcome, S3WriteError> {
    let rpath =
        rclone_path_for(&req.bucket, req.prefix.as_deref()).map_err(S3WriteError::Invalid)?;
    let _guard = RCLONE_CONF_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let existing = read_rclone_conf(path)
        .map_err(|e| S3WriteError::Io(format!("Failed to read {}: {}", path.display(), e)))?
        .unwrap_or_default();
    if sentryusb_archive_media::is_encrypted(&existing) {
        return Err(S3WriteError::Encrypted);
    }
    let spec = sentryusb_archive_media::S3RemoteSpec {
        endpoint: req.endpoint.trim().to_string(),
        region: req.region.trim().to_string(),
        access_key_id: req.access_key_id.trim().to_string(),
        secret_access_key: req.secret_access_key.clone(),
        path_style: req.path_style,
    };
    let text = sentryusb_archive_media::upsert_s3_remote(
        &existing,
        sentryusb_archive_media::WIZARD_REMOTE,
        &spec,
    )
    .map_err(|e| S3WriteError::Invalid(format!("{:#}", e)))?;
    write_private_atomic(path, &text)
        .map_err(|e| S3WriteError::Io(format!("Failed to write {}: {}", path.display(), e)))?;
    info!(
        "[setup] wrote rclone remote [{}] to {} (RCLONE_PATH={})",
        sentryusb_archive_media::WIZARD_REMOTE,
        path.display(),
        rpath
    );
    Ok(S3WriteOutcome {
        drive: sentryusb_archive_media::WIZARD_REMOTE.to_string(),
        path: rpath,
    })
}

/// The stored remote's non-secret fields; never includes the secret itself.
pub(crate) fn s3_remote_json(remote: &sentryusb_archive_media::RcloneRemote) -> serde_json::Value {
    let fields = &remote.fields;
    let get = |key: &str| fields.get(key).cloned().unwrap_or_default();
    serde_json::json!({
        "endpoint": get("endpoint"),
        "region": if get("region").is_empty() { "us-east-1".to_string() } else { get("region") },
        "accessKeyId": get("access_key_id"),
        "pathStyle": !matches!(get("force_path_style").to_ascii_lowercase().as_str(), "false" | "f" | "0"),
        "secretSet": fields
            .get("secret_access_key")
            .is_some_and(|secret| !secret.is_empty()),
        "kind": remote.kind,
    })
}

/// `(bucket, prefix)` from the active sentryusb.conf, empty unless the
/// wizard's remote is the configured one.
pub(crate) fn split_rclone_path(
    conf: &std::collections::HashMap<String, String>,
) -> (String, String) {
    let drive = conf.get("RCLONE_DRIVE").map(String::as_str).unwrap_or("");
    if drive != sentryusb_archive_media::WIZARD_REMOTE {
        return (String::new(), String::new());
    }
    let path = conf.get("RCLONE_PATH").map(|p| p.trim()).unwrap_or("");
    match path.split_once('/') {
        Some((bucket, prefix)) => (bucket.to_string(), prefix.trim_matches('/').to_string()),
        None => (path.to_string(), String::new()),
    }
}

/// The GET response for the rclone.conf at `root_dir`.
pub(crate) fn rclone_s3_view(
    conf: &std::collections::HashMap<String, String>,
    root_dir: &Path,
) -> (StatusCode, Json<serde_json::Value>) {
    let not_configured = || crate::json_error(StatusCode::NOT_FOUND, "No S3 remote is configured");
    let path = match resolve_rclone_conf(root_dir) {
        Ok(path) => path,
        Err(e) => {
            return crate::json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("Failed to find rclone.conf: {}", e),
            );
        }
    };
    let text = match read_rclone_conf(&path) {
        Ok(Some(text)) => text,
        Ok(None) => return not_configured(),
        Err(e) => {
            return crate::json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("Failed to read {}: {}", path.display(), e),
            );
        }
    };
    if sentryusb_archive_media::is_encrypted(&text) {
        return crate::json_error(StatusCode::CONFLICT, ENCRYPTED_MESSAGE);
    }
    let remote = match sentryusb_archive_media::parse_rclone_conf(&text) {
        Ok(remotes) => remotes
            .into_iter()
            .find(|remote| remote.name == sentryusb_archive_media::WIZARD_REMOTE),
        Err(e) => {
            return crate::json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("Failed to read rclone.conf: {}", e),
            );
        }
    };
    let Some(remote) = remote else {
        return not_configured();
    };

    let mut body = s3_remote_json(&remote);
    let (bucket, prefix) = split_rclone_path(conf);
    body["bucket"] = bucket.into();
    body["prefix"] = prefix.into();
    (StatusCode::OK, Json(body))
}

/// GET /api/setup/rclone-s3
///
/// The stored remote minus its secret, plus `secretSet`. Bucket and prefix
/// come from `RCLONE_PATH` in sentryusb.conf, since rclone.conf doesn't hold
/// them. Read-only: it doesn't run the `/mutable` migration.
pub async fn get_rclone_s3(State(_s): State<AppState>) -> (StatusCode, Json<serde_json::Value>) {
    let conf = match sentryusb_config::parse_file(sentryusb_config::find_config_path()) {
        Ok((active, _)) => active,
        Err(e) => {
            return crate::json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("Failed to read config: {}", e),
            );
        }
    };
    rclone_s3_view(&conf, Path::new(RCLONE_CONF_DIR))
}

/// PUT /api/setup/rclone-s3
///
/// Only writes the file. rclone itself is installed by the archive test and
/// by setup's `configure_archive`, not here.
pub async fn put_rclone_s3(
    State(_s): State<AppState>,
    Json(req): Json<S3RemoteRequest>,
) -> (StatusCode, Json<serde_json::Value>) {
    if let Err(e) = rclone_path_for(&req.bucket, req.prefix.as_deref()) {
        return crate::json_error(StatusCode::BAD_REQUEST, &e);
    }

    // On a finished install, move the config onto /mutable first so the
    // write survives the read-only root.
    if let Err(e) = sentryusb_setup::archive::ensure_rclone_config_on_mutable().await {
        tracing::warn!("[setup] could not move the rclone config to /mutable: {e}");
    }
    // That migration restores a read-only root; before partitioning the file
    // lands under /root, which needs it writable.
    let _ = sentryusb_shell::run("mount", &["/", "-o", "remount,rw"]).await;

    let path = match resolve_rclone_conf(Path::new(RCLONE_CONF_DIR)) {
        Ok(path) => path,
        Err(e) => {
            return crate::json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("Failed to find rclone.conf: {}", e),
            );
        }
    };
    match write_s3_remote_at(&path, &req) {
        Ok(out) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "RCLONE_DRIVE": out.drive,
                "RCLONE_PATH": out.path,
            })),
        ),
        Err(e) => e.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `MakeWriter` into a shared buffer, so a test can assert what setup logs.
    #[derive(Clone)]
    struct LogCapture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for LogCapture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogCapture {
        type Writer = LogCapture;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    /// tracing caches callsite interest globally; a parallel test hitting the
    /// write's log line without a subscriber can disable it for the log test.
    static WRITE_S3_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn write_s3_serialized(
        path: &Path,
        req: &S3RemoteRequest,
    ) -> Result<S3WriteOutcome, S3WriteError> {
        let _serial = WRITE_S3_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        write_s3_remote_at(path, req)
    }

    const EXAMPLE_SECRET: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";

    /// What `rclone config encryption set` (v1.60.1) actually writes.
    const ENCRYPTED_CONF: &str = "# Encrypted rclone configuration File\n\n\
RCLONE_ENCRYPT_V0:\n\
Ae3jvR9mH4y0k8m3l1gC1bVp4sTl0yB0ZcQ2u8b8Ym7GmXhR5Yw+JmQp1Q==\n";

    fn s3_request() -> S3RemoteRequest {
        S3RemoteRequest {
            endpoint: "http://10.0.1.25:3900".into(),
            region: "garage".into(),
            bucket: "sentry".into(),
            prefix: Some("/cam/".into()),
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: Some(EXAMPLE_SECRET.into()),
            path_style: true,
        }
    }

    fn wizard_conf() -> std::collections::HashMap<String, String> {
        [
            ("ARCHIVE_SYSTEM", "rclone"),
            ("RCLONE_DRIVE", "sentryusb-s3"),
            ("RCLONE_PATH", "sentry/cam"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    fn status_of(err: S3WriteError) -> (StatusCode, String) {
        let (status, Json(body)) = err.into_response();
        (
            status,
            body["error"].as_str().unwrap_or_default().to_string(),
        )
    }

    #[test]
    fn put_writes_0600_and_returns_drive_and_path() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rclone.conf");
        let out = write_s3_serialized(&path, &s3_request()).unwrap();
        assert_eq!(out.drive, sentryusb_archive_media::WIZARD_REMOTE);
        assert_eq!(out.path, "sentry/cam");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "mode {mode:o}");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("endpoint = http://10.0.1.25:3900\n"),
            "{text}"
        );
        assert!(text.contains("no_check_bucket = true\n"), "{text}");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, ["rclone.conf"], "temp files left behind");
    }

    #[test]
    fn put_rejects_bucket_with_slash_or_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rclone.conf");
        for bucket in ["", "a/b", "..", "sentry cam"] {
            let mut req = s3_request();
            req.bucket = bucket.into();
            let err = write_s3_serialized(&path, &req).unwrap_err();
            assert_eq!(status_of(err).0, StatusCode::BAD_REQUEST, "{bucket:?}");
        }
        assert!(!path.exists(), "a rejected request must not write the file");
    }

    #[test]
    fn put_refuses_encrypted_conf_and_leaves_it_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rclone.conf");
        std::fs::write(&path, ENCRYPTED_CONF).unwrap();
        let err = write_s3_serialized(&path, &s3_request()).unwrap_err();
        assert_eq!(
            status_of(err),
            (StatusCode::CONFLICT, ENCRYPTED_MESSAGE.to_string())
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), ENCRYPTED_CONF);
    }

    #[test]
    fn unreadable_conf_is_an_error_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();

        // Not UTF-8: reading it as empty would wipe every other remote.
        let path = dir.path().join("rclone.conf");
        let bytes = b"[gdrive]\ntype = drive\ntoken = \xff\xfe\n".to_vec();
        std::fs::write(&path, &bytes).unwrap();
        let err = write_s3_serialized(&path, &s3_request()).unwrap_err();
        assert_eq!(status_of(err).0, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);

        // A directory where the file should be.
        let path = dir.path().join("as-dir");
        std::fs::create_dir(&path).unwrap();
        let err = write_s3_serialized(&path, &s3_request()).unwrap_err();
        assert_eq!(status_of(err).0, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(path.is_dir());

        // GET reports the same file as a 500, not "not configured".
        let root = dir.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("rclone.conf"), &bytes).unwrap();
        assert_eq!(
            rclone_s3_view(&wizard_conf(), &root).0,
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }

    #[test]
    fn write_io_errors_are_500_not_400() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        let path = locked.join("rclone.conf");
        let result = write_s3_serialized(&path, &s3_request());
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Root ignores directory permissions; only assert when it applied.
        if let Err(err) = result {
            assert_eq!(status_of(err).0, StatusCode::INTERNAL_SERVER_ERROR);
        }
    }

    #[test]
    fn get_never_returns_secret() {
        let dir = tempfile::tempdir().unwrap();
        write_s3_serialized(&dir.path().join("rclone.conf"), &s3_request()).unwrap();
        let (status, Json(json)) = rclone_s3_view(&wizard_conf(), dir.path());
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["secretSet"], true);
        assert_eq!(json["endpoint"], "http://10.0.1.25:3900");
        assert_eq!(json["region"], "garage");
        assert_eq!(json["pathStyle"], true);
        assert_eq!(json["accessKeyId"], "AKIAIOSFODNN7EXAMPLE");
        assert_eq!(json["bucket"], "sentry");
        assert_eq!(json["prefix"], "cam");
        assert!(
            !json.to_string().contains(EXAMPLE_SECRET),
            "GET response leaked the secret: {json}"
        );
        assert!(json.get("secretAccessKey").is_none(), "{json}");
    }

    #[test]
    fn get_reports_409_for_encrypted_and_404_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            rclone_s3_view(&wizard_conf(), dir.path()).0,
            StatusCode::NOT_FOUND
        );

        std::fs::write(dir.path().join("rclone.conf"), "[gdrive]\ntype = drive\n").unwrap();
        assert_eq!(
            rclone_s3_view(&wizard_conf(), dir.path()).0,
            StatusCode::NOT_FOUND
        );

        std::fs::write(dir.path().join("rclone.conf"), ENCRYPTED_CONF).unwrap();
        let (status, Json(body)) = rclone_s3_view(&wizard_conf(), dir.path());
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"], ENCRYPTED_MESSAGE);
    }

    #[test]
    fn get_splits_bucket_and_prefix_from_sentryusb_conf() {
        let mut conf = wizard_conf();
        assert_eq!(split_rclone_path(&conf), ("sentry".into(), "cam".into()));

        conf.insert("RCLONE_DRIVE".to_string(), "gdrive".to_string());
        assert_eq!(split_rclone_path(&conf), (String::new(), String::new()));

        conf.insert("RCLONE_DRIVE".to_string(), "sentryusb-s3".to_string());
        conf.insert("RCLONE_PATH".to_string(), "sentry".to_string());
        assert_eq!(split_rclone_path(&conf), ("sentry".into(), String::new()));
    }

    #[test]
    fn path_style_false_spellings() {
        for (value, expected) in [
            ("false", false),
            ("FALSE", false),
            ("0", false),
            ("f", false),
            ("true", true),
            ("", true),
        ] {
            let text = format!("[sentryusb-s3]\ntype = s3\nforce_path_style = {value}\n");
            let remote = sentryusb_archive_media::parse_rclone_conf(&text)
                .unwrap()
                .remove(0);
            assert_eq!(s3_remote_json(&remote)["pathStyle"], expected, "{value:?}");
        }
    }

    #[test]
    fn debug_output_redacts_the_secret() {
        let shown = format!("{:?}", s3_request());
        assert!(!shown.contains(EXAMPLE_SECRET), "{shown}");
        assert!(shown.contains("<redacted>"), "{shown}");
    }

    #[test]
    fn secret_absent_from_response_and_logs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rclone.conf");

        let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_writer(LogCapture(logs.clone()))
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .finish();
        let _serial = WRITE_S3_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let out = tracing::subscriber::with_default(subscriber, || {
            // Parallel tests hit the same callsite with no subscriber, which can
            // cache it as disabled; re-register it against this one.
            tracing::callsite::rebuild_interest_cache();
            write_s3_remote_at(&path, &s3_request()).unwrap()
        });

        let response = serde_json::json!({
            "RCLONE_DRIVE": out.drive,
            "RCLONE_PATH": out.path,
        });
        let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
        assert!(!logs.is_empty(), "the write should log its target");
        assert!(
            !logs.contains(EXAMPLE_SECRET),
            "logs leaked the secret: {logs}"
        );
        assert!(
            !response.to_string().contains(EXAMPLE_SECRET),
            "response leaked the secret: {response}"
        );
        assert!(
            logs.contains("sentryusb-s3"),
            "logs identify the remote: {logs}"
        );
    }

    #[test]
    fn put_on_finished_install_without_link_writes_under_mutable() {
        // /root/.config/rclone → /mutable/configs/rclone, as setup leaves it.
        let tmp = tempfile::tempdir().unwrap();
        let mutable = tmp.path().join("mutable/configs/rclone");
        let root = tmp.path().join("root/.config/rclone");
        std::fs::create_dir_all(&mutable).unwrap();
        std::fs::create_dir_all(root.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&mutable, &root).unwrap();

        let path = resolve_rclone_conf(&root).unwrap();
        assert_eq!(path, mutable.canonicalize().unwrap().join("rclone.conf"));
        write_s3_serialized(&path, &s3_request()).unwrap();
        assert!(mutable.join("rclone.conf").is_file());
        assert!(
            std::fs::symlink_metadata(&root)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the link itself must survive the write"
        );
    }

    #[test]
    fn put_before_mutable_exists_writes_root_config() {
        let tmp = tempfile::tempdir().unwrap();
        let mutable = tmp.path().join("mutable/configs/rclone");
        let root = tmp.path().join("root/.config/rclone");

        let path = resolve_rclone_conf(&root).unwrap();
        assert_eq!(path, root.join("rclone.conf"));
        write_s3_serialized(&path, &s3_request()).unwrap();
        assert!(root.join("rclone.conf").is_file());
        assert!(!mutable.exists());
    }

    #[test]
    fn dangling_rclone_link_is_an_error_not_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("rclone");
        std::os::unix::fs::symlink(tmp.path().join("unmounted/configs/rclone"), &root).unwrap();
        let err = resolve_rclone_conf(&root).unwrap_err();
        assert!(err.to_string().contains("missing directory"), "{err}");
        assert!(
            std::fs::symlink_metadata(&root)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            rclone_s3_view(&wizard_conf(), &root).0,
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }
}
