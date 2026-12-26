# Archive, storage layout, and media access — research for a fleet companion app

Date: 2026-12-26
Scope: read-only inspection of:

- `FLEET = /home/jlambert/development/personal/sentry-usb-fleet` (fresh fork, `main` @ `9b1a3f9`)
- `OLD = /home/jlambert/development/personal/Sentry-USB-Rusty` (older clone @ `main` `5c47c7d`, plus feature branches)
- `COMP = /home/jlambert/development/personal/sentryusb-companion` (Rust companion service)
- `FEAT = /home/jlambert/development/personal/sentryusb-features` (`PLAN.md`, `DECISIONS.md`)

All paths below are relative to those roots unless prefixed. Branch references are written
`OLD@<branch>:<path>:<line>`. Nothing in this report was tested on hardware; every claim is from
source inspection.

> Branch status caveat: the feature branches named in the task are in `OLD` only. None is an
> ancestor of `OLD` `main`, and none exists in `FLEET` `main`. `FLEET` `main` contains neither
> `crates/archive_media`, `crates/api/src/drive_media.rs`, `drive_download.rs`,
> `companion.rs`, `setup_rclone_s3.rs`, `api_tokens.rs`, nor `crates/drives/src/clip_index.rs`.
> Treat the branches as design/reference implementations that would need rebasing/porting into
> the fork.

---

## 0. Executive summary

1. **Today the Pi's archive is "move the clip files off the Pi into a destination root".** It is
   not a catalog and has no notion of a device. All backends land the same relative tree at the
   configured destination root:
   `RecentClips/`, `SavedClips/`, `SentryClips/`, `TeslaTrackMode/`, plus `drive-data.json`,
   `backups/` and (on CIFS/NFS) `.sentryusbtmp/`. There is no `TeslaCam/` wrapper directory; the
   configured remote path / export / share *is* the TeslaCam folder.
2. **Metadata is Pi-local SQLite at `/backingfiles/drive-data.db`.** There are no `drives` or
   `clips` tables: `routes` holds one row per extracted clip (SEI-derived GPS/telemetry), and
   drives are computed at read time by `crates/drives/src/grouper.rs`. A portable, deterministic
   `drive-data.json` mirror is written on the Pi and (on successful archive) copied to the
   archive root. `drive-data.json` is the only metadata that crosses to the archive in main.
3. **The archive has no index and no device namespace.** `drive-data.json`, `backups/`, and
   `backups/sentryusb-backup-<date>.json` are single names at the destination root, so multiple
   Pis archiving to one root overwrite each other. The `clip_index` branch only indexes locally
   on the Pi from the snapshot tree and `/mutable/sentry_files_archived`; it neither reads the
   archive nor syncs an inventory to it.
4. **Media access today is local-only.** `/TeslaCam/*` serves the Pi's snapshot link farm with
   Range and index-first MP4 rewriting. `/api/clips` and `/api/clips/telemetry` read only
   `/mutable/TeslaCam`. `/api/files/download` streams local files with no Range support.
5. **The unmerged branches already contain a credible first slice for archived playback:**
   - `archive_media` crate: rclone-conf parsing, S3 backend selection, archive path -> object key
     mapping, and pure-Rust SigV4 presigned GET URLs (offline signing).
   - `GET /api/drives/{id}/media`: per-drive, per-clip, per-camera source resolution with
     `local` / `archived` (presigned URL + `expiresAt`) / `archived, streamable:false` / `gone`.
   - `clip_index` table + `?pad=` pre/post-roll in the media endpoint.
   - `GET /api/drives/{id}/download` ZIP of local and archived clips.
   - Pi-side companion proxy (`GET /api/companion`, `GET /api/drives/{id}/companion`) and a
     companion service that builds continuous per-camera MP4s with ffmpeg and serves ranged,
     HMAC-signed media URLs.
6. **For a fleet app, the central bottleneck is not the player, it is the catalog and device
   identity.** A fleet solution needs (a) a per-Pi namespace/manifest in the archive, (b) a
   central indexer/catalog that can enumerate any backend (S3 ListObjects, NFS/SMB walk), parse
   Tesla paths, merge per-Pi metadata, and resolve drive -> camera clip keys, (c) range-capable
   object/file streaming with an auth model that does not require the Pi to be online, and
   (d) telemetry sidecars (the Pi-only `/api/clips/telemetry` re-parses the MP4 SEI; archived
   clips cannot use it).
7. **Backend capability is asymmetric.** Only `rclone` with `type = s3` is directly presignable
   today (branch code). CIFS/NFS/rsync have no remote read path from the Pi; direct archive
   access by the app is possible for NAS (mount SMB/NFS) and S3 (presign/SDK), but needs an
   abstraction plus per-backend streaming. A central companion/indexer that mounts NFS/SMB or
   talks S3 is the most uniform route for "any backend, any Pi offline".

---

## 1. Archive loop, backends, and storage layout

### 1.1 Supported backends and configuration

Source of truth: `FLEET:crates/setup/src/archive.rs` (`ArchiveSystem` at :11-31, required keys
:37-89) and the per-backend scripts under `FLEET:run/*_archive/`.

| `ARCHIVE_SYSTEM` | How data leaves the Pi | Destination root | Required config keys | Notes |
|---|---|---|---|---|
| `rsync` | `ssh` + `rsync --remove-source-files` from Pi to server (`FLEET:run/rsync_archive/archive-clips.sh:111-115`) | `RSYNC_USER@RSYNC_SERVER:RSYNC_PATH` | `RSYNC_USER`, `RSYNC_SERVER`, `RSYNC_PATH`; optional `RSYNC_SSH_PORT`, `RSYNC_CHOWN`, `RSYNC_RSH` | SSH host key trusted by setup (`archive.rs:100-...` `trust_rsync_host_key`). Exit 75 on transport timeout. |
| `rclone` | `rclone --config /root/.config/rclone/rclone.conf move ... --files-from ... "$RCLONE_DRIVE:$RCLONE_PATH"` (`FLEET:run/rclone_archive/archive-clips.sh:72`) | `RCLONE_DRIVE:RCLONE_PATH` (e.g. `sentry` bucket + optional prefix, or any rclone remote) | `RCLONE_DRIVE`, `RCLONE_PATH` | Works with any rclone backend (Google Drive, S3, B2, ...), not only S3. rclone config lives at `/root/.config/rclone` -> symlink to `/mutable/configs/rclone` (`rclone_archive/verify-and-configure-archive.sh:39-52`). |
| `cifs` | On-demand CIFS mount `/mnt/archive`, then `rsync --remove-source-files` into it (`FLEET:run/cifs_archive/archive-clips.sh:34-36`) | `ARCHIVE_MOUNT` (`/mnt/archive`, `archiveloop:137`) -> share | `ARCHIVE_SERVER`, `SHARE_NAME`, `SHARE_USER`, `SHARE_PASSWORD`; optional `SHARE_DOMAIN`, `CIFS_VERSION`, `CIFS_NOSERVERINO` | fstab line written by setup (`archive.rs:693-705`): `//server/share /mnt/archive cifs rw,noauto,credentials=/root/.teslaCamArchiveCredentials,iocharset=utf8,file_mode=0777,dir_mode=0777,vers=3.0`. Reachability probe TCP 445 (`run/cifs_archive/archive-is-reachable.sh`). |
| `nfs` | On-demand NFS mount `/mnt/archive`, then same mounted rsync path (`run/nfs_archive/archive-clips.sh`) | `/mnt/archive` -> `SERVER:SHARE_NAME` | `ARCHIVE_SERVER`, `SHARE_NAME`; `NFS_VERSION` `3` or `4.1` | fstab line `server:/export /mnt/archive nfs rw,noauto,vers=... 0 0` (`archive.rs:633-672`). Probe TCP 2049. |
| `none` | no-op | - | - | `run/none_archive/*` are stubs. |

Mount options for the car's *local* cam disk image are separate:
`run/mountoptsforimage` emits `vfat utf8,umask=000,offset=...,time_offset=-420` or exfat, etc.
The Pi's own archive mounts are `noauto` and are mounted per archive cycle/backup under a
shared flock (`/tmp/sentryusb_archive_mount.lock`, see
`FLEET:crates/drives/src/archive_mount_lock.rs` and `run/{cifs,nfs}_archive/connect-archive.sh`).

There is also a setup-wizard-only S3 remote path in `OLD@feat/f1-archive-media-signer`:
`OLD@feat/f1-archive-media-signer:crates/api/src/setup_rclone_s3.rs` adds
`GET/PUT /api/setup/rclone-s3`, writes `[sentryusb-s3] type = s3 ...` to `rclone.conf`
(secret only on disk, never returned; `secretSet` boolean in GET), and returns
`{"RCLONE_DRIVE": "sentryusb-s3", "RCLONE_PATH": "<bucket>[/<prefix>]"}`. Request shape
(`setup_rclone_s3.rs:28-47`): `{endpoint, region, bucket, prefix?, accessKeyId,
secretAccessKey?, pathStyle?}`. That branch also makes setup install `rclone` if missing
(`OLD@feat/f1-archive-media-signer:crates/setup/src/archive.rs` diff, `extra_packages`).

`POST /api/setup/test-archive` (`FLEET:crates/api/src/setup.rs:524-...`) probes each backend:
CIFS/NFS do a real temporary mount, rsync does `ssh ... echo ok`, rclone does
`rclone --config ... lsd <drive>:<path>`. `POST /api/setup/find-shares` is NFS-only
(`setup.rs:1107+`).

### 1.2 Cycle flow (`run/archiveloop`)

Entry points: `run_archive_cycle` (`FLEET:run/archiveloop:969`), `archive_clips` (:2599), and
`archive_teslacam_clips` (:1983). Order of a cycle:

1. `connect-archive.sh` mounts or verifies the backend (:2610-2625). CIFS/NFS mount `/mnt/archive`
   and optionally `/mnt/musicarchive`.
