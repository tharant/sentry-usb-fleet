//! Per-drive media resolution: every camera file of a drive, as a URL the
//! browser can play, or a reason it cannot.
//!
//! The camera matrix on the drive page and the viewer both consume this
//! shape, so an archived clip needs no special-casing in the player: each
//! camera resolves on its own, and a tile can be local while its neighbour
//! is archived.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use chrono::{DateTime, NaiveDateTime, Utc};
use sentryusb_archive_media::{
    Backend, S3Target, SignError, Unstreamable, load_backend, object_key, presign_get,
};
use serde_json::{Value, json};

use crate::router::AppState;
use sentryusb_drives::grouper;

const TESLACAM_ROOT: &str = "/mutable/TeslaCam";

/// Exactly the keys of the web UI's `CAMERA_LABELS`.
pub(crate) const CAMERAS: [&str; 6] = [
    "front",
    "back",
    "left_repeater",
    "right_repeater",
    "left_pillar",
    "right_pillar",
];

/// Where one camera file lives, as far as this request can tell.
pub(crate) enum Resolved {
    // No resolver produces this yet; a future one might serve archived
    // files back through the Pi.
    #[allow(dead_code)]
    Local(String),
    Archived {
        url: String,
        expires_at: i64,
    },
    /// The file is in the archive, but the archive cannot stream it.
    Unstreamable(&'static str),
    Gone,
}

/// Turns an archive-relative path into a playable URL, or says why not.
pub(crate) trait ArchiveResolver {
    fn resolve(&self, rel: &str) -> Resolved;
    fn summary(&self) -> Value;
}

/// No archive is configured, so everything not on disk is gone.
pub(crate) struct NoArchive;

impl ArchiveResolver for NoArchive {
    fn resolve(&self, _rel: &str) -> Resolved {
        Resolved::Gone
    }

    fn summary(&self) -> Value {
        json!({ "kind": "none", "streamable": false })
    }
}

/// Which clip categories `archiveloop` moves to the archive. A file of a
/// category it keeps on the Pi is simply gone once Tesla rotates it out.
pub(crate) struct ArchivePolicy {
    recent: bool,
    saved: bool,
    sentry: bool,
    track_mode: bool,
}

impl ArchivePolicy {
    /// Same reading as `run/archiveloop`: `[ "${FLAG:-default}" = "true" ]`.
    pub(crate) fn from_conf(conf: &HashMap<String, String>) -> Self {
        let flag = |key: &str, default: bool| match conf.get(key).map(String::as_str) {
            None | Some("") => default,
            Some(value) => value == "true",
        };
        ArchivePolicy {
            recent: flag("ARCHIVE_RECENTCLIPS", false),
            saved: flag("ARCHIVE_SAVEDCLIPS", true),
            sentry: flag("ARCHIVE_SENTRYCLIPS", true),
            track_mode: flag("ARCHIVE_TRACKMODECLIPS", true),
        }
    }

    /// `rel` is relative to the TeslaCam root, as `archive_rel` builds it.
    pub(crate) fn archives(&self, rel: &str) -> bool {
        match rel.split('/').next() {
            Some("RecentClips") => self.recent,
            Some("SavedClips") => self.saved,
            Some("SentryClips") => self.sentry,
            Some("TeslaTrackMode") => self.track_mode,
            _ => false,
        }
    }
}

/// Presigned URLs are dated this far back, so a Pi clock running up to five
/// minutes fast still yields a URL the object store accepts as valid now.
const SKEW_BACKDATE_S: i64 = 300;
/// How long the browser may use a URL, counted from the Pi's `now`.
const URL_VALIDITY_S: i64 = 3600;

/// An S3-compatible archive: files not on the Pi are presigned, never
/// probed, so a file the store doesn't have surfaces as a tile error.
pub(crate) struct S3Archive {
    target: S3Target,
    now: DateTime<Utc>,
    policy: ArchivePolicy,
}

impl S3Archive {
    pub(crate) fn new(target: S3Target, now: DateTime<Utc>, policy: ArchivePolicy) -> Self {
        S3Archive {
            target,
            now,
            policy,
        }
    }

    fn sign(&self, key: &str) -> Result<String, SignError> {
        presign_get(
            &self.target,
            key,
            self.now - chrono::Duration::seconds(SKEW_BACKDATE_S),
            (URL_VALIDITY_S + SKEW_BACKDATE_S) as u32,
        )
    }
}

impl ArchiveResolver for S3Archive {
    fn resolve(&self, rel: &str) -> Resolved {
        if !self.policy.archives(rel) {
            return Resolved::Gone;
        }
        match self.sign(&object_key(&self.target, rel)) {
            Ok(url) => Resolved::Archived {
                url,
                expires_at: self.now.timestamp() + URL_VALIDITY_S,
            },
            Err(SignError::Clock) => Resolved::Unstreamable("clock"),
        }
    }

