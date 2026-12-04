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
use chrono::NaiveDateTime;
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
// The archived variants are produced by Package D's resolver; wave 1 has no
// archive, so only `Gone` is ever constructed here.
#[allow(dead_code)]
pub(crate) enum Resolved {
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
/// Package D implements this over `archive_media`; wave 1 has no archive.
pub(crate) trait ArchiveResolver {
    fn resolve(&self, rel: &str) -> Resolved;
    fn summary(&self) -> Value;
}

/// Wave 1: no archive is configured, so everything not on disk is gone.
pub(crate) struct NoArchive;

impl ArchiveResolver for NoArchive {
    fn resolve(&self, _rel: &str) -> Resolved {
        Resolved::Gone
    }

    fn summary(&self) -> Value {
        json!({ "kind": "none", "streamable": false })
    }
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
    // car at all (a HW3 drive has no pillars), so leave its tile out.
    let mut present: HashSet<&'static str> = HashSet::new();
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
            let (value, is_present) =
                resolve_camera(file, camera, teslacam_root, &mut dirs, archive);
            if is_present {
                present.insert(camera);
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

/// One camera of one clip: the first resolvable source, and whether the
/// camera exists at all.
fn resolve_camera(
    file: &str,
    camera: &str,
    teslacam_root: &Path,
    dirs: &mut HashMap<PathBuf, HashSet<OsString>>,
    archive: &dyn ArchiveResolver,
) -> (Value, bool) {
    if let Some(local) = local_rel(file)
        .and_then(|rel| camera_rel(&rel, camera))
        .filter(|rel| local_exists(teslacam_root, rel, dirs))
    {
        return (
            json!({ "state": "local", "url": format!("/TeslaCam/{local}") }),
            true,
        );
    }

    let Some(rel) = camera_rel(&archive_rel(file), camera) else {
        return (json!({ "state": "gone" }), false);
    };
    match archive.resolve(&rel) {
        Resolved::Local(url) => (json!({ "state": "local", "url": url }), true),
        Resolved::Archived { url, expires_at } => (
            json!({ "state": "archived", "url": url, "expiresAt": expires_at }),
            true,
        ),
        Resolved::Unstreamable(reason) => (
            json!({ "state": "archived", "streamable": false, "reason": reason }),
            true,
        ),
        Resolved::Gone => (json!({ "state": "gone" }), false),
    }
}

/// GET /api/drives/{id}/media
pub async fn drive_media_handler(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
) -> (StatusCode, Json<Value>) {
    let store = state.drives.store.clone();
    tokio::task::spawn_blocking(move || {
        drive_media_blocking(store, id, Path::new(TESLACAM_ROOT), &NoArchive)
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

    #[test]
    fn unknown_drive_is_404() {
        let store = std::sync::Arc::new(sentryusb_drives::DriveStore::open_memory().unwrap());
        let root = TempDir::new().unwrap();
        let (status, _) = drive_media_blocking(store, "0".to_string(), root.path(), &NoArchive);
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
