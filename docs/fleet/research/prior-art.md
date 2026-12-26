# Prior art: Sentry USB companion, archived playback, Sentry Connect, and fleet requirements

Date: 2026-12-26
Scope: read-only inspection for a new native iOS/Android app and Web app managing a fleet of
Sentry USB Pis, where all Pis archive to one central tailnet-accessible archive and the app must
view any archived Drive and its footage for any fleet member directly in-app.

Roots inspected (all absolute under `/home/jlambert/development/personal/`):

- `sentry-usb-fleet` — fork, `main` @ `9b1a3f9` (plus the `feat/tailscale-support` branch name,
  which currently points at the same commit; only untracked `docs/fleet/` exists).
- `sentryusb-companion` — Rust/axum companion service, git `c56b12b` (3 commits).
- `sentryusb-features` — planning repo; current checkout `docs/f2-telemetry-overlay`, plus
  branch `docs/f10-drive-experience-design` holding `IMPL.md`, `designs/F10-drive-experience.md`,
  `research/03-tailscale.md`, `research/01-pi-recon.md`, `research/prs/*`.
- `Sentry-USB-Rusty` — older clone @ `main` `5c47c7d`, plus all feature branches listed below.
- `Sentry-USB-Rusty-wt/*` — worktrees mapped: `CPPI=feat/companion-pi-api`,
  `CPWEB=feat/companion-player`, `CPWEB2=feat/bbu-wizard-web`, `PLAY=feat/drive-playback`,
  `INT=feat/static-net`, `A=feat/f3-places-api`, `B=feat/f3-places-ui`, `C=feat/s3-remote-wizard`,
  `D=feat/f1-archived-playback`, `DL=feat/drive-downloads`, `E=feat/f2-camera-matrix`,
  `F=feat/f4-api-tokens`, `F8a=feat/clip-index`, `F8b=feat/drive-media-padding`,
  `F8c=feat/drive-padding-ui`, `F9=feat/label-remembered-places`, `MRG=deploy/2026-12-07`,
  `UP504=feat/merge-upstream-504`, `ISSUE326-*` (USB gadget issue).
- `sentryusb-imager` — Raspberry Pi Imager fork with SentryUSB seed/branding.
- `sentry-usb-fleet/wiki/*.md`, `docs/fleet/research/{api-surface,archive-media,imaging-runtime,setup-wizard}.md`.

> **Branch caveat (from `archive-media.md` and confirmed):** none of the `feat/companion-*`,
> `feat/f1-*`, `feat/f2-*`, `feat/f3-*`, `feat/f4-api-tokens`, `feat/clip-index`,
> `feat/drive-*`, or `feat/s3-remote-*` branches is merged into `sentry-usb-fleet` `main`.
> `main` has no `crates/archive_media`, `crates/api/src/drive_media.rs`, `drive_download.rs`,
> `companion.rs`, `setup_rclone_s3.rs`, `api_tokens.rs`, or `crates/drives/src/clip_index.rs`.
> Everything below marked "(branch)" is reference/design code that must be rebased or ported.
> Existing companion-app analysis lives in `docs/fleet/research/api-surface.md` and
> `docs/fleet/research/archive-media.md`; this report adds the prior-art synthesis, Sentry
> Connect comparison, fleet-management and native-app requirements, and architecture options.

---

## 1. Existing architecture and API contracts for companion / archived playback

### 1.1 The Pi today (main, no branches)

Summarised from `docs/fleet/research/api-surface.md` and `archive-media.md` (source refs there):

- **Server**: one plain-HTTP axum server on `[::]:80` (`crates/sentryusb/src/main.rs`), no TLS
  listener (`crates/tls` is outbound only), no CORS layer, no API version prefix, no OpenAPI spec
  (grep for `openapi|swagger` is empty). SPA (React 19 + Vite + TypeScript + Tailwind 4 +
  Leaflet/MapLibre/Recharts) is embedded via `rust-embed`.
- **Auth**: optional web login (`WEB_USERNAME`/`WEB_PASSWORD`; auth is **off** if either is empty)
  → `sentryusb_session` cookie (opaque 64-hex, 24 h, `HttpOnly; SameSite=Strict`, no `Secure`).
  Only the `Cookie` header is honoured except `/api/integration/*`. **Loopback (`127.0.0.1`/`::1`)
  bypasses all auth for `/api/*` and media mounts** (`crates/api/src/auth.rs:343-432`). No LAN or
  tailnet IP trust. `/api/status`, `/api/health`, `/api/setup/status`, `/api/auth/*` are always
  exempt; `/api/setup/*` and `/api/logs/setup` are open until setup finishes.
- **Local media**: `/TeslaCam/*` and `/fs/*` are `ServeDir` mounts behind `require_login`
  (`main.rs:449-478`). `IndexFirstMedia` (`crates/api/src/teslacam_media.rs`) rewrites index-last
  Tesla MP4s (`ftyp/free/mdat/moov`) to index-first for range-friendly seeking: GET/HEAD, single
  byte `Range`, `If-Range`, `206/416`, `ETag: "ix-<size>-<mtime>"`, cached patched index (256
  entries). `/api/files/download` has **no Range** and is limited to `ALLOWED_BASES`; `/mnt/archive`
  is not included.
- **Clips/telemetry**: `GET /api/clips` lists only `/mutable/TeslaCam` (newest-first, `limit`
  default 20/max 200, `before=<date>`). `GET /api/clips/telemetry?path=&file=` opens the local
  MP4, parses H.264 SEI protobuf (`crates/drives/src/extract.rs`) and sample times
  (`mp4_samples.rs`), synchronously and uncached; response `{frames:[{t,lat,lng,speed_mps,gear,
  autopilot,accel_pos,flags,accel_mps2_x,accel_mps2_y,steering_angle_deg}], duration_sec,
  has_gps, has_autopilot}`. `flags` bits: 1 left blinker, 2 right, 4 brake, 8 accelerator.
  **Archived clips cannot use this endpoint** (404/403 outside `/mutable/TeslaCam`).
- **Drives**: SQLite at `/backingfiles/drive-data.db`; `routes` stores one row per SEI-bearing
  clip; drives are computed at read time by `crates/drives/src/grouper.rs`. A deterministic
  `drive-data.json` mirror is written on the Pi and copied to the archive only after a successful
  archive. `GET /api/drives` (paged), `/api/drives/{id}` (full points/gear/fsd arrays),
  `/api/drives/clip-ids` (ETag), `/api/drives/status`, `/api/drives/data/download|upload|export-for-sync`.
  `DriveSummary`/`Drive` are camelCase; most other JSON is snake_case; timestamps mix Unix s,
  Unix ms, RFC3339 and naive local ISO.
- **Live updates**: one `/api/ws` broadcast bus (`{"type","data"}`), cookie-only auth, 30 s server
  pings, 60 s read deadline, capacity 256 with dropped messages, **no subscriptions, no event IDs,
  no replay**. `live_status` batches `/api/status` + `/api/drives/status` + BLE latest sample and
  is only computed while at least one client is connected (`crates/api/src/live_status.rs`).
- **Other device surfaces**:
  - Home Assistant integration: open `GET /api/integration/v1/info` (short hash id, name,
    version, board, availability); `POST /api/integration/v1/pair` exchanges web login for a
    read-only access key (`susb_<64 hex>`, SHA-256 stored in
    `/mutable/.sentryusb-integration-keys.json`, max 10 keys, last-used throttle 1 h, revocable);
    `GET /status`, `POST /check-update`, optional gated `POST /command`
    (`crates/api/src/integration/{mod,keys,reading,control}.rs`).
  - BLE GATT proxy (`server/ble/sentryusb-ble.py`): service `6e400010-…`, request/response
    characteristics `6e400011`/`6e400012` forwarding JSON `{id,method,path,body,gz,bin,zd,resend}`
    to `http://127.0.0.1:<port>/api<path>` (relies on loopback trust); claim PIN `AUTH_UUID`
    `6e400006-…`; Wi-Fi scan/config/status, device-info characteristics. Mobile apps can drive the
    Pi API over BLE without a network.
  - Notifications pairing and Sentry Cloud pairing (see §2).
- **Archive loop**: all backends (`rsync`, `rclone`, `cifs`, `nfs`, `none`) land the same tree at
  the destination root: `RecentClips/`, `SavedClips/`, `SentryClips/`, `TeslaTrackMode/`, plus
  `drive-data.json`, `backups/`. No `TeslaCam/` wrapper, **no Pi namespace**, no catalog, no
  archive read path. `rclone move` removes local clips after upload; only `clip_index` (branch,
  local-only) remembers archived file metadata.
- **Fleet gaps** (api-surface §9–10): no enrollment/device token, no multi-device batch API, no
  scoped tokens, no archive browsing/streaming, no time-series telemetry, no pagination cursors
  for drive deltas, no OTA rollout channel, no audit log, no relay/NAT traversal.
- **Updates**: GitHub Releases; `POST /api/system/check-update` (channel pre-release),
  `POST /api/system/update {version?}` (takes lock, WS `update_status`, reboots),
  `POST /api/system/update-file` + `/install` (raw zip; validates manifest/board/size/checksum;
  **updates are not signed** — wiki/Updates.md), auto-update installs stable after an archive when
  archive reachable and car Park/Sentry-off. `boot_id` from `/api/system/version` detects reboot.