    fn summary(&self) -> Value {
        // The signer owns the clock rule; ask it rather than repeat it.
        let streamable = self.sign("").is_ok();
        json!({ "kind": "s3", "streamable": streamable })
    }
}

/// An archive that exists but can't be streamed from (not S3, or an S3
/// remote this process can't read).
pub(crate) struct UnstreamableArchive {
    kind: String,
    reason: &'static str,
    policy: ArchivePolicy,
}

impl ArchiveResolver for UnstreamableArchive {
    fn resolve(&self, rel: &str) -> Resolved {
        if self.policy.archives(rel) {
            Resolved::Unstreamable(self.reason)
        } else {
            Resolved::Gone
        }
    }

    fn summary(&self) -> Value {
        json!({ "kind": self.kind, "streamable": false })
    }
}

/// The resolver for the configured archive backend.
pub(crate) fn resolver_for(
    backend: Backend,
    policy: ArchivePolicy,
    now: DateTime<Utc>,
) -> Box<dyn ArchiveResolver + Send> {
    match backend {
        Backend::S3(target) => Box::new(S3Archive::new(target, now, policy)),
        Backend::Unstreamable { kind, reason } => {
            let reason = match reason {
                Unstreamable::Backend => "backend",
                Unstreamable::Config => "config",
                Unstreamable::None => return Box::new(NoArchive),
            };
            Box::new(UnstreamableArchive {
                kind,
                reason,
                policy,
            })
        }
    }
}

const RCLONE_CONF: &str = "/root/.config/rclone/rclone.conf";

/// Read the archive settings fresh for each request, so a wizard re-run
/// takes effect without a restart.
fn load_resolver(now: DateTime<Utc>) -> Box<dyn ArchiveResolver + Send> {
    let Ok((active, _)) = sentryusb_config::parse_file(sentryusb_config::find_config_path()) else {
        return Box::new(NoArchive);
    };
    let rclone = std::fs::read_to_string(RCLONE_CONF).ok();
    resolver_for(
        load_backend(&active, rclone.as_deref()),
        ArchivePolicy::from_conf(&active),
        now,
    )
}

/// Every car records these four; pillar cameras came with HW4.
const BASE_CAMERAS: [&str; 4] = ["front", "back", "left_repeater", "right_repeater"];
const PILLARS: [&str; 2] = ["left_pillar", "right_pillar"];

/// The cameras this car records, for clips the Pi no longer holds: the base
/// four, plus the pillars if any clip still on the Pi has one. The scan
/// runs once per TeslaCam root per process; a tree with no camera files at
/// all isn't cached, so the answer improves once clips arrive.
fn detected_cameras(root: &Path) -> HashSet<&'static str> {
    static CACHE: std::sync::Mutex<Option<HashMap<PathBuf, HashSet<&'static str>>>> =
        std::sync::Mutex::new(None);
    if let Some(cameras) = CACHE
        .lock()
        .ok()
        .and_then(|cache| cache.as_ref()?.get(root).cloned())
    {
        return cameras;
    }

    let (seen_any, pillars) = scan_for_pillars(root);
    let mut cameras: HashSet<&'static str> = BASE_CAMERAS.into_iter().collect();
    cameras.extend(pillars);
    if seen_any && let Ok(mut cache) = CACHE.lock() {
        cache
            .get_or_insert_with(HashMap::new)
            .insert(root.to_path_buf(), cameras.clone());
    }
    cameras
}

/// Walks `<category>/<dir>/*.mp4` (and flat RecentClips files). Returns
/// whether any camera file was seen, and the pillar cameras found. Stops as
/// soon as both pillars turn up.
fn scan_for_pillars(root: &Path) -> (bool, HashSet<&'static str>) {
    let mut seen_any = false;
    let mut pillars = HashSet::new();
    for category in ["RecentClips", "SavedClips", "SentryClips", "TeslaTrackMode"] {
        let Ok(entries) = std::fs::read_dir(root.join(category)) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let names: Vec<OsString> = if path.is_dir() {
                std::fs::read_dir(&path)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|file| file.file_name())
                    .collect()
            } else {
                vec![entry.file_name()]
            };
            for name in names {
                let Some(camera) = file_camera(&name.to_string_lossy()) else {
                    continue;
                };
                seen_any = true;
                if PILLARS.contains(&camera) {
                    pillars.insert(camera);
                }
            }
            if pillars.len() == PILLARS.len() {
                return (seen_any, pillars);
            }
        }
    }
    (seen_any, pillars)
}

fn file_camera(name: &str) -> Option<&'static str> {
    CAMERAS
        .into_iter()
        .find(|camera| name.ends_with(&format!("-{camera}.mp4")))
}

