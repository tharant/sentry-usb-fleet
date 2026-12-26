# SentryUSB-Fleet — architecture and delivery plan

Date: 2026-12-26
Status: proposal for review
Companion documents: [API.md](API.md), [NATIVE-APPS.md](NATIVE-APPS.md), [WEB-APP.md](WEB-APP.md), [DECISIONS.md](DECISIONS.md)

## 1. Goal and assumptions

Build a robust, performant, beautiful companion experience for a fleet of Sentry USB Raspberry Pis:

- A **native app for iOS and Android** and a **fleet web app** to manage every Pi on one tailnet.
- Every fleet member archives to the **same central, tailnet-accessible archive**.
- The user can open **any Pi's archived Drives and associated footage from inside the apps**, with the Pi offline, as long as the device is on the tailnet and the archive is attached.
- Live/local Pi data (status, unarchived clips, controls) is a bonus, not a prerequisite for archived viewing.
- Self-hosted and tailnet-first: no mandatory Sentry Six cloud service; map tiles, push relay, and search stay under our control where practical.

Non-goals for the first release: changing the car-facing USB gadget/archive capture behaviour, replacing the Pi's per-device web UI, commercial multi-tenant SaaS hosting, and video/telemetry in a third-party cloud.

## 2. What was done in this fork

- Created a separate GitHub fork `tharant/sentry-usb-fleet` from upstream `Sentry-Six/Sentry-USB-Rusty` main (`9b1a3f9`) and cloned it at `personal/sentry-usb-fleet`.
- Branch `feat/tailscale-support` adds:
  - Config keys and validation: `TAILSCALE_ENABLED`, `TAILSCALE_HOSTNAME`, `TAILSCALE_LOGIN_SERVER`, `TAILSCALE_ADVERTISE_TAGS`, `TAILSCALE_ACCEPT_ROUTES`, `TAILSCALE_ACCEPT_DNS`, and one-time `TAILSCALE_AUTH_KEY` (staged, never persisted in `sentryusb.conf`).
  - Setup runner phase (`crates/setup/src/tailscale.rs`): installs Tailscale from the official Debian/Raspbian repo for the detected release/arch, keeps state on `/mutable/.tailscale` bind-mounted to `/var/lib/tailscale` (with tmpfs cache and systemd ordering), enables `tailscaled`, joins with a one-time key via `--auth-key=file:<0600 temp>`, or starts browser sign-in.
  - API (`crates/api/src/tailscale.rs`): `GET /api/tailscale/status`, `POST /api/tailscale/connect`, `/disconnect`, `/logout`, `/clear-key`; WS broadcasts `tailscale_status`.
  - Web UI: Tailscale fields in the wizard Network step, Review masking, Network & Remote Access settings group with live connection status/actions, validation and tests; wiki page `wiki/Tailscale.md`.
- This plan and the research under `docs/fleet/research/` are separate from the existing custom fork and worktrees. Nothing from the existing fork was copied in.

### Tailscale decisions that shape the fleet design

- **No Tailscale Serve/Funnel to the Pi for now.** The Pi trusts loopback unconditionally for `/api/*` and media (`crates/api/src/auth.rs`). Proxying `127.0.0.1:80` would make every tailnet caller look local and bypass the web login. Fleet apps should reach the Pi directly at its tailnet IP/MagicDNS name only where its own auth still applies; archived viewing goes through the fleet service.
- **MagicDNS is off by default on the Pi** (`--accept-dns=false`) because Sentry USB manages `/etc/resolv.conf` through NetworkManager; the setting is available when the Pi must resolve tailnet names (for example an archive hostname only known to MagicDNS).
- **State stays on `/mutable/.tailscale` (0700)**; auth/enrollment keys are consumed and deleted, never written to backups/config.
- **Tailnet is transport, not application auth.** Use ACLs (tag Pis `tag:sentryusb`), separate per-Pi and per-user credentials at the service, and HTTPS at the service.

## 3. What exists today and what is missing

### 3.1 Pi API (summary)

Full inventory and exact shapes are in `research/api-surface.md`.