2. `archive_teslacam_clips`:
   - Refreshes `ARCHIVE_SAVEDCLIPS`, `ARCHIVE_SENTRYCLIPS`, `ARCHIVE_TRACKMODECLIPS`,
     `ARCHIVE_RECENTCLIPS`, `ARCHIVE_RECENTCLIPS_DRIVING_ONLY`, `RSYNC_CHOWN` (:1984-1986).
   - Mounts an overlay with `lowerdir=/mutable/TeslaCam`, `upperdir=/tmp/cam/upper`,
     `merged=/tmp/cam/merged` (:1990-2000). This is the snapshot symlink farm; the lower tree is
     read-only in practice and deletions become overlay whiteouts.
   - Builds a candidate list of **symlinks** under the enabled categories (:2010-2035), only
     `-type l` paths:
     - `SavedClips/*` if `ARCHIVE_SAVEDCLIPS=true` (default true)
     - `SentryClips/*` if `ARCHIVE_SENTRYCLIPS=true` (default true)
     - `TeslaTrackMode/*` if `ARCHIVE_TRACKMODECLIPS=true` (default true)
     - `RecentClips/*` if `ARCHIVE_RECENTCLIPS=true` (default **false** in
       `archiveloop`; the web wizard default is `true` — see
       `FLEET:web/src/lib/setup/defaults.ts:11-17`). This mismatch matters for fleet coverage.
   - Removes candidates already listed in `/mutable/sentry_files_archived` (:2037-2048).
     That file is intersected with the current snapshot-link list first, so entries whose
     snapshot links are gone drop out. It is a "do not re-archive" ledger, not a permanent
     archive inventory.
   - Drops any `.mp4` smaller than 100000 bytes (:2050-2072) and later deletes those from the
     cam image (`clean_cam_mount`, :1846-1848).
   - If `ARCHIVE_RECENTCLIPS_DRIVING_ONLY=true`, calls the Rust helper
     `sentryusb filter-recent-driving` to drop RecentClips whose SEI shows only Park (:2101-2110).
     Failure keeps all clips.
   - Optional user filter hook `/root/bin/archive-filter` (`filterfile`, :1585-1590).
   - Writes status JSON to `/tmp/archive_status.json` (progress fields consumed by
     `GET /api/drives/status`, `FLEET:crates/api/src/drives_handler.rs:454-495`).
   - Creates optional trigger marker files in `/tmp/triggers/{SavedClips,SentryClips,RecentClips}`
     and `/tmp/triggers/` when `TRIGGER_FILE_*` are configured (:2178-2203). These are **also
     transferred to the archive** because `archive-clips.sh` loops over `(source, files-from)`
     argument pairs: `(overlaymerged, /tmp/sentry_files)`, then `(triggerdir, triggerlist)`.
   - Runs `archive-clips.sh` with `TRAVEL_MODE_ACTIVE` (:2212), kills it if the connection dies
     (watchdog in each script), and records completed files in `/mutable/sentry_files_archived`
     (:2286-2290).
3. After transfer, if the archive is reachable, `clean_cam_mount freespace` runs (:2371-2390,
   :1807-1890): removes fsck leftovers, deletes short `<100000`-byte mp4s, then deletes oldest
   files from the **live cam image** (`/mnt/cam`, `CAM_MOUNT`) until at least 20 GB is free.
   This is local-buffer cleanup, not archive retention. It does **not** delete archive objects.
4. `post-archive-process.sh` processes `RecentClips` from the local snapshot tree via
   `POST /api/drives/process?post_archive=1` (`FLEET:run/post-archive-process.sh:279-...`), then
   exports/syncs `drive-data.json` to the archive (:375-435), then triggers
   `POST /api/system/backup` (:437-445).
5. `cloud_upload_step`, then `disconnect-archive.sh` unmounts CIFS/NFS (:2706-2720).

Cancellation is one-cycle only: `run/archive-control.sh` + Rust
`FLEET:crates/drives/src/archive_control.rs` use `/tmp/archive-cycle` and per-cycle cancel files;
cancellation protects footage from cleanup (`/mutable/sentryusb_cam_cleanup_deferred`).

Snapshots are taken hourly by default (`SNAPSHOT_INTERVAL`, default 3480 s) by `snapshotloop`
(`archiveloop:2776-2798`) and by boot/archive (`make_snapshot.sh`). The car's live image is
`/backingfiles/cam_disk.bin`; each snapshot is `cp --reflink=always` to
`/backingfiles/snapshots/snap-NNNNNN/snap.bin` plus `snap.bin.toc` (size + relative path per
file; `run/make_snapshot.sh:359-384, :426`). Snapshots are local-only and are **not** part of
the archive.

### 1.3 What exists on the Pi for media (`/mutable/TeslaCam`)

`/mutable/TeslaCam` is a symlink farm into snapshot mounts (`make_snapshot.sh:52-107`):

```
/mutable/TeslaCam/
  RecentClips/<YYYY-MM-DD>/<YYYY-MM-DD_HH-MM-SS>-<camera>.mp4 -> /tmp/snapshots/snap-N/mnt/TeslaCam/RecentClips/...
  SavedClips/<event-ts>/<...mp4, event.json, thumb.png, ...>  -> snapshot
  SentryClips/<event-ts>/<...mp4, event.json, thumb.png, ...> -> snapshot
  TeslaTrackMode/<...>                                        -> snapshot
```

`make_snapshot.sh` date-buckets flat car RecentClips files by the first 10 chars of the filename
(`linksnapshotfiletorecents`, :52-66); event folders keep their Tesla event directory name.
Saved/Sentry event files are linked only into their event folder, not into RecentClips
(:68-107). The `usb_gadget` Rust snapshot code also maintains gap-fill aliases in RecentClips
for event clips that fill a timeline hole (`FLEET:crates/usb_gadget/src/snapshot.rs:1330-1460`).
When a snapshot is released (`run/release_snapshot.sh`), links pointing into it are either
re-pointed to a surviving snapshot's TOC (largest copy wins) or deleted; the snapshot image is
deleted. This is why a clip can disappear from local playback while its metadata row in SQLite
remains.

The HTTP server serves this link farm through a bind mount:
`/mutable/TeslaCam` -> `/var/www/html/TeslaCam` (`FLEET:crates/setup/src/teslacam_mount.rs:24`),
and nests it at URL `/TeslaCam` (`FLEET:crates/sentryusb/src/main.rs:449-468`). `/mutable/TeslaCam`
itself is also the root the processor scans (`Processor::DEFAULT_CLIP_DIR`,
`FLEET:crates/drives/src/processor.rs:264`).

### 1.4 Archive destination layout

All three transfer paths pass the *contents* of `/mutable/TeslaCam` (the overlay merged root)
with relative paths from the `find` (e.g. `SavedClips/<event>/<clip>.mp4`,
`RecentClips/<date>/<clip>.mp4`, `TeslaTrackMode/...`). Therefore the destination root is:

```
<archive root>/                  # RCLONE_PATH (bucket[/prefix]), RSYNC_PATH, or /mnt/archive
  RecentClips/<YYYY-MM-DD>/<YYYY-MM-DD_HH-MM-SS>-<camera>.mp4   (if RecentClips archiving enabled)
  SavedClips/<event-ts>/<clip>-<camera>.mp4
  SavedClips/<event-ts>/event.json
  SavedClips/<event-ts>/thumb.png        (if present in the snapshot; all files are listed)
  SentryClips/<event-ts>/...             (mp4, event.json, thumb.png)
  TeslaTrackMode/...                     (mp4, laptelemetry.csv, etc.)
  drive-data.json                        # copied/overwritten on successful archive
  backups/sentryusb-backup-<date>.json   # config backup (for archive backends)
  backups/sentryusb-backup-<date>.drive-data.db.gz  # daily drive DB snapshot
  <optional TRIGGER_FILE_* paths>        # e.g. SavedClips/.trigger
  .sentryusbtmp/                         # CIFS/NFS only, rsync temp dir, removed each run
```

Notes:
- The `find` list includes every symlink under an enabled category, not just `.mp4`, so
  `event.json` and `thumb.png` are archived too (short-file filter only checks `.mp4`).
- `drive-data.json` is copied with `rclone copy` to `<RCLONE_PATH>/drive-data.json`
  (`post-archive-process.sh:423-434`) or `rsync` to `<RSYNC_PATH>/drive-data.json`
  (:402-420); on CIFS/NFS the Rust `DriveStore::sync_to_archive()` copies to
  `/mnt/archive/drive-data.json` (`FLEET:crates/drives/src/db.rs:171-173, 2697-...`, called at
  the end of processing in `processor.rs:826-845`). `post-archive-process.sh` also exports a
  fresh mirror via `POST /api/drives/data/export-for-sync` (:384-392). The mirror path is
  `/backingfiles/drive-data.json` (`db.rs:163`).
- Backend path semantics are exactly those of the configured remote:
  - rclone object key = `RCLONE_PATH` + `/` + relative path. `archive_media` encodes this in
    `OLD@feat/f1-archive-media-signer:crates/archive_media/src/keys.rs:22-44`
    (`object_key`, `route_file_to_rel`).
  - CIFS/NFS: files land directly under `/mnt/archive/<relative path>` (no `TeslaCam` prefix).
- The destination path/exports themselves are often named `TeslaCam` by users (see
  `FLEET:wiki/Archive-Methods.md`), which is why the archive root is effectively the TeslaCam
  directory without an extra level.
- **No snapshot files or `.toc` are archived.** The archive contains only files present in the
  snapshot link farm at archive time.

### 1.5 Move vs copy, retention and deletion

- Clips are **moved** out of the overlay merged tree: `rclone move` for rclone;
  `rsync --remove-source-files` for rsync and mounted CIFS/NFS. The actual bytes are read through
  snapshot symlinks (`rclone -L`, `rsync -L`). The Pi's snapshot link farm at `/mutable/TeslaCam`
  remains until snapshot eviction.
- `drive-data.json` and backups are **copied** (not removed).
- `rclone move` / rsync do not delete anything on the archive side beyond replacing/overwriting
  the same path; there is **no archive retention, pruning, quota, or verification** in the Pi
  code. Deleting archive data is external (NAS policy, Sentry Studio, object lifecycle).
