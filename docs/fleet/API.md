# API deep dive and proposed fleet service contract

Date: 2026-12-26
Sources: `research/api-surface.md` (full Pi route inventory/line refs), `research/archive-media.md` (archive/media schemas), `research/prior-art.md` (branch APIs, companion, mobile notes).

## 1. What the Pi exposes today (summary)

The full table is in `research/api-surface.md`. The important conclusions for companion apps:

| Area | Existing surface | What works for apps | Gaps |
|---|---|---|---|
| Transport | Plain HTTP axum on `[::]:80`, embedded React SPA, no TLS, no CORS | Tailnet direct `http://<tailnet-ip>` for fallback/live | No HTTPS/HSTS/Secure cookie; ATS/Android cleartext needs exceptions |
| Auth | Optional single web login (`WEB_USERNAME`/`WEB_PASSWORD`; open if either blank) → `sentryusb_session` cookie 24 h; loopback bypass; Home Assistant bearer key for `/api/integration/*` only | `POST /api/auth/login`, `GET /api/auth/check`, `POST /api/auth/logout`; HA key for read-only metrics | No general scoped API tokens (branch `feat/f4-api-tokens` narrow allowlist lacks drives/media), no OIDC, no revocation for sessions, no roles, no audit |
| Status | `GET /api/status`, `/api/status/storage`, `/api/dashboard-snapshot`, `/api/system/version`, `/api/system/health-check`, `/api/storage/health`, `/api/profile` | Point-in-time health snapshot, version/boot_id/board, profile/camera set | String-heavy values, mixed formats, no history/time-series, no fleet aggregation, `/api/status` is open |
| Live | `GET /api/ws` broadcast `{type,data}`, cookie/loopback auth; `live_status` `{status,drive,car}` on connect/change + 15 s heartbeat; 30 s pings, 60 s deadline | Live Pi dashboard while tailnet-connected | No subscriptions, event IDs, replay, or SSE fallback; only computed while clients connected |
| Setup/config | `/api/setup/{status,config,run,run-on-restart,phases,preflight,test-archive,find-shares}`, `/api/config/preference`, notifications provider config with optimistic concurrency | Wizard/settings flows, config export/import, backup/restore | `PUT /api/setup/config` whole-map, no ETag/optimistic concurrency, secrets returned in plaintext to authenticated browser, open before setup completes, no per-key schema API |
| Clips/media | `/api/clips`, `/api/clips/telemetry`, `/TeslaCam/*`, `/fs/*` (Range + index-first MP4), `/api/clips/{freshness,refresh}` | Local live clips and frame telemetry; Range-capable local MP4 playback | Local `/mutable/TeslaCam` only; no archived browsing/streaming, no thumbnails/scrub previews, telemetry uncached/recomputed, no batch or archive manifest |
| Drives | `/api/drives` (paged when `limit`), `/api/drives/{id}`, `/routes`, `/clip-ids` (ETag), `/tags`, `/status`, `/process`, `/reprocess`, `/data/{download,upload,export-for-sync,import-history}`, `/stats`, `/fsd-analytics`, `/safety-analytics`, analytics/battery/temperature series | Rich drive metadata (camelCase), route points, telemetry, tags, analytics | No delta cursor/ETag on drive list, export is heavy full JSON, drive files/clip paths not enumerated, branch tables (places/labels/clip_index) not in export |
| Charging/climate/BLE | `/api/charging*`, `/api/climate/action`, `/api/keep-awake/*`, `/api/away-mode/*`, `/api/travel-mode*`, `/api/system/ble-*`, `/api/system/keep-accessory*`, `/api/keep-accessory*` | Car status/controls when BLE healthy | Fail-closed BLE health checks but no role separation/confirmation tokens/audit |
| Files | `/api/files/{ls,mkdir,mv,cp}`, `/api/files`, `/api/files/upload` (512 MB), `/api/files/download`, zip endpoints | Local file browser/download | Download no Range, allowed bases exclude archive mounts, no fleet semantics |
| Snapshots | `/api/snapshots`, `DELETE /api/snapshots/{id}`, `/api/backingfiles/free-space` | List/delete local snapshots | No per-snapshot clip listing/playback |
| Logs/diagnostics | `/api/logs/*`, `/api/diagnostics*`, `/api/system/health-check`, `/api/ble-debug/*` | Troubleshooting | Logs not redacted; diagnostics redacted; no fleet log query |
| Notifications | `POST /api/notifications/generate-code`, paired-devices list/remove, test/send, settings/providers/history | Sentry Connect push pairing via external relay (`notifications.sentry-six.com`), provider config | External service dependency; no self-hosted push devices/tokens/prefs in API |
| Cloud | `/api/cloud/{status,queue,pair/begin,pair/cancel,unpair,upload-now,backfill-ble}` | Sentry Cloud history pairing/upload | Encrypted history only, no video |
| System/update | reboot/shutdown, gadget enable/disable/toggle, trigger/cancel archive, speedtest, ping, SSH pubkey/keygen, check-internet/version/check-update/update/update-status, update-file upload/install, block-devices, system packages, Wi-Fi firmware, storage repair, backup/restore | Per-Pi control/OTA | No channels/rollouts/batch/rollout status, unsigned update metadata, no audit |
| Home Assistant | `/api/integration/v1/{info,pair,status,check-update,command}` with `susb_` bearer key, `/api/home-assistant/*` management | Best existing scoped-key pattern (`susb_<64 hex>`, SHA-256 at rest, revocable, last-used throttle, metric units + nulls + capabilities) | Only read-only/limited controls, not for media/drives/fleet |
| BLE proxy | GATT service `6e400010-…` JSON `{id,method,path,body}` → `http://127.0.0.1/api<path>`, claim PIN + web-login proof | In-car local access without network | No multipart/binary; relies on loopback trust; no fleet/archive |