- One plain-HTTP axum server on port 80; React SPA embedded; ~180 routes; no `/api/v1` versioning, no OpenAPI, mixed snake_case/camelCase and timestamp formats.
- Auth: optional single web login (`WEB_USERNAME`/`WEB_PASSWORD`, off if either is blank) issuing a 24 h `sentryusb_session` cookie (`HttpOnly`, `SameSite=Strict`, no `Secure`), plus unconditional loopback trust. Only Home Assistant has a scoped bearer key (`susb_`, read-only `/api/integration/*`). Notification and Sentry Cloud pairing use 6-char/6-digit codes and external backends.
- Live updates: one `/api/ws` broadcast bus (`{type,data}`), no subscriptions/replay/event IDs; `live_status` pushes `{status,drive,car}` on connect/change/heartbeat.
- Local media: `/TeslaCam/*` and `/fs/*` (Range-capable, index-first MP4 rewrite, cookie-gated); `/api/clips` lists local clips only; `/api/clips/telemetry` parses local MP4 SEI per request; `/api/files/download` has no Range and excludes `/mnt/archive`; `/api/snapshots` lists/deletes only.
- Drives: `/backingfiles/drive-data.db` SQLite on the Pi; drives computed by `grouper.rs`; `/api/drives`, `/api/drives/{id}`, `/api/drives/clip-ids` (ETag), `/api/drives/data/download|upload|export-for-sync`; `drive-data.json` exported to the archive after a successful archive, but with no Pi id and no clip inventory.
- Status/updates: `/api/status` point-in-time snapshot; `/api/system/health-check`, `/api/storage/health`, `/api/diagnostics`; OTA via GitHub releases or uploaded zip (`update-file`), unsigned metadata; `/api/system/packages` for apt upgrades; no time-series history, no fleet/rollout API, no audit API.
- Mobile path that exists: BLE GATT proxy to the local API (claim PIN), web session cookie, Home Assistant key, Sentry Connect push relay, Sentry Cloud history pairing.

### 3.2 Archive and archived media

Details are in `research/archive-media.md`.

- All backends (CIFS/SMB, NFS, rsync, rclone) write the same root-relative tree: `RecentClips/`, `SavedClips/<event>/`, `SentryClips/<event>/`, `TeslaTrackMode/`, `drive-data.json`, `backups/`, with no `TeslaCam/` wrapper and **no per-Pi namespace**. Multiple Pis to one root overwrite `drive-data.json`/`backups/` and can collide in the clip tree.
- Archive loop uses `rclone move` / `rsync --remove-source-files`, so local clips disappear after archiving; the Pi never prunes the archive.
- Archived playback is absent on main. Unmerged branch work exists: `archive_media` crate (S3 target from rclone config + offline SigV4 presign), `GET /api/drives/{id}/media` (`local|archived|unstreamable|gone` camera states, `?pad=`), drive downloads, `clip_index` (local-only), companion proxy on the Pi, and `sentryusb-companion` (MIT, single-Pi Rust/axum service that builds continuous per-camera MP4s with ffmpeg and serves HMAC-signed Range URLs).
- Missing for a fleet: per-Pi archive prefix and manifest, archive catalog/indexer, archived telemetry sidecars, thumbnails/scrub previews, Pi-independent playback (branch presigning/companion still needs the Pi), archive-agnostic streaming (S3/CIFS/NFS/rsync), fleet auth, and retention/verification.

### 3.3 Setup/imaging/runtime constraints

Details are in `research/imaging-runtime.md`.

- Image is built from a recent Pi OS Lite (64-bit, Trixie-era), runs `install-pi.sh`, and relies on the idempotent Rust setup runner; no seed config is baked into the imager.
- After setup the root filesystem is read-only; `/mutable` (ext4, ~300 MiB) persists runtime state and `/backingfiles` (XFS) holds footage images. Runtime root writes go through `WritableRoot` (flock + remount/restore). Persistent runtime data follows `/mutable/.<name>` bind-mount patterns (`/mutable/.bluetooth`, `/mutable/.sentryusb`).
- OTA swaps `/opt/sentryusb` binaries and refreshes runtime patches; OS packages are upgraded through `system_packages.rs` (lists on `/backingfiles`, requires restart); updates are not cryptographically signed.
- A Pi fleet agent/service that writes runtime state must put state on `/mutable` (0600 dirs/files; tokens outside `sentryusb.conf`), must not block boot/archive/gadget, and must survive root read-only.

## 4. Sentry-Manager: verdict

Full report: `research/sentry-manager.md`.

