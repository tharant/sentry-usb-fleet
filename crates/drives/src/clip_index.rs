//! Clip index — one row per TeslaCam camera file, keyed by its path
//! relative to the TeslaCam root.
//!
//! Derived data for F8 drive padding: the media endpoint asks "which
//! clips exist within `[start, end]`" without walking the archive or the
//! snapshot tree. The processor fills it as clips arrive (including
//! parked event clips and no-SEI copies that never become routes), and a
//! one-time startup backfill seeds it from the on-disk tree plus
//! `/mutable/sentry_files_archived`. Nothing here is in drive-data
//! backups: the table rebuilds from those two sources.
//!
//! The schema is created idempotently from [`crate::schema::migrate`] and
//! rides outside `CURRENT_SCHEMA_VERSION`, like the F3 tables — there is
//! no route-cache invalidation tied to it.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::{Local, NaiveDateTime, TimeZone};
use rusqlite::{Connection, params};
use tracing::{info, warn};

use crate::db::DriveStore;

/// Tesla's camera suffixes on clip filenames.
pub const CAMERAS: &[&str] = &[
    "front",
    "back",
    "left_repeater",
    "right_repeater",
    "left_pillar",
    "right_pillar",
];

/// `/mutable` marker written only after a successful backfill. Its
/// presence means "the one-time seed already ran"; failures leave it
/// absent so the next boot retries.
pub const CLIP_INDEX_MARKER: &str = "/mutable/.clip-index-v1";

/// Archive bookkeeping list archiveloop maintains on `/mutable`: one
/// TeslaCam-root-relative path per line. It is the only record of clips
/// `rclone move` took off the Pi.
pub const ARCHIVE_LIST: &str = "/mutable/sentry_files_archived";

/// Standalone idempotent table + timestamp index. No
/// `CURRENT_SCHEMA_VERSION` bump: presence is guaranteed by
/// `IF NOT EXISTS`, and the table is unrelated to the route cache the
/// version key invalidates.
pub const CLIP_INDEX_TABLE: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS clip_index (
        rel        TEXT PRIMARY KEY,
        ts         INTEGER NOT NULL,
        category   TEXT NOT NULL,
        dir        TEXT NOT NULL,
        camera     TEXT NOT NULL,
        size       INTEGER,
        indexed_at INTEGER NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS clip_index_ts ON clip_index(ts)",
];

/// One indexed camera file, as F8b consumes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedClip {
    pub rel: String,
    pub ts: i64,
    pub category: String,
    pub dir: String,
    pub camera: String,
}

/// Parsed form of a clip path (internal to the table writer).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedClip {
    rel: String,
    ts: i64,
    category: String,
    dir: String,
    camera: String,
}

/// Counts from one backfill attempt. `indexed` counts parseable camera
/// files upserted (idempotent, so a re-run without the marker reports
/// the same number); `skipped` counts lines/entries that were not
/// parseable camera paths or were RecentClips event cross-link aliases;
/// `errors` counts per-entry filesystem errors that were tolerated.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ClipIndexBackfillStats {
    pub indexed: usize,
    pub skipped: usize,
    pub errors: usize,
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Tesla writes clip names with the car's local clock. Convert the same
/// way `aggregate_telemetry::window_for_route_file` does so index
/// timestamps line up with telemetry windows. `earliest()` handles the
/// ambiguous DST fall-back hour instead of returning `None`.
fn clip_unix_ts(dt: NaiveDateTime) -> Option<i64> {
    Local
        .from_local_datetime(&dt)
        .earliest()
        .map(|local| local.timestamp())
}

/// `2026-12-03_13-59-11-front.mp4` → timestamp + camera. Unknown
/// cameras and anything that isn't a full Tesla stamp are rejected.
fn parse_camera_filename(name: &str) -> Option<(NaiveDateTime, String)> {
    let stem = name.strip_suffix(".mp4")?;
    let stamp = stem.get(..19)?;
    let dt = NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d_%H-%M-%S").ok()?;
    let camera = stem.get(19..)?.strip_prefix('-')?;
    if !CAMERAS.contains(&camera) {
        return None;
    }
    Some((dt, camera.to_string()))
}

/// True for `YYYY-MM-DD` (the RecentClips date-dir shape).
fn is_date_dir(s: &str) -> bool {
    s.len() == 10
        && s.as_bytes().get(4) == Some(&b'-')
        && s.as_bytes().get(7) == Some(&b'-')
        && s.get(..4)
            .is_some_and(|y| y.bytes().all(|b| b.is_ascii_digit()))
        && s.get(5..7)
            .is_some_and(|m| m.bytes().all(|b| b.is_ascii_digit()))
        && s.get(8..10)
            .is_some_and(|d| d.bytes().all(|b| b.is_ascii_digit()))
}