### Existing schema examples worth reusing

- `GET /api/drives` paged envelope; `Drive` camelCase fields (see `api-surface.md` §7.3–7.4).
- `GET /api/clips/telemetry`: `{frames:[{t,lat,lng,speed_mps,gear,autopilot,accel_pos,flags,accel_mps2_x,accel_mps2_y,steering_angle_deg}], duration_sec, has_gps, has_autopilot}`; `flags`: 1 left blinker, 2 right, 4 brake, 8 accelerator.
- `GET /api/integration/v1/status`: metric units + nullable values + `updated_at` + capability flags — the right shape to copy for fleet metrics.
- Branch `GET /api/drives/{id}/media`: `DriveMedia` with per-clip/camera states (`local|archived|unstreamable|gone`), `?pad=`, `archive:{kind,streamable}`, `serverNow`, `driveStartMs/driveEndMs`, `padBeforeMs/padAfterMs`. Fleet service extends this (see §3.4).
- Companion signed media URLs: HMAC-SHA256 over `path\nprofile\nexp`; job endpoints `/v1/media/jobs`; range via `ServeFile`.

## 2. Existing API gaps for a fleet (prioritized)

1. **No stable fleet identity or enrollment** (`pi_id` missing; only open HA hash id/device suffix; VIN in config/BLE, not `/api/status`).
2. **No per-Pi archive namespace or manifest/catalog**, so multi-Pi archives collide and archived playback needs scanning.
3. **No archived media/telemetry/thumbnail API** for the fleet service or offline Pi.
4. **No scoped app/auth model** beyond cookie/HA key/narrow branch tokens; no revocation/roles/audit.
5. **No time-series/health aggregation**, event history, or delta cursors; WS has no replay.
6. **No fleet OTA/config control** (channels/cohorts/rollout status/audit), no signed update metadata.
7. **No self-hosted push device model**; notification pairing is tied to Sentry Six relay.
8. **Inconsistent API contract**: no versioning/OpenAPI, mixed casing/time formats, inconsistent success/error envelopes, plain-text errors, some 200-with-error bodies.
9. **Config writes are whole-map** and return secrets; no optimistic concurrency per key, no schema registry.
10. **Security**: loopback trust + no Serve/Funnel safety, no TLS on Pi, no CSP/HSTS, diagnostics/log redaction gaps, unsigned updates, open pre-setup endpoints.

## 3. Proposed fleet service API (`/v1`)