- **What it is:** `Sentry-Six/Sentry-Manager` (fork of `skittles-fivem/Sentry-Manager`), very active two-month-old Rust/axum single-container app (~168k LOC `lean/`), SQLite `manager.db`, 203 unversioned API routes, 1,564 tests, vanilla JS UI + Sentry Studio renderer, 2 GitHub stars, issues disabled.
- **What it does well:** NAS archive consumer for one household; multiple vehicles on SMB3 shares/folders; archive scanner/catalog; synced six-camera archived viewer with SEI telemetry (H.264/HEVC/AV1), `drive-data.json` support, map, scrub previews, thumbnails, Range media, recycle bin/policies; accounts + TOTP 2FA + CSRF/CSP/HTTPS; health checks/alerts; Home Assistant MQTT; read-only Sentry USB tab reading `.sentryusb/{device-status,archive-status}.json`; strong CAN Bridge device upload/auth protocol (per-device bearer, first-use binding, pinned TLS, resumable SHA-256 chunks, signed audit chain).
- **What it lacks for our fleet:** any Pi identity/enrollment/heartbeat/revocation/reachability, OTA/config control, phone/browser push, OIDC/Tailscale identity, scoped API tokens for apps, audit DB, S3/object-store archive, per-`pi_id` namespace, tailnet discovery, HLS/continuous media. It never talks to a Pi; archive is SMB3/folder-only and refuses duplicate/nested shares.
- **License:** current `lean/` Rust and `web/` are PolyForm Noncommercial 1.0.0 with `Required Notice: Copyright 2025-2026 Jhoan Romero` (despite `lean/Cargo.toml` saying MIT). Only code up to commit `0688e30` (2026-11-13) and `src/` (Sentry Studio) are MIT. Our fork is also PolyForm NC, so noncommercial reuse is possible with notices, but **our confirmed stance is private-use-only for now: copy no Sentry-Manager code/assets at all (even MIT files); reimplement from contracts/descriptions clean-room** so the eventual FOSS license stays open.

**Decision:** Do **not** fork Sentry-Manager as the fleet web app base. Use it as reference prior art and a donor of proven patterns/protocols, and reimplement in our own stack:

1. Archive catalog/scanner schema ideas (`catalog_files` keyed by `(pi_id, key)`, light folder-mtime rescan, unsettled window, day index, codec/duration cache).
2. `drive-data.json` streaming tokenizer/grouping (bounded memory for large files), Park split, FSD stats.
3. SEI telemetry readers (H.264/HEVC/AV1) and thumbnail/scrub-preview generation behavior.
4. Sentry USB share-file contract (`.sentryusb/device-status.json`, `archive-status.json`, `car-files.tsv`) and coexistence rules (never delete `drive-data.json`/`.sentryusb`, derivatives outside originals, checksum manifest if rewriting).
5. CAN Bridge-style Pi→fleet channel (one-time code enrollment, per-Pi token hashed at rest, signed manifests with TOFU key pin, resumable chunks, rate limits, tombstones).
6. Account/security UX (scrypt, `__Host-` cookie, CSRF/Origin, re-confirm, TOTP/recovery, bans, proxy/tailnet range logic, CSP) plus our additions (OIDC/Tailscale identity, scoped tokens, per-Pi roles, audit DB).
7. Notifications condition/dedupe/hysteresis model, extended with self-hosted push (Android UnifiedPush/ntfy, iOS direct APNs from our service, Web Push VAPID).
8. Viewer/UX behavior as the quality bar (synced six cameras, lead clock/drift correction, telemetry overlay, day/drive lists, scrub previews, Sentry USB status line, watch-only/roles, 24 h clock, mobile frame stepping).
9. Deployment checklist for if the service mounts NFS/SMB (unprivileged app, caps dropped, no-new-privileges, PUID/PGID, TLS/proxy modes). Prefer writing our own Dockerfile/compose; current HEAD files are PolyForm.

Do not take any code/assets from it (confirmed private-use clean-room stance): no legacy 203-route API/frozen contract, converter/encoder/CAN-DBC/UI-pack subsystems, SMB-only archive model, cookie-only user auth, or copied files from either the current PolyForm tree or the older MIT snapshot.

## 5. Target architecture

```
                    ┌───────────────────────────── Tailnet ─────────────────────────────┐
                    │                                                                    │
  iOS app (SwiftUI) ───┐                                                               │
  Android (Compose) ───┼── HTTPS ──►  Fleet service (Rust axum + SQLite + OpenAPI 3.1)   │
  Fleet web app (React)┘                 │       │          │          │                  │
                                          │       │          │          └─ push (direct APNs / UnifiedPush-ntfy / Web Push VAPID)
                                          │       │          └─ workers: telemetry, thumbnails, HLS/continuous, indexer
                                          ▼       ▼
                             Central archive (S3/Garage or mounted NFS/SMB/rsync target)
                             <root>/<pi_id>/{RecentClips,SavedClips,SentryClips,TeslaTrackMode,
                                             pi.json, drive-data.json, clip-manifest.json,
                                             telemetry/, thumbs/, backups/, .sentryusb/}
                                          ▲
                                          │ archive writes + status/manifest/events/heartbeat
                             Sentry USB Pi (fork) ── tailscale ── tailnet
                             • edge capture, USB gadget, BLE, archiver
                             • optional local media fallback / live clips
                             • fleet agent: enrollment, heartbeat, manifest push, command poll
```

### 5.1 Design principles