- Local retention: live cam image is trimmed oldest-first to ~20 GB free after a successful
  archive (`clean_cam_mount`, `archiveloop:1807-1890`); snapshots are evicted oldest-by-footage-
  time when `/backingfiles` is below `10 GB + 3% of total` or when `/mutable` inodes are low
  (`run/manage_free_space.sh:92-289`). Snapshot eviction deletes the bytes (for clips no longer in
  any snapshot), which is safe only because archive has them.
- Archive failure: no cleanup (`archiveloop:2371-2393`); retries in home mode pace 60/120/240/300 s
  (`archiveloop:1132-1180`).
- `/mutable/sentry_files_archived`: newline-separated relative paths (symlink farm relative),
  intersect-pruned against the current snapshot list every cycle (`archiveloop:1585-1606,
  2037-2048, 2286-2290`). It only lists paths still present in the Pi's snapshot farm; once a
  snapshot is released and its links disappear, entries are pruned. Do not treat it as an archive
  catalog.

### 1.6 Multi-Pi / central archive collisions found in current code

1. **No device identity in archive paths.** `drive-data.json`, `backups/`, and
   `backups/sentryusb-backup-<date>.*` are fixed names at the destination root. Two Pis sharing
   one root will overwrite each other's `drive-data.json` and backups. Clip relative paths are
   timestamp-prefixed and local-wall-clock based; collisions across cars are possible though
   unlikely for `SavedClips`/event folders (same second + timestamp). No Pi id is embedded.
2. **Workaround without code changes:** configure each Pi with a distinct prefix/path
   (`RCLONE_PATH=bucket/fleet/<pi>`, `RSYNC_PATH=/fleet/<pi>`, distinct NFS export/subdir/share),
   but then the fleet catalog needs to know that path -> Pi mapping, and CIFS share naming is
   less flexible (`SHARE_NAME` is a share or share-subfolder; `SHARE_PATH` is not used by the
   setup validation).
3. **`drive-data.json` overwrite is non-atomic across Pis** and there is no manifest of which
   Pi/version/export time produced it. The JSON itself has no Pi id or VIN/hostname field
   (top-level keys: `processedFiles`, `routes`, `driveTags`, `telemetrySamples?`,
   `chargeTags?`, `chargeCosts?`; `FLEET:crates/drives/src/json_compat.rs:854-882`).
4. **Config backups in archive are sensitive** (config, SSH keys, rclone config, BLE keys,
   notification credentials; `FLEET:crates/api/src/backup.rs:53-78`). If multiple Pis share a
   root, a single `backups/sentryusb-backup-<date>.json` also collides; restore code chooses the
   first/latest by date.
5. **RecentClips default flag mismatch:** `archiveloop` treats missing `ARCHIVE_RECENTCLIPS` as
   false (`:2031`, `:1984-1986`), while wizard defaults write `true`. A fleet app cannot assume
   continuous RecentClips are archived for every Pis; it must inspect config (if reachable) or
   degrade to archived `SavedClips`/`SentryClips`/`TrackMode` only.

---

## 2. Data model

### 2.1 SQLite location and tables (main)

- Canonical DB: `/backingfiles/drive-data.db` (`FLEET:crates/drives/src/db.rs:151`), guarded by
  a separate-mount check (`crates/drives/src/storage.rs`).
- Schema version: `CURRENT_SCHEMA_VERSION = 24` (`FLEET:crates/drives/src/schema.rs:141`).
- Tables created by `schema.rs` (`CREATE TABLE IF NOT EXISTS`):

| Table | Key / columns (main) | Purpose |
|---|---|---|
| `meta` | `key TEXT PK, value TEXT` | schema version, caches (`drive_list_cache`, etc.), sync baselines, created_at |
| `routes` | `file TEXT PK` + `date_dir`, `point_count`, `raw_park_count`, `raw_frame_count`, `start_ts`, `end_ts`, `distance_m`, `first_lat/lon`, BLOBs, `updated_at`; v2+ ALTER columns: aggregates (`max_speed_mps`, `avg_speed_mps`, `fsd_engaged_ms`, distances, disengagement counts, start/end lat/lon), cloud columns, Tessie provenance, battery/temps/TPMS/odometer/location rollups, `flag_runs_blob`, `ap_runs_blob`, `accel_x/y_blob`, safety columns | **One row per processed clip** with SEI-extracted GPS points/gear/autopilot/speeds/accel and precomputed aggregates. `file` is the canonical route key (see 2.2). |
| `processed_files` | `file TEXT PK, added_at` | Files already processed (including event clips skipped by the driving gate and no-SEI clips). |
| `drive_tags` | `(drive_key, tag)` PK | User tags keyed by **drive start-time string** (`%Y-%m-%dT%H:%M:%S%.3f`), see `grouper.rs` `build_summary...`. |
| `telemetry_samples` | `ts INTEGER PK` + BLE columns (battery, temps, HVAC, tires + seen_ts, odometer, location_name, charger/charging columns, climate setpoint, etc.; `schema.rs:348+`, many ALTERs) | Raw Tesla BLE sampler rows; joined into route rollups by time window; also exported/imported. |
| `charge_tags`, `charge_costs`, `charge_uploads`, `charge_delete_outbox` | keyed by charge session `session_ts` (unix start) or cloud id | Charging metadata / cloud sync. |
| mutable sync tables (`mutable_dirty`, `mutable_route_source_clock`, `mutable_intent_state`, `mutable_intent_events`, `mutable_drive_scope`, `drive_clock_migrations`, `drive_clock_legacy_keys`) | | Two-way Sentry Cloud mutable edit queue and clock migration. |
| `drive_preview_cache`, `charge_projection_clock`, `charge_list_projection` | | Caches/projections created by migrate (`schema.rs:853-878`). |

There is **no `drives` table and no `clips` table** in main. Drives are a derived view:
`grouper.rs` groups `RouteSummary` rows by time/gear/park splits (RecentClips continuous clips;
event-folder rows are mostly filtered or gap-filled). Relevant references:
`group_summary_clips`, `build_summary_from_aggregates`, `DriveIndex`, `resolve_drive_selection`
(`FLEET:crates/drives/src/grouper.rs`), and API handlers
(`FLEET:crates/api/src/drives_handler.rs`).

### 2.2 Keying: clip path, drive id, clip ids

- `routes.file` is the clip path normalized by `db::normalize_path`
  (`FLEET:crates/drives/src/db.rs:5162-5172`): backslashes -> `/`, and a leading `RecentClips/`
  is stripped (so `RecentClips/YYYY-MM-DD/x.mp4` and `YYYY-MM-DD/x.mp4` are the same row).
  `SavedClips/...` and `SentryClips/...` prefixes are kept (to filter/identify event clips).
  Examples:
  - `2026-12-03/2026-12-03_13-59-11-front.mp4` (RecentClips)
  - `SentryClips/2026-12-03_14-14-19/2026-12-03_14-03-12-front.mp4`
- `RouteSummary::cloud_clip_id()` (`types.rs:876-884`) = cached `cloud_route_id` or
  `SHA-256(normalized file string)` hex64 (`cloud_crypto/src/ids.rs:12-15`). It is the same id
  Sentry Cloud uses and `/api/drives/clip-ids` exposes `{startTime: [clipId...]}` (ETag from
  route-source revision + DB created stamp; `drives_handler.rs:227-272`, `db.rs:1105-1150`).
  Note: because it is a hash of the relative path, two Pis using the same relative path produce
  the same clip id.
- A drive id accepted by `/api/drives/{id}` is either:
  - numeric index into the current grouped list (order unstable across data changes), or
  - the canonical start-time string `%Y-%m-%dT%H:%M:%S%.3f` (also the `drive_tags.drive_key`), or
  - legacy second-precision `%Y-%m-%dT%H:%M:%S` fallback (`grouper::resolve_group_index`).
  Numeric ids are not stable across Pi restarts/data changes; a fleet catalog should key on
  device id + canonical start time (and clip file keys).
- Drive membership is the set of route files in a group, with park-split frame windows
  (`DriveClipWindow {file,start_frame,end_frame,total_frames}`; `grouper.rs:659-675`). A single
  clip file can belong to multiple park-split drives at different frame ranges. `/api/drives/{id}`
  returns full points (`Drive` type, `types.rs:160-...`) with `points: [lat, lng, timeMs,
  speedMps]`; `/api/drives` returns `DriveSummary` pages.
- Clip duration per drive is in `DriveSelection.clip_spans_ms` (`HashMap<file, ms>`); media
  endpoints use it.

### 2.3 What survives archiving

- On the Pi: `routes` rows, `drive_tags`, `processed_files`, `telemetry_samples`, charge tables
  and caches remain in `/backingfiles/drive-data.db` **indefinitely** (unless user bulk-deletes
  drives via `/api/drives/data` or `/api/drives/bulk-delete`). Archiving/cleanup only removes
  media files from the live cam image and snapshots; it does not delete DB rows. Therefore a
  reachable Pi can still serve drive metadata/telemetry history for archived clips.
- On the archive: `drive-data.json` contains `processedFiles`, `routes` (full `Route` objects:
  `file`, GPS `points`, `gearStates`/`autopilotStates` base64, `speeds`, `accelPositions`,
  `rawParkCount`, `rawFrameCount`, gear/flag/ap runs, IMU accel arrays, battery/tire/odometer/
  location strings, `tempSamples`, provenance), `driveTags`, optional `telemetrySamples`,
  `chargeTags`, `chargeCosts` (`json_compat.rs:772-940`, `types.rs:38-150`). It is deterministic
  (sorted keys/routes) and intentionally compact (not pretty) for rsync delta.
- Not exported to `drive-data.json` in main: drive list caches, `processed_files` timestamps,
  mutable sync tables, and (on branches) `saved_places`, `drive_label_overrides`, `clip_index`
  rows, and API tokens. Those are Pi-local derived/private data.
- Optional archive backups: `POST /api/system/backup` creates
  `sentryusb-backup-<date>.json` (config + SSH/BLE/rclone/notification secrets) and a daily
  gzipped SQLite snapshot `sentryusb-backup-<date>.drive-data.db.gz` (shipped to
  `backups/` on CIFS/NFS/rsync/rclone; `FLEET:crates/api/src/backup.rs:373-546, 562-630`). These
  are not continuously updated and are keyed by date, so multi-Pi collision applies.