- Versioned prefix `/v1`; OpenAPI 3.1 spec is the source of truth; generated clients for Swift/Kotlin/TypeScript.
- JSON snake_case consistently; timestamps RFC3339 UTC (`2026-12-26T18:30:00Z`) plus original `local_stamp`/`timezone` where relevant; IDs/paths stable (`pi_id`, `drive_id`, clip `key`).
- Errors: `{"error":{"code":"not_found|unauthorized|forbidden|invalid_request|conflict|rate_limited|upstream_unavailable","message":"...","details":{...}},"request_id":"..."}` with proper HTTP status codes (400/401/403/404/409/422/429/502/503).
- Pagination: cursor-based `?limit=&cursor=` → `{items:[...], next_cursor:"..."}`; keyset indexes; ETag/If-None-Match for large immutable resources; `updated_since`/delta sync for catalog/drives.
- Media URLs: never expose archive keys/credentials; return short-lived signed URLs (or stable `/v1/media/...` authenticated endpoint redirects/proxies) with `expires_at` and `server_now`; signature binds `pi_id/key/profile/exp`; refresh margin 300 s; TTL 1 h default (configurable up to 24 h for downloads).
- Auth: bearer token or `__Host-` session cookie for user clients; scopes `fleet:read`, `fleet:write`, `media:read`, `media:download`, `ota:write`, `config:write`, `audit:read`, `admin`; roles owner/admin/viewer/driver. Pi edge uses separate per-Pi token + endpoint paths (`/v1/edge/...`), never a user token.
- Real-time: `GET /v1/events/stream` SSH/SSE (or WebSocket) with `Last-Event-ID`, event types `pi_status`, `pi_online/offline`, `archive_status`, `job_status`, `drive_updated`, `ota_status`, `alert`, `notification`; replay bounded; clients refetch on reconnect gaps. Keep REST polling as fallback.
- Rate limits/idempotency: `Idempotency-Key` on mutations; per-token rate limits; audit every mutation and media view/download.

### 3.1 Auth & users

| Method | Path | Purpose |
|---|---|---|
| POST | `/v1/auth/login` | Local user login (scrypt/argon2 + TOTP if enabled), sets `__Host-` session cookie (service TLS) |
| POST | `/v1/auth/logout` | End session |
| GET | `/v1/auth/me` | User, roles, scopes, accessible Pis |
| POST | `/v1/auth/tokens` | Create scoped bearer token (shown once; SHA-256 at rest) |
| GET | `/v1/auth/tokens` / DELETE `/v1/auth/tokens/{id}` | List/revoke app tokens |
| POST | `/v1/auth/device/authorize` / token | Optional OIDC/device-code flow (future) |
| GET | `/v1/users` `/v1/users/{id}` | Admin user/role management |
| POST | `/v1/pis/{pi_id}/enrollment-code` | Generate one-time enrollment code (QR/pairing) |
| DELETE | `/v1/pis/{pi_id}/credentials/{id}` | Revoke Pi credential |

### 3.2 Fleet & Pi status

| Method | Path | Purpose |
|---|---|---|
| GET | `/v1/fleet/status` | Counts/states: Pis online/offline, archive attached/degraded, storage/temp alerts, updates available, active jobs; `generated_at` |
| GET | `/v1/pis` | Fleet list with summary, last_seen, archive status, version, tailnet name/IP; filter/search; pagination |
| POST | `/v1/pis/enroll` | Complete enrollment (code exchange / claim) or create pending Pi record |
| GET | `/v1/pis/{pi_id}` | Detail: identity, status summary, archive state, health, capabilities, tailscale info |
| PATCH | `/v1/pis/{pi_id}` | Display name, VIN, timezone, tags (`If-Match`) |
| GET | `/v1/pis/{pi_id}/status` | Latest full normalized status + provenance (`heartbeat|probe`) + stale flag |
| GET | `/v1/pis/{pi_id}/health` | Health check categories, score, issues |
| GET | `/v1/pis/{pi_id}/metrics?metric=&from=&to=&step=` | Time-series samples (downsampled) |
| GET | `/v1/pis/{pi_id}/events?cursor=` | Pi event feed |
| POST | `/v1/pis/{pi_id}/probe` | Trigger reachability/health probe (bounded timeout) |
| GET | `/v1/pis/{pi_id}/archive` | Archive backend/root/capability, attached state, last archive, pending/errors, retention |
| POST | `/v1/pis/{pi_id}/archive/reconcile` | Queue catalog scan/reconcile for this Pi |

### 3.3 Archived drives & clips