fn is_category(s: &str) -> bool {
    matches!(
        s,
        "RecentClips" | "SavedClips" | "SentryClips" | "TeslaTrackMode"
    )
}

/// Describe where a row lives in the table:
///
/// * `RecentClips/2026-12-03/2026-12-03_13-59-11-front.mp4` → date dir;
/// * `2026-12-03/2026-12-03_13-59-11-front.mp4` (snapshot scan shape) →
///   RecentClips + that date dir;
/// * `2026-12-03_13-59-11-front.mp4` (flat legacy RecentClips name) →
///   RecentClips + date derived from the filename;
/// * `SavedClips/<event>/…`, `SentryClips/<event>/…`,
///   `TeslaTrackMode/<event>/…` → category + event folder.
///
/// Backslash paths are normalized. Anything else is not a clip.
fn parse_clip_rel(path: &str) -> Option<ParsedClip> {
    let mut normalized = path.replace('\\', "/");
    while let Some(rest) = normalized.strip_prefix("./") {
        normalized = rest.to_string();
    }
    let normalized = normalized.trim_start_matches('/');
    if normalized.is_empty() {
        return None;
    }

    let first = normalized.split('/').next()?;
    let (category, category_rel): (&str, String) = if is_category(first) {
        (first, normalized.to_string())
    } else if is_date_dir(first) {
        ("RecentClips", format!("RecentClips/{normalized}"))
    } else {
        // A bare filename only — parse_camera_filename below validates it.
        if !first.contains('/') && parse_camera_filename(first).is_some() {
            ("RecentClips", format!("RecentClips/{normalized}"))
        } else {
            return None;
        }
    };

    let after_category = category_rel.strip_prefix(category)?.trim_start_matches('/');
    let basename = after_category.rsplit('/').next()?;
    let (dt, camera) = parse_camera_filename(basename)?;
    // First path component after the category: the date dir for
    // RecentClips, the event folder for the event categories. A flat
    // legacy name has no component here.
    let sub = after_category
        .split_once('/')
        .map(|(first_component, _)| first_component);

    let dir = if category == "RecentClips" {
        match sub {
            Some(date) if is_date_dir(date) => date.to_string(),
            _ => dt.format("%Y-%m-%d").to_string(),
        }
    } else {
        sub.unwrap_or("").to_string()
    };

    Some(ParsedClip {
        rel: category_rel,
        ts: clip_unix_ts(dt)?,
        category: category.to_string(),
        dir,
        camera,
    })
}

fn index_one(conn: &Connection, clip: &ParsedClip, size: Option<i64>, now: i64) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO clip_index (rel, ts, category, dir, camera, size, indexed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(rel) DO UPDATE SET
             ts         = excluded.ts,
             category   = excluded.category,
             dir        = excluded.dir,
             camera     = excluded.camera,
             size       = COALESCE(excluded.size, clip_index.size),
             indexed_at = excluded.indexed_at",
    )?
    .execute(params![
        clip.rel,
        clip.ts,
        clip.category,
        clip.dir,
        clip.camera,
        size,
        now
    ])?;
    Ok(())
}

fn index_one_new(conn: &Connection, clip: &ParsedClip, size: Option<i64>, now: i64) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO clip_index (rel, ts, category, dir, camera, size, indexed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(rel) DO NOTHING",
    )?
    .execute(params![
        clip.rel,
        clip.ts,
        clip.category,
        clip.dir,
        clip.camera,
        size,
        now
    ])?;
    Ok(())
}

impl DriveStore {
    /// Upsert one clip row. Idempotent; non-mp4 or unparseable names are
    /// ignored (`Ok(())`) so bulk callers can feed raw filenames.
    pub fn index_clip(&self, rel: &str, size: Option<i64>) -> Result<()> {
        let Some(clip) = parse_clip_rel(rel) else {
            return Ok(());
        };
        let now = now_unix();
        self.with_locked_conn(|conn| index_one(conn, &clip, size, now).context("index clip"))
    }