### 2.4 Clip inventory (`clip_index`) — branch only

`OLD@feat/companion-pi-api` (and `feat/clip-index`/`feat/drive-media-padding`) adds
`crates/drives/src/clip_index.rs`:

```sql
CREATE TABLE IF NOT EXISTS clip_index (
  rel TEXT PRIMARY KEY,        -- TeslaCam-root-relative path, e.g. RecentClips/2026-12-03/<stamp>-front.mp4
  ts INTEGER NOT NULL,         -- clip filename time converted through Local (earliest DST)
  category TEXT NOT NULL,      -- RecentClips|SavedClips|SentryClips|TeslaTrackMode
  dir TEXT NOT NULL,           -- date dir for RecentClips, event folder otherwise
  camera TEXT NOT NULL,        -- front/back/left_repeater/right_repeater/left_pillar/right_pillar
  size INTEGER,
  indexed_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS clip_index_ts ON clip_index(ts);
```

(`OLD@feat/companion-pi-api:crates/drives/src/clip_index.rs:51-63`, parser at :112-206.)
It is populated per processing pass (all camera files of a clip, including parked event clips
and no-SEI copies) and by a one-time startup backfill from the local tree plus
`/mutable/sentry_files_archived` (`clip_index.rs:255-...`, `run_clip_index_backfill` :476-527,
`spawn_backfill` :529-...). It is explicitly local/derived: no archive listing, no deletion of
stale rows, no per-Pi sync. Query used by padding: `indexed_clips_between(start_s, end_s)`
(:309-...). The marker `/mutable/.clip-index-v1` is only written after a successful seed.

### 2.5 Branch-only schema additions relevant to metadata

From `OLD@feat/companion-pi-api` (stacked after F3/F8/F2 work):

- `saved_places(id, name, lat, lon, radius_m, created_at)` and
  `drive_label_overrides(first_file, first_start_frame, start_label, end_label, updated_at)`
  (`OLD:feat/companion-pi-api:crates/drives/src/schema.rs` diff). Keyed by first clip window, not
  start time. Not in `drive-data.json` export (check `json_compat.rs` branch for added
  fields if porting; the branch diff adds ~350 lines to json_compat, so verify before relying on
  it).
- API tokens JSON at `/root/.sentryusb/api-tokens.json` (hashed `sut_<64 hex>` tokens;
  `OLD:feat/companion-pi-api:crates/api/src/api_tokens.rs`). Bearer allowlist
  (`bearer_may_use` :336-372) covers only status/away/travel/lockchime — **not** drives, files,
  `/TeslaCam`, or media. Token management requires session login.

---

## 3. Media endpoints and existing feature work

### 3.1 Main (`FLEET` @ `9b1a3f9`)

#### `GET /api/clips`

- Handler: `FLEET:crates/api/src/clips.rs:128-147`; params
  `category` (default `SavedClips`; only `SavedClips|SentryClips|RecentClips` accepted) `limit`
  (default 20, max 200), `before` (date cursor). Reads `TESLACAM_DIR = /mutable/TeslaCam`
  (`clips.rs:12`) only. No archive/TrackMode/padding/clip_index.
- Response (`clips.rs:72-125`; web type `FLEET:web/src/lib/api.ts:145-172`):

```json
[{
  "name": "RecentClips",
  "clips": [{
    "date": "2026-12-03",
    "path": "/TeslaCam/RecentClips/2026-12-03",
    "files": ["2026-12-03_13-59-11-front.mp4", "..."],
    "event": { "timestamp": "...", "city": "...", "street": "...", "reason": "...",
               "camera": "...", "latitude": "...", "longitude": "..." } // optional, from event.json
  }],
  "hasMore": false
}]
```

Entries are symlinked directories; `path` is a URL prefix under `/TeslaCam`, not filesystem.
Newest-first by directory name.

#### `GET /api/clips/telemetry?path=/TeslaCam/...&file=<camera>.mp4`

- Handler: `clips.rs:149-261`; opens `full_path = /mutable/TeslaCam/<clip_rel>/<file>` after
  lexical path checks requiring `/mutable/TeslaCam` prefix (:165-199). It reads the MP4 on the
  Pi: `extract::scan_sei_frames` (mdat H.264 SEI protobuf parse, `crates/drives/src/extract.rs`)
  and `mp4_samples::video_sample_times` (mp4 stts/ctts/elst -> presentation time per sample,
  `crates/drives/src/mp4_samples.rs`), plus `mp4_duration_sec` (`clips.rs:294-...`).
- Response (`clips.rs:236-260`):

```json
{
  "frames": [{
    "t": 12.345, "lat": 37.0, "lng": -122.0, "speed_mps": 15.2,
    "gear": 1, "autopilot": 1, "accel_pos": 0.35,
    "flags": 0, "accel_mps2_x": 0.0, "accel_mps2_y": 0.0, "steering_angle_deg": 0.0
  }],
  "duration_sec": 60.0,
  "has_gps": true,
  "has_autopilot": true
}
```

`flags` bits: 1 left blinker, 2 right blinker, 4 brake, 8 accelerator (comment :230). Frames are
sorted by presentation time. No caching of result; CPU/IO heavy on Pi. **Only local files**;
archived clips outside `/mutable/TeslaCam` return 404/403. This is the key reason an archived
clip cannot get frame telemetry from this endpoint.

#### `GET /api/files/*` (local file manager)

- `ALLOWED_BASES` (`FLEET:crates/api/src/files.rs:24-34`): `/mutable`, `/mnt/cam`,
  `/mnt/cam/TeslaCam`, `/mutable/LicensePlate`, `/mutable/LockChime`, `/mnt/music`,
  `/mnt/lightshow`, `/mnt/boombox`, `/var/www/html/fs`. `/mnt/archive` is **not** allowed.
- `GET /api/files/ls` (`files.rs:120-235`): JSON `{path, entries:[{name,path,is_dir,size,
  mod_time}], total?}`.
- `GET /api/files/download?path=...` (`files.rs:445-473`): streams full file via ReaderStream,
  `Content-Type: application/octet-stream`, `Content-Disposition: attachment`, **no Range, no
  Accept-Ranges, no HEAD-specific handling**. Not suitable as a media endpoint for seeking.
- `GET /api/files/download-zip?path=dir` and `POST /api/files/download-zip-multi` (`files.rs:475-...`):
  stream Stored (uncompressed) ZIP64 entries; local paths only.
- Upload/mkdir/mv/cp/delete are local-only; `cleanup_snapshot_symlinks` runs on delete.

#### `/TeslaCam/*` and `/fs/*`

- `FLEET:crates/sentryusb/src/main.rs:449-478`: `/TeslaCam` = login-gated
  `ServeDir("/var/www/html/TeslaCam")` + `IndexFirstMedia` middleware; `/fs` = login-gated
  ServeDir for music/lightshow/boombox autofs mounts.
- `IndexFirstMedia` (`FLEET:crates/api/src/teslacam_media.rs`): for plain `.mp4` paths, resolves
  under root, detects Tesla's `[ftyp][free][mdat][moov]` layout, patches chunk offsets to serve
  the same bytes as `[ftyp][moov][free][mdat]` (index first), caches patched layout by path,
  size, mtime (256 entries). Supports GET/HEAD, single byte `Range`, `If-Range`, ETag
  (`ix-<size>-<mtime>`), Last-Modified, 206/416; otherwise falls through to ServeDir.
  Files not in that layout are served unchanged by ServeDir (which has tower-http range
  support). No archive support; no auth other than the login gate.
- Login gate: `auth_middleware` (`FLEET:crates/api/src/auth.rs:343-404`) applies to `/api/*`;
  non-`/api` services use `require_login` attached at nest time (`auth.rs:406-426`,
  `main.rs:457-478`). Rules: auth disabled if username/password empty; loopback always passes;
  `EXEMPT_ALWAYS` = `/api/status`, `/api/health`, `/api/setup/status`, `/api/auth/login|logout|check`;
  setup endpoints exempt until setup finished; otherwise valid session cookie
  `sentryusb_session` required (24 h TTL, sessions persisted; `auth.rs:13-16` etc.).
  **There is no LAN/tailnet IP trust** — any non-loopback client (including tailnet) needs a
  session cookie. API tokens branch does not cover media.

#### Other relevant APIs

- `GET /api/drives?limit=&page=&from=&to=&tag=&min_distance=&sort=` (`drives_handler.rs:175-225`):
  returns cached `DriveSummary` JSON (no limit -> full list; with limit -> `{drives, tags, total,
  page, limit, revision, capabilities, stats}`; `stats` keys camelCase). DriveSummary fields are
  camelCase (`FLEET:web/src/types/drives.ts:1-63`).
- `GET /api/drives/{id}` (`drives_handler.rs:274-402`): full `Drive` with points/gear/fsd arrays
  and summary overlay; 409 if route revision changes during load.
- `GET /api/drives/routes?max_points=&starts=` cached route overviews.
- `GET /api/drives/clip-ids` -> map with ETag (above).
- `GET /api/drives/status` -> processing/archive status (`drives_handler.rs:454-495`).
- `POST /api/drives/process?post_archive=1` -> starts processing new clips under
  `/mutable/TeslaCam` (default `RecentClips`; body optional `clips_dir`, `throttle_ms`).
- `POST /api/drives/reprocess`, `/api/drives/data/download|upload`, `/api/drives/data/export-for-sync`.
- `GET /api/clips/freshness` / `POST /api/clips/refresh` (`FLEET:crates/api/src/clips_refresh.rs`):
  on-demand local snapshot; response is snake_case `{snapshot_ts, refreshing, next_refresh_ts,
  checked_ts, server_ts}` (:178-196).
- `GET /api/snapshots`, `DELETE /api/snapshots/{id}`, `GET /api/backingfiles/free-space`
  (`crates/api/src/snapshots.rs`): list/delete local snapshots.
- `GET /api/status`, `/api/dashboard-snapshot`, `/api/status/storage`, etc.

### 3.2 `archive_media` crate and S3 setup (branches)

`OLD@feat/f1-archive-media-signer` (also included in later branches):