/// Resolve every camera file of a drive.
///
/// `files` are the drive's route keys (`RecentClips/` stripped, event
/// folders kept), `spans_ms` each clip's length, and `drive_start` the same
/// time base as the drive detail's `points[i][2]`.
pub(crate) fn drive_media(
    files: &[String],
    spans_ms: &HashMap<String, i64>,
    drive_start: NaiveDateTime,
    teslacam_root: &Path,
    archive: &dyn ArchiveResolver,
) -> Value {
    let mut dirs: HashMap<PathBuf, HashSet<OsString>> = HashMap::new();
    // A camera that is gone in every clip of the drive is not part of this
    // car at all (a HW3 drive has no pillars), so leave its tile out. The
    // archive is never probed, so an archived entry only proves the camera
    // exists if this car records it (`detected_cameras`).
    let mut local: HashSet<&'static str> = HashSet::new();
    let mut remote: HashSet<&'static str> = HashSet::new();
    let mut clips = Vec::new();

    for file in files {
        let Some(ts) = grouper::parse_clip_timestamp(file) else {
            continue;
        };
        let start_ms = (ts - drive_start).num_milliseconds();
        let duration_ms = spans_ms.get(file).copied().unwrap_or(0);
        let start = ts.format("%Y-%m-%dT%H:%M:%S").to_string();

        if route_key(file).contains("-front-bridge.mp4") {
            // A synthetic gap-fill row: it covers a parking gap in the
            // route, but no camera ever recorded it.
            clips.push(json!({
                "start": start,
                "startMs": start_ms,
                "durationMs": duration_ms,
                "cameras": {},
            }));
            continue;
        }

        let mut cameras = Vec::new();
        for camera in CAMERAS {
            let (value, found) = resolve_camera(file, camera, teslacam_root, &mut dirs, archive);
            match found {
                Found::Local => {
                    local.insert(camera);
                }
                Found::Remote => {
                    remote.insert(camera);
                }
                Found::Nowhere => {}
            }
            cameras.push((camera, value));
        }
        let mut map = serde_json::Map::new();
        for (camera, value) in cameras {
            map.insert(camera.to_string(), value);
        }
        clips.push(json!({
            "start": start,
            "startMs": start_ms,
            "durationMs": duration_ms,
            "cameras": map,
        }));
    }

    let mut present = local;
    if !remote.is_subset(&present) {
        let detected = detected_cameras(teslacam_root);
        present.extend(remote.intersection(&detected));
    }

    // Drop cameras that never appeared anywhere in the drive.
    for clip in &mut clips {
        if let Some(cameras) = clip["cameras"].as_object_mut() {
            cameras.retain(|camera, _| present.contains(camera.as_str()));
        }
    }

    json!({
        "clips": clips,
        "archive": archive.summary(),
        "serverNow": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
    })
}

/// Where a camera's file was found.
enum Found {
    Local,
    /// Assumed to be in the archive; never checked.
    Remote,
    Nowhere,
}

/// One camera of one clip: the first resolvable source, and where it was
/// found.
fn resolve_camera(
    file: &str,
    camera: &str,
    teslacam_root: &Path,
    dirs: &mut HashMap<PathBuf, HashSet<OsString>>,
    archive: &dyn ArchiveResolver,
) -> (Value, Found) {
    if let Some(local) = local_rel(file)
        .and_then(|rel| camera_rel(&rel, camera))
        .filter(|rel| local_exists(teslacam_root, rel, dirs))
    {
        return (
            json!({ "state": "local", "url": format!("/TeslaCam/{local}") }),
            Found::Local,
        );
    }

    let Some(rel) = camera_rel(&archive_rel(file), camera) else {
        return (json!({ "state": "gone" }), Found::Nowhere);
    };
    match archive.resolve(&rel) {
        Resolved::Local(url) => (json!({ "state": "local", "url": url }), Found::Local),
        Resolved::Archived { url, expires_at } => (
            json!({ "state": "archived", "url": url, "expiresAt": expires_at }),
            Found::Remote,
        ),
        Resolved::Unstreamable(reason) => (
            json!({ "state": "archived", "streamable": false, "reason": reason }),
            Found::Remote,
        ),
        Resolved::Gone => (json!({ "state": "gone" }), Found::Nowhere),
    }
}

/// GET /api/drives/{id}/media
pub async fn drive_media_handler(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
) -> (StatusCode, Json<Value>) {
    let store = state.drives.store.clone();
    tokio::task::spawn_blocking(move || {
        let archive = load_resolver(Utc::now());
        drive_media_blocking(store, id, Path::new(TESLACAM_ROOT), archive.as_ref())
    })
    .await
    .unwrap_or_else(|_| {
        crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, "drive media task failed")
    })
}