    /// Batch form used by the processor hook and the startup backfill:
    /// one transaction for the whole group, unparseable paths skipped.
    /// Returns the number of rows upserted.
    pub fn index_clips(&self, items: &[(String, Option<i64>)]) -> Result<usize> {
        let parsed: Vec<(ParsedClip, Option<i64>)> = items
            .iter()
            .filter_map(|(rel, size)| parse_clip_rel(rel).map(|clip| (clip, *size)))
            .collect();
        if parsed.is_empty() {
            return Ok(0);
        }
        let now = now_unix();
        self.with_locked_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            for (clip, size) in &parsed {
                index_one(&tx, clip, *size, now).context("index clips batch")?;
            }
            tx.commit()?;
            Ok(parsed.len())
        })
    }

    /// Insert-only batch form for the per-pass disk sweep. Existing rows
    /// are left untouched (no `indexed_at` churn on every processing
    /// pass); only new paths are added. Unparseable paths are skipped.
    pub fn index_new_clips(&self, items: &[(String, Option<i64>)]) -> Result<usize> {
        let parsed: Vec<(ParsedClip, Option<i64>)> = items
            .iter()
            .filter_map(|(rel, size)| parse_clip_rel(rel).map(|clip| (clip, *size)))
            .collect();
        if parsed.is_empty() {
            return Ok(0);
        }
        let now = now_unix();
        self.with_locked_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            for (clip, size) in &parsed {
                index_one_new(&tx, clip, *size, now).context("index new clips batch")?;
            }
            tx.commit()?;
            Ok(parsed.len())
        })
    }

    /// Every indexed clip whose filename timestamp lies in
    /// `[start_s, end_s]`, ordered by timestamp then path.
    pub fn indexed_clips_between(&self, start_s: i64, end_s: i64) -> Result<Vec<IndexedClip>> {
        self.with_read_conn(|conn| -> Result<Vec<IndexedClip>> {
            let mut stmt = conn.prepare_cached(
                "SELECT rel, ts, category, dir, camera
                 FROM clip_index
                 WHERE ts >= ?1 AND ts <= ?2
                 ORDER BY ts, rel",
            )?;
            let rows = stmt.query_map(params![start_s, end_s], |row| {
                Ok(IndexedClip {
                    rel: row.get(0)?,
                    ts: row.get(1)?,
                    category: row.get(2)?,
                    dir: row.get(3)?,
                    camera: row.get(4)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// True when the DB has at least one indexed clip. The backfill
    /// marker alone is not enough: a restored or rebuilt drive DB can
    /// leave `/mutable` (and the marker) intact while `clip_index` is
    /// empty, so the seed keys off marker **and** rows.
    pub fn has_indexed_clips(&self) -> Result<bool> {
        self.with_read_conn(|conn| -> Result<bool> {
            let has: i64 =
                conn.query_row("SELECT EXISTS(SELECT 1 FROM clip_index)", [], |row| {
                    row.get(0)
                })?;
            Ok(has != 0)
        })
    }
}

/// `(TeslaCam-root-relative path, size in bytes when known)`.
type ClipRows = Vec<(String, Option<i64>)>;

/// Recursively collect `*.mp4` paths under `root`. Only real directories
/// are descended into (matching the processor's scan: following snapshot
/// symlinks as directories would mount every snapshot). File symlinks
/// are still collected; their size stays `None` because reading it would
/// follow the link into a snapshot.
///
/// Per-entry filesystem errors are logged, counted in `stats.errors` and
/// skipped so one bad directory cannot abort the whole seed. Only a
/// failure to open the root is fatal.
fn collect_mp4(root: &Path, stats: &mut ClipIndexBackfillStats) -> Result<ClipRows> {
    let entries =
        std::fs::read_dir(root).with_context(|| format!("walk: read_dir {}", root.display()))?;
    let mut out = Vec::new();
    walk_mp4(root, entries, &mut out, stats);
    Ok(out)
}

fn walk_mp4(
    root: &Path,
    entries: std::fs::ReadDir,
    out: &mut ClipRows,
    stats: &mut ClipIndexBackfillStats,
) {
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                warn!("clip index backfill: entry skipped: {e}");
                stats.errors += 1;
                continue;
            }
        };
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(e) => {
                warn!("clip index backfill: file_type {}: {e}", path.display());
                stats.errors += 1;
                continue;
            }
        };
        if file_type.is_dir() {
            match std::fs::read_dir(&path) {
                Ok(children) => walk_mp4(root, children, out, stats),
                Err(e) => {
                    warn!("clip index backfill: read_dir {}: {e}", path.display());
                    stats.errors += 1;
                }
            }
            continue;
        }
        if !entry.file_name().to_string_lossy().ends_with(".mp4") {
            continue;
        }
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        // RecentClips playback aliases point back into event folders; the
        // processor's recent scan excludes them, so the backfill does too.
        if recent_shape(&rel) && crate::processor::is_event_crosslink(&path) {
            stats.skipped += 1;
            continue;
        }
        let size = if file_type.is_file() {
            entry.metadata().ok().map(|m| m.len() as i64)
        } else {
            None
        };
        out.push((rel, size));
    }
}

/// True when `rel` is a RecentClips-shaped path: a `RecentClips/` or
/// `YYYY-MM-DD/` prefix, or a flat legacy file name.
pub(crate) fn recent_shape(rel: &str) -> bool {
    match rel.split_once('/') {
        Some((first, _)) => first == "RecentClips" || is_date_dir(first),
        None => true,
    }
}

/// Rows per backfill transaction. Keeps the writer lock short so API and
/// processor queries interleave with a long seed on a full Pi.
const BACKFILL_BATCH: usize = 500;

/// Read the archive list, returning parseable mp4 rel paths and counting
/// malformed (or unparseable) lines.
fn read_archive_list(path: &Path) -> Result<(ClipRows, usize)> {
    let file =
        std::fs::File::open(path).with_context(|| format!("backfill: open {}", path.display()))?;
    let mut rows = Vec::new();
    let mut skipped = 0usize;
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else {
            skipped += 1;
            continue;
        };
        let rel = line.trim();
        if rel.is_empty() || !rel.ends_with(".mp4") || parse_clip_rel(rel).is_none() {
            skipped += 1;
            continue;
        }
        rows.push((rel.to_string(), None));
    }
    Ok((rows, skipped))
}

/// Upsert rows in bounded batches; returns how many parsed and landed.
fn index_rows(store: &DriveStore, rows: &ClipRows) -> Result<usize> {
    let mut indexed = 0;
    for chunk in rows.chunks(BACKFILL_BATCH) {
        indexed += store.index_clips(chunk)?;
    }
    Ok(indexed)
}

/// One-time backfill body. Returns early (zero counts) only when the
/// marker exists **and** the DB has at least one indexed clip: a restored
/// or rebuilt drive DB leaves `/mutable` (and the marker) intact, so the
/// seed must run again for an empty `clip_index`. Writes the marker only
/// after both sources complete, so a fatal error leaves it absent for the
/// next boot to retry. Sync by design — callers run it on the blocking
/// pool.
pub fn run_clip_index_backfill(
    store: &DriveStore,
    clip_dir: &Path,
    archive_list: &Path,
    marker: &Path,
) -> Result<ClipIndexBackfillStats> {
    if marker.exists() {
        if store
            .has_indexed_clips()
            .context("clip index backfill: check marker/rows")?
        {
            return Ok(ClipIndexBackfillStats::default());
        }
        info!("clip index backfill: marker present but clip_index is empty; re-running seed");
    }
    // A missing tree on a real install means /mutable isn't ready (or the
    // wrong path was passed). Fail so the marker isn't written and the
    // next boot retries rather than permanently marking an empty index.
    if !clip_dir.exists() {
        anyhow::bail!(
            "clip index backfill: clip dir {} does not exist",
            clip_dir.display()
        );
    }

    let mut stats = ClipIndexBackfillStats::default();
    let rows = collect_mp4(clip_dir, &mut stats)?;
    let found = rows.len();
    let indexed = index_rows(store, &rows)?;
    stats.indexed += indexed;
    stats.skipped += found - indexed;

    if archive_list.exists() {
        let (archive_rows, skipped) = read_archive_list(archive_list)?;
        stats.skipped += skipped;
        stats.indexed += index_rows(store, &archive_rows)?;
    } else {
        info!(
            "clip index backfill: archive list {} absent, treating as empty",
            archive_list.display()
        );
    }

    std::fs::write(marker, b"v1\n")
        .with_context(|| format!("clip index backfill: write marker {}", marker.display()))?;
    Ok(stats)
}

/// Spawn the startup backfill. `marker` defaults to
/// [`CLIP_INDEX_MARKER`]; the same marker+rows check is repeated inside
/// [`run_clip_index_backfill`]. Returns the task handle, or `None` when
/// the marker exists and `clip_index` already has rows. Failures log and
/// leave the marker unwritten so the next boot retries.
pub fn spawn_backfill(
    store: Arc<DriveStore>,
    clip_dir: PathBuf,
    archive_list: PathBuf,
    marker: Option<PathBuf>,
) -> Option<tokio::task::JoinHandle<()>> {
    let marker = marker.unwrap_or_else(|| PathBuf::from(CLIP_INDEX_MARKER));
    if marker.exists() {
        match store.has_indexed_clips() {
            Ok(true) => return None,
            Ok(false) => info!(
                "clip index backfill: marker present but clip_index is empty; re-running seed"
            ),
            Err(e) => warn!("clip index backfill: cannot read clip_index ({e}); re-running seed"),
        }
    }
    Some(tokio::spawn(async move {
        let result = tokio::task::spawn_blocking(move || {
            run_clip_index_backfill(&store, &clip_dir, &archive_list, &marker)
        })
        .await;
        match result {
            Ok(Ok(stats)) => info!(
                "clip index backfill: {} clip(s) indexed, {} skipped, {} error(s)",
                stats.indexed, stats.skipped, stats.errors
            ),
            Ok(Err(e)) => warn!("clip index backfill failed (will retry next boot): {e:#}"),
            Err(e) => warn!("clip index backfill task failed (will retry next boot): {e}"),
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expected_ts(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> i64 {
        chrono::NaiveDate::from_ymd_opt(y, mo, d)
            .unwrap()
            .and_hms_opt(h, mi, s)
            .unwrap()
            .and_local_timezone(Local)
            .earliest()
            .unwrap()
            .timestamp()
    }

    #[test]
    fn parses_recentclips_date_dir_shape() {
        let p =
            parse_clip_rel("RecentClips/2026-12-03/2026-12-03_13-59-11-front.mp4").expect("parse");
        assert_eq!(
            p.rel,
            "RecentClips/2026-12-03/2026-12-03_13-59-11-front.mp4"
        );
        assert_eq!(p.category, "RecentClips");
        assert_eq!(p.dir, "2026-12-03");
        assert_eq!(p.camera, "front");
        assert_eq!(p.ts, expected_ts(2026, 12, 3, 13, 59, 11));
    }

    #[test]
    fn parses_snapshot_date_dir_without_recentclips_prefix() {
        let p = parse_clip_rel("2026-12-03/2026-12-03_13-59-11-left_repeater.mp4").expect("parse");
        assert_eq!(
            p.rel,
            "RecentClips/2026-12-03/2026-12-03_13-59-11-left_repeater.mp4"
        );
        assert_eq!(p.category, "RecentClips");
        assert_eq!(p.dir, "2026-12-03");
        assert_eq!(p.camera, "left_repeater");
    }

    #[test]
    fn parses_flat_legacy_recent_name() {
        let p = parse_clip_rel("2025-01-15_12-30-45-back.mp4").expect("parse");
        assert_eq!(p.rel, "RecentClips/2025-01-15_12-30-45-back.mp4");
        assert_eq!(p.category, "RecentClips");
        assert_eq!(p.dir, "2025-01-15");
        assert_eq!(p.camera, "back");
        assert_eq!(p.ts, expected_ts(2025, 1, 15, 12, 30, 45));
    }

    #[test]
    fn parses_every_event_category() {
        for (category, dir) in [
            ("SavedClips", "2026-05-17_18-47-59"),
            ("SentryClips", "2026-05-17_18-46-39"),
            ("TeslaTrackMode", "2026-05-17_18-45-00"),
        ] {
            let path = format!("{category}/{dir}/2026-05-17_18-47-34-right_pillar.mp4");
            let p = parse_clip_rel(&path).expect("parse");
            assert_eq!(p.rel, path);
            assert_eq!(p.category, category);
            assert_eq!(p.dir, dir);
            assert_eq!(p.camera, "right_pillar");
            assert_eq!(p.ts, expected_ts(2026, 5, 17, 18, 47, 34));
        }
    }

    #[test]
    fn parses_backslash_paths() {
        let p = parse_clip_rel("SavedClips\\2026-05-17_18-47-59\\2026-05-17_18-47-34-front.mp4")
            .expect("parse");
        assert_eq!(
            p.rel,
            "SavedClips/2026-05-17_18-47-59/2026-05-17_18-47-34-front.mp4"
        );
    }

    #[test]
    fn rejects_non_clips_and_malformed_names() {
        for path in [
            "SavedClips/ev/event.json",
            "SavedClips/ev/thumb.png",
            "2026-13-40_25-61-61-front.mp4",
            "2026-07-17_19-34-53-FRONT.mp4",
            "2026-07-17_19-34-53-selfie.mp4",
            "2026-07-17_19-34-53-front.mp4.tmp",
            "",
        ] {
            assert!(parse_clip_rel(path).is_none(), "{path:?} must not parse");
        }
    }

    #[test]
    fn index_clip_is_idempotent() {
        let store = DriveStore::open_memory().unwrap();
        let rel = "RecentClips/2026-12-03/2026-12-03_13-59-11-front.mp4";
        store.index_clip(rel, Some(100)).unwrap();
        store.index_clip(rel, Some(200)).unwrap();
        let rows = store
            .indexed_clips_between(
                expected_ts(2026, 12, 3, 13, 59, 11),
                expected_ts(2026, 12, 3, 13, 59, 11),
            )
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].rel, rel);
        // Duplicate upsert refreshed the size rather than adding a row.
        let size: i64 = store.with_read_conn(|c| {
            c.query_row(
                "SELECT size FROM clip_index WHERE rel = ?1",
                params![rel],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(size, 200);
    }

    #[test]
    fn new_clip_batch_does_not_refresh_existing_rows() {
        let store = DriveStore::open_memory().unwrap();
        let rel = "RecentClips/2026-12-03/2026-12-03_13-59-11-front.mp4";
        store.index_clip(rel, Some(1)).unwrap();
        store.with_locked_conn(|conn| {
            conn.execute("UPDATE clip_index SET indexed_at = 0", [])
                .unwrap()
        });
        store.index_new_clips(&[(rel.to_string(), None)]).unwrap();
        let at: i64 = store.with_read_conn(|conn| {
            conn.query_row(
                "SELECT indexed_at FROM clip_index WHERE rel = ?1",
                params![rel],
                |row| row.get(0),
            )
            .unwrap()
        });
        assert_eq!(at, 0, "pass sweep must not rewrite existing rows");
    }

    #[test]
    fn upsert_refreshes_indexed_at() {
        let store = DriveStore::open_memory().unwrap();
        let rel = "RecentClips/2026-12-03/2026-12-03_13-59-11-front.mp4";
        store.index_clip(rel, Some(1)).unwrap();
        store.with_locked_conn(|conn| {
            conn.execute("UPDATE clip_index SET indexed_at = 0", [])
                .unwrap()
        });
        store.index_clip(rel, Some(1)).unwrap();
        let at: i64 = store.with_read_conn(|conn| {
            conn.query_row(
                "SELECT indexed_at FROM clip_index WHERE rel = ?1",
                params![rel],
                |row| row.get(0),
            )
            .unwrap()
        });
        assert!(at > 0, "re-upsert must refresh indexed_at");
    }

    #[test]
    fn range_query_is_inclusive_and_timestamp_ordered() {
        let store = DriveStore::open_memory().unwrap();
        for (i, stamp) in [
            "2026-12-03_13-57-11",
            "2026-12-03_13-59-11",
            "2026-12-03_13-58-11",
        ]
        .iter()
        .enumerate()
        {
            store
                .index_clip(
                    &format!("RecentClips/2026-12-03/{stamp}-front.mp4"),
                    Some((i + 1) as i64),
                )
                .unwrap();
        }
        let start = expected_ts(2026, 12, 3, 13, 58, 11);
        let end = expected_ts(2026, 12, 3, 13, 59, 11);
        let rows = store.indexed_clips_between(start, end).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.rel.as_str()).collect::<Vec<_>>(),
            vec![
                "RecentClips/2026-12-03/2026-12-03_13-58-11-front.mp4",
                "RecentClips/2026-12-03/2026-12-03_13-59-11-front.mp4",
            ]
        );
        assert_eq!(
            store
                .indexed_clips_between(0, expected_ts(2026, 12, 3, 13, 57, 10))
                .unwrap()
                .len(),
            0
        );
    }

    fn write(path: &Path, body: &[u8]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn backfill_indexes_tree_and_archive_list_once() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let clip_dir = root.join("TeslaCam");
        write(
            &clip_dir.join("RecentClips/2026-12-03/2026-12-03_13-59-11-front.mp4"),
            b"",
        );
        write(
            &clip_dir.join("RecentClips/2026-12-03/2026-12-03_13-59-11-back.mp4"),
            b"",
        );
        write(
            &clip_dir.join("SavedClips/2026-12-03_14-14-19/2026-12-03_14-03-12-front.mp4"),
            b"",
        );
        // Ignored: not a camera clip.
        write(&clip_dir.join("RecentClips/2026-12-03/thumb.png"), b"");
        write(&clip_dir.join("RecentClips/2026-12-03/notes.txt"), b"");

        let archive = root.join("sentry_files_archived");
        std::fs::write(
            &archive,
            "SentryClips/2026-12-03_14-14-19/2026-12-03_14-05-00-left_repeater.mp4\n\
             not-a-clip\n\
             SavedClips/ev/event.json\n\
             \n\
             2026-12-03_14-06-00-right_pillar.mp4\n",
        )
        .unwrap();

        let marker = root.join(".clip-index-v1");
        let store = DriveStore::open_memory().unwrap();

        let first = run_clip_index_backfill(&store, &clip_dir, &archive, &marker).unwrap();
        assert_eq!(first.indexed, 5, "3 local + 2 parseable archive lines");
        assert_eq!(first.skipped, 3, "bad line, json line, blank line");
        assert!(marker.exists(), "marker written only after success");

        let all = store.indexed_clips_between(0, i64::MAX).unwrap();
        assert_eq!(all.len(), 5);
        assert!(
            all.iter()
                .any(|c| c.rel == "RecentClips/2026-12-03/2026-12-03_13-59-11-back.mp4")
        );
        assert!(
            all.iter().any(|c| c.rel
                == "SentryClips/2026-12-03_14-14-19/2026-12-03_14-05-00-left_repeater.mp4")
        );
        assert!(
            all.iter()
                .any(|c| c.rel == "RecentClips/2026-12-03_14-06-00-right_pillar.mp4")
        );

        // Marker present: a second boot does nothing, even with new files.
        write(
            &clip_dir.join("RecentClips/2026-12-03/2026-12-03_15-00-00-front.mp4"),
            b"",
        );
        let second = run_clip_index_backfill(&store, &clip_dir, &archive, &marker).unwrap();
        assert_eq!(second, ClipIndexBackfillStats::default());
        assert_eq!(store.indexed_clips_between(0, i64::MAX).unwrap().len(), 5);
    }

    #[test]
    fn backfill_retries_without_marker_and_stays_idempotent() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let clip_dir = root.join("TeslaCam");
        write(
            &clip_dir.join("RecentClips/2026-12-03/2026-12-03_13-59-11-front.mp4"),
            b"",
        );
        let archive = root.join("sentry_files_archived");
        let marker = root.join(".clip-index-v1");
        let store = DriveStore::open_memory().unwrap();

        let first = run_clip_index_backfill(&store, &clip_dir, &archive, &marker).unwrap();
        assert_eq!(first.indexed, 1);
        std::fs::remove_file(&marker).unwrap();
        let again = run_clip_index_backfill(&store, &clip_dir, &archive, &marker).unwrap();
        assert_eq!(again.indexed, 1, "re-run re-upserts, does not duplicate");
        assert_eq!(store.indexed_clips_between(0, i64::MAX).unwrap().len(), 1);
    }

    #[test]
    fn backfill_missing_tree_leaves_no_marker() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let marker = root.join(".clip-index-v1");
        let store = DriveStore::open_memory().unwrap();
        let missing = root.join("missing");
        let err = run_clip_index_backfill(&store, &missing, &root.join("missing-list"), &marker)
            .unwrap_err();
        assert!(err.to_string().contains("does not exist"));
        assert!(!marker.exists());

        // The tree appears on a later boot: the seed then succeeds.
        write(
            &missing.join("RecentClips/2026-12-03/2026-12-03_13-59-11-front.mp4"),
            b"",
        );
        let stats =
            run_clip_index_backfill(&store, &missing, &root.join("missing-list"), &marker).unwrap();
        assert_eq!(stats.indexed, 1);
        assert!(marker.exists());
    }

    #[test]
    fn backfill_without_archive_list_indexes_the_tree() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let clip_dir = root.join("TeslaCam");
        write(
            &clip_dir.join("RecentClips/2026-12-03/2026-12-03_13-59-11-front.mp4"),
            b"",
        );
        let marker = root.join(".clip-index-v1");
        let store = DriveStore::open_memory().unwrap();
        let stats =
            run_clip_index_backfill(&store, &clip_dir, &root.join("absent-list"), &marker).unwrap();
        assert_eq!(stats.indexed, 1);
        assert_eq!(stats.skipped, 0);
        assert!(marker.exists());
    }

    #[cfg(unix)]
    #[test]
    fn backfill_skips_recent_event_crosslinks() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let clip_dir = root.join("TeslaCam");
        let event = clip_dir.join("SavedClips/ev/2026-07-15_04-50-00-front.mp4");
        write(&event, b"");
        let recent = clip_dir.join("RecentClips/2026-07-15/2026-07-15_04-50-00-front.mp4");
        std::fs::create_dir_all(recent.parent().unwrap()).unwrap();
        symlink(&event, &recent).unwrap();

        let marker = root.join(".clip-index-v1");
        let store = DriveStore::open_memory().unwrap();
        let stats =
            run_clip_index_backfill(&store, &clip_dir, &root.join("absent-list"), &marker).unwrap();
        assert_eq!(stats.indexed, 1, "only the event-folder row is indexed");
        assert_eq!(stats.skipped, 1, "the RecentClips alias is skipped");
        let rows = store.indexed_clips_between(0, i64::MAX).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].rel.starts_with("SavedClips/"));
    }

    #[test]
    fn backfill_reruns_when_marker_present_but_index_is_empty() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let clip_dir = root.join("TeslaCam");
        write(
            &clip_dir.join("RecentClips/2026-12-03/2026-12-03_13-59-11-front.mp4"),
            b"",
        );
        let marker = root.join(".clip-index-v1");
        // Simulates a restored/rebuild drive DB with /mutable intact.
        std::fs::write(&marker, b"v1\n").unwrap();
        let store = DriveStore::open_memory().unwrap();

        let stats =
            run_clip_index_backfill(&store, &clip_dir, &root.join("absent-list"), &marker).unwrap();
        assert_eq!(
            stats.indexed, 1,
            "empty index must re-run despite the marker"
        );
        assert_eq!(store.indexed_clips_between(0, i64::MAX).unwrap().len(), 1);
    }

    #[test]
    fn backfill_skips_when_marker_present_and_index_has_rows() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let clip_dir = root.join("TeslaCam");
        write(
            &clip_dir.join("RecentClips/2026-12-03/2026-12-03_13-59-11-front.mp4"),
            b"",
        );
        let marker = root.join(".clip-index-v1");
        std::fs::write(&marker, b"v1\n").unwrap();
        let store = DriveStore::open_memory().unwrap();
        store
            .index_clip("RecentClips/2026-12-02/2026-12-02_10-00-00-front.mp4", None)
            .unwrap();

        let stats =
            run_clip_index_backfill(&store, &clip_dir, &root.join("absent-list"), &marker).unwrap();
        assert_eq!(stats, ClipIndexBackfillStats::default());
        let rows = store.indexed_clips_between(0, i64::MAX).unwrap();
        assert_eq!(rows.len(), 1, "existing rows mean the seed is already done");
    }

    #[tokio::test]
    async fn spawn_backfill_short_circuits_on_marker() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let clip_dir = root.join("TeslaCam");
        write(
            &clip_dir.join("RecentClips/2026-12-03/2026-12-03_13-59-11-front.mp4"),
            b"",
        );
        let marker = root.join(".clip-index-v1");
        std::fs::write(&marker, b"v1\n").unwrap();
        let store = Arc::new(DriveStore::open_memory().unwrap());
        store
            .index_clip("RecentClips/2026-12-02/2026-12-02_10-00-00-front.mp4", None)
            .unwrap();
        let handle = spawn_backfill(
            store.clone(),
            clip_dir,
            root.join("absent-list"),
            Some(marker),
        );
        assert!(
            handle.is_none(),
            "marker + rows short-circuits before spawning"
        );
        assert_eq!(store.indexed_clips_between(0, i64::MAX).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn spawn_backfill_reruns_when_marker_present_but_index_is_empty() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let clip_dir = root.join("TeslaCam");
        write(
            &clip_dir.join("RecentClips/2026-12-03/2026-12-03_13-59-11-front.mp4"),
            b"",
        );
        let marker = root.join(".clip-index-v1");
        std::fs::write(&marker, b"v1\n").unwrap();
        let store = Arc::new(DriveStore::open_memory().unwrap());
        spawn_backfill(
            store.clone(),
            clip_dir,
            root.join("absent-list"),
            Some(marker),
        )
        .expect("empty index => task spawned")
        .await
        .unwrap();
        assert_eq!(store.indexed_clips_between(0, i64::MAX).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn spawn_backfill_runs_with_a_custom_marker() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let clip_dir = root.join("TeslaCam");
        write(
            &clip_dir.join("RecentClips/2026-12-03/2026-12-03_13-59-11-front.mp4"),
            b"",
        );
        let marker = root.join(".clip-index-v1");
        let store = Arc::new(DriveStore::open_memory().unwrap());
        spawn_backfill(
            store.clone(),
            clip_dir,
            root.join("absent-list"),
            Some(marker.clone()),
        )
        .expect("no marker => task spawned")
        .await
        .unwrap();
        assert_eq!(store.indexed_clips_between(0, i64::MAX).unwrap().len(), 1);
        assert!(marker.exists());
    }
}