- `crates/archive_media/src/backend.rs`:
  - `S3Target { endpoint, region, access_key_id, secret_access_key, path_style, bucket, prefix }`
    (:13-25).
  - `Backend::S3(S3Target)` or `Unstreamable { kind, reason }` where `Unstreamable` is
    `Backend | Config | None` (:42-57).
  - `load_backend(conf, rclone_conf)` (:60-98): reads `ARCHIVE_SYSTEM`, `RCLONE_DRIVE`,
    `RCLONE_PATH`. Only `ARCHIVE_SYSTEM=rclone` with a plain `type = s3` remote and unencrypted
    rclone.conf is streamable; CIFS/NFS/rsync/none and non-S3 rclone remotes return
    `Unstreamable`. Handles `provider` virtual-host quirks, `force_path_style`, endpoint default
    (`https://s3.<region>.amazonaws.com`), splits `RCLONE_PATH` into bucket + prefix. Known
    limitation: `RCLONE_FLAGS --s3-*` overrides are ignored (sigv4 module comment).
- `crates/archive_media/src/keys.rs`: `object_key(target, rel)` (:22-33),
  `route_file_to_rel(route_file)` (:35-44: event categories pass through, otherwise prepend
  `RecentClips/`), `camera_variant(rel, camera)` (:46-54, swaps `-<camera>.mp4`), `CAMERAS` (:10-17).
- `crates/archive_media/src/sigv4.rs`: `presign_get(target, key, now, expires_s)` (:33-45),
  pure Rust SigV4 query presigning (ring), path/virtual-host style, URI encode, `MAX_EXPIRES_S =
  604800` (7 days), refuses year < 2024 (unset RTC clock) (:17-45). Signing is offline (only
  needs creds + clock).
- `crates/archive_media/src/rclone.rs`: `parse_rclone_conf`, `upsert_s3_remote`,
  `is_encrypted` (refuses encrypted configs), `WIZARD_REMOTE = "sentryusb-s3"` (:18, :50-171).
- `crates/api/src/setup_rclone_s3.rs`: `GET/PUT /api/setup/rclone-s3` (see 1.1); secret never
  returned; GET returns `endpoint, region, accessKeyId, pathStyle, secretSet, kind, bucket,
  prefix` (:242-263, :274-341).
- `crates/setup/src/archive.rs`: rclone installed during setup if missing.

This crate has no CIFS/NFS/rsync streaming implementation. It also has no object existence
probe or listing (`S3Archive::resolve` never checks whether the key exists; see 3.3).

### 3.3 Per-drive media endpoint (branches)

Evolution across branches:

1. `OLD@feat/f2-drive-media-api:crates/api/src/drive_media.rs` (581 lines): adds
   `GET /api/drives/{id}/media`. Wave 1 resolver is `NoArchive`; local files resolve under
   `/mutable/TeslaCam`, archived variants are trait stubs.
2. `OLD@feat/f1-archived-playback` (and `feat/f1-archive-media-signer` + merged F2):
   adds `S3Archive` / `UnstreamableArchive` / `ArchivePolicy`, wired via `load_resolver` reading
   `sentryusb.conf` + `/root/.config/rclone/rclone.conf` per request (`drive_media.rs:184-218`).
   - `ArchivePolicy` (:73-108) mirrors `archiveloop` flags (`ARCHIVE_RECENTCLIPS` default false;
     Saved/Sentry/TrackMode default true). A clip in a category not archived resolves `gone`.
   - `S3Archive` (:115-159): signs the object key; URLs are dated `now - 300 s` and valid
     `3600 + 300 s` (`SKEW_BACKDATE_S=300`, `URL_VALIDITY_S=3600`, :109-111); `expiresAt` is
     `now + 3600`; `summary()` returns `{kind:"s3", streamable:bool}` (sign tests clock). Never
     probes the object store; a missing object surfaces as a player error.
   - `UnstreamableArchive`: resolves archived files to
     `{state:"archived", streamable:false, reason:"backend"|"config"|"clock"}` when policy says
     archived; `summary` `{kind, streamable:false}`; `NoArchive` when `ARCHIVE_SYSTEM` none.
3. `OLD@feat/drive-media-padding` adds `?pad=` and `clip_index` integration (:883-...; defaults
   `DRIVE_PAD_SECONDS=300`, max 900, step 60 s; `clamp_pad`, `pad_seconds_from_conf`).

#### Request / response schema (`GET /api/drives/{id}/media`)

Query: optional `pad` seconds (padding branch; `0` disables; clamped 0..900; query overrides
`DRIVE_PAD_SECONDS` setting). Handler returns 404 if drive id not found/ambiguous, 409 if route
source revision changes mid-request, 500 on store errors, else 200.

```json
{
  "clips": [
    {
      "start": "2025-01-15T12:30:45",
      "startMs": 0,
      "durationMs": 60000,
      "cameras": {
        "front": { "state": "local", "url": "/TeslaCam/RecentClips/2025-01-15/2025-01-15_12-30-45-front.mp4" },
        "back":  { "state": "archived", "url": "https://s3.../RecentClips/...-back.mp4?X-Amz-...", "expiresAt": 1736951445 },
        "left_pillar": { "state": "archived", "streamable": false, "reason": "backend" },
        "right_repeater": { "state": "gone" }
      }
    }
  ],
  "archive": { "kind": "s3", "streamable": true },
  "serverNow": 1736947845
}
```

- Added in padding branch when `pad>0`: top-level `driveStartMs`, `driveEndMs`, `padBeforeMs`,
  `padAfterMs` (`OLD@feat/drive-media-padding:crates/api/src/drive_media.rs:479-489`); pre/post
  clips are inserted in `clips` with negative or >drive-end `startMs`. Web type
  `DriveMedia` documents the optional fields (`OLD@feat/companion-player:web/src/types/media.ts`).
- `start` is car wall-clock time (`%Y-%m-%dT%H:%M:%S`), `startMs` is relative to drive start (same
  base as `/api/drives/{id}` `points[i][2]`, may be negative with pad); `durationMs` from
  `DriveSelection.clip_spans_ms` (0 if unknown). Cameras present in any clip of the drive are
  kept; cameras never found anywhere are dropped. A synthetic gap-fill route key containing
  `-front-bridge.mp4` produces a clip with empty `cameras` (no real file).
- Local source: resolves `/mutable/TeslaCam` via `local_rel` (RecentClips route keys are
  date-bucketed by clip timestamp; event keys pass through) and checks directory listing /
  `exists()`. Archived source: `archive_rel` (`RecentClips/<route key>` unless event category),
  `camera_variant`, policy, `object_key`, presign; remote `present` is inferred from local
  camera scan (`detected_cameras`: base 4 + pillars only if seen in local tree), never by probing
  the archive. So a fully archived HW4 drive seen from a Pi with no local pillar clips can drop
  pillar tiles; and an archive object deleted out-of-band still appears as `archived` URL that
  404s.
- Security/path checks: event keys/camera variants are validated (`safe_clip_rel` in later
  branch) before signing; web `driveMedia.ts` drops URLs blocked as mixed content (`https:` page
  + `http:` archive URL) and refreshes URLs when `expiresAt - estimated Pi now < 300 s`
  (`EXPIRES` margin; uses `serverNow` + elapsed browser time).