- **Pi is edge; archive + fleet service are source of truth for viewing.** Archived Drive browsing and playback must not depend on the Pi being online.
- **One central service, versioned API, generated clients.** OpenAPI 3.1 is the contract; native/web clients are thin over it. Do not expose the Pi's mixed unversioned API directly to apps as the primary interface.
- **No archive credentials on phones.** The service holds archive access and brokers short-lived presigned URLs or Range/HLS proxies.
- **Per-Pi identity and namespace everywhere.** Every archive object, catalog row, drive, metric, audit event, token, and job is keyed by `pi_id`; display names/vehicles are attributes, not identity.
- **Offline-first UI, Pi-offline service.** Service tolerates Pi and archive blips; clients cache metadata and tolerate signed URL expiry.
- **Tailnet-first, HTTPS at the service.** Tailscale/Headscale provides transport identity and ACLs; the service still authenticates users and Pis. Never rely on loopback trust across a tailnet.

### 5.2 Fleet service (new component)

Repository recommendation: a new repo `sentryusb-fleet-service` (or `fleet/` subtree outside the Pi Cargo workspace) containing:
- `server/` — Rust axum 0.8 service, SQLite (rusqlite, WAL), OpenAPI 3.1 spec, migrations, workers.
- `web/` — React 19 + Vite + TypeScript + Tailwind fleet web app (served embedded/static by the service).
- `openapi/` — generated clients and contract fixtures shared with iOS/Android.
- `deploy/` — Docker/compose or native systemd unit; config via env/secret files; TLS via Tailscale certs or homelab reverse proxy; health endpoint.

Module layout:
- **Catalog & indexer**: archive backend abstraction (`S3` ListObjectsV2 + SigV4 presign; `Filesystem` walk + Range for mounted NFS/SMB/rsync target), per-Pi manifest ingest, `drive-data.json` streaming import, drive grouping via shared `sentryusb-drives` crate/ported algorithms, clip inventory, reconciliation scan (periodic/incremental), clip/drive search and cursor pagination.
- **Media delivery**: short-lived SigV4 presigned URLs for S3 (TTL 1 h default, refresh margin 300 s using `serverNow`), or authenticated Range proxy for filesystem archives; optional faststart/index-first derivative cache; HLS/continuous per-drive/camera renditions; 1 MiB write chunks for proxy fairness; HEAD/Content-Length/ETag/If-Range/206/416; signed media URLs with a signing secret separate from bearer tokens.
- **Derivation workers**: persistent SQLite job queue (queued/running/done/failed, retries/backoff, bounded concurrency): ffmpeg/ffprobe duration probing, SEI telemetry sidecars (H.264/HEVC/AV1, same frame schema as Pi `/api/clips/telemetry`), thumbnails and scrub-preview sprites, faststart remux, continuous per-drive per-camera MP4/HLS, optional 720p/ABR renditions; outputs stored in a derivatives namespace/object prefix, never modifying archived originals; LRU disk cache with quotas.
- **Fleet control plane**:
  - `pis` registry, enrollment codes, per-Pi edge tokens (32-byte random, SHA-256 at rest, last-used throttled), revoke/rotate, `pi_id` binding.
  - Heartbeat ingest (status, storage, version, archive state, BLE summary, queue/error info), health samples table with retention/downsampling, reachability probes with bounded timeouts and provenance (`heartbeat` vs `probe`), alerts with dedupe/hysteresis.
  - Events ingest (archive start/finish/fail, drive processed, errors) and service events; event feed with cursors.
  - OTA coordinator: release/channel/cohort/rollout records; verifies per-Pi update status/version/boot_id; safety windows (parked/Sentry off/archive reachable); supports uploaded fork builds via Pi `update-file`; signed release manifest/checksums (new Pi verification); rollback/audit.
  - Config management: schema/registry of editable keys (type, validation, default, restart vs live, secret), per-key read/write or ETag-protected whole-map save, redaction of secrets, profiles/templates, diff/review/apply (using Pi setup run semantics), backup awareness.
- **Auth/identity**: local accounts (scrypt/argon2, sessions with `__Host-` cookies, CSRF/Origin checks, TOTP/recovery, rate limiting) + scoped bearer tokens for web/native clients; optional OIDC/Tailscale identity; roles (owner/admin, viewer, driver/vehicle-scoped viewer); per-Pi edge credentials; audit log table + API/UI for all mutations, media views/exports, pairing/token events.
- **Notifications/push**: notification condition store with dedupe (`dedupe_key` unique over open rows), resolve/read/dismiss, hysteresis (e.g. storage low 10% warn/5% critical/clear 11%), per-user/Pi/event preferences, quiet hours, retry/backoff delivery log. Providers: direct APNs from our service (p8 token, mutable-content, Live Activities), UnifiedPush/self-hosted ntfy for Android (no FCM/Google dependency), Web Push VAPID for the web app, and ntfy/webhook compatibility with the Pi's existing providers. Minimal payload summaries (no footage/locations).
- **Operations**: SQLite WAL + nightly backup; Prometheus-style metrics; structured logs with request IDs; redacted diagnostics; migration/upgrade path; Docker/systemd deployment; config validation; health endpoint for the service and archive.