pub(crate) fn drive_media_blocking(
    store: std::sync::Arc<sentryusb_drives::DriveStore>,
    id: String,
    teslacam_root: &Path,
    archive: &dyn ArchiveResolver,
) -> (StatusCode, Json<Value>) {
    let source_revision = match store.mutable_route_source_revision() {
        Ok(revision) => revision,
        Err(error) => {
            return crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string());
        }
    };
    let tags = match store.get_all_drive_tags() {
        Ok(tags) => tags,
        Err(error) => {
            return crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string());
        }
    };
    let selected = match store.resolve_drive_selection_cached(&id, &tags) {
        Ok(Some(selected)) => selected,
        Ok(None) => {
            return crate::json_error(
                StatusCode::NOT_FOUND,
                "drive selection not found or ambiguous",
            );
        }
        Err(error) => {
            return crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string());
        }
    };
    let drive_start = parse_drive_start(&selected.summary.start_time);
    let Some(drive_start) = drive_start else {
        return crate::json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "drive start time is not a timestamp",
        );
    };
    let value = drive_media(
        &selected.files,
        &selected.clip_spans_ms,
        drive_start,
        teslacam_root,
        archive,
    );
    if store.mutable_route_source_revision().ok() != Some(source_revision) {
        return crate::json_error(
            StatusCode::CONFLICT,
            "drive changed while loading; refresh and retry",
        );
    }
    (StatusCode::OK, Json(value))
}

fn parse_drive_start(start_time: &str) -> Option<NaiveDateTime> {
    const FORMAT: &str = "%Y-%m-%dT%H:%M:%S%.f";
    NaiveDateTime::parse_from_str(start_time, FORMAT).ok()
}

fn route_key(route_file: &str) -> String {
    route_file.replace('\\', "/")
}

fn is_event_rel(norm: &str) -> bool {
    norm.starts_with("SavedClips/")
        || norm.starts_with("SentryClips/")
        || norm.starts_with("TeslaTrackMode/")
}

/// The path `archiveloop` handed to rclone, relative to the TeslaCam root.
fn archive_rel(route_file: &str) -> String {
    let norm = route_key(route_file);
    if is_event_rel(&norm) {
        norm
    } else {
        format!("RecentClips/{norm}")
    }
}

/// The same file where the snapshot tree keeps it. RecentClips files are
/// date-bucketed; a legacy flat key still names its date.
fn local_rel(route_file: &str) -> Option<String> {
    let norm = route_key(route_file);
    if is_event_rel(&norm) {
        return Some(norm);
    }
    if norm.contains('/') {
        return Some(format!("RecentClips/{norm}"));
    }
    let ts = grouper::parse_clip_timestamp(&norm)?;
    Some(format!("RecentClips/{}/{}", ts.format("%Y-%m-%d"), norm))
}

/// Replace the trailing camera in a camera file name.
fn camera_rel(rel: &str, camera: &str) -> Option<String> {
    for known in CAMERAS {
        if let Some(stem) = rel.strip_suffix(&format!("-{known}.mp4")) {
            return Some(format!("{stem}-{camera}.mp4"));
        }
    }
    None
}