| Method | Path | Purpose |
|---|---|---|
| GET | `/v1/pis/{pi_id}/drives?from=&to=&tags=&q=&cursor=&limit=` | Drive summaries (archived + optional local), total/range aggregates |
| GET | `/v1/pis/{pi_id}/drives/{drive_id}` | Full drive: route points, gear/fsd/analytics, tags/places, clip spans, timezone, footage summary |
| GET | `/v1/pis/{pi_id}/drives/{drive_id}/media?profile=&pad_seconds=` | `DriveMedia` response (see §3.4) with HLS/signed URLs and states |
| GET | `/v1/pis/{pi_id}/drives/{drive_id}/timeline` | Unified ms timeline: chapters, FSD transitions, clips/spans, speed bands |
| GET | `/v1/pis/{pi_id}/drives/{drive_id}/download?cameras=&from_ms=&to_ms=` | Async job or stream ZIP; audit logged |
| GET | `/v1/pis/{pi_id}/clips?category=&from=&to=&cursor=` | Clip inventory (including parked/no-SEI clips) |
| GET | `/v1/pis/{pi_id}/clips/{key}` | Clip metadata (cameras, event.json, sizes, durations, ETag) |
| GET | `/v1/pis/{pi_id}/clips/{key}/telemetry?camera=` | Cached SEI frame sidecar (same frame schema as Pi) or `202` while generating |
| GET | `/v1/pis/{pi_id}/clips/{key}/thumbnail?size=&at_ms=` | WebP/JPEG thumbnail (signed/authorized, cache headers) |
| GET | `/v1/pis/{pi_id}/clips/{key}/scrub` | Scrub-preview sprite/metadata |
| GET | `/v1/pis/{pi_id}/media/{token}` | Authenticated redirect/proxy/HLS manifest endpoint (if not direct signed S3) |
| GET | `/v1/search?q=&pi_id=&cursor=` | Cross-fleet drives/places/tags search (later) |

### 3.4 `DriveMedia` response (proposed)

```json
{
  "pi_id": "pi_01H...",
  "drive_id": "2026-12-20T14-03-11",
  "timezone": "America/Edmonton",
  "server_now": 1798300000,
  "archive": { "kind": "s3", "attached": true, "streamable": true, "last_archived_at": "..." },
  "drive_start_ms": 0,
  "drive_end_ms": 3600000,
  "pad_before_ms": 300000,
  "pad_after_ms": 300000,
  "timeline": {
    "chapters": [{ "start_ms": 0, "end_ms": 600000, "kind": "fsd", "label": "FSD" }],
    "clip_spans": [{ "clip_key": "SavedClips/.../2026-...-front.mp4", "start_ms": 0, "duration_ms": 60000 }]
  },
  "renditions": {
    "front": {
      "hls": { "url": "https://fleet.tailnet.ts.net/v1/media/...", "profile": "720p", "expires_at": 1798303600 },
      "status": "ready"
    }
  },
  "clips": [
    {
      "key": "SavedClips/2026-12-20_14-03-11/2026-12-20_14-03-11-front.mp4",
      "start_ms": 0,
      "duration_ms": 60000,
      "start_local": "2026-12-20T14:03:11",
      "start_utc": "2026-12-20T21:03:11Z",
      "cameras": {
        "front": { "state": "archived", "url": "https://...presigned...", "expires_at": 1798303600, "size": 51234567, "mime": "video/mp4" },
        "back": { "state": "archived", "url": "...", "expires_at": 1798303600 },
        "left_pillar": { "state": "unstreamable", "reason": "backend" },
        "right_repeater": { "state": "missing" }
      },
      "telemetry": { "url": "/v1/pis/pi_.../clips/.../telemetry?camera=front", "status": "ready" },
      "thumbnail": { "url": "/v1/pis/pi_.../clips/.../thumbnail", "status": "ready" }
    }
  ]
}
```

Camera states: `local | archived | archived_pending | unarchived | unstreamable(reason) | missing | error`. For HLS/continuous renditions, `renditions[camera]` can point at a drive-wide HLS manifest and `clips[].cameras[camera]` can reference the same source plus seek spans; clients prefer renditions when ready.

### 3.5 Jobs, telemetry, thumbnails, media

| Method | Path | Purpose |
|---|---|---|
| POST | `/v1/jobs` | Enqueue probe/telemetry/thumbnail/scrub/faststart/HLS/continuous/export job (idempotency key; priority) |
| GET | `/v1/jobs/{id}` | Status/progress/result/error |
| GET | `/v1/jobs?pi_id=&kind=&status=&cursor=` | Job list |
| POST | `/v1/jobs/{id}/cancel` | Cancel queued/running job |
| GET | `/v1/pis/{pi_id}/renditions?drive_id=` | Rendition cache status (profile, ready/pending/expired) |
| POST | `/v1/pis/{pi_id}/drives/{drive_id}/prefetch` | Optional pre-generation request (e.g. next drive / pinned drive) |

### 3.6 Notifications, push, audit

| Method | Path | Purpose |
|---|---|---|
| GET | `/v1/notifications?state=open|all&cursor=` | Condition/dedupe notifications |
| POST | `/v1/notifications/{id}/read` / `dismiss` / `resolve` | State changes |
| GET/PUT | `/v1/notifications/preferences` | Per-user/Pi/event prefs, quiet hours |
| POST/GET/DELETE | `/v1/push/devices` `/v1/push/devices/{id}` | Register/list/remove direct APNs / UnifiedPush-ntfy / Web Push (VAPID) endpoints |
| POST | `/v1/push/test` | Send test notification |
| GET | `/v1/push/deliveries?cursor=` | Delivery log/retry state |
| GET | `/v1/audit?actor=&kind=&pi_id=&from=&to=&cursor=` | Append-only audit search |