- Existing web integration: `web/src/api/media.ts` fetches this endpoint;
  `web/src/lib/driveMedia.ts` converts to `ClipSet[]` (`{timestamp, cameras}`), maps scrubber ms
  to `clipAt`, handles empty minutes, stable merges, tile notices ("Archived", "Archive can't
  stream", "Not on Pi or archive"). `CameraMatrix` in `feat/f1-archived-playback` consumes this;
  the older `ClipPlayer`/`CameraGrid`/`TelemetryOverlay` still consumes `/api/clips/telemetry`
  per clip and expects local `/TeslaCam` URLs; archived URLs alone won't give overlay telemetry.

### 3.4 Drive downloads (branch)

`OLD@feat/drive-downloads:crates/api/src/drive_download.rs`:

- `GET /api/drives/{id}/download?cameras=front,back&fromMs=&toMs=` -> streaming ZIP attachment
  `drive-<safe-id>-<from>-<to>.zip`.
- Plans clips via `drive_media::download_plan_window_blocking` (reuses local/archive resolver and
  clip_index windows; `download_plan_window_blocking` in branch drive_media). Local entries
  written Stored into ZIP via existing `files.rs` stream helpers; archive entries are resolved to
  a presigned URL, fetched **through the Pi** with a blocking reqwest client (10 s connect, 120 s
  timeout) to a temp file, then zipped (`drive_download.rs:153-230`). Unavailable/archive-
  unstreamable entries are noted in `NOTES.txt` in the zip. Uses `CAMERAS` from drives crate;
  validates `fromMs <= toMs`, rejects unknown cameras, 409 when no footage overlaps. No Range,
  Pi is the egress proxy; not suited for large fleet downloads.

### 3.5 Companion Pi proxy + web player (branches)

`OLD@feat/companion-pi-api:crates/api/src/companion.rs`:

- Config is read fresh from `sentryusb.conf` per request (`configured_companion`, :112-...):
  - `COMPANION_URL` (base URL, no trailing slash)
  - `COMPANION_TOKEN_FILE` (default `/root/.companion/token`; token kept out of conf on purpose)
  - `COMPANION_MEDIA` must be `"true"` to enable
  Token is never logged/Display/Debug. Missing config => endpoints report unconfigured.
- `GET /api/companion` (:202-...): `{"configured": false, "media": false}` when unset; otherwise
  calls companion `GET /v1/capabilities` (3 s timeout, 10 s cache keyed by url+token) and returns
  `{configured:true, media:true, reachable:true|false, modules:[...], version}`. Unreachable => no
  modules/version, still 200.
- `GET /api/drives/{id}/companion` (:315-...):
  - 404 `{"reason":"not-configured"}` if companion unset; 404 `{"reason":"unknown-drive"}` if id
    doesn't resolve in drive store.
  - In-memory map `AppState.companion_jobs` (`Mutex<HashMap<driveId, jobId>>`, keyed
    `driveId\u2014 009original`) caches the companion job id; single-flight create.
  - Calls companion `POST /v1/media/jobs` with `{"driveId": id}`. If response has `id` returns it
    directly; if legacy `{job_id}` then immediately `GET /v1/media/jobs/{job_id}`. Returns the
    companion job JSON (view) on 200. On 404 from a cached job id, removes cache entry and
    recreates. Errors => 502 `{"reason":"unreachable","detail":"..."}` or
    `{"reason":"companion-error","status":<code>}`.
- Requires `AppState.companion_jobs` field added in branch router (`router.rs` diff); route added
  as `/api/drives/{id}/companion`. No archive credentials on Pi/companion exchange; the companion
  fetches URLs from Pi's `/api/drives/{id}/media?pad=<padSeconds>`.

`OLD@feat/companion-player:web/src/api/companion.ts` + `useCompanionPlayback.ts` +
`CompanionPlayer.tsx`:

- Browser polls `/api/companion` then `/api/drives/{id}/companion` every 2 s while
  `queued|running`; on `done` maps `media.urls` (ordered per `CAMERA_ORDER`), `offset_ms`,
  `drive_start_ms`, `drive_end_ms`, `duration_ms` into a player model; `minMs=-offsetMs`,
  `maxMs=-offsetMs+durationMs`. Companion player sets `<video>` `currentTime = (positionMs +
  offsetMs)/1000`, syncs all camera `<video>` elements to the front/lead camera, follows
  scrubber, pauses at end, retries failed URLs (3 times), replaces `CameraMatrix` when ready,
  falls back to `CameraMatrix` on not-configured; shows notice on unreachable/error.
- `web/src/lib/driveMedia.ts` in `feat/companion-player` also adds `driveWindow()` for pad range
  fields; uses `serverNow`-based URL refresh from `web/src/api/media.ts` in F1 branch.

### 3.6 Companion service (`COMP=/home/jlambert/development/personal/sentryusb-companion`)

Rust/axum, MIT, docker service in homelab. Config env (`src/config.rs:9-90`):
`COMPANION_TOKEN` (required), `PI_URL` (required), `PI_TOKEN`, `COMPANION_PUBLIC_URL`,
`COMPANION_BIND` (default `0.0.0.0:8080`), `COMPANION_SIGNING_SECRET` (default token),
`CACHE_DIR` (`/cache`), `CACHE_MAX_GB` (default 50; 0 disables eviction), `FFMPEG`, `SIGNED_URL_TTL_SECS`
(default 86400), `MAX_JOBS` (2), `ARCHIVE_PUBLIC_ENDPOINT`, `ARCHIVE_BUCKET`,
`ARCHIVE_REGION`, `ARCHIVE_PATH_STYLE` (archive info for Pi wizard).

Routes (`src/lib.rs:17-46`):
- `GET /healthz` no auth -> `{status:"ok", name, version}`.
- Bearer-protected (`Authorization: Bearer <COMPANION_TOKEN>`, exact compare; `src/auth.rs:35-55`):
  - `GET /v1/capabilities` -> `{name, version, modules:["archive","media"], profiles:["original","720p"], piUrl, archive:{endpoint,bucket,region,path_style}}`
    (actual code emits keys camelCase/serde of `ArchiveInfo` which uses snake_case field names?
    `ArchiveInfo` derives Serialize without rename, so JSON keys are `path_style`; README shows
    `pathStyle` — verify before relying; `src/config.rs:9-15`, `src/lib.rs:60-73`.)
  - `GET /v1/archive/info` -> archive endpoint info.
  - `POST /v1/media/jobs` body `{driveId, cameras?, profile?, padSeconds?}` -> 202
    `{job_id}` (`media.rs:30-44, 95-138, 555-...`). Profile must be `original` or `720p`.
  - `GET /v1/media/jobs/{id}` -> `JobView` (`media.rs:57-75`):
    ```json
    {
      "id": "uuid", "drive_id": "...", "profile": "original",
      "status": "queued|running|done|failed",
      "progress": 1, "total": 1, "error": null,
      "media": {
        "urls": { "front": "http://companion/media/<drive>/front.mp4?profile=original&exp=...&sig=..." },
        "duration_ms": 60000, "offset_ms": 7000,
        "drive_start_ms": 0, "drive_end_ms": 60000
      },
      "created_at": 1700000000,
      "duration_ms": 60000
    }
    ```
    (Job IDs and state are in-memory only; lost on restart; not persisted/queued across restarts.)
- Browser media route (`CORS Any` for GET/HEAD with `Range`, `Content-Type`; no auth bearer):
  - `GET /media/{drive}/{camera}.mp4?profile=&exp=&sig=` (`media.rs:511-548`): HMAC-SHA256 over
    `path\nprofile\nexp` where `path = "<drive>/<camera>"` (`auth.rs:14-32`), checks expiry
    (`exp < now` -> 401), serves cached file with `ServeFile` (Range supported; tested in
    `tests/media_end_to_end.rs` for 206). Filename sanitization turns drive id non-alnum to `_`
    for cache path (`safe_drive`, `media_path` :437-444).
- Job execution (`media.rs:152-316`):
  - Fetches `GET {PI_URL}/api/drives/{id}/media?pad=<padSeconds>` with optional bearer `PI_TOKEN`;
    decodes into `pi::PiMedia` (`src/pi.rs:17-43`): expects `clips[].startMs`, `durationMs`,
    `cameras.<name>.url` and top-level `driveStartMs`/`driveEndMs` (optional). Note the current
    Pi media endpoint in `feat/f1-archived-playback` (without padding branch) does **not** emit
    top-level `driveStartMs`/`driveEndMs`, only `serverNow`/`archive`; the companion test fake
    does emit them, and the padded branch does too. Compatibility needs checking if porting.
  - Cameras ordered per `CAMERA_ORDER = [left_pillar, front, right_pillar, left_repeater, back,
    right_repeater]`, intersected with cameras present and requested (`pi.rs:7-15, 87-104`).
  - Downloads each clip URL (local relative URL is prefixed with `PI_URL`; absolute presigned
    URL used as-is; `pi.rs:66-74`) sequentially into temp dir, writes ffmpeg concat list, runs
    `ffmpeg -f concat -safe 0 -i list -map 0:v:0` with `-c copy -f mp4 -movflags +faststart` for
    `original`, or `scale=-2:720 -c:v libx264 -preset veryfast -crf 23 -an` for `720p`
    (`media.rs:353-400`). Result cached at
    `CACHE_DIR/media/<safe drive>/<profile>/<camera>.mp4`; temp cleaned; `probe_ms` uses ffprobe
    format duration; LRU eviction by mtime when cache exceeds `CACHE_MAX_GB` (`media.rs:317-351,
    446-...`). Permits cap concurrent camera builds (`MAX_JOBS`).
  - `offset_ms` = `-media.clips[0].startMs`; `drive_start_ms`/`drive_end_ms` from Pi media (or
    clip fallbacks); `duration_ms` = min prepared file duration.
- The companion never holds archive credentials; it is a single-Pi hub (one `PI_URL`) and only
  sees what the Pi's `/api/drives/{id}/media` hands it. If Pi is offline, job creation fails; if
  archive backend is CIFS/NFS/rsync, Pi resolver returns `streamable:false` and job fails/no
  archived URL. README roadmap: Pi integration (`COMPANION_URL`/token/`/api/companion`), pull-on-
  complete, offloaded processing, HLS/ABR + mosaic, archive lifecycle — only the first media
  slice is implemented here (archive info module is config-only).

---

## 4. Requirements, gaps, and architecture options for a fleet app

### 4.1 Requirements implied by the product goal

The app (native iOS/Android/macOS?) must let a user:

1. Select a fleet member (Pi/car) and browse its **drives** (list + map + timeline + telemetry).
2. View any archived drive's **footage** (all cameras, in sync, seek/scrub across minute clips,
   including pre/post-roll where desired) for any fleet member.
3. Work when the originating Pi is **offline** (car away/garaged, no tailnet/Wi-Fi) because
   footage lives in the central archive.
4. Reach the archive over the **tailnet** (S3-compatible Garage, NAS SMB/NFS, or rsync target)
   with per-user auth; support range streaming / seeking and reasonable mobile bandwidth.
5. Show **telemetry overlay** (speed/gear/blinker/brake/accelerator/steering/AP/FSD) frame-
   accurately for archived clips, plus drive-level tags/places/summary.
6. Show thumbnails/preview and handle missing clips gracefully (unarchived categories, deleted
   objects, short clips).
7. Remain secure: no archive credentials in the app if avoidable; signed/expiring URLs or
   per-user auth; no collision/leak between fleet members.
8. Be operable at fleet scale: incremental indexing, metadata sync, cache/eviction, observability.

### 4.2 Concrete gaps in current code