fn local_exists(root: &Path, rel: &str, dirs: &mut HashMap<PathBuf, HashSet<OsString>>) -> bool {
    let full = root.join(rel);
    let (Some(parent), Some(name)) = (full.parent(), full.file_name()) else {
        return false;
    };
    let listing = dirs.entry(parent.to_path_buf()).or_insert_with(|| {
        std::fs::read_dir(parent)
            .map(|entries| entries.flatten().map(|entry| entry.file_name()).collect())
            .unwrap_or_default()
    });
    listing.contains(name) && full.exists()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// Camera files for one clip, at `dir/<stamp>-<camera>.mp4`.
    fn write_clip(root: &Path, dir: &str, stamp: &str, cameras: &[&str]) {
        let path = root.join(dir);
        fs::create_dir_all(&path).unwrap();
        for camera in cameras {
            fs::write(path.join(format!("{stamp}-{camera}.mp4")), b"").unwrap();
        }
    }

    fn spans(entries: &[(&str, i64)]) -> HashMap<String, i64> {
        entries
            .iter()
            .map(|(file, ms)| (file.to_string(), *ms))
            .collect()
    }

    fn drive_start() -> NaiveDateTime {
        NaiveDateTime::parse_from_str("2025-01-15T12:30:45", "%Y-%m-%dT%H:%M:%S").unwrap()
    }

    fn cameras_of(clip: &Value) -> Vec<String> {
        clip["cameras"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect()
    }

    #[test]
    fn lists_cameras_present_anywhere_in_drive() {
        for cameras in [
            vec!["front", "back", "left_repeater", "right_repeater"],
            vec![
                "front",
                "back",
                "left_repeater",
                "right_repeater",
                "left_pillar",
                "right_pillar",
            ],
        ] {
            let root = TempDir::new().unwrap();
            write_clip(
                root.path(),
                "RecentClips/2025-01-15",
                "2025-01-15_12-30-45",
                &cameras,
            );
            let files = vec!["2025-01-15/2025-01-15_12-30-45-front.mp4".to_string()];
            let media = drive_media(
                &files,
                &spans(&[(&files[0], 60_000)]),
                drive_start(),
                root.path(),
                &NoArchive,
            );
            assert_eq!(media["clips"].as_array().unwrap().len(), 1);
            assert_eq!(cameras_of(&media["clips"][0]).len(), cameras.len());
        }
    }

    #[test]
    fn missing_camera_in_one_clip_is_gone() {
        let root = TempDir::new().unwrap();
        write_clip(
            root.path(),
            "RecentClips/2025-01-15",
            "2025-01-15_12-30-45",
            &["front", "back"],
        );
        write_clip(
            root.path(),
            "RecentClips/2025-01-15",
            "2025-01-15_12-31-45",
            &["front"],
        );
        let first = "2025-01-15/2025-01-15_12-30-45-front.mp4".to_string();
        let second = "2025-01-15/2025-01-15_12-31-45-front.mp4".to_string();
        let media = drive_media(
            &[first.clone(), second.clone()],
            &spans(&[(&first, 60_000), (&second, 60_000)]),
            drive_start(),
            root.path(),
            &NoArchive,
        );
        let clips = media["clips"].as_array().unwrap();
        assert_eq!(clips[0]["cameras"]["back"]["state"], "local");
        assert_eq!(clips[1]["cameras"]["back"]["state"], "gone");
        assert_eq!(clips[1]["cameras"]["front"]["state"], "local");
    }

    #[test]
    fn local_urls_are_teslacam_paths() {
        let root = TempDir::new().unwrap();
        write_clip(
            root.path(),
            "RecentClips/2025-01-15",
            "2025-01-15_12-30-45",
            &["front", "back"],
        );
        let file = "2025-01-15/2025-01-15_12-30-45-front.mp4".to_string();
        let media = drive_media(
            std::slice::from_ref(&file),
            &spans(&[(&file, 60_000)]),
            drive_start(),
            root.path(),
            &NoArchive,
        );
        let cameras = &media["clips"][0]["cameras"];
        assert_eq!(
            cameras["front"]["url"],
            "/TeslaCam/RecentClips/2025-01-15/2025-01-15_12-30-45-front.mp4"
        );
        assert_eq!(
            cameras["back"]["url"],
            "/TeslaCam/RecentClips/2025-01-15/2025-01-15_12-30-45-back.mp4"
        );
        assert_eq!(cameras["front"]["state"], "local");
    }

    #[test]
    fn event_clip_urls_keep_category() {
        let root = TempDir::new().unwrap();
        write_clip(
            root.path(),
            "SentryClips/2025-01-15_12-30-45",
            "2025-01-15_12-29-50",
            &["front"],
        );
        let file = "SentryClips/2025-01-15_12-30-45/2025-01-15_12-29-50-front.mp4".to_string();
        let media = drive_media(
            std::slice::from_ref(&file),
            &spans(&[(&file, 60_000)]),
            drive_start(),
            root.path(),
            &NoArchive,
        );
        assert_eq!(
            media["clips"][0]["cameras"]["front"]["url"],
            "/TeslaCam/SentryClips/2025-01-15_12-30-45/2025-01-15_12-29-50-front.mp4"
        );
    }

    #[test]
    fn start_ms_is_file_time_minus_drive_start_and_duration_from_spans() {
        let root = TempDir::new().unwrap();
        write_clip(
            root.path(),
            "RecentClips/2025-01-15",
            "2025-01-15_12-29-45",
            &["front"],
        );
        write_clip(
            root.path(),
            "RecentClips/2025-01-15",
            "2025-01-15_12-30-45",
            &["front"],
        );
        write_clip(
            root.path(),
            "RecentClips/2025-01-15",
            "2025-01-15_12-31-45",
            &["front"],
        );
        let parked = "2025-01-15/2025-01-15_12-29-45-front.mp4".to_string();
        let first = "2025-01-15/2025-01-15_12-30-45-front.mp4".to_string();
        let second = "2025-01-15/2025-01-15_12-31-45-front.mp4".to_string();
        let media = drive_media(
            &[parked.clone(), first.clone(), second.clone()],
            &spans(&[(&parked, 60_000), (&first, 60_000), (&second, 43_210)]),
            drive_start(),
            root.path(),
            &NoArchive,
        );
        let clips = media["clips"].as_array().unwrap();
        assert_eq!(clips[0]["start"], "2025-01-15T12:29:45");
        assert_eq!(clips[0]["startMs"], -60_000);
        assert_eq!(clips[0]["durationMs"], 60_000);
        assert_eq!(clips[1]["startMs"], 0);
        assert_eq!(clips[2]["startMs"], 60_000);
        assert_eq!(clips[2]["durationMs"], 43_210);
    }

    #[test]
    fn bridge_rows_have_no_cameras() {
        struct PanicArchive;
        impl ArchiveResolver for PanicArchive {
            fn resolve(&self, _rel: &str) -> Resolved {
                panic!("a synthetic bridge row has no files to resolve");
            }
            fn summary(&self) -> Value {
                json!({ "kind": "none", "streamable": false })
            }
        }

        let root = TempDir::new().unwrap();
        write_clip(
            root.path(),
            "RecentClips/2026-07-21",
            "2026-07-21_09-01-00",
            &["front"],
        );
        let file = "2026-07-21/2026-07-21_09-01-00-front-bridge.mp4".to_string();
        let media = drive_media(
            std::slice::from_ref(&file),
            &spans(&[(&file, 60_000)]),
            NaiveDateTime::parse_from_str("2026-07-21T09:00:00", "%Y-%m-%dT%H:%M:%S").unwrap(),
            root.path(),
            &PanicArchive,
        );
        let clips = media["clips"].as_array().unwrap();
        assert_eq!(clips.len(), 1);
        assert!(clips[0]["cameras"].as_object().unwrap().is_empty());
    }

    #[test]
    fn legacy_flat_recent_file_maps_to_date_dir() {
        let root = TempDir::new().unwrap();
        write_clip(
            root.path(),
            "RecentClips/2025-01-15",
            "2025-01-15_12-30-45",
            &["front"],
        );
        let file = "2025-01-15_12-30-45-front.mp4".to_string();
        let media = drive_media(
            std::slice::from_ref(&file),
            &spans(&[(&file, 60_000)]),
            drive_start(),
            root.path(),
            &NoArchive,
        );
        assert_eq!(
            media["clips"][0]["cameras"]["front"]["url"],
            "/TeslaCam/RecentClips/2025-01-15/2025-01-15_12-30-45-front.mp4"
        );
    }

    #[test]
    fn response_reports_no_archive_and_server_now() {
        let root = TempDir::new().unwrap();
        let file = "2025-01-15/2025-01-15_12-30-45-front.mp4".to_string();
        let media = drive_media(
            std::slice::from_ref(&file),
            &spans(&[(&file, 60_000)]),
            drive_start(),
            root.path(),
            &NoArchive,
        );
        assert_eq!(
            media["archive"],
            json!({ "kind": "none", "streamable": false })
        );
        assert!(media["serverNow"].is_number());
    }

    fn s3_target() -> S3Target {
        S3Target {
            endpoint: "http://10.0.1.25:3900".into(),
            region: "garage".into(),
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            path_style: true,
            bucket: "sentry".into(),
            prefix: "cam".into(),
        }
    }

    fn noon() -> DateTime<Utc> {
        "2026-12-03T12:00:00Z".parse().unwrap()
    }

    /// Every category archived, RecentClips included.
    fn archive_all() -> ArchivePolicy {
        ArchivePolicy::from_conf(&HashMap::from([(
            "ARCHIVE_RECENTCLIPS".to_string(),
            "true".to_string(),
        )]))
    }

    fn s3(now: DateTime<Utc>) -> S3Archive {
        S3Archive::new(s3_target(), now, archive_all())
    }

    fn one_clip_media(root: &Path, file: &str, archive: &dyn ArchiveResolver) -> Value {
        let file = file.to_string();
        drive_media(
            std::slice::from_ref(&file),
            &spans(&[(&file, 60_000)]),
            drive_start(),
            root,
            archive,
        )
    }

    const RECENT_FRONT: &str = "2025-01-15/2025-01-15_12-30-45-front.mp4";

    #[test]
    fn archived_camera_gets_presigned_url_and_expiry() {
        let root = TempDir::new().unwrap();
        let media = one_clip_media(root.path(), RECENT_FRONT, &s3(noon()));
        let front = &media["clips"][0]["cameras"]["front"];
        assert_eq!(front["state"], "archived");
        let url = front["url"].as_str().unwrap();
        assert!(
            url.starts_with(
                "http://10.0.1.25:3900/sentry/cam/RecentClips/2025-01-15/2025-01-15_12-30-45-front.mp4?"
            ),
            "{url}"
        );
        assert!(url.contains("X-Amz-Signature="), "{url}");
        assert_eq!(front["expiresAt"], noon().timestamp() + 3600);
    }

    #[test]
    fn archived_url_is_backdated_for_skew() {
        let root = TempDir::new().unwrap();
        let media = one_clip_media(root.path(), RECENT_FRONT, &s3(noon()));
        let front = &media["clips"][0]["cameras"]["front"];
        let url = front["url"].as_str().unwrap();
        assert!(url.contains("X-Amz-Date=20261203T115500Z"), "{url}");
        assert!(url.contains("X-Amz-Expires=3900"), "{url}");
        assert_eq!(front["expiresAt"], noon().timestamp() + 3600);
    }

    #[test]
    fn non_s3_backend_reports_backend_reason() {
        let root = TempDir::new().unwrap();
        let resolver = resolver_for(
            Backend::Unstreamable {
                kind: "cifs".into(),
                reason: Unstreamable::Backend,
            },
            archive_all(),
            noon(),
        );
        let media = one_clip_media(root.path(), RECENT_FRONT, resolver.as_ref());
        assert_eq!(
            media["clips"][0]["cameras"]["front"],
            json!({ "state": "archived", "streamable": false, "reason": "backend" })
        );
        assert_eq!(
            media["archive"],
            json!({ "kind": "cifs", "streamable": false })
        );
    }

    #[test]
    fn unreadable_rclone_remote_reports_config_reason() {
        let root = TempDir::new().unwrap();
        let resolver = resolver_for(
            Backend::Unstreamable {
                kind: "rclone".into(),
                reason: Unstreamable::Config,
            },
            archive_all(),
            noon(),
        );
        let media = one_clip_media(root.path(), RECENT_FRONT, resolver.as_ref());
        assert_eq!(media["clips"][0]["cameras"]["front"]["reason"], "config");
        assert_eq!(
            media["archive"],
            json!({ "kind": "rclone", "streamable": false })
        );
    }

    #[test]
    fn no_archive_reports_gone_and_kind_none() {
        let root = TempDir::new().unwrap();
        write_clip(
            root.path(),
            "RecentClips/2025-01-15",
            "2025-01-15_12-30-45",
            &["front"],
        );
        let resolver = resolver_for(
            Backend::Unstreamable {
                kind: "none".into(),
                reason: Unstreamable::None,
            },
            archive_all(),
            noon(),
        );
        let first = RECENT_FRONT.to_string();
        let second = "2025-01-15/2025-01-15_12-31-45-front.mp4".to_string();
        let media = drive_media(
            &[first.clone(), second.clone()],
            &spans(&[(&first, 60_000), (&second, 60_000)]),
            drive_start(),
            root.path(),
            resolver.as_ref(),
        );
        assert_eq!(media["clips"][1]["cameras"]["front"]["state"], "gone");
        assert_eq!(
            media["archive"],
            json!({ "kind": "none", "streamable": false })
        );
    }

    #[test]
    fn bad_clock_reports_clock() {
        let root = TempDir::new().unwrap();
        let unset: DateTime<Utc> = "1970-01-01T00:03:00Z".parse().unwrap();
        let media = one_clip_media(root.path(), RECENT_FRONT, &s3(unset));
        assert_eq!(
            media["clips"][0]["cameras"]["front"],
            json!({ "state": "archived", "streamable": false, "reason": "clock" })
        );
        assert_eq!(
            media["archive"],
            json!({ "kind": "s3", "streamable": false })
        );
    }

    #[test]
    fn partial_archive_mixes_local_and_archived() {
        let root = TempDir::new().unwrap();
        write_clip(
            root.path(),
            "RecentClips/2025-01-15",
            "2025-01-15_12-30-45",
            &["front"],
        );
        let media = one_clip_media(root.path(), RECENT_FRONT, &s3(noon()));
        let cameras = &media["clips"][0]["cameras"];
        assert_eq!(cameras["front"]["state"], "local");
        assert_eq!(cameras["back"]["state"], "archived");
        assert!(
            cameras["back"]["url"]
                .as_str()
                .unwrap()
                .contains("2025-01-15_12-30-45-back.mp4?")
        );
    }

    #[test]
    fn archive_block_reflects_backend() {
        let root = TempDir::new().unwrap();
        let resolver = resolver_for(Backend::S3(s3_target()), archive_all(), noon());
        let media = one_clip_media(root.path(), RECENT_FRONT, resolver.as_ref());
        assert_eq!(
            media["archive"],
            json!({ "kind": "s3", "streamable": true })
        );
        assert_eq!(media["clips"][0]["cameras"]["front"]["state"], "archived");
    }

    #[test]
    fn recent_clips_not_archived_by_default_are_gone() {
        let root = TempDir::new().unwrap();
        write_clip(
            root.path(),
            "RecentClips/2025-01-15",
            "2025-01-15_12-30-45",
            &["front", "back"],
        );
        write_clip(
            root.path(),
            "RecentClips/2025-01-15",
            "2025-01-15_12-31-45",
            &["front"],
        );
        let archive = S3Archive::new(
            s3_target(),
            noon(),
            ArchivePolicy::from_conf(&HashMap::new()),
        );
        let first = RECENT_FRONT.to_string();
        let second = "2025-01-15/2025-01-15_12-31-45-front.mp4".to_string();
        let saved = "SavedClips/2025-01-15_12-33-00/2025-01-15_12-32-45-front.mp4".to_string();
        let media = drive_media(
            &[first.clone(), second.clone(), saved.clone()],
            &spans(&[(&first, 60_000), (&second, 60_000), (&saved, 60_000)]),
            drive_start(),
            root.path(),
            &archive,
        );
        let clips = media["clips"].as_array().unwrap();
        assert_eq!(clips[1]["cameras"]["back"]["state"], "gone");
        // Saved clips are archived unless switched off.
        assert_eq!(clips[2]["cameras"]["back"]["state"], "archived");
    }

    #[test]
    fn archive_policy_follows_archiveloop_flags() {
        let policy = ArchivePolicy::from_conf(&HashMap::new());
        assert!(!policy.archives("RecentClips/2025-01-15/a-front.mp4"));
        assert!(policy.archives("SavedClips/e/a-front.mp4"));
        assert!(policy.archives("SentryClips/e/a-front.mp4"));
        assert!(policy.archives("TeslaTrackMode/e/a-front.mp4"));

        let conf: HashMap<String, String> = [
            ("ARCHIVE_RECENTCLIPS", "true"),
            ("ARCHIVE_SAVEDCLIPS", "false"),
            ("ARCHIVE_SENTRYCLIPS", "false"),
            ("ARCHIVE_TRACKMODECLIPS", ""),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let policy = ArchivePolicy::from_conf(&conf);
        assert!(policy.archives("RecentClips/2025-01-15/a-front.mp4"));
        assert!(!policy.archives("SavedClips/e/a-front.mp4"));
        assert!(!policy.archives("SentryClips/e/a-front.mp4"));
        // archiveloop reads `${ARCHIVE_TRACKMODECLIPS:-true}`: empty is the default.
        assert!(policy.archives("TeslaTrackMode/e/a-front.mp4"));
    }

    const HW4: [&str; 6] = [
        "front",
        "back",
        "left_repeater",
        "right_repeater",
        "left_pillar",
        "right_pillar",
    ];
    const HW3: [&str; 4] = ["front", "back", "left_repeater", "right_repeater"];

    fn sorted(mut cameras: Vec<String>) -> Vec<String> {
        cameras.sort();
        cameras
    }

    fn names(cameras: &[&str]) -> Vec<String> {
        sorted(cameras.iter().map(|c| c.to_string()).collect())
    }

    #[test]
    fn fully_archived_drive_uses_detected_camera_set() {
        // A HW4 car: some other, newer clip is still on the Pi with pillars.
        let hw4 = TempDir::new().unwrap();
        write_clip(
            hw4.path(),
            "RecentClips/2025-02-01",
            "2025-02-01_08-00-00",
            &HW4,
        );
        let media = one_clip_media(hw4.path(), RECENT_FRONT, &s3(noon()));
        assert_eq!(sorted(cameras_of(&media["clips"][0])), names(&HW4));

        // A HW3 car: no pillar files anywhere, so no pillar tiles.
        let hw3 = TempDir::new().unwrap();
        write_clip(
            hw3.path(),
            "SentryClips/2025-02-01_08-00-00",
            "2025-02-01_07-59-00",
            &HW3,
        );
        let media = one_clip_media(hw3.path(), RECENT_FRONT, &s3(noon()));
        assert_eq!(sorted(cameras_of(&media["clips"][0])), names(&HW3));

        // Nothing local at all: the four cameras every car has.
        let empty = TempDir::new().unwrap();
        let media = one_clip_media(empty.path(), RECENT_FRONT, &s3(noon()));
        assert_eq!(sorted(cameras_of(&media["clips"][0])), names(&HW3));
    }

    #[test]
    fn unstreamable_archive_uses_detected_camera_set() {
        let resolver = resolver_for(
            Backend::Unstreamable {
                kind: "rsync".into(),
                reason: Unstreamable::Backend,
            },
            archive_all(),
            noon(),
        );
        let hw3 = TempDir::new().unwrap();
        write_clip(
            hw3.path(),
            "RecentClips/2025-02-01",
            "2025-02-01_08-00-00",
            &HW3,
        );
        let media = one_clip_media(hw3.path(), RECENT_FRONT, resolver.as_ref());
        assert_eq!(sorted(cameras_of(&media["clips"][0])), names(&HW3));

        let hw4 = TempDir::new().unwrap();
        write_clip(
            hw4.path(),
            "RecentClips/2025-02-01",
            "2025-02-01_08-00-00",
            &HW4,
        );
        let media = one_clip_media(hw4.path(), RECENT_FRONT, resolver.as_ref());
        assert_eq!(sorted(cameras_of(&media["clips"][0])), names(&HW4));
    }

    #[test]
    fn locally_present_camera_is_kept_outside_the_detected_set() {
        // The drive's own local pillar file counts, even if detection
        // (cached from an earlier scan) did not see one.
        let root = TempDir::new().unwrap();
        write_clip(
            root.path(),
            "RecentClips/2025-01-15",
            "2025-01-15_12-30-45",
            &["front", "left_pillar"],
        );
        let first = RECENT_FRONT.to_string();
        let second = "2025-01-15/2025-01-15_12-31-45-front.mp4".to_string();
        let media = drive_media(
            &[first.clone(), second.clone()],
            &spans(&[(&first, 60_000), (&second, 60_000)]),
            drive_start(),
            root.path(),
            &s3(noon()),
        );
        assert_eq!(
            media["clips"][1]["cameras"]["left_pillar"]["state"],
            "archived"
        );
    }

    #[test]
    fn unknown_drive_is_404() {
        let store = std::sync::Arc::new(sentryusb_drives::DriveStore::open_memory().unwrap());
        let root = TempDir::new().unwrap();
        let (status, _) = drive_media_blocking(store, "0".to_string(), root.path(), &NoArchive);
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