- **Status/health**: `/api/status` is a point-in-time, string-heavy snapshot (temp/storage/network/
  uptime/snapshots/device_suffix); `/api/system/health-check`, `/api/storage/health`,
  `/api/diagnostics`, logs. No historical metrics store.

### 1.2 `sentryusb-companion` (independent homelab service)

Source: `/home/jlambert/development/personal/sentryusb-companion/{README.md,src/*,tests/*}`.
Rust/axum 0.8, MIT, Docker (`Dockerfile` installs ffmpeg; `docker-compose.yml` bundles MinIO and a
bucket-init). One instance is configured for **one Pi** (`PI_URL`).

**Purpose**: hub-and-edge helper. The Pi stays edge (capture, USB gadget, BLE, local buffer,
archive upload, drive DB of record); the companion owns homelab CPU/storage: an S3-compatible
archive endpoint info service and **continuous per-drive, per-camera media files**.

**Configuration (`src/config.rs`)**:

| Env | Meaning / default |
|---|---|
| `COMPANION_TOKEN` | required; bearer the Pi sends |
| `PI_URL` | required; Pi base URL (e.g. `http://10.0.1.240`) |
| `PI_TOKEN` | optional bearer the companion sends to the Pi (only useful with an API-token scope; branch tokens don't yet cover media) |
| `COMPANION_PUBLIC_URL` | base for signed media URLs (default `http://localhost:8080`) |
| `COMPANION_BIND` | default `0.0.0.0:8080` |
| `COMPANION_SIGNING_SECRET` | defaults to `COMPANION_TOKEN` |
| `CACHE_DIR` / `CACHE_MAX_GB` | `/cache`, default 50 GB (0 disables LRU eviction) |
| `FFMPEG`, `MAX_JOBS` | `ffmpeg`, 2 concurrent builds |
| `SIGNED_URL_TTL_SECS` | **86400 in code** (README table says 3600; commit `c56b12b` says 24 h) |
| `ARCHIVE_PUBLIC_ENDPOINT` / `_BUCKET` / `_REGION` / `_PATH_STYLE` | archive info for the Pi wizard |

**HTTP surface (`src/lib.rs`, `src/media.rs`, `src/auth.rs`)**:

| Route | Auth | Shape / notes |
|---|---|---|
| `GET /healthz` | none | `{status:"ok", name:"sentryusb-companion", version}` |
| `GET /v1/capabilities` | `Authorization: Bearer <COMPANION_TOKEN>` (exact compare) | `{name, version, modules:["archive","media"], profiles:["original","720p"], piUrl, archive:{endpoint,bucket,region,path_style}}` — note `ArchiveInfo` serialises **snake_case `path_style`**, README shows `pathStyle` |
| `GET /v1/archive/info` | bearer | `{endpoint, bucket, region, path_style}` |
| `POST /v1/media/jobs` | bearer | `{driveId, cameras?, profile?("original"|"720p"), padSeconds?}` → `202 {job_id}` |
| `GET /v1/media/jobs/{id}` | bearer | `JobView`: `{id, drive_id, profile, status:"queued"|"running"|"done"|"failed", progress, total, error, media?:{urls:{camera:url}, duration_ms, offset_ms, drive_start_ms, drive_end_ms}, created_at, duration_ms?}` |
| `GET /media/{drive}/{camera}.mp4?profile=&exp=&sig=` | HMAC-signed URL | 401 invalid/expired; 404 "rendition not ready"; `ServeFile` gives Range/206; `Content-Disposition: inline`; CORS `Any` for GET/HEAD with `Range` only |

- **Signing (`src/auth.rs`)**: HMAC-SHA256 over `"{drive}/{camera}\n{profile}\n{exp}"`, hex,
  constant-time verify; profile is bound so one URL cannot be replayed for another rendition.
  Expiry checked against `Utc::now()`. No user/device identity, one global secret.
- **Job execution (`src/media.rs`)**: fetches `{PI_URL}/api/drives/{id}/media?pad=<padSeconds>`
  with optional bearer, parses `PiMedia {clips:[{startMs,durationMs,cameras:{name:{url}}}],
  driveStartMs?, driveEndMs?}` (`src/pi.rs`). The companion **never holds archive credentials**;
  it downloads the same local or presigned URLs the browser would (local URLs are prefixed with
  `PI_URL`). Cameras ordered `[left_pillar, front, right_pillar, left_repeater, back,
  right_repeater]`, intersected with present/requested. Downloads sequentially to temp, writes an
  ffmpeg concat list, runs `ffmpeg -f concat -safe 0 -i list -map 0:v:0` with `-c copy
  -movflags +faststart` for `original` or `scale=-2:720 -c:v libx264 -preset veryfast -crf 23 -an`
  for `720p`; result cached at `CACHE_DIR/media/<safe_drive>/<profile>/<camera>.mp4` (drive id
  non-alnum → `_`), partial renamed at end, `ffprobe` duration, LRU eviction by mtime,
  `MAX_JOBS` semaphore.
- **Timeline math**: `offset_ms = -clips[0].startMs`; `duration_ms = min(probed file durations)`;
  `drive_start_ms`/`drive_end_ms` from Pi media (with clip fallbacks). A player maps
  drive-relative ms to file seconds as `(positionMs + offset_ms) / 1000`.
- **State/limits**: jobs are **in-memory only** (lost on restart, no persistence/queue across
  restarts); one `PI_URL`; if the Pi is offline, job creation fails and playback falls back to the
  Pi/Garage path; no object existence check; no thumbnails/telemetry/HLS yet (roadmap items);
  `original` is remux only, `720p` re-encodes on CPU; derived files never modify archive originals.
- **Tests (`tests/media_end_to_end.rs`)**: fake Pi serving `/api/drives/{id}/media` + `ServeDir`
  clips, real ffmpeg to build 1.1 s clips, asserts job lifecycle, URL prefix/encoding, `offset_ms`,
  `duration_ms`, full GET >10 KB, Range `206`, and ffprobe duration.

### 1.3 Pi-side branch work (reference implementations, unmerged)

All in `Sentry-USB-Rusty` branches (worktrees noted in the header):

1. **`archive_media` crate + S3 wizard** (`feat/f1-archive-media-signer`, `feat/s3-remote-api`,
   `feat/s3-remote-wizard`):
   - `crates/archive_media/src/backend.rs`: `S3Target {endpoint, region, access_key_id,
     secret_access_key, path_style, bucket, prefix}`; `load_backend(conf, rclone_conf)` reads
     `ARCHIVE_SYSTEM`, `RCLONE_DRIVE`, `RCLONE_PATH`. **Only** `ARCHIVE_SYSTEM=rclone` with a
     plain `type = s3` remote (unencrypted conf) is streamable; CIFS/NFS/rsync/non-S3 rclone →
     `Unstreamable { kind, reason: Backend|Config|None }`. Virtual-host provider list mirrors
     rclone 1.60.1; ignores `RCLONE_FLAGS --s3-*` overrides.
   - `keys.rs`: `object_key(target, rel)`, `route_file_to_rel` (RecentClips prepended unless an
     event category), `camera_variant`, `CAMERAS`.
   - `sigv4.rs`: pure-Rust SigV4 GET presigning (`ring`), path/virtual-host style, `MAX_EXPIRES_S`
     604800, refuses clocks before 2024. **Signing is offline** (needs only creds + clock).
   - `rclone.rs`: parse/upsert rclone conf, refuse encrypted configs, `WIZARD_REMOTE =
     "sentryusb-s3"`.
   - `crates/api/src/setup_rclone_s3.rs`: `GET/PUT /api/setup/rclone-s3`
     `{endpoint, region, bucket, prefix?, accessKeyId, secretAccessKey?, pathStyle?}`; secret never
     returned (`secretSet` bool); returns `{RCLONE_DRIVE, RCLONE_PATH}`. Setup installs rclone
     on demand and does a write probe.
2. **Per-drive media endpoint** (`feat/f2-drive-media-api` wave 1 →
   `feat/f1-archived-playback` adds `S3Archive`/`UnstreamableArchive`/`ArchivePolicy`):
   `GET /api/drives/{id}/media[?pad=seconds]` (branch padding via `feat/drive-media-padding`,
   `DRIVE_PAD_SECONDS` default 300, max 900, step 60).
   Response:
   ```json
   {
     "clips": [{
       "start": "2025-01-15T12:30:45",
       "startMs": 0, "durationMs": 60000,
       "cameras": {
         "front": {"state":"local","url":"/TeslaCam/..."},
         "back": {"state":"archived","url":"https://s3...?X-Amz-...","expiresAt":1736951445},
         "left_pillar": {"state":"archived","streamable":false,"reason":"backend|config|clock"},
         "right_repeater": {"state":"gone"}
       }
     }],
     "archive": {"kind":"s3","streamable":true},
     "serverNow": 1736947845,
     "driveStartMs": 0, "driveEndMs": 60000, "padBeforeMs": 300000, "padAfterMs": 300000
   }
   ```
   - `S3Archive` backdates presign by 300 s, validity 3600 s, `expiresAt = now + 3600`; never
     probes the archive; presence is inferred from local scan (`detected_cameras`), so an
     archived-only HW4 drive may drop pillar tiles and deleted objects surface as player errors.
     `ArchivePolicy` mirrors `ARCHIVE_RECENTCLIPS` (default false), Saved/Sentry/TrackMode (true);
     clip in a non-archived category resolves `gone`. Synthetic `-front-bridge.mp4` gap clips have
     empty cameras. Web `driveMedia.ts` drops mixed-content URLs and refreshes URLs when
     `expiresAt - estimated Pi now < 300 s`.
   - Security: `safe_clip_rel`-style validation of event keys/camera variants before signing;
     archive resolver reads conf/rclone conf per request.
3. **Clip index and padding** (`feat/clip-index`, `feat/drive-media-padding`,
   `feat/drive-padding-ui`): local `clip_index` table built from snapshot tree and archived ledger;
   parser grammar (`RecentClips|SavedClips|SentryClips|TeslaTrackMode`/event dir/`<ts>-<camera>.mp4`,
   `event.json`, `thumb.png`), DST-safe local timestamps via earliest local instant. Used for
   pre/post-roll padding. **Not synced to archive.**
4. **Drive downloads** (`feat/drive-downloads`): `GET /api/drives/{id}/download?cameras=&fromMs=&toMs=`
   streams a stored ZIP; local entries from disk, archive entries fetched **through the Pi** from
   presigned URLs to temp then zipped; unavailable entries noted in `NOTES.txt`; no Range.
5. **Pi companion proxy** (`feat/companion-pi-api`, worktree `CPPI`,
   `crates/api/src/companion.rs`):
   - Reads `COMPANION_URL`, `COMPANION_TOKEN_FILE` (default `/root/.companion/token`), and
     `COMPANION_MEDIA` must be `"true"`; token kept out of `sentryusb.conf` on purpose; never
     logged/Debugged; read fresh per request (no restart needed); errors strip URLs.
   - `GET /api/companion` → `{configured:false, media:false}` or `{configured:true, media:true,
     reachable:true|false, modules, version}` (calls companion `/v1/capabilities`, 3 s timeout,
     10 s cache keyed url+token; unreachable still 200).
   - `GET /api/drives/{id}/companion` → 404 `not-configured` / `unknown-drive`; single-flight
     in-memory `companion_jobs` map keyed drive+profile; calls `POST /v1/media/jobs`, accepts
     legacy `{job_id}` by immediately GETting the job view, returns the companion job JSON;
     removes cached id on 404 and recreates; errors 502 `{reason:"unreachable"|"companion-error"}`.
6. **Companion web player** (`feat/companion-player`, worktree `CPWEB`):
   `web/src/api/companion.ts`, `hooks/useCompanionPlayback.ts`, `components/drives/
   CompanionPlayer.tsx`, types in `web/src/types/media.ts`.
   - Poll `/api/companion`, then `/api/drives/{id}/companion` every 2 s while
     `queued|running`; on `done`, order cameras per `CAMERA_ORDER`, compute
     `minMs = -offsetMs`, `maxMs = -offsetMs + duration_ms`.
   - `<video>` per camera, all muted; `currentTime = (positionMs + offsetMs)/1000`; lead camera
     (`front` or first) is the clock published every 250 ms; non-lead cameras drift-corrected
     every 2 s when off by > 0.3 s; seek debounced 150 ms; pause 0.5 s before file end; retries
     failed URLs (3×); keyboard `Esc` exits focus; falls back to `CameraMatrix` (F1/F2 path) on
     not-configured/unreachable; URL refresh does not recreate video elements (`sourceKey`
     guards drive+URL set).
7. **API tokens** (`feat/f4-api-tokens`, `crates/api/src/api_tokens.rs`):
   - `sut_<64 hex>` shown once; SHA-256 stored in `/root/.sentryusb/api-tokens.json`
     (bind-mounted `/mutable`, created lazily, refuses writes if file unreadable);
     `{id,name,createdAt,lastUsedAt}`; last-used persisted at most hourly; revoke deletes record;
     management requires a **web session** (loopback/bearer cannot mint tokens).
   - `bearer_may_use(method, path)` allowlist is deliberately narrow: `GET /api/status`,
     lock-chime list/activate/clear/randomize, Away/Travel status+mode toggles. **Drives, media,
     files, system/config/update, tokens are NOT allowed.** Tokens cross the LAN in cleartext.
8. **Drive experience F10** (built on `integration`, worktree `INT`/`PLAY`, design in
   `sentryusb-features` branch `docs/f10-drive-experience-design`): one millisecond timeline
   (drive ± pad), one transport, time-based scrubber, chapter ticks derived from raw `points` +
   `fsdStates` (FSD on/off, max speed), unified raw clock (route `rawTimes`), gap skipping, focus
   restores active camera set, drive-aware clip-granular ZIP download.
9. **Web player today** (`sentry-usb-fleet/web`): `hooks/useClipPlayer.ts` uses two `<video>`
   buffers per camera (swap 8 s before minute end, `PRELOAD_SECONDS=8`), lead camera, drift
   0.2 s, 66 ms clock updates via `createPlaybackClock` + `useSyncExternalStore`, 6-connection
   browser limit workaround, stall detection (`lib/streamHealth.ts`: drop cameras, recoverable),
   seek grace 3 s, stuck 4 s. `useTelemetry` prefetches clip telemetry; `TelemetryOverlay` draws
   speed/gear/blinkers/brake/accel/steering/AP/FSD. This is the UX quality bar to match natively.

### 1.4 Indexes, telemetry and offline behaviour summary

- **Pi DB**: `/backingfiles/drive-data.db` only; archive gets a single flat `drive-data.json`
  mirror (can be 100s of MB, no delta cursor, no `piId`, no clip inventory, excludes branch tables
  for places/labels/clip_index). Multiple Pis to one root **overwrite** `drive-data.json`,
  `backups/`, and share the same clip tree (collision risk if timestamps/dates match).
- **Telemetry**: extracted on demand from MP4 SEI on the Pi; drive-level `routes` blobs are
  deduped/RLE and not frame-equivalent to `/api/clips/telemetry`; no sidecar in any branch; no
  archived telemetry path. Drive `points` (`[lat,lng,timeMs,speedMps]`), `gear`, `fsdStates`
  are in `drive-data.json`/`GET /api/drives/{id}` and cover map/scrubber/FSD bands/chapters.
- **Offline**: Pi has no queue for external consumers; WS has no replay; companion jobs die with
  the process and require the Pi at job creation; presigned URLs expire (1 h Pi branch / 24 h
  companion) and are minted from the Pi's clock (Pi branch refuses clocks before 2024); archived
  playback is only possible when the Pi or a service that understands the archive is reachable.
  The archive itself has no catalog, so "list what exists for Pi X" currently requires scanning
  the bucket/filesystem.

---

## 2. What Sentry Connect (iOS) already does, and what a fleet app adds

### 2.1 Sentry Connect per repo docs and code

There is no Sentry Connect source in these repos; the contract is visible through the Pi side,
wiki and README:

- README: Sentry Connect is "the iPhone companion app for this Pi" (sentry-six.com/sentry-connect);
  sibling apps are Sentry Studio (desktop TeslaCam viewer) and Sentry Drive (history/FSD analytics).
- **Push notifications** (`wiki/Notifications.md`, `crates/notify/src/sentry_connect.rs`,
  `crates/api/src/notifications.rs`, `crates/api/src/push_retry.rs`):
  - Pi generates local `{device_id: 64-hex, device_secret: 128-hex}` once, stored
    `/root/.sentryusb/notification-credentials.json` (0600, dir 0700); not hardware-derived;
    resetting gives a new id.
  - Pairing: web UI/app calls `POST /api/notifications/generate-code` → Pi mints 6-char code
    (charset excluding 0/O/1/I/L, 5 min expiry, max 3 active) → Pi calls
    `POST {SENTRY_NOTIFICATION_URL}/register-code` with `{device_id, device_secret, code,
    hostname}` → app finalises directly against backend (wiki: "app pairs itself, no code to
    type"); backend keeps per-device state; Pi lists/removes paired devices only by proxying to
    backend `GET/DELETE {base}/devices?device_id=…` with `X-Device-Secret`; `POST
    /api/notifications/test` sends to Sentry Connect only.
  - Push send: `POST {base}/send` with `X-Device-Secret`, JSON `{title, message, device_id,
    notification_type?, live_activity?:{action:"start",phase:"archiving",current:0,total,
    device_name}}` when `type=="start"` + `notification_type=="archive_start"` +
    `ARCHIVE_TOTAL_COUNT`. iOS app can start a **Live Activity** reliably from the payload; the
    Android SentryConnect variant used Firebase Cloud Functions relay.
  - Relay base defaults to `https://notifications.sentry-six.com`, overridable via
    `SENTRY_NOTIFICATION_URL` env or `sentryusb.conf` (third-party relay supported). Push tokens
    are Apple APNs / Google FCM registered by the app with the backend; device name/platform
    stored; unpaired hostnames cleared; idle 90-day cleanup (`wiki/Privacy.md` §7).
  - Event types that can trigger: archive start/success/fail, drives mapped, temperature/storage/
    RTC warnings, keep-awake failure, accessory-power automation, update available, music sync.
  - `MOBILE_PUSH_ENABLED` pref; paired phones listed under Notifications → Delivery → Mobile
    Notifications; retries persisted on Pi (`push_retry.rs`).
- **Sentry Cloud sign-in** (`wiki/Sentry-Cloud.md`): the app can sign in to sentryusb.com to see
  drive/charging history ("You can also sign in from the Sentry Connect app on iPhone and iPad").
  Cloud stores encrypted drive/charging history only, **no video**; pairing via 6-digit code from
  sentryusb.com Settings → Devices entered on the Pi (`POST /api/cloud/pair/begin`), per-device
  token; Pi encrypts before upload (`cloud_crypto`, `cloud_uploader`); DEK rotation exists.
- **BLE connection to the Pi**: wiki/Tesla-BLE-Telemetry notes the USB BLE dongle choice "applies
  to both Tesla BLE and the Sentry Connect app"; `keep_accessory.rs` mentions the app as a caller;
  the BLE GATT proxy (api-surface §8) exposes the Pi API (status, drives, BLE sample, settings,
  actions) over BLE with claim PIN and loopback-forwarded auth. So Sentry Connect can reach a Pi
  in the car over BLE, not only over LAN/cloud.
- **Notifications settings** (`web/src/components/settings/areas/notifications/*`): app is a
  "Where they go" provider row; test sends via the Sentry Connect relay only.

**What Sentry Connect is not**: it is single-Pi, iPhone/iPad-only (per README; an Android variant
exists via the relay), notification/cloud-history oriented, **cannot see archived video**, does
not aggregate a fleet, does not discover or manage Pis over a tailnet, has no OTA/config rollout,
no audit, and depends on Sentry Six's notification backend and Sentry Cloud for cross-network use.

### 2.2 What the new fleet app adds beyond Sentry Connect

1. **Multi-Pi fleet inventory and switching** (cars, drivers, garages, status at a glance).
2. **Archived footage playback for any member, with the originating Pi offline** — the central
   archive + indexer is the source of truth; video never in a third-party cloud.
3. **Self-hosted/tailnet-first** connectivity and notifications (no Sentry Six cloud dependency;
   optional relay or direct APNs/FCM from the fleet service).
4. **Fleet operations**: enrollment/pairing, per-device tokens and revocation, health/time-series
   aggregation, config management, OTA channels/rollouts, audit log.
5. **Native-quality archive Drive viewer**: synced multi-camera, telemetry/FSD overlay, map
   route, chapters, thumbnails/scrub previews, download/export, offline caching, background sync.
6. **Cross-platform parity**: Android as a first-class client (Sentry Connect is iOS-first).
7. **Web app** for desktop management (the Pi's own SPA is per-Pi and LAN-only).

---

## 3. Fleet management requirements

### 3.1 Enrollment / pairing

- Every Pi needs a **stable `pi_id`** independent of hostname/IP (hostname + board serial; serial
  helper exists `crates/cloud_crypto/src/ids.rs:19-31`; VIN is in config/BLE, not in `/api/status`).
  The Pi's open `GET /api/integration/v1/info` gives a stable 10-hex hash id usable as a
  discoverable fingerprint before auth; pair it with hostname/MagicDNS name.
- **Pairing flow options** (all precedented in repo):
  - Pi-initiated code: like notifications `generate-code` (6-char, 5 min, max 3) registered to a
    fleet service `POST /api/fleet/pair/begin` → returns `{code, expires_at}`; user enters/QR
    scans in app/service → service issues a per-Pi enrollment token to the Pi (outbound HTTPS,
    so it works behind NAT/tailnet). No inbound access needed for enrollment.
  - Service-initiated code: like Sentry Cloud (service shows code, Pi enters it in Settings →
    `POST /api/cloud/pair/begin` pattern) — good when the Pi cannot reach the service yet.
  - Manual URL + token paste in Settings (wizard/Settings field) as fallback.
  - BLE claim (existing `AUTH_UUID` PIN) for in-car pairing without network.
- Persist `pi_id` in config (new key) and inject into archive paths/manifests (see §4.1).
- Keep pairing codes single-use, expiring, rate-limited, never logged; store Pi-side token file
  0600 under `/root/.sentryusb/` (survives read-only root via bind mount on `/mutable`).

### 3.2 Auth / token model

Recommended model:

- **Transport auth**: tailnet ACLs (WireGuard identity) as network layer + **application auth**
  at the fleet service (tailscale is not an authorization boundary inside the app). Service
  issues per-user session tokens (OIDC/Tailscale identity or device code flow) and per-Pi
  enrollment credentials.
- **Per-Pi outbound credentials**: `fleet_id`/`pi_token` (random 32 bytes, hash stored on both
  sides, revocable individually) used by the Pi to register/heartbeat/push metadata/upload
  telemetry sidecars and to fetch commands (or use long-poll/WS). Mirror `susb_`/`sut_` patterns:
  prefix + 32 random bytes, SHA-256 at rest, `last_used` throttled writes, revoke endpoint.
- **App credentials**: service-issued short-lived access tokens; optionally Tailscale identity
  headers if behind `tailscale serve` on the service (not on the Pi), or mTLS. No long-lived S3
  or archive credentials in the app — service brokers short-lived presigned URLs or HMAC signed
  media URLs (reuse companion `path\nprofile\nexp` signing, add `pi_id`/scope).
- **Pi-side read API tokens** (for direct fallback over tailnet): extend
  `bearer_may_use` with a new scope covering read-only `/api/status`, `/api/drives`,
  `/api/drives/{id}`, `/api/drives/{id}/media`, `/api/system/version`, `/api/clips/telemetry`,
  and possibly `/TeslaCam` (needs bearer-aware media gate, not just cookie). Tokens must not
  unlock config/setup/system/tokens/files/terminal. Add `Authorization: Bearer` support to
  `require_login` for media only if needed; keep loopback bypass semantics unchanged.
- **Revocation**: per-device revoke on both ends; unenroll deletes Pi token/Pi record; rotate on
  reflash/replacement (Sentry Cloud pairing re-pairs; history retained by account).
- **Scopes**: read-only vs control (car commands, OTA, config writes); separate enrollment from
  normal API tokens; never let a media URL signing key equal the bearer token (companion
  currently defaults `COMPANION_SIGNING_SECRET` to `COMPANION_TOKEN` — separate them).

### 3.3 Discovery over the tailnet

- mDNS `sentryusb.local` works on LAN but not across subnets; use **MagicDNS** names
  (`<hostname>.<tailnet>.ts.net`) and/or tailnet IPs (`100.x`). Tailscale status JSON gives
  peers; the fleet service can also be an exit-node-free peer that polls.
- Pi identity endpoints: `GET /api/status` (public, exposes SSID/IP/device suffix), `/api/health`,
  `/api/system/version` (`version, boot_id, sbc_model`), `/api/integration/v1/info` (open short
  hash id).
- Discovery should be **service-driven inventory**, not broadcast scanning: Pi calls the service
  on enrollment/heartbeat (outbound HTTPS/HTTP over tailnet), service records last_seen, IP/DNS
  name, version, tailnet node id; app lists inventory from service.
- Tailnet tags (e.g. `tag:sentryusb`) and ACLs must be in the homelab policy; key expiry disabled
  for Pi nodes (documented in `imaging-runtime.md` §5.4). Service can optionally integrate with
  the Tailscale API to read device list/acls (no cloud dependency requirement means avoid
  hard dependency; treat as optional).

### 3.4 Health / status aggregation

- Pi `/api/status` has temp, storage, network, uptime, snapshots, device suffix; `/api/system/
  health-check` gives structured categories; `/api/storage/health`; `/api/drives/status`; BLE
  sample; HA `reading.rs` is the best existing "metric units + null + updated_at + units +
  controls capability flags" schema.
- Requirements:
  - **Time-series store** in fleet service (SQLite per persistence rule; e.g. samples table per
    Pi with retention/downsampling) fed by Pi heartbeats and/or on-demand collection; include
    archive state/last archive, storage, temp, uptime, version, update available, BLE link,
    last seen, tailnet reachability, drive/charging counts, archive queue/errors.
  - **Aggregate views**: fleet dashboard (offline/online, archive failures, low storage, updates
    available, temp warnings), per-Pi drill-down, alert rules → push notifications.
  - **Reachability probes** from service (bounded timeout) with cached state; never block app on
    offline Pi; show stale badge with last-seen timestamp and source (heartbeat vs probe).
  - Event feed for archive start/finish/fail, drive processed, update state; Pi WS `live_status`
    only usable live over tailnet and has no history, so service must persist events.
  - Offline Pi behaviour: queue commands, show pending state, never let archive/capture be blocked.

### 3.5 Push notifications

- No-cloud constraint means **the fleet service must own push delivery**:
  - iOS: APNs provider token (p8) held by service; app registers device token via service;
    support mutable-content notifications, Live Activities (ActivityKit push updates), critical
    alerts opt-in, category actions ("View drive", "Acknowledge").
  - Android: FCM requires Google cloud; alternatives: UnifiedPush (ntfy self-hosted, already a
    supported provider on Pi) or WebPush (VAPID) for the web app. Document tradeoff; allow
    self-hosted relay override (`SENTRY_NOTIFICATION_URL` pattern) so existing Sentry Connect
    relay can still be a provider.
  - Event preferences per user/per Pi/per event type, quiet hours, dedupe, retry with backoff,
    delivery log (Pi already has `notification_center` history shape `{events, total, limit,
    offset}` and `push_retry`), test button.
  - Service should accept Pi-originated events (webhook from Pi `notification_providers` "Webhook"
    provider or fleet heartbeat) and service-detected events (offline, update, disk, archive
    stale). Avoid duplicate alerting when both Pi and service detect.

### 3.6 OTA updates and rollouts

- Existing: per-Pi `check-update` (stable/prerelease, GitHub Releases), `update {version}`,
  `update-file` staged zip (manifest/board/checksum, **unsigned**), auto-update after archive
  with safety gates (archive reachable, Park/Sentry off), reboot, `boot_id`.
- Fleet requirements:
  - **Signed release metadata** (service can host mirror/rollout manifest with SHA-256 and
    signature; Pi already verifies checksums; add signature verification or at least pinned
    checksums from service). Note upstream license PolyForm Noncommercial — fork builds.
  - **Channels/cohorts** (stable/beta/per-Pi pin), staged rollout (% or explicit device list),
    maintenance windows (only when parked/home/archived), dependency on archive reachable,
    rollback/revert (current pre-release→stable revert exists; keep previous binary).
  - Service orchestration: queue jobs, per-Pi concurrency lock (Pi returns 409 when update
    running), poll `/api/system/update-status` / WS `update_status`, wait for `boot_id` change
    and version match, record outcome, alert on failure. Use Pi-side `update-file` for fork
    builds if not published to GitHub.
  - OS packages (`/api/system/packages`) and Wi-Fi firmware (`wifi_firmware`) should be rollout
    categories with the same audit/rollback discipline.
  - Tailscale package upgrades need the `system_packages` path and drop-in/fstab survival checks
    (`imaging-runtime.md` §5.7).

### 3.7 Config management

- Pi config is a flat `sentryusb.conf` map: `GET/PUT /api/setup/config` returns
  `{KEY:{value,active}}` and PUT writes the whole map (dangerous for partial/parallel edits; no
  optimistic concurrency). Preferences (`GET/PUT /api/config/preference`) are a JSON map keyed by
  string (typed values). Notification provider settings use optimistic concurrency
  (`expected`/`changes` → 409) and `Cache-Control: no-store`.
- Requirements:
  - **Schema/registry** of editable keys with types, validation, defaults, restart-required flags
    (wizard `validation.ts` has partial validation), per-key read/write instead of whole-map PUT
    (or ETag/If-Match optimistic concurrency); redact secrets (`SHARE_PASSWORD`, tokens, web
    password, SSH keys, BLE keys, rclone secret, notification provider secrets) in API and audit.
  - Fleet config profiles/templates (e.g. archive destination, notification providers,
    retention, timezone/units, update channel, drive padding, fleet service URL/token), apply to
    selected Pis with staged "Review & apply" semantics; show diff; restart/apply-on-restart
    state via `/api/setup/status` `apply_on_restart`.
  - Archive destination changes require re-running setup's archive configuration (backend script
    is installed by setup) — a fleet change must handle this and re-pair archive namespace (§4).
  - Backup/restore (`/api/system/backup`, `/restore`, `/backups`) envelopes contain secrets; fleet
    service should treat them as sensitive, never index/display secrets, and prefer per-Pi config
    export without keys where possible.

### 3.8 Audit

- There is **no audit log API** on the Pi today. Requirements: append-only event log (SQLite)
  in the fleet service for enrollment, token issue/revoke, config changes, OTA actions, car
  commands, archive/delete/download/export, access to footage (who viewed which drive/clip and
  when), pairing/unpairing, plus optional Pi-local log. Include actor (user/device/service),
  target Pi, action, outcome, request id, source (tailnet node/user), timestamp; never secrets or
  media content. Retention policy and export; show in app; Pi-side write actions should also be
  logged even when performed directly against the Pi.

### 3.9 Multi-tenant? and tailnet ACL assumptions

- Likely single-household fleet (1–few users, 2–N Pis/cars). Still design for **roles**:
  owner/admin (enroll, OTA, config, revoke), viewer (browse/view footage), driver (own car
  commands?) — because "multi-tenant" mostly means multiple drivers/vehicles sharing a tailnet.
  Full multi-tenant is not needed; avoid shared signing secrets across tenants.
- Tailnet assumptions to document/enforce:
  - Tailnet (Tailscale SaaS or Headscale) provides encrypted transport and device identity; the
    Pi **must not use userspace-networking or `tailscale serve/funnel`** because loopback peer =
    full auth bypass (`imaging-runtime.md` §5.5; `crates/api/src/auth.rs` comment). Direct
    connections to `http://<tailnet IP>:80` keep the real non-loopback source so cookie/token auth
    works.
  - Pi tailscaled state on `/mutable/.tailscale` (0700) via bind/noatime; `--accept-dns=false`
    because NetworkManager owns `/tmp/resolv.conf`; no DNS fight (`research/03-tailscale.md`,
    `imaging-runtime.md` §5.3); `--hostname=$SENTRYUSB_HOSTNAME`; auth keys via `file:` (never
    argv/log); disable key expiry for Pi nodes; tag nodes `tag:sentryusb` for ACL scoping.
  - ACL policy: only the fleet service, web app host, and user devices may reach Pi port 80 (and
    SSH 22 if used); Pis may reach the fleet service and the archive endpoint; Pis should not
    reach each other by default (least privilege, limits lateral movement if one Pi is
    compromised); block Funnel/public exposure.
  - Service itself must be reachable from phones over tailnet; if it terminates HTTPS, use
    Tailscale HTTPS certs or a homelab reverse proxy with proper auth; never rely on loopback
    trust there either.
  - Tailnet nodes expire/need re-auth, Headscale has separate ACLs/tags and no Funnel/auto HTTPS
    — document supported matrix; keep fleet functional with tailscale absent (LAN direct mode).

---

## 4. Archived Drive viewing UX / data flow

### 4.1 Central archive layout and index

Current archive root is the flat TeslaCam folder: `RecentClips/`, `SavedClips/<event>/`,
`SentryClips/<event>/`, `TeslaTrackMode/`, `drive-data.json`, `backups/`. For a fleet this is
insufficient (collisions, no provenance, no catalog). Required Pi-side changes:

1. **Per-Pi namespace**: write under `<root>/<pi_id>/` for every backend (configure rclone
   `RCLONE_PATH`/rsync path/NFS export subdir/SMB share subdir, or prefix in archive scripts);
   write `<pi_id>/pi.json` `{piId, name, vin?, board, createdAt, schemaVersion, timezone}` and
   `<pi_id>/drive-data.json` (or versioned `drive-data.<gen>.json` + `latest.json` pointer),
   `<pi_id>/backups/`; tolerate legacy root by adopting existing root to the first Pi explicitly.
2. **Metadata manifest**: extend `drive-data.json` (or sibling `manifest.json`/`clip-index.json`)
   with `piId`, schema version, timezone/offset, clip inventory (every camera file, event.json
   metadata, size, mtime/ETag if available, duration), drive grouping hints (`processedFiles`
   exists), tags/places/labels (include branch tables), telemetry sidecar presence. Bounded and
   deterministic; chunk per day/month for large fleets; atomic publish (unique generation +
   pointer; S3 has no rename; use ETag/If-Match or content hash).
3. **Central catalog/indexer** (fleet service): SQLite catalog (persistence preference) with
   tables `pis`, `clips(pi_id, key, category, event_dir, filename_ts_local, ts_utc, camera,
   size, etag, duration_ms, has_thumb)`, `drives` (or derive via grouper from merged routes),
   `drive_tags/places/labels`, `telemetry_sidecar`, `thumbnails`, `jobs`, `events/audit`,
   `push_devices`, `samples`. Index source: S3 `ListObjectsV2` (paginated, ETag/mtime delta) and/or
   NFS/SMB filesystem walk; prefer **push from Pi after archive** (new `FLEET_URL`/token settings +
   `COMPANION_URL`/`COMPANION_TOKEN_FILE`-style config; call a service endpoint after successful
   archive) with periodic reconciliation scan as fallback. Also allow pull from reachable Pi
   (`/api/drives`, `/api/drives/{id}/media`) to catch unarchived/new clips.
4. **Per-Pi drive metadata sync**: ingest `drive-data.json`/manifest snapshots; convert naive
   local times with the Pi's timezone/offset to UTC and keep raw filename stamps (DST ambiguity:
   `clip_index` uses local earliest); merge routes/charging/tags/places; expose delta cursor
   (`updated_since`/revision) — main's `/api/drives/data/download` has no delta and is heavy.
   Keep the Pi DB as record of truth; service stores a normalized mirror plus live overrides
   (edits from app could be pushed back to Pi via new API endpoint or stored only in service —
   decide; F3 places/labels are Pi-local today).
5. **"Archive attached" state**: per Pi show archive backend kind, streamable capability, last
   successful archive, pending uploads/queue, paired/companion status, and whether the archive
   is reachable from the service. Pi branch `/api/drives/{id}/media` exposes `archive:{kind,
   streamable}` and per-camera `streamable:false, reason: backend|config|clock`; service should
   expose a richer per-Pi `archive_status` (`none|attached|degraded|unavailable`) plus per-drive
   `footage` state: `local` (on Pi only), `archived` (in archive, streamable), `archived_pending`
   (indexing/job queued), `unarchived` (policy excludes category), `missing` (gone/deleted),
   `error` (backend can't stream).

### 4.2 Clip lookup / streaming with Range

- **Resolution**: map drive id → ordered clips via `grouper`/`clip_index` grammar; each clip has
  per-camera sources. Reuse the `DriveMedia` JSON shape (section 1.3) as the service API model,
  extended with `piId`, `key`, `thumbUrl`, `telemetryUrl`, `durationMs`, `size`, and UTC time.
  Prefer returning service-signed URLs, not raw archive keys/credentials.
- **Streaming paths**:
  - S3-compatible (Garage/S3): service signs short-TTL SigV4 GET URLs (reuse `archive_media::
    sigv4`, bind `pi_id`/key in signature, TTL 1–24 h, refresh margin 300 s using `serverNow`),
    app streams directly from tailnet endpoint with Range (AVPlayer/ExoPlayer/`hls.js` do Range).
    Native avoids browser mixed-content/CORS; still needs Tailscale on the device and endpoint
    reachability. Consider service Range proxy to hide archive endpoint/credentials and enforce
    auth/audit, at bandwidth cost.
  - NFS/SMB/rsync: service mounts the share (read-only) and serves Range HTTP (tower-http
    `ServeFile`/`ServeDir`), or falls back to the existing ffmpeg continuous-file companion
    pipeline. CIFS/NFS on mobile is not viable directly.
  - **Index-first MP4**: Tesla clips are `[ftyp][free][mdat][moov]` (moov at end). S3 presigned
    direct requires the player to fetch tail for moov; service/companion can pre-remux to
    faststart (`-c copy -movflags +faststart`, cheap) or serve patched index like
    `IndexFirstMedia`. Native players handle tail-fetch via Range but first-frame latency is
    worse; a pre-generated continuous or faststart derivative is better for scrubbing.
  - **Continuous per-drive files**: companion builds one MP4 per camera using ffmpeg concat of
    all minute clips, preserving `offset_ms` so drive timeline maps to file time; enables
    cross-minute seeking without client playlist logic; costs storage/CPU and pre-generation.
    HLS/ABR ladder (720p and lower bitrate for tailnet/mobile) is a companion roadmap item; for
    fleet service consider HLS segments per drive/camera with pre-generated or on-demand jobs.
  - **Clip-based** approach (current web `useClipPlayer`): per-clip URLs, dual buffer per camera,
    prefetch next minute 8 s early, lead camera + drift correction, drop cameras on stalls. On
    mobile, AVPlayer's `AVQueuePlayer`/`AVPlayerItem` prefetch or ExoPlayer preload; need a
    client-side state machine and URL-refresh hook (signed URLs expire mid-drive).
- **Byte sizes**: raw Tesla clips are ~tens of MB/min/camera (4 cams HW3, 6 HW4); a 1 h drive is
  GBs across cameras. Client should prefer 720p/HLS for remote viewing, single/lead camera by
  default, lazy tiles, and allow original download separately.

### 4.3 Thumbnails / waveforms

- Existing archive contains `event.json` and `thumb.png` only for Saved/Sentry event folders.
  No thumbnails for RecentClips/TrackMode, no thumbnail API. Companion roadmap lists thumbnails.
- Requirements: generate first/mid-frame JPEG/WebP thumbnails at ingest (ffmpeg) or Pi-side
  (cheaper on service), cache keyed `(pi_id, key, size, etag)`; serve via service signed URL or
  authenticated endpoint; use for drive list cards, clip strip, scrubber preview (sprite sheet
  or per-second frame index for hover/scrub, like a video storyboard). Event `thumb.png` can be
  reused when present.
- **Waveforms**: Tesla dashcam clips are video-only (no audio track; companion explicitly maps
  `0:v:0` and strips audio for 720p). There is no waveform to draw; the equivalent "activity
  strip" is speed/telemetry trace and FSD bands on the scrubber, plus thumbnails. If future
  audio exists, waveform via ffmpeg `showwavespic`/peaks JSON; out of scope now.

### 4.4 Telemetry / FSD overlay, maps, chapters

- **Telemetry source**: Pi extracts SEI per clip on demand; archived clips cannot call
  `/api/clips/telemetry`. Service must extract once at ingest (or on demand in a worker) reusing
  `crates/drives/src/{extract.rs, mp4_samples.rs}` logic (share as Rust crate) → sidecar keyed
  `(pi_id, clip_key, camera, etag/size)` with the exact `frames` schema (`t` presentation time
  relative to clip, `lat,lng,speed_mps,gear,autopilot,accel_pos,flags,accel_mps2_x/y,
  steering_angle_deg`) plus `duration_sec`, `has_gps`, `has_autopilot`; serve by clip key, cache
  immutable. Fallback to drive-level `points`/`fsdStates` from metadata for map/scrubber before
  sidecar ready; handle missing SEI (older cars/parked clips) gracefully (hide overlay).
- **Drive timeline**: reuse F10 model — one millisecond timeline over raw drive clock ± pad,
  chapters from start/end, FSD transitions, max speed; speed/gear/blinkers/brake/accel/steering
  overlay synced to frame time; AP/FSD state. In service API expose same `points`, `fsdStates`,
  `gear`, speeds, `clip_spans_ms`.
- **Map routes**: drive `points` are `[lat,lng,timeMs speedMps]`; map route line + start/end
  markers + moving pulse on raw clock; optional BLE place names/geofence (home/Away Mode config
  has lat/lon/radius). Web uses Leaflet + MapLibre GL with tiles from `https://tiles.sentryusb.com`
  (third-party Cloudflare-hosted; privacy disclosure). Native app should use MapLibre Native
  (iOS/Android) with configurable/self-hosted tile source (e.g. homelab-protomaps/tiles) to keep
  no-cloud promise; offline tile cache for cached drives; render routes from GeoJSON. Do not
  silently call Sentry Six tile server in a private fleet app.
- **Places/labels**: F3 branch adds saved places (name+point+radius), per-drive label overrides,
  multi-tag filters; include in service catalog and app UI if accepted; they are Pi-local today.

### 4.5 Offline caching, background sync, large media, states

- **Offline**: cache fleet inventory, Pi status snapshots, drive summaries/routes, thumbnails,
  telemetry sidecars, and optionally media per clip/drive in app-scoped storage (LRU with size
  budget, user "keep offline" pin). Because drive/telemetry JSON is small relative to video,
  cache metadata aggressively; video only on demand/pin. Allow viewing cached archived drives
  while service/tailnet unreachable with clear "offline / last synced" state.
- **Background sync**: iOS `BGTaskScheduler`/background `URLSession` (download tasks for pinned
  media) + APNs silent push (optional); Android WorkManager + foreground service for large
  downloads; sync metadata via delta cursor/ETag; refresh signed URLs on foreground and before
  expiry; retry with backoff; handle app suspension/kill mid-job and resume via persistent job
  state in service.
- **Large media**: stream with Range, never buffer whole files; tile/camera laziness; default
  lead single camera or small grid; adaptive bitrate/HLS for mobile; prefetch next minute/clip;
  server cache (companion LRU style) with per-Pi quotas; avoid service becoming the egress
  bottleneck for multi-camera HD; support HEAD/size checks and `Content-Range`/416; handle
  expired signatures with transparent retry; support HTTP/2/3 multiplexing (AVPlayer/OkHttp) to
  avoid 6-connection HTTP/1.1 limits.
- **Playback states** (model per camera/clip): `local` / `archived` (playable) / `archived`
  `streamable:false` with reason (`backend|config|clock`) / `pending` (archive/index/job
  queued) / `missing` / `unarchived` / `error` (network/signature). Show notices in tiles
  ("On Pi", "Archived", "Archive can't stream", "Not on Pi or archive"); allow "try Pi" fallback
  when Pi reachable; show archive attached status per Pi; show URL-expiry refresh transparently.
- **Time/scale**: display drive times in Pi-local timezone with UTC stored separately; handle
  multi-timezone fleet; paginate/search drives server-side; clip keys should be stable across
  archive/index scans (category/event/filename) and tolerate retention deletion.

---

## 5. Native app architecture options, backend changes, roadmap

### 5.1 Architecture options

| Option | Description | Pros | Cons |
|---|---|---|---|
| **A. Native clients + shared OpenAPI model** | SwiftUI (iOS/iPadOS/macOS?) + Kotlin/Compose (Android), each talks to the fleet service's versioned HTTP API; generate clients from OpenAPI; share only the spec and test fixtures | Best platform polish (AVPlayer/ActivityKit/Widgets/background, ExoPlayer/Media3/WorkManager), simplest debugging, independent release cadence; server owns all index/telemetry/signing logic | Two UI/playback state machines to build/test; API contract discipline required (repo has no OpenAPI today; write one for the new service) |
| **B. KMP shared core + native UI** | Kotlin Multiplatform module (Ktor client, serialization, repository, sync, playback clock/state, caching) consumed by Compose Android and SwiftUI iOS (via KMP XCFramework); platform-specific video/map/push adapters | Shared business logic/sync/state; idiomatic UI; good tooling (KMP wizard, SKIE); avoids Rust FFI build complexity in Xcode; can generate models from OpenAPI | KMP/Swift interop rough edges (suspend, flow, concurrency), binary size; still need native video/map/push glue; team must know Kotlin; iOS build chain impact |
| **C. Rust core + thin native/Web UIs** | Reuse repo Rust crates (grouper, clip_index grammar, SEI extract, mp4_samples, archive_media keys, SigV4) in a `fleet-core` crate exposed via UniFFI (iOS Swift Package + Android AAR/JNI) to SwiftUI/Compose (and maybe a CLI/desktop) | Maximum logic reuse with Pi/service Rust, one parser/telemetry/signing implementation, deterministic and fast; aligns with service written in Rust; open-source-friendly | Heaviest build/packaging (cross-compile aarch64/x86_64/sim, XCFramework, NDK), FFI debugging, Swift concurrency bridging, binary size, team ramp; less natural for UI state |
| **D. Web-first PWA (+ optional native wrapper)** | Extend React/Vite or new app (Next/SvelteKit) with service API; Service Worker cache/offline; `hls.js`/video element; MapLibre; installable PWA; optional Capacitor shell for push/background | Fastest to build; reuses existing web viewer UX (useClipPlayer, CameraMatrix, telemetry overlay, F2/F10 components); one codebase desktop/mobile; easy local dev | Web video/memory limits, no reliable background sync/Live Activities/native push on iOS, ATS/Tailscale/battery constraints, Safari codec/range quirks, less "beautiful native" feel, background downloads hard |
| **E. Native shell around shared Web UI** | Capacitor/React Native WebView for most screens + native player for video | Reuses web UI, native push/shell | Worst of both for playback/performance; not recommended for a video-first app |

**Recommendation**: **Fleet service in Rust (axum, like companion) + SQLite + OpenAPI 3.1 spec**;
**native clients with Option B (KMP shared core) or A**, choosing between them by whether the
team wants one shared sync/cache/state layer. For a single developer/agent-driven build, **A
(native + generated client from a tight OpenAPI) is lower risk to start**, with a small shared
"playback clock/segment scheduler" library per platform; if logic grows, factor a KMP core (B).
Use **Rust only on the backend** initially; share `crates/drives` parsers by making the service
depend on them (or copy proven algorithms) rather than embedding Rust in the app. The Web app
should be **React 19/Vite** (matching the Pi SPA so components/UX patterns can be ported) served
by the service, with native clients sharing the same API. Reconsider Option C if telemetry
sidecar/grouper logic must be identical offline on-device; it is the best long-term single-source
option.

**Performance/beauty opportunities**:
- Native players: AVPlayer/AVPlayerItem video composition or synchronized `AVPlayer` instances
  for camera matrix; Metal-backed overlays; ExoPlayer/Media3 with preload and surface pooling;
  HLS/LL-HLS for fast seek/start; index-first/faststart derivatives and per-drive continuous
  files; sprite-sheet scrub previews.
- Design: unified timeline (F10), chapter ticks, map + camera + telemetry all on one clock;
  Live Activities/Dynamic Island for archiving progress and "archive ready"; widgets for fleet
  status; CarPlay/Android Auto read-only drive status (no video while driving); haptics on
  scrub; SwiftUI/Compose adaptive layouts (iPhone/iPad/landscape/desktop); MapLibre vector maps
  with route glow/pulse; offline-first instant lists; QR pairing flow mirroring notifications
  pairing; dark theme consistent with Sentry USB web.
- Service: pre-generate continuous media after archive ("pull-on-complete"), cache thumbnails/
  telemetry; incremental S3 scan; prioritized job queue (recent drives first); per-Pi bandwidth
  controls; HLS/ABR ladder and optional 6-camera mosaic (companion roadmap) for weak tailnet links.

### 5.2 Backend changes required

**Pi firmware (fork or upstreamable PRs)**:
1. Rebase/port branch work into fork main: `archive_media`, `drive_media.rs`,
   `clip_index` + padding, `companion.rs` proxy, `setup_rclone_s3.rs` + `api_tokens.rs` (expanded
   scopes), drive downloads, F10 web pieces (optional).
2. **Stable `PI_ID`** config + include in archive root namespace, `pi.json`, `drive-data.json`
   (`piId`, schema, timezone, clip manifest/durations/thumb info). Migrate existing root.
3. **Fleet settings** (`FLEET_URL`, `FLEET_TOKEN_FILE` 0600, `FLEET_ENABLED`, similar to
   companion config) and outbound calls: enrollment/pairing, heartbeat/status push, archive
   completion + manifest/catalog notification, optional telemetry sidecar upload or service pull,
   command poll/WS for OTA/config; all best-effort, never block archive/boot, strict timeouts,
   no secrets in logs/backups/diagnostics.
4. **Pi-side media/auth support**: bearer tokens scoped to read-only drives/media/status (if app
   falls back direct to Pi); add `/api/drives/{id}/media` to main; optionally a fleet-aware
   `/api/fleet/*`; fix loopback/Serve hazard if tailscale serve is ever offered; ensure
   `COMPANION_TOKEN`/fleet signing secrets separate; CORS not needed for native, keep restricted.
5. **Metadata API**: delta/revision export (clip inventory + drive/route updates), push edits
   (places/labels/tags) from service to Pi or keep service-side; include branch tables.
6. **Signed updates** (or service-pinned checksums) and OTA channel/rollback support; expose
   update channel/version in status; keep auto-update gates.
7. **Thumbnail/telemetry generation** either Pi-side at archive (reuse crates, cheap on Pi CPU?
   Pi Zero slower) or service-side; if service-side, ensure archive originals accessible and
   Pi can be offline.

**Central fleet service / indexer (new, tailnet-hosted)**:
1. **Core**: Rust axum + SQLite (catalog/events/audit/push/samples) + object-store/NFS clients;
   reuse companion ffmpeg/continuous media, HMAC signing, config patterns; per-Pi records, not
   single `PI_URL`.
2. **APIs** (versioned, OpenAPI): `/v1/fleet/status`, `/v1/pis` (CRUD/enroll/revoke), `/v1/pis/{id}`
   (status/health/config/update), `/v1/pis/{id}/drives[/{driveId}]`, `/v1/pis/{id}/drives/{driveId}/
   media` (DriveMedia + signed URLs), `/v1/.../telemetry`, `/v1/.../thumbnail`, `/v1/media/...`
   range proxy/HMAC-signed, `/v1/jobs` (media/transcode/index), `/v1/events`, `/v1/notifications`,
   `/v1/push/devices`, `/v1/audit`, `/v1/config/templates`, `/v1/ota/rollouts`, `/v1/enroll/...`.
   Bearer auth for app/Pi with scopes; HMAC/presign short TTL; CORS only for web app origin (not
   `Any` for APIs).
3. **Indexer/metadata sync**: S3 ListObjectsV2/fs watch, manifest ingest, drive grouper, clip
   inventory, telemetry/thumbnail workers, duration probing, dedup/retention/verification; handle
   Pi offline (use last-known manifest, mark stale) and archive blips (retry/circuit breaker).
4. **Media delivery**: S3 presign (or range proxy), NFS/SMB range server, continuous file
   pre-generation/cache (LRU), HLS/ABR optional, index-first/faststart derivatives, 720p profile.
5. **Fleet ops**: health time-series + alert rules, push fan-out (APNs/FCM/UnifiedPush/WebPush),
   config schema/validation/apply, OTA rollout coordinator with safety windows and verification,
   audit log, metrics/observability, backup of service DB.
6. **Discovery/enrollment**: optional Tailscale API/MagicDNS awareness; otherwise Pi-initiated
   heartbeat. Multi-user roles; per-device revocation; no cloud dependency (self-hosted in
   homelab next to Garage; Headscale compatible).

### 5.3 Phased roadmap

- **Phase 0 — Consolidate fork**: port/rebase branch work into `sentry-usb-fleet` (or submodules):
  `archive_media`, `drive_media`, `clip_index`/padding, `companion` proxy, S3 wizard, API token
  scope; add tests; decide upstream vs private fork (features repo Phase 0 pending). Verify on
  hardware only with Jacob's OK.
- **Phase 1 — Central catalog + namespace (Web)**: Pi `PI_ID` namespace + manifest +
  archive-complete push; fleet service (indexer/catalog/DriveMedia API/S3 presign/Range
  proxy/telemetry sidecar/thumbnails) + web app (fleet list, Pi select, drives, archived playback
  reusing web viewer patterns). Works with Pi offline for archived drives. Add health heartbeat +
  archive-attached state; basic auth (service token/SSO) + audit.
- **Phase 2 — Native viewer (iOS SwiftUI + Android Compose)**: fleet list/status, drives, unified
  timeline + camera matrix, archived + local sources via service API, telemetry/FSD overlay, map
  routes, thumbnails/chapters, signed URL refresh, offline metadata cache, download/export;
  APNs/FCM push for service/Pi events; enrollment QR/pairing; per-device tokens.
- **Phase 3 — Fleet management**: health time-series/alerting, OTA channels/staged rollouts with
  signature/checksum verification and safe-window gates, config schema + templates + diff/apply,
  backup/restore awareness, audit log UI, roles/revocation, Tailscale/tailnet status surfacing.
- **Phase 4 — Scale & polish**: continuous per-drive pre-generation and HLS/ABR ladder, 2×3
  mosaic, sprite scrub previews, offline pinned downloads/background sync, Live
  Activities/widgets/CarPlay, map tile self-hosting + offline maps, multi-timezone search/analytics,
  retention/verification, self-hosted push relay (UnifiedPush/ntfy) and Headscale validation.

---

## 6. Security / privacy constraints

- **Tailnet is transport, not auth.** Tailscale ACLs should restrict port 80/22 to the fleet
  service/users; the Pi's own auth/token layer remains required. Use kernel TUN (peer sees real
  100.x source); **never** `tailscale serve`/`funnel` or userspace-networking to the Pi's
  `127.0.0.1:80` until loopback trust is reworked — those make every tailnet request look
  loopback and bypass web login, `/TeslaCam`, `/fs`, and setup endpoints (`imaging-runtime.md`
  §5.5; `crates/api/src/auth.rs` comment). If Serve is desired later, add a proxy-trust token/
  header or separate listener, and test with non-loopback source.
- **Tailscale operational constraints** on the Pi (read-only root): state dir `/mutable/.tailscale`
  (0700, bind/noatime), `--accept-dns=false` (NetworkManager owns `/tmp/resolv.conf`), no auth
  key in config/argv/logs (use `file:` and delete), hostname alignment, key expiry disabled,
  tags via tailnet policy, no subnet router/exit node by default, failure must not block boot/
  archive/gadget, OTA/runtime-patch survival; document Headscale differences (no Funnel/auto
  HTTPS certs, own DERP/ACLs).
- **HTTP/ATS and cleartext**: Pi API is plain HTTP on `[::]:80`; cookie has no `Secure`; no
  HSTS/CSP headers. iOS App Transport Security needs `NSAllowsLocalNetworking`/exception for
  `*.ts.net`/100.64.0.0/10 or use HTTPS on the fleet service and never talk cleartext to
  archive/Pi from the native app when avoidable. Android needs `network_security_config`
  cleartext allowlist for tailnet domains/IPs (or use HTTPS). Web app served over HTTPS cannot
  load `http://` media (mixed content) — service should terminate TLS (Tailscale certs or
  homelab reverse proxy) and serve media through its own HTTPS origin; S3 direct HTTP (Garage
  tailnet endpoint `http://100.64.0.12:3900`) is blocked in HTTPS pages and needs either HTTPS
  endpoint/proxy or native client only. `tiles.sentryusb.com` is external; self-host tiles for
  privacy.
- **Credentials/secrets**: never ship long-lived S3/NAS/archive credentials in the app; service
  holds them (vault/env), brokers short-TTL signed URLs/HMAC media URLs; separate signing secret
  from bearer tokens; never place tokens in `sentryusb.conf` (admin-readable, whole-map PUT;
  use `/root/.sentryusb/*` 0600 files bind-mounted from `/mutable`); redact secrets from logs,
  diagnostics, backups, audit, push payloads; TLS only for tokens outside tailnet (API tokens
  currently cross LAN cleartext — scope them narrowly and document).
- **Loopback auth trust**: any local process on the Pi has full API access (loopback bypass) and
  the BLE daemon relies on it; fleet service/agent on the Pi must be treated as root-equivalent
  and not exposed to other tailnet peers; don't proxy app requests to Pi loopback without the
  same auth; setup endpoints are open pre-setup and `/api/status` is public (SSID/IP/device
  suffix) — don't rely on them for secrets; restrict `/api/terminal`, setup, config PUT, update,
  file/delete/format endpoints from mobile/fleet tokens.
- **Per-device revocation and identity**: per-Pi tokens with ids/hashes/last-used (mirror
  `susb_`/`sut_` patterns), revoke endpoints on service and Pi, re-pair on reflash; short pairing
  code expiry/single-use/rate limit; service session tokens revocable; BLE claim PIN; no shared
  global bearer across Pis; rotate signing keys; audit every issue/revoke.
- **Privacy / no cloud dependency**: keep drive/video/telemetry/thumbnails on tailnet/homelab;
  avoid Sentry Six notification/cloud endpoints by default (self-hosted service; if Sentry
  Connect relay or Sentry Cloud is optionally used, disclose and keep it opt-in — existing
  `SENTRY_NOTIFICATION_URL` override supports a self-hosted relay); no analytics/crash reporters
  without opt-in; map tiles self-hosted/offline; thumbnails/frames are sensitive (homes/people);
  push payloads should be minimal summaries (no clip content/locations) and encrypted at rest;
  retention/deletion policy for clips, sidecars, audit, samples; support local-only mode without
  tailnet (LAN direct) and per-user data separation (drivers shouldn't necessarily see all
  family trips — role/vehicle scoping).
- **Licensing**: upstream Sentry-USB-Rusty is PolyForm Noncommercial 1.0.0 with CLA; fork
  changes must respect that (and MIT-derived scripts in NOTICE); `sentryusb-companion` is MIT;
  Imager fork is Apache-2.0 + SentryUSB notices/trademark text.

---

## 7. Gap matrix (quick)

| Need | Today | Required |
|---|---|---|
| Multi-Pi inventory/enrollment | none (per-Pi web login; open HA info) | `pi_id`, pairing code/token, fleet service registry, roles |
| Archive namespace/catalog | flat root, overwriting `drive-data.json` | per-Pi prefix + manifest + SQLite catalog/indexer |
| Archived playback | local-only `/TeslaCam`; branch S3 presign; companion continuous files per drive | service DriveMedia API, presign/proxy Range, index-first/faststart, continuous/HLS |
| Archived telemetry | `/api/clips/telemetry` local-only, uncached | sidecar extraction at ingest, keyed by clip ETag, cached |
| Thumbnails/scrub previews | only `thumb.png` in event folders | worker-generated thumbs + sprite previews |
| Map routes | Leaflet/MapLibre + external tiles | native MapLibre/self-hosted tiles + offline cache |
| Pi offline viewing | impossible (Pi required to sign/resolve) | service-owned index/catalog + media URLs |
| Auth | cookie 24 h, loopback bypass, narrow `sut_` tokens, HA `susb_` keys, notification/cloud pairing | service auth + scoped per-Pi/app tokens, revocation, audit |
| Push | Pi → notifications.sentry-six.com (APNs/FCM), live activity | self-hosted service push (APNs/FCM/UnifiedPush/WebPush), preferences, delivery log |
| Health/history | point-in-time `/api/status`, WS live_status no replay | time-series store, alerting, event feed |
| OTA rollout | per-Pi check/update, unsigned zip, auto after archive | signed metadata, cohorts/windows, status/rollback, audit |
| Config mgmt | whole-map config PUT, prefs JSON, secret redaction limited | schema/validation, per-key/ETag, templates/diff, secret-safe |
| Offline/native UX | none (web per Pi) | metadata cache, background sync, pinned downloads, states |
| Tailnet | no tailscale in repo yet; loopback/Serve hazard | approved provisioning path, ACL/tag policy, no Serve/Funnel |
| Discovery | mDNS/`sentryusb.local`, HA open info | MagicDNS/peer list + Pi heartbeat to service |

## 8. Key source references

- `sentryusb-companion`: `README.md`; `src/{lib.rs,config.rs,auth.rs,media.rs,pi.rs,state.rs,
  main.rs}`; `tests/media_end_to_end.rs`; `Dockerfile`; `docker-compose.yml`; git `c56b12b`.
- `Sentry-USB-Rusty` branches: `feat/companion-pi-api:crates/api/src/companion.rs`;
  `feat/companion-player:web/src/{api/companion.ts,hooks/useCompanionPlayback.ts,components/drives/
  CompanionPlayer.tsx,types/media.ts}`; `feat/f2-drive-media-api` & `feat/f1-archived-playback`:
  `crates/api/src/drive_media.rs`, `crates/archive_media/src/*`; `feat/clip-index` &
  `feat/drive-media-padding`: `crates/drives/src/clip_index.rs`; `feat/drive-downloads:
  crates/api/src/drive_download.rs`; `feat/f4-api-tokens:crates/api/src/api_tokens.rs`;
  `feat/f1-archive-media-signer:crates/api/src/setup_rclone_s3.rs`.
- Worktrees: `Sentry-USB-Rusty-wt/{CPPI,CPWEB,CPWEB2,PLAY,INT,D,DL,E,F,F8a,F8b,F8c,...}` (see map
  above).
- `sentryusb-features`: `PLAN.md`, `DECISIONS.md`, `AGENTS.md`; branch
  `docs/f10-drive-experience-design` → `IMPL.md`, `designs/F10-drive-experience.md`,
  `research/{03-tailscale.md,01-pi-recon.md,13-upstream-review-v2026.50.4.md}`, `research/prs/*`.
- `sentry-usb-fleet`: `wiki/{Notifications,Sentry-Cloud,Privacy,Home-Assistant,Archive-Methods,
  Drives,Updates,Tesla-BLE-Telemetry,Settings,Setup-Wizard-Guide}.md`;
  `docs/fleet/research/{api-surface.md,archive-media.md,imaging-runtime.md,setup-wizard.md}`;
  `crates/api/src/{auth.rs,notifications.rs,clips.rs,drives_handler.rs,files.rs,teslacam_media.rs,
  integration/keys.rs,integration/reading.rs}`; `crates/notify/src/sentry_connect.rs`;
  `crates/api/src/push_retry.rs`; `crates/api/src/notification_center.rs`;
  `web/src/hooks/{useClipPlayer.ts,useTelemetry.ts}`, `web/src/components/viewer/*`,
  `web/src/lib/{playbackClock.ts,streamHealth.ts,viewerEngine.ts}`,
  `web/src/components/settings/areas/notifications/*`.
- `sentryusb-imager`: `README.md`; `src/{sentryusb_seed.h,sentryusb_seed.cpp,imagewriter.cpp
  :4616-4707,downloadthread.cpp:2210,3198-3224,config.h}`, `src/test/sentryusb_seed_test.cpp`,
  git log (`a845b604`, `f540f6f5`, `77d2c952`, `d5a50c78`). Seed contract: `sentryusb.conf` (full
  spec defaults + overrides: hostname/SSH user/SSID+WIFIPASS, `BBU_ENABLED`, `RTC_TYPE`,
  `FANHAT_ENABLED`, `TOUCHLCD_ENABLED`, `SYSTEM_TEMPERATURE_UNIT`; generated 16-char
  `WEB_PASSWORD` shown on done screen) plus empty `SENTRYUSB_SETUP_AUTOSTART` marker in boot
  partition FAT; no fleet/archive/notification/token fields in seed today (archive/notifications
  still configured in wizard or settings).

*End of report.*