| Gap | Evidence |
|---|---|
| **No device namespace in archive** | All destinations use root-relative paths and fixed `drive-data.json`/`backups/` names (`archiveloop:1990-2035`, `post-archive-process.sh:395-435`, `backup.rs:19-20, 494-520`); no Pi id in paths or `drive-data.json`. |
| **Archive has no catalog/index** | Pi only writes files; `sentry_files_archived` is a live-link ledger (`archiveloop:2037-2048`); `clip_index` is local-only (`clip_index.rs:6-31, 476-527`). No S3 List/walk/index code in main or branches. |
| **Metadata sync is a single overwritten JSON** | `drive-data.json` has no Pi id/version; updated only on successful archive/processing (with a size guard); `drive-data.json` excludes newer tables (places, label overrides, clip_index, tokens) and is not a clip inventory. No atomic multi-writer story. |
| **Archive metadata lacks all clips** | `routes` only has clips that produced SEI-based route rows; parked event clips/no-SEI clips are marked processed but absent (`processor.rs:114-182`). `drive-data.json.processedFiles` lists processed normalized paths, but mapping to every camera file in archive relies on filename conventions; padding/event clip discovery needs `clip_index` or an archive walk. |
| **`drive-data.json` and DB backup collisions / size** | Multi-Pi root overwrite; export can be hundreds of MB (comment `db.rs:163-166`); size guard shared with shell (`post-archive-process.sh:44-...`) only per Pi local cache. |
| **No archive media endpoint for all backends** | Only branch `S3Archive` (rclone type=s3); CIFS/NFS/rsync reported `streamable:false` (`archive_media/backend.rs:60-98`, `drive_media.rs:184-218`). No direct archive range streaming through Pi for NAS/rsync; branch downloads proxy archive via Pi only for ZIP. |
| **Archived clip telemetry unsupported** | `/api/clips/telemetry` only reads `/mutable/TeslaCam` (`clips.rs:12, 165-199`); F1 media endpoint returns no frame sidecar; `routes` blobs are drive-level/deduped (points/gear/AP/speeds/accel, flag/ap RLE, IMU arrays) and not frame-identical to the per-frame SEI endpoint (which includes steering/flags/IMU per SEI sample + exact presentation times). |
| **Archived thumbnails missing** | Only `event.json`/`thumb.png` from event folders are archived; no thumbnails for `RecentClips`/`TrackMode`, no thumbnail API; companion lists thumbnails as future work. |
| **Range/file serving gaps** | `/api/files/download` has no Range (`files.rs:445-473`); `/TeslaCam` local ServeDir/IndexFirstMedia has range but only local files; companion ServeFile has range for derived files. S3 direct supports range (presigned GET). CIFS/NFS native range depends on app/client mounting; web can't mount. |
| **Auth/identity for fleet** | Pi auth is session cookie + loopback bypass (`auth.rs:343-432`); API token branch allowlist excludes drives/media/files (`api_tokens.rs:336-372`); tailnet client is not trusted specially. Companion has one static bearer token + HMAC browser URLs (`auth.rs`), no per-user/multi-Pi auth; F1 presigned URLs expire in 1 h (`drive_media.rs:109-111`); companion default 24 h. No Tailscale identity integration. |
| **Pi dependency at playback time** | F1 presigning requires Pi HTTP request (and Pi clock); companion requires `PI_URL` reachable for job creation/fetch; only archive object store can be fetched direct. Pi may be offline. |
| **Mixed content/CORS** | Browser UI is HTTP Pi UI; archive endpoint HTTP on HTTPS page blocked (`driveMedia.ts:20-27`), and S3 direct needs bucket CORS (PLAN.md notes Garage CORS is a homelab change). Native app avoids browser mixed content but still needs TLS/tailnet routing and S3 endpoint reachability. |
| **Fleet scale / caching** | No fleet index service; each Pi `/api/drives` cached JSON ~2 MB/1500 drives; `/api/drives/{id}` recomputes; no cross-Pi search; companion job state in-memory, no pre-generation/queue persistence (`media.rs:82-93`), derived files per drive/camera on demand. |
| **Missing clip semantics** | Archived policy depends on per-Pi config flags (RecentClips default off; short `<100KB` mp4 skipped); gap-fill synthetic `-front-bridge.mp4` route keys have no file; camera set inferred only from local tree for fully archived drives (`drive_media.rs:236-260`). |
| **Archive retention/lifecycle** | Nothing prunes or verifies archive; app needs external retention policy/verification and must tolerate missing objects. |

### 4.3 Options

#### Option A — Pi-brokered (extends current F1 + companion proxy)

`app -> Pi (tailnet) -> /api/drives/{id}/media -> {local / preset S3 URLs}`; optional companion
service builds continuous files from same URLs.

- Pros: reuses existing branch code (`archive_media`, `drive_media.rs`, companion player/service);
  minimal new backend work for S3; Pi is the metadata source of truth; no archive creds in app.
- Cons: Pi must be online/tailnet-reachable at browse/play time; CIFS/NFS/rsync not streamable
  (would need Pi to proxy bytes, slow); Pi CPU/clock/signing; per-Pi session auth or token
  work; doesn't scale to browsing drives across many offline Pis; URL refresh required.
- Good as a **local/edge fallback** and for live/unarchived clips.

#### Option B — Direct archive access from app

App talks directly to central archive: S3 SDK (tailnet endpoint, SigV4) or SMB/NFS client mount;
reads metadata (`drive-data.json` per Pi) and media objects directly.

- Pros: Pi-independent; S3 range streaming with no byte proxy; best bandwidth; no Pi clock/cookie
  dependency (if app holds/obtains credentials or presigned URLs from a broker).
- Cons: app needs archive credentials (bad if device stolen) or a signing service; **no index** —
  enumerating bucket/files and merging per-Pi metadata, event.json/thumb, clip paths, drive
  mapping, telemetry sidecars must be built and run somewhere (could be on device, but mobile
  full-bucket listing/parsing is heavy); SMB/NFS on mobile is awkward/unreliable; CIFS/NFS/rsync
  expose no HTTP range endpoints; mixed Pi layouts/prefixes; collisions/namespace unresolved;
  app must know per-Pi config. Best only for a single-user S3 archive with a precomputed manifest.

#### Option C — Central companion/indexer service on tailnet (recommended for fleet)

A service (Rust, similar to `sentryusb-companion` but fleet-aware) runs in homelab, mounts or
talks to the central archive and maintains a fleet catalog:

- **Indexer:** watches/enumerates archive storage (S3 ListObjectsV2 incremental via ETag/mtime or
  NFS/SMB filesystem walk), parses Tesla path grammar (`RecentClips|SavedClips|SentryClips|
  TeslaTrackMode`, event folder, filename timestamp/camera, `event.json`, `thumb.png`), records
  per-Pi (from configured namespace/prefix or `pi.json` manifest) clip keys, size, mtime, ETag,
  duration (ffprobe/cache), SHA/URL.
- **Metadata sync:** ingest per-Pi `drive-data.json` snapshots (per-Pi namespaced/versioned),
  reconstruct drives via the same grouper logic (or store normalized drive JSON), merge
  drive_tags/places/labels/telemetry; optionally pull live from Pi API over tailnet when
  reachable (to cover clips processed after last archive). Expose catalog API to app:
  `/v1/fleet/..., /v1/pi/{pi}/drives, /v1/pi/{pi}/drives/{id}, /v1/pi/{pi}/drives/{id}/media,
  /v1/.../clip/{key}/telemetry, /v1/.../thumb`.
- **Media delivery:** for S3, return short-lived presigned URLs (service holds creds or proxy).
  For NFS/SMB/rsync, service serves Range-capable HTTP (can mount share; or pre-stage/cache
  continuous per-camera files with ffmpeg, like companion). Add HLS/ABR/mosaic if needed. Optionally
  pre-generate continuous files after archive ingest (pull-on-complete).
- **Telemetry sidecars:** on ingest or on demand extract SEI once (reuse `crates/drives`
  `extract`/`mp4_samples` logic or ffprobe) and cache per camera clip keyed by object key+ETag/
  size; serve same `frames` schema as `/api/clips/telemetry` plus `duration_sec`, etc. Also
  derive drive-level timeline points from `drive-data.json` immediately; fill sidecars
  asynchronously (queue).
- **Thumbnails:** generate mid/first-frame JPEG/WebP via ffmpeg, cache; use existing `thumb.png`
  for event clips when present.
- **Auth:** tailnet ACL + per-user token/OIDC or mTLS; service-side signing means app holds only
  service token, not archive creds. Existing companion HMAC media URL pattern can be reused
  (profile/path/exp signed; CORS-open only for media; bearer for API).

- Pros: uniform over S3/NFS/SMB/rsync; works when Pis offline; central cache/index/telemetry/
  thumbnails; preserves Pi as edge capture; reuses companion ffmpeg pipeline and F1 URL schema;
  avoids app archive credentials.
- Cons: new service to build/operate (indexer state DB, queues, cache); must keep metadata fresh
  when Pi archives (poll archive or receive webhook-like signal; S3 event/mtime scan); Pi-side
  changes still needed for per-Pi namespace and (optionally) push manifest; storage/cost for
  sidecars/derived media; CIFS/NFS service mount auth.

#### Option D — Hybrid A + C

Use C as primary fleet catalog/streamer for archived footage and B/live fallback when the Pi is
reachable (local clips not yet archived, newest drives, live status, commands) and A/companion
for edge-local continuous media. Recommended target.

### 4.4 Recommended design implications (concrete)

**Archive namespace (must change on Pi before fleet):**
- Give every Pi a stable id (hostname + serial/VIN; serial available via `cloud_crypto::ids::read_serial_number`,
  `FLEET:crates/cloud_crypto/src/ids.rs:19-31`; VIN in config/BLE).
- Write archive under `<root>/<pi-id>/...` for all backends (or bucket/prefix per Pi):
  update `RCLONE_PATH`/`RSYNC_PATH`/NFS export/subdir or add a per-Pi prefix in archive scripts;
  include `pi.json` manifest at `<pi-id>/pi.json` with `{piId, name, vin?, createdAt, schemaVersion}`.
- Move `drive-data.json` -> `<pi-id>/drive-data.json`; backups -> `<pi-id>/backups/`; ensure
  atomic upload (`.tmp` rename not available on S3; use unique version/ETag, or upload
  `drive-data.<generation>.json` + pointer/latest manifest). Keep `backups/` out of media listing.
- Decide whether archive root is per-Pi share/bucket vs common; the indexer can discover via a
  fleet manifest file (`fleet.json`) or configured list.

**Clip catalog model (suggested):**
- `fleet_pis(pi_id, name, vin, archive_backend, archive_root, last_seen, metadata_rev...)`
- `clips(id/key, pi_id, rel_path, category, event_dir, timestamp_utc/ local, camera, size,
  etag/mtime, duration_ms, state, event_json, thumb_key)` (reuse `clip_index` parser grammar).
- `drives` derived by running the existing grouper over merged `routes` for each Pi (or persist
  per-Pi drive summaries + clip windows); store canonical start time + first clip window id;
  tags keyed by `(pi_id, drive_key/start_time)`.
- `telemetry_sidecar(pi_id, clip_key, camera, hash, frames_json or blob, schema_version)`.
- `thumbnails(pi_id, clip_key, size, source)`.

**Metadata sync:**
- Per-Pi `drive-data.json` remains portable ground truth for routes/tags/telemetry/charging;
  extend it (or add a sibling `clip-manifest.json`/`clip-index.json`) to include full clip
  inventory (all camera files, event.json metadata, durations) and schema/version/piId; update
  `json_compat.rs` export/import to include branch tables if fleet needs places/labels. Keep
  export deterministic and bounded; consider per-day chunks or SQLite file upload for scale.