### 5.3 Pi-side changes (fork)

Port/rebase proven work from the existing fork branches into `sentry-usb-fleet` first (separate PRs), then add fleet-specific pieces:

**Port from existing branch work (rebase onto latest upstream main, tests updated):**
1. `archive_media` crate (S3 config/signing/object keys, safe clip path validation) + S3 wizard endpoint.
2. `clip_index` + `drive-media-padding` (grammar parser; local clip index with durations/sizes; DST-safe local timestamps).
3. `GET /api/drives/{id}/media` with camera states `local|archived|unstreamable|gone` and `?pad=`, extended to fleet service fields.
4. `companion` proxy/config patterns (token file outside config, timeouts, no URL logging) if useful for local fallback.
5. API token scopes extended for read-only status/drives/media/telemetry/version (bearer auth on media where needed); never allow tokens to config/setup/system/files/terminal/tokens/update/restore.
6. Drive downloads / F10 timeline pieces as reference for web reuse.

**New fleet pieces (fork):**
1. **Stable `PI_ID`**: new config key generated once (e.g. lowercase ULID/UUID or deterministic hash from board serial + random salt; persisted on `/mutable`/root config), exposed in `/api/status`/`/api/fleet/info`; `pi.json` in archive.
2. **Per-Pi archive namespace**: all archive destinations write under `<root>/<pi_id>/` (adjust `RCLONE_PATH`, `RSYNC_PATH`, NFS/SMB target subdir or archive scripts). Include explicit legacy adoption/migration: an existing flat root can be adopted by one Pi via config/flag; new Pis always namespace.
3. **Archive manifest**: after each archive/processing, atomically publish `<pi_id>/clip-manifest.json` (or generation files + pointer) containing Pi identity/timezone, schema version, full clip inventory (category, event dir, filename timestamp/local+UTC, camera, size, duration, event.json/thumb presence), drive-data reference; keep `drive-data.json` compatible and versioned with `piId`/schema. Extend export/import for branch tables needed by fleet (tags/places/labels/telemetry). Use atomic generation + pointer/ETag; never partially overwrite.
4. **Sentry USB share contract**: write `.sentryusb/device-status.json` (schema 1), `.sentryusb/archive-status.json`, `.sentryusb/car-files.tsv` (atomic tmp+rename, bounded small files), so both Sentry-Manager and the fleet service can show status without a live Pi link. Coordinate so archive tooling never deletes/rewrites them.
5. **Optional fleet agent settings**: `FLEET_URL`, `FLEET_TOKEN_FILE` (0600 file under `/root/.sentryusb` bind-mounted from `/mutable`; never in `sentryusb.conf`/logs/backups/diagnostics), `FLEET_ENABLED`. Outbound HTTPS/HTTP over tailnet only; strict timeouts; best-effort, never blocking archive/boot/USB gadget. Features:
   - enrollment pairing (Pi-generated 6-char code registered to service, or service-initiated code entered in Settings/wizard; mirrors notification/cloud patterns; QR link in UI);
   - heartbeat every 1–5 min and after archive/state changes with redacted status snapshot;
   - push manifest/drive metadata/events after archive (and retry with backoff; service reconciles by scan);
   - optional command poll/long-poll for OTA trigger/config apply/token rotate (or service directly calls Pi where reachable; commands idempotent with request IDs);
   - per-Pi mTLS or token; signed manifest optional (TOFU key) if implemented.
6. **Tailscale integration**: done; add fleet service hint in wizard/wiki if desired; ensure Tailscale package updates survive via `system_packages`/runtime patches; document ACL/tag policy; keep `tailscale serve`/`funnel` off.
7. **Security fixes before service integration**:
   - loopback trust must not be reachable via any proxy/Serve path (or add explicit trusted-proxy token semantics);
   - update metadata signature verification (or service-pinned checksums) for fleet OTA;
   - ensure diagnostics/logs/backups redact fleet/Pi tokens;
   - optionally per-key config save/ETag to reduce whole-map clobbering (service can diff/merge carefully until then).

### 5.4 Central archive layout

Recommended shared layout (root can be an S3 bucket/prefix, NFS/SMB share, or rsync target mounted by service):