### 3.7 OTA and config

| Method | Path | Purpose |
|---|---|---|
| GET | `/v1/ota/releases` POST `/v1/ota/releases` | List/import release manifest (version, board/arch, checksum, signature, notes, channel) |
| GET/POST | `/v1/ota/rollouts` | List/create rollout (release, cohort/Pi list, % or explicit, maintenance window, safety gates) |
| GET | `/v1/ota/rollouts/{id}` | Targets, states (pending/running/succeeded/failed/rolled_back), versions/boot_ids |
| POST | `/v1/ota/rollouts/{id}/{action}` | Pause/resume/cancel/retry target |
| POST | `/v1/ota/targets/{pi_id}/update` | Immediate update (version or uploaded build via Pi update-file; audit/confirm) |
| GET/PUT | `/v1/config/schema` | Editable key registry: types, validation, defaults, restart/live, secret flags |
| GET/POST | `/v1/config/profiles` | Templates/profiles for fleet config |
| POST | `/v1/config/apply` | Apply profile/diff to selected Pis (review token/idempotency; restart/apply-on-restart) |
| GET | `/v1/config/revisions?pi_id=` | Redacted config history/diffs |

### 3.8 Pi edge API (`/v1/edge`, per-Pi token)

Outbound from Pi to service (works behind NAT/tailnet; HTTPS or pinned tailnet endpoint; retries/backoff; idempotency keys).

| Method | Path | Purpose |
|---|---|---|
| POST | `/v1/edge/enroll` | Exchange one-time enrollment code + Pi public info for per-Pi token (bind on first use) |
| POST | `/v1/edge/heartbeat` | Status/metrics/archive/BLE/version snapshot + timestamp; returns server time & pending command hint |
| PUT | `/v1/edge/manifest` | Upload clip manifest/drive metadata delta or generation; bounded/chunked; ETag/checksum; idempotent |
| POST | `/v1/edge/events` | Archive start/finish/fail, drives mapped, errors; batched with event IDs |
| GET | `/v1/edge/commands?wait=25s` | Long-poll (or WS) for commands: OTA update, config apply, manifest resync, token rotate; acks/results |
| POST | `/v1/edge/commands/{id}/result` | Command outcome/error/progress |
| POST | `/v1/edge/telemetry` / thumbnails optional | Push precomputed sidecars if generated on Pi (or let service pull/generate) |
| POST | `/v1/edge/token/rotate` | Rotate per-Pi token |

## 4. Pi-side API additions (for fleet/local fallback)

- `GET /api/fleet/info` (or `/api/status` additions): `pi_id`, display name, board, version, timezone, tailnet name/IP if Tailscale active, archive status/capability, capabilities/feature flags.
- `GET /api/drives/{id}/media` (port branch + extend): include `pi_id`, clip `key`s, telemetry/thumbnail URLs, UTC/local times, renditions availability; local fallback over tailnet using scoped bearer tokens.
- `POST /api/fleet/enroll/begin` (or reuse settings flow): generate pairing code and register with `FLEET_URL`; store token in 0600 file under `/mutable`; status endpoint for UI.
- `GET /api/fleet/status`: configured/enrolled/reachable/service info, pending commands, last heartbeat/error (never token).
- `POST /api/fleet/manifest`? Pi pushes to service; local endpoint optional for service pull.
- Read-only scoped bearer tokens: extend `bearer_may_use`/media gate only for status, version, drives list/detail/media, clips/telemetry, thumbnails; no config/setup/system/files/terminal/tokens/update/restore. Keep loopback bypass unchanged and fix Serve/Funnel hazard.
- `GET /api/config/schema` (optional): machine-readable key metadata shared with fleet config UI (or keep schema in service).
- Signed update verification endpoint/metadata if added (see plan).

## 5. Migration and compatibility

- Keep `/api/*` Pi behavior backward compatible; add `/api/v1` only for new fleet endpoints where practical.
- Preserve `drive-data.json` compatibility for existing tools/Manager/cloud; add `piId`/schema and manifest alongside, never rewrite old keys incompatibly. Legacy archive root adoption is explicit per Pi.
- OpenAPI spec lives in `openapi/` with generated client packages; contract tests validate fixtures and response schemas in CI. Version breaking changes as `/v2`, additive fields are non-breaking.