- Indexer can also pull `GET /api/drives`, `/api/drives/{id}`, `/api/drives/{id}/media` from a
  tailnet-reachable Pi to catch up recent changes; but archived-only Pis must work from JSON.

**Streaming:**
- Prefer direct S3 Range via presigned GET (short TTL, signed by indexer, object key path
  `<pi-id>/<rel>`); for NAS/rsync use indexer Range proxy (tower-http ServeFile or ServeDir-like
  stream) or companion continuous files. Reuse `IndexFirstMedia` moov rewriting at the edge only
  if serving raw Tesla MP4s with moov at end (important for fast seek: indexer/proxy can serve
  index-first from disk; for S3 presign direct, MP4 has moov at end — browser/native can range
  fetch tail; consider optional faststart remux/derived cache).
- Return the existing `DriveMedia` shape extended with `piId`/object key/`durationMs` per clip;
  avoid probing archive for every camera on request; index durations from sidecars/ffprobe at
  ingest.
- For continuous playback across minute clips, either client playlist of per-clip URLs (native
  player can pre-roll next clip; web current ClipPlayer approach) or server-built continuous file
  (companion ffmpeg concat on cache; precompute per drive/camera). Note Tesla clip boundaries are
  60 s and timestamps are local wall clock; DST/ambiguity handled by `clip_index` Local earliest.

**Telemetry:**
- Extract per-camera clip SEI once at ingest (reuse `FLEET:crates/drives/src/extract.rs` and
  `mp4_samples.rs` in a shared crate/companion; avoid Pi CPU) -> sidecar with exact `frames`
  schema (`t` from MP4 sample tables, flags, IMU, steering) plus `duration_sec`, `has_gps`,
  `has_autopilot`. Serve by clip key; fallback to drive `points` from `drive-data.json` for map/
  scrubber when sidecar not yet generated. For event clips with no SEI, return empty/absent
  gracefully.
- Keep `routes` export blobs as fast drive-level aggregate; document that they differ from
  per-frame sidecar (deduped GPS points/RLE runs).

**Thumbnails / preview:**
- Serve archived `SavedClips`/`SentryClips` `thumb.png` (already in archive) for event clips;
  generate thumbnails for RecentClips/TrackMode and fallback (first/mid frame) on ingest/indexer,
  cache in object store or service cache; return via authenticated proxy/signed URL. Respect
  privacy (thumbnails are images of surroundings).

**Auth / tailnet:**
- Do not expose Pi session cookie to a fleet app as primary auth. Options: service issues
  per-user tokens (tailnet ACL restricting service to user devices), OIDC/Tailscale identity at
  service, mTLS; app only talks to service over HTTPS/tailnet. If app needs S3 direct, service
  brokers short-lived presigned URLs (no long-lived S3 creds in app). Add CORS only if web client
  needs direct S3; native app still needs endpoint reachability (Tailscale on device; tailnet
  HTTP/HTTPS choice; Garage `http://100.64.0.12:3900` as noted in PLAN).
- Extend Pi auth/API tokens if Pi fallback direct is wanted: `bearer_may_use` is currently
  narrowly scoped; a media/read token scope would need allowlisting `/api/drives` and
  `/api/drives/{id}/media` (and maybe `/TeslaCam` with cookie-less bearer handling). Avoid
  weakening loopback bypass.

**Offline / mobile:**
- App should cache fleet list/drive summaries/thumbnails; stream media on demand with range;
  show "archived but missing/backlog" states. Service should tolerate Pis offline and S3/NFS
  blips (timeouts, retries, circuit breakers). Indexer needs incremental scan + queue rather than
  full-bucket scan on every request; S3 ListObjectsV2 is paginated; NFS walk can be large.
- Timezones: Tesla filenames use local wall-clock, `clip_index` converts with `Local` and DST
  earliest; store both raw filename stamp and UTC to avoid off-by-DST across fleet timezones
  (Pi timezone config is per Pi; `FLEET:crates/config` / setup TIME_ZONE). Drive startTime is
  Pi-local naive ISO; include Pi timezone/offset in catalog for correct multi-timezone display.
- Archive size/bandwidth: raw clips are ~tens of MB/min per camera (HW3 4 cams / HW4 6 cams);
  continuous per-drive files can be hundreds of MB; prefer per-clip range + prefetch/next clip
  or 720p/HLS cache for remote tailnet.

### 4.5 Open questions to resolve before design approval

1. Where does the fleet catalog run (homelab CT/VM next to Garage, same as existing companion)?
   Which backend is authoritative: S3 Garage only for first slice, or NFS/SMB from day one?
2. How is Pi identity assigned and injected into archive paths — config key (`PI_ID`) or
   hostname/serial at archive time? Need a migration story for already-archived clips (existing
   root has no Pi id; one Pi per existing root can be adopted with an explicit mapping).
3. Should metadata sync be pull (indexer scans `drive-data.json` in archive) or push (Pi
   uploads manifest/ETag to service over tailnet)? How to trigger promptly after archive without
   waiting for S3 scan; maybe Pi calls companion endpoint as part of post-archive (new setting)
   while retaining archive copy for offline/restore.
4. How to handle clips on Pi that are not yet archived (live/local fallback) and clips deleted
   from archive by retention? Contract for `local|archived|missing` and cache invalidation.
5. Telemetry sidecar format/storage: per clip JSON (size ~? 60 s * 36 SEI frames = ~2k frames) vs
   compressed/SQLite blob; when to generate (archive ingest via S3 event? periodic scan?).
6. Auth model for fleet (single user vs multiple drivers; Tailscale ACL/OIDC) and whether the app
   is allowed to receive presigned archive URLs directly (S3 CORS not needed for native, but URL
   expiry/TTL and tailnet endpoint reachability matter).
7. Which media rendition strategy: raw per-clip MP4 range (seeking within clip only; pre-roll next
   clip), server continuous concat per drive/camera (seek anywhere; storage compute cost), or
   HLS/ABR for tailnet/mobile. Existing companion ffmpeg concat is a reference, not yet
   fleet-scale.
8. How to reconcile branch implementations with fork `main` (port `archive_media`, `drive_media`,
   `clip_index`, companion proxy/player) and whether these should be upstreamed vs built into the
   fleet service.

---

## 5. Key file references (absolute roots)

- `FLEET:/home/jlambert/development/personal/sentry-usb-fleet`
  - `run/archiveloop` (archive selection :1983-2205; move/cleanup :2212-2412; `archive_clips` :2599-2720; snapshots :2776+; cleanup :1807-1890; ledger :1585-1606)
  - `run/archive-control.sh`; `run/post-archive-process.sh` (:279+ processing; :375-435 JSON sync/backups)
  - `run/{rclone,rsync,cifs,nfs}_archive/archive-clips.sh`; `run/mounted-archive-monitor.sh`; `run/mountoptsforimage`
  - `run/make_snapshot.sh` (:52-66 Recent date buckets; :68-107 event links; :359-384 reflink snapshot; :426 TOC); `run/release_snapshot.sh`; `run/manage_free_space.sh`
  - `crates/drives/src/schema.rs` (:141 version; tables :147-878); `crates/drives/src/db.rs` (`normalize_path` :5162; paths :151-173; `drive_clip_ids_json` :1105; `sync_to_archive` :2697); `crates/drives/src/grouper.rs`; `crates/drives/src/processor.rs` (:114-199 clipping gate; :620-860 processing sync); `crates/drives/src/json_compat.rs` (:772-940 export; :100-440 import); `crates/drives/src/extract.rs`; `crates/drives/src/mp4_samples.rs`; `crates/drives/src/types.rs` (:38-150 Route; :160-... Drive; :876 cloud_clip_id)
  - `crates/api/src/clips.rs` (:12 root; :128 listing; :153 telemetry; :236-260 response); `crates/api/src/files.rs` (:24 bases; :445-473 download; :475+ zip); `crates/api/src/teslacam_media.rs`; `crates/api/src/drives_handler.rs` (:128+ routes; :274+ single drive); `crates/api/src/auth.rs` (:343-432); `crates/api/src/backup.rs` (:19-20, :373-546, :562-630); `crates/api/src/setup.rs` (:524+ test-archive; :1107+ find-shares); `crates/setup/src/archive.rs` (:11-110, :456-525, :633-715); `crates/usb_gadget/src/snapshot.rs`; `crates/sentryusb/src/main.rs` (:449-478); `crates/cloud_crypto/src/ids.rs` (:12-15)
  - `wiki/Archive-Methods.md`; `web/src/lib/api.ts` (:145-172 ClipEntry/ClipGroup; :306-... Telemetry); `web/src/types/drives.ts`
- `OLD:/home/jlambert/development/personal/Sentry-USB-Rusty`
  - `feat/f1-archive-media-signer`: `crates/archive_media/src/{backend,keys,sigv4,rclone,lib}.rs`, `crates/api/src/setup_rclone_s3.rs`
  - `feat/f2-drive-media-api` / `feat/f1-archived-playback`: `crates/api/src/drive_media.rs`, `web/src/types/media.ts`, `web/src/lib/driveMedia.ts`, `web/src/api/media.ts`
  - `feat/companion-pi-api`: `crates/api/src/companion.rs`, `crates/drives/src/clip_index.rs`, `crates/api/src/api_tokens.rs`
  - `feat/drive-media-padding`: `crates/api/src/drive_media.rs` (`?pad`, fields, index use)
  - `feat/drive-downloads`: `crates/api/src/drive_download.rs`
  - `feat/companion-player`: `web/src/api/companion.ts`, `web/src/hooks/useCompanionPlayback.ts`, `web/src/components/drives/CompanionPlayer.tsx`
- `COMP:/home/jlambert/development/personal/sentryusb-companion`
  - `src/lib.rs`, `src/config.rs`, `src/auth.rs`, `src/media.rs`, `src/pi.rs`, `tests/media_end_to_end.rs`, `README.md`
- `FEAT:/home/jlambert/development/personal/sentryusb-features`
  - `PLAN.md` (F1 archived playback, F2 camera matrix, Garage S3 endpoint context); `DECISIONS.md`