```
<root>/
  <pi_id>/
    pi.json                  {piId, name, vin?, board, timezone, createdAt, schemaVersion}
    drive-data.json          drive/route/telemetry mirror (versioned; compatible with Pi export)
    clip-manifest.json       full clip inventory + generation/ETag (or manifest.<gen>.json + latest.json)
    RecentClips/…
    SavedClips/<event>/…     event.json, thumb.png, mp4s
    SentryClips/<event>/…
    TeslaTrackMode/…
    backups/
    .sentryusb/device-status.json
    .sentryusb/archive-status.json
    .sentryusb/car-files.tsv
  _fleet/                    optional service-owned derivatives (or external bucket/prefix)
    telemetry/<pi_id>/<key>.json.zst
    thumbs/<pi_id>/<key>/<size>.webp
    scrub/<pi_id>/<key>/sprite.jpg
    renditions/<pi_id>/<drive_id>/<camera>/<profile>/index.m3u8 + segments or faststart.mp4
```

- Derivatives stay outside the Pi namespace, never modify originals; service data directory can hold hot caches while object store is optional long-term storage.
- Legacy flat root: explicit adoption command maps the existing root to one `pi_id`; no automatic guessing when multiple Pis could match.
- Backend abstraction: `S3` (preferred for presigned direct streaming) or `Filesystem` (service mounts NFS/SMB/rsync destination read-only). Both expose list/stat/open-range/read-metadata; catalog rows keyed by `(pi_id, key)` where `key` is normalized relative path (category/event/filename), independent of backend.

### 5.5 Fleet service data model (SQLite)

All timestamps stored UTC RFC3339/epoch plus keep raw `local_stamp` and Pi `timezone`; every row with Pi scope carries `pi_id`.

- `pis` (pi_id PK, display_name, vin, board, timezone, tailscale_node_id/dns, archive_backend, archive_root, created_at, last_seen_at, last_seen_source, status_summary JSON, version, enrolled_at, revoked_at)
- `pi_credentials` / `enrollment_codes` (id, pi_id, token_hash, scopes, created_at, last_used_at, revoked_at; codes with expiry/single-use/rate limit)
- `status_samples` (pi_id, ts, temp_c, storage_free/used, uptime, version, update_available, archive_state, ble_state, metrics JSON) + retention/downsample indexes
- `clips` (pi_id, key, category, event_dir, filename_ts_local, ts_utc, camera, size, etag/mtime, duration_ms, has_thumb, state, updated_at; PK `(pi_id,key)`)
- `drives` / `drive_meta` (pi_id, drive_key/canonical_start, start/end utc, timezone, summary JSON, tags, places, fsd/analytics; derived via grouper + persisted)
- `telemetry_sidecars` (pi_id, clip_key, camera, etag/size, schema_version, payload/blobs, created_at)
- `renditions` / `media_jobs` (job id, kind probe|telemetry|thumb|scrub|faststart|hls|continuous, pi_id, drive_key/clip_key, profile, status, progress, error, attempts, priority, created_at/started/finished, result JSON)
- `events` (id, pi_id, kind, ts, payload JSON, source; feed cursor)
- `notifications` (id, dedupe_key partial unique where open, kind, pi_id, severity, title/body, created_at, resolved_at, read_at) + `push_devices` + `delivery_log` + prefs
- `users`, `sessions`, `user_tokens`, `roles`/`pi_access`
- `config_profiles`, `config_revisions` (redacted snapshots, diff)
- `ota_releases`, `ota_rollouts`, `ota_targets` (status, version before/after, boot_id, outcome)
- `audit` (append-only: actor, kind, target, outcome, request_id, source, ts, metadata redacted)
- `alerts_rules`, `archive_roots`, `settings`/migrations.

### 5.6 Archive viewing states and timeline

Per camera/clip source state model (service and clients):
`local` (on Pi only, reachable), `archived` (streamable), `archived_pending` (index/job queued), `unarchived` (policy excludes category), `streamable:false` with reason `backend|config|clock`, `missing` (deleted/gone), `error` (network/signature/expired). Per Pi `archive_status`: `attached|degraded|unavailable|none` with last successful archive and reachability.

Drive timeline: reuse F10 model — one millisecond timeline over the drive clock ± padding; chapters from start/end, FSD transitions, max speed, clip spans; synchronized transport for all cameras and map; telemetry frame overlay (`t, lat, lng, speed_mps, gear, autopilot, accel_pos, flags, accel_mps2_x/y, steering_angle_deg`) with fallback to drive-level points/fsdStates until sidecars exist.

### 5.7 Media delivery strategy

Default preference order per Pi/backend:
1. **HLS/faststart continuous per-drive, per-camera rendition** generated on demand or after archive (best mobile/tailnet experience, seek anywhere, AVPlayer/ExoPlayer native HLS, optional 720p/ABR ladder; cached LRU; default lead camera on phone, grid/mosaic on Wi-Fi/tailnet when bandwidth permits).
2. **Index-first/faststart MP4 Range** per clip (fallback and when rendition not ready; direct S3 presign for S3, service Range proxy for filesystem; signed URL refresh margin).
3. **Client playlist of raw clip URLs** with dual-buffer/prefetch (compatibility fallback, mirrors current web `useClipPlayer`).

The service API returns a `DriveMedia`-shaped response with serverNow, clips/cameras, stream URLs (signed/HLS), archive capability, drive timeline bounds, and refresh metadata. The app never needs archive keys.

### 5.8 Deployment and connectivity

- Fleet service on a homelab VM/CT (or Docker) on the tailnet, next to the central archive (Garage/MinIO/S3 endpoint or read-only NFS/SMB mount). Expose HTTPS via Tailscale cert (`*.ts.net`) or homelab reverse proxy; bind only to tailnet/LAN as appropriate.
- Tailnet ACL policy baseline: user devices + service → service:443; service → Pi:80 (fallback/live) and Pi → service:443; service + Pis → archive endpoint; Pis do not reach each other; no Funnel/public exposure. Tag Pis `tag:sentryusb`; disable key expiry for Pi nodes; use MagicDNS names in service config.
- Service must work with Tailscale absent on Pi (LAN direct fallback) and with Headscale (no Funnel, own DERP/ACLs, HTTPS cert via own reverse proxy/CA).

## 6. Roadmap

Each phase is independently useful and ends with tests and a demoable artifact.

### Phase 0 — Fork and Tailscale (done) + consolidate branch work (next)
- Done: new fork, `feat/tailscale-support`, docs/research.
- Next: port/rebase unmerged branch work into `sentry-usb-fleet` as focused PRs: `archive_media` + S3 wizard, `drive_media`, `clip_index` + padding, companion proxy, API token scopes, drive downloads/F10 pieces as needed; resolve upstream vs fork decisions.
- Fork work is committed on `feat/tailscale-support`.

### Phase 1 — Central archive namespace + fleet service + web app (archived viewing works with Pi offline)
1. Pi: stable `PI_ID`, per-Pi archive namespace + migration/adoption, manifest export, `.sentryusb` status files, fleet heartbeat/manifest push/enroll (minimal).
2. Fleet service: skeleton (auth, SQLite migrations, OpenAPI, config), archive backend abstraction (filesystem + S3), catalog/indexer, drive grouper/metadata ingest, `DriveMedia` API, S3 presign/Range proxy, telemetry/thumb workers, health heartbeat, basic events.
3. Web app: fleet dashboard, Pi detail/status, fleet archive drives browser/search, Drive viewer (multi-camera + telemetry + map + timeline), archive-attached states, jobs/activity.
4. Acceptance: a drive archived by Pi A (then Pi A powered off) is listed and plays with sync/seek/telemetry in the web app from the service; Pi B appears in the same fleet and does not overwrite A's metadata; secrets are redacted; archive credentials never reach the browser; tests and a MinIO/Garage fixture pass.

### Phase 2 — Native iOS and Android apps
- SwiftUI + Compose apps with generated clients; fleet list/status, Pi detail, drives, unified timeline/multi-camera playback (HLS/continuous and MP4 fallback), telemetry/FSD overlay, MapLibre Native routes with self-hosted tiles, thumbnails/chapters, offline metadata cache, signed URL refresh, downloads, enrollment QR/pairing, push registration and notification preferences.
- Acceptance: view any archived Drive and footage for any fleet member on iPhone/iPad/Android with Pi offline and archive attached; smooth 60fps UI, fast drive open/play/seek on tailnet; offline cached metadata works; push for archive fail/complete; TestFlight/internal APK and automated UI/playback tests.

### Phase 3 — Fleet operations
- Health time-series/alert rules, notifications/dedupe/push delivery log, OTA channels/cohorts/staged rollouts/signed metadata/rollback/audit, config schema/profiles/diff/apply, roles/access scoping, audit UI, Tailscale/archive status surfacing, backup/restore awareness.
- Acceptance: update a cohort of Pis safely (parked/archived), apply a config template to selected Pis with review/audit, get alerts for offline/stale archive/low storage, revoke a lost Pi token.

### Phase 4 — Scale, polish, and performance
- Pre-generated continuous/HLS/ABR renditions, 2×3 mosaic, sprite scrub previews, offline pinned media + background sync, Live Activities/widgets, CarPlay/Android Auto read-only status (no video while driving), offline maps/tiles, multi-timezone search/analytics, retention/verification, self-hosted push (UnifiedPush/ntfy) and Headscale validation, capacity/perf tuning.
- Acceptance: 100 Ps/100k clips catalog responsive; first frame/seek targets met over tailnet; memory/battery benchmarks; accessibility and localization checks.

## 7. Performance, reliability, and observability targets

- Service: catalog list/search p95 < 200 ms cached; drive detail < 300 ms; media start (faststart/HLS on tailnet) < 1 s, seek < 500 ms typical; incremental indexing (no full-bucket scan per request); SQLite WAL, indexes on `(pi_id, ts_utc, category)` and keyset pagination; bounded worker concurrency; backoff/retries/circuit breakers for archive and Pi; idempotent job manifests; graceful offline states with `last_synced`/stale badges; never block on offline Pi.
- Clients: 60/120 fps transitions and scrub; camera grid lazily loaded; default single lead camera on constrained links; memory budget per screen; signed URL refresh before expiry; no full-file buffering (Range/HLS streaming); offline cache LRU with user pins; battery-conscious polling/WS with backoff.
- Observability: structured logs with request/job IDs, Prometheus metrics (requests, errors, job queue depth/durations, archive scan, signed URL failures, push delivery), health endpoint, diagnostics bundle redaction, audit log.

## 8. Testing strategy

- **Pi (Rust/shell/web):** unit tests for config validation/signing/manifest/namespace/grammar/telemetry; setup/shell tests for Tailscale and archive scripts; web tests for new wizard/settings and viewer; fixture tests with synthetic Tesla MP4s and fake archives; hardware validation on a real Pi (read-only persistence, Tailscale hosted + Headscale, offline/clock/AP/Travel Mode, OTA).
- **Fleet service:** unit + integration tests with temp SQLite and MinIO/Garage + filesystem archive fixtures; fake Pi heartbeat/manifest/enrollment; OpenAPI contract tests; job worker tests with real ffmpeg/ffprobe; security tests (authn/z, redaction, signed URL expiry, CSRF/Origin, rate limits); load tests for catalog/search.
- **Web:** existing Node test runner/happy-dom tests for components/state, API mock tests, viewer playback fixtures, accessibility checks.
- **Native:** XCTest/XCUITest and Compose UI tests; API mock/server fixture playback tests; snapshot/accessibility; background download and push payload tests; device matrices (iPhone/iPad, phone/tablet, landscape); performance profiles (hitch rate, memory, startup, seek latency).
- **Contract:** OpenAPI 3.1 spec validated in CI; generated Swift/Kotlin/TypeScript clients compile-checked; schema fixtures shared.

## 9. Security and privacy checklist

- Tailnet ACLs + tags; never Tailscale Serve/Funnel to Pi loopback; service TLS via Tailscale certs/reverse proxy; restrict service to tailnet/user devices.
- Separate credentials: user sessions/scoped bearer; per-Pi edge token (hashed, revocable, rotate); media URL signing secret separate from bearer; short TTL; no archive creds on client; Pi tokens in 0600 files under `/mutable` (never config/backup/log/diagnostics).
- Roles: owner/admin, viewer, driver/vehicle-scoped; media view/download/export audited; destructive actions re-confirm; config/OTA secrets redacted; CSRF/Origin/CSP/HSTS at service; rate limits and login lockout.
- Native transport: HTTPS preferred; ATS exceptions only for tailnet `.ts.net`/100.64.0.0/10 if cleartext fallback used; Android `network_security_config` allowlist; Keychain/Keystore storage; biometric app lock optional; no secrets in logs/crash reports.
- Privacy: no third-party map tiles/analytics by default; self-hosted tiles/PMTiles; minimal push payloads; retention/delete policies for clips/sidecars/telemetry/audit; opt-in push providers; Sentry Connect/Sentry Cloud compatibility optional only.

## 10. Confirmed decisions and remaining proposals

Confirmed by Jacob on 2026-12-26 (details in [DECISIONS.md](DECISIONS.md)):
1. **Archive backends:** both S3-compatible (Garage/MinIO presign) and filesystem (mounted NFS/SMB/rsync Range proxy/HLS) from Phase 1.
2. **Service host:** `fleet.lab.tharant.net` (HTTPS via homelab reverse proxy and/or Tailscale cert).
3. **User auth:** local accounts + TOTP + roles/scoped tokens first; OIDC/Tailscale identity optional later.
4. **Licensing:** private-use-only for now; safe/considerate clean-room reimplementation — do not copy Sentry-Manager code/assets; keep third-party deps permissive and tracked; decide public FOSS license later.
5. **Push:** self-hosted — Android UnifiedPush/ntfy (no FCM), iOS direct APNs from our service (own p8 key), Web Push VAPID from our service; Pi ntfy/webhook providers integrate.

Proposed defaults (change if desired):
6. Keep Pi fleet/Tailscale changes in this fork for now; port existing branch work here; upstream only when licensing/stance are clear.
7. Self-hosted Protomaps/PMTiles map tiles on the homelab; custom style URL in apps; offline region caching for pinned drives.
8. Read-only archive catalog/verification first; explicit retention/deletion actions later.
9. Phase 1 = fleet status + archived viewing + basic enrollment/heartbeat; car controls/full OTA/config in Phase 3.
10. New private repo for fleet service + web + OpenAPI; separate native repos or mobile monorepo later.
