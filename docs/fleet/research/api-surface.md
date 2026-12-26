# Sentry USB Pi HTTP/WebSocket API — Deep Dive (API surface for companion apps & fleet web app)

Repository: `/home/jlambert/development/personal/sentry-usb-fleet` (fresh fork of `Sentry-Six/Sentry-USB-Rusty` upstream `main`).
Scope: current Pi-exposed API only (Rust Axum server in `crates/api`, WS hub in `crates/ws`, server assembly in `crates/sentryusb/src/main.rs`, BLE proxy in `server/ble/sentryusb-ble.py`, config in `crates/config`, drives data shapes in `crates/drives`). Upstream wiki (`wiki/*.md`) and README were checked; there is **no OpenAPI/Swagger spec anywhere in the repo** (grep for `openapi|swagger` returns nothing).

Line references are to files at the time of this report; all paths are relative to the repo root unless shown absolute.

---

## 1. Executive summary

- The Pi runs a single **plain-HTTP** Axum server (no TLS listener in the repo; `crates/tls` is an outbound reqwest/rustls client only). Systemd starts it with `--port 80` (`install-pi.sh:318`, `setup/pi/setup-sentryusb:516`); binary default port is `8788` (`crates/sentryusb/src/main.rs:21-26`). It binds `[::]:port` (`main.rs:556-561`). There is no auth proxy, no nginx (installer disables nginx, `install-pi.sh:309-314`), and no CORS layer.
- **Auth is a single web login** (`WEB_USERNAME` + `WEB_PASSWORD` in `/root/sentryusb.conf`) and a **session cookie** `sentryusb_session` (opaque 64-hex token, 24 h TTL, `HttpOnly; SameSite=Strict`, **no `Secure` flag**; `crates/api/src/auth.rs:14-16, 122-138, 555-560`). No bearer token, no API key, no OAuth for the Pi API. The only bearer mechanism is the read-mostly Home Assistant integration key, which only opens `/api/integration/*`.
- **Default credentials are not set.** The sample config has `WEB_USERNAME='pi'` / `WEB_PASSWORD='raspberry'` commented out (`pi-gen-sources/00-sentryusb-tweaks/files/sentryusb.conf.sample:160-164`); the wizard lets the user leave both empty to disable web auth entirely (`wiki/Setup-Wizard-Guide.md:114-118`; `web/src/lib/setup/validation.ts:128-129` rejects only one-sided credentials). With either field empty, `auth_required()` is false and **all API routes are open** (`auth.rs:116-120, 358-360`).
- **Pre-setup the Pi is fully open** for all `/api/setup/*` routes and `/api/logs/setup` until `SENTRYUSB_SETUP_FINISHED` exists (`auth.rs:331-340, 391-397`). `/api/status`, `/api/health`, `/api/setup/status`, `/api/auth/*` are always exempt (`auth.rs:379-389`).
- **Loopback is fully trusted**: any request whose peer address is `127.0.0.1`/`::1` (IPv4-mapped normalized) bypasses auth for `/api/*` and for media mounts (`auth.rs:366-376, 410-419`). The BLE GATT daemon proxies phone API calls over loopback and is therefore the only gate for BLE peers (`server/ble/sentryusb-ble.py:542-550, 929-985`).
- **CSRF**: no CSRF token and no `Origin`/`Referer`/`Sec-Fetch-Site` check on the general API. Protection comes from `SameSite=Strict` cookie + `HttpOnly` + native apps not being browsers. The only Origin/Sec-Fetch-Site validation in the codebase is the AI Support proxy (`crates/api/src/support.rs:351-406`).
- **WebSocket** `/api/ws` is behind the same auth middleware (cookie required from non-loopback). It is a **broadcast-only, unfiltered pub/sub bus** (`{"type":..., "data":...}`), with server pings every 30 s, 60 s client deadline, and no subscription protocol. `live_status` batches `/api/status` + `/api/drives/status` + `/api/system/ble-latest-sample` and is only computed while at least one WS client is connected (`crates/api/src/live_status.rs:1-11, 53-89`).
- **Media streaming**: `/TeslaCam/*` (dashcam clips through the snapshot symlink tree at `/var/www/html/TeslaCam`) and `/fs/*` (music/lightshow/boombox) are gated by `require_login` (cookie or loopback), support HTTP `Range` (tower-http `ServeDir` + custom "index-first" MP4 middleware that serves `ftyp+moov` first, single range only, ETag/Last-Modified/If-Range). There is **no API endpoint that serves archived (NAS/cloud) media** — `/api/files` is restricted to `ALLOWED_BASES` (`files.rs:24-34`) which do not include the archive mount.
- **Remote access**: none built into this repo. The Pi is reached on LAN via `http://sentryusb.local` / IP, or via its own Wi-Fi hotspot ("Away Mode" / optional AP). Sentry Cloud is outbound-only encrypted drive/charging history upload; Sentry Connect is outbound push via `notifications.sentry-six.com`; Home Assistant reads over LAN.
- **Fleet/mobile gaps** are substantial: no device discovery/registration, no multi-device or batch API, no server-side bearer/device-token auth, no API versioning, no OpenAPI, inconsistent JSON casing and timestamp units, no pagination for charging/drives-without-limit, no archived-clip browsing, no time-series endpoints for fleet metrics, no per-client WS subscriptions or event replay, no OTA push channel.

---

## 2. Server composition, transport, limits

File: `crates/sentryusb/src/main.rs`, `crates/api/src/router.rs`, `crates/api/src/degraded.rs`.

| Layer | Behaviour | Ref |
|---|---|---|
| Full router | `build_router(AppState)` mounts all `/api/*` routes, `/api/ws` and `/memory` | `router.rs:38-355` |
| Degraded router | If `DriveStore::open` fails (DB corrupt/locked or footage drive unmounted), serves `build_degraded_router`: `/api/health` and `/api/status` return `200 {"degraded":"database_unavailable"|"footage_unavailable","degraded_reason":...}`; allowlist (`/api/setup/status`, auth routes, `/api/system/version|reboot|shutdown|gadget-enable|gadget-disable`, diagnostics, logs `{name}` tail/page, storage health/repair, `/api/ws`, integration `routes()`); everything else `503 {"error":<kind>,"reason":...}` | `degraded.rs:1-111`; `main.rs:244-307` |
| Media mount `/TeslaCam` | `nest_service` → `IndexFirstMedia` middleware → `ServeDir("/var/www/html/TeslaCam")`, wrapped in `login_gated` | `main.rs:457-468`; `teslacam_media.rs:133-217` |
| Media mount `/fs` | `nest_service` → `ServeDir("/var/www/html/fs")`, wrapped in `login_gated` | `main.rs:471-478` |
| SPA fallback | Embedded `rust-embed` SPA (`embed::spa_handler`), pre-compressed `.br`/`.gz` siblings, `/assets/*` immutable cache, `index.html` no-cache; disabled with `--dev` | `main.rs:480-486`; `crates/sentryusb/src/embed.rs` |
| Compression | brotli/gzip/deflate, quality 6, min size 1024 B, skipped for `video/`, `audio/`, `image/`, `application/octet-stream`, `application/zip`, `application/grpc`, `text/event-stream` | `main.rs:488-542` |
| Auth middleware | `auth_middleware` wraps everything after routes/fallback/compression | `main.rs:544-548`; `auth.rs:343-403` |
| Slow-request log | outermost, logs `>=500 ms` with archive/db-backup state | `router.rs:357-380`; `main.rs:550-554` |
| Graceful shutdown | SIGTERM/Ctrl-C, drains up to 5 s then `exit(0)` (open media downloads do not block reboot indefinitely) | `main.rs:572-599` |
| Listener | `axum::serve` with `ConnectInfo<SocketAddr>`; **HTTP/1.1 cleartext only** | `main.rs:556-576` |
| Body limits | Axum default 2 MB everywhere except: `POST /api/files/upload` = 512 MB; `POST /api/system/speedtest/upload` = disabled layer, handler caps at 1 GiB; `POST /api/system/update-file` = disabled layer (handler streams and enforces its own limits); `POST /api/support/ai/conversations/{id}/files` = 3 MB. Note `POST /api/drives/data/upload` takes `Body` directly (extractor-level limit does not apply to raw `Body`), `POST /api/lockchime/upload` takes `Bytes` and checks 1 MB itself | `router.rs:1, 83-88, 134-138, 150-157, 200-203`; `files.rs:373`; `system.rs:579-617`; `update_file.rs:655-680`; `lock_chime.rs:1086-1136` |

No TLS termination exists inside the Pi binary. Outbound HTTPS uses `sentryusb_tls` with rustls + `X25519MLKEM768` (`crates/tls/src/lib.rs`). Cookie has no `Secure` attribute, so even behind an external TLS reverse proxy it would be sent over HTTP as configured; there is no HSTS header. iOS App Transport Security / Android cleartext-traffic exceptions will be needed for direct LAN connections.

---

## 3. Authentication & session model

File: `crates/api/src/auth.rs`.

### 3.1 Credentials & defaults

- Credentials read at startup from `sentryusb_config::find_config_path()` (`/root/sentryusb.conf`, `/boot/firmware/sentryusb.conf`, `/boot/sentryusb.conf`, or `SENTRYUSB_CONFIG_PATH` override): `WEB_USERNAME`, `WEB_PASSWORD` (`auth.rs:274-311`; `crates/config/src/lib.rs:22-54`).
- `auth_required()` is true only when **both** are non-empty (`auth.rs:116-120`). Partial credentials disable auth.
- Defaults: sample config has `pi`/`raspberry` commented out; fresh installs have no active web login unless the wizard user sets one (wizard allows empty; see `wiki/Setup-Wizard-Guide.md:114-118`, `web/src/components/setup/steps/SecurityStep.tsx:49-52`).
- Credential comparison is constant-time (`auth.rs:159-163`).

### 3.2 Session cookie

- Cookie name `sentryusb_session`; token = 32 random bytes hex (64 chars); TTL 24 h; server-side in-memory map with hourly cleanup (`auth.rs:14-16, 122-188`).
- Sessions persisted atomically to `<mutable_dir>/.sentryusb-sessions.json` (mode 0600, root-only) so sign-ins survive restarts/updates; stored with a SHA-256 "login mark" of username+password so changing either invalidates all saved sessions (`auth.rs:190-263, 280`).
- Cookie attributes on login: `Path=/; HttpOnly; SameSite=Strict; Max-Age=86400` (no `Domain`, no `Secure`) (`auth.rs:555-560`). Logout clears with `Max-Age=0` (`auth.rs:585-596`).
- Only the `Cookie` header is consulted (`has_valid_session`, `auth.rs:435-443`). `Authorization` is ignored everywhere except `/api/integration/*`.

### 3.3 Endpoints

| Method+Path | Auth | Request | Response | Notes | Ref |
|---|---|---|---|---|---|
| `POST /api/auth/login` | always exempt | JSON `{username, password}` | `200 {"success":true}` + `Set-Cookie`; `400 {"error":"Authentication is not configured"}` when auth disabled; `401 {"error":"Invalid username or password"}`; `429 {"error":"Too many failed attempts — try again in a few minutes"}` | Rate limit: 5 failures / 5 min per peer IP, in-memory static, **shared with HA integration pairing** (`LOGIN_RATE_WINDOW`, `LOGIN_RATE_MAX_FAILS`, `auth.rs:482-518`); successful login does not clear failures | `auth.rs:520-568` |
| `POST /api/auth/logout` | always exempt | none (reads cookie) | `200 {"success":true}` + clear cookie | Removes session from store/disk | `auth.rs:570-597` |
| `GET /api/auth/check` | always exempt | none | `200 {"authenticated":bool,"auth_required":bool}` | Used by SPA to decide login vs setup vs app | `auth.rs:599-623` |

### 3.4 Middleware rules (`auth_middleware`, `auth.rs:343-403`)

Order of checks:
1. If path is under `/api/integration` (or equals it) → `integration::gate` (section 8.12), which does its own enabled/bearer checks and never consults the session cookie.
2. If auth not required → allow all.
3. If path does not start with `/api/` → allow (static SPA and `/memory` are not gated here; `/TeslaCam`, `/fs`, `/memory` carry `require_login` themselves).
4. If peer is loopback → allow.
5. Always exempt: `/api/status`, `/api/health`, `/api/setup/status`, `/api/auth/login`, `/api/auth/logout`, `/api/auth/check`.
6. If setup not finished (`/sentryusb/`, `/boot/firmware/`, `/boot/` marker `SENTRYUSB_SETUP_FINISHED`) and path starts `/api/setup/` or equals `/api/logs/setup` → allow.
7. Valid session cookie → allow.
8. Otherwise `401 {"error":"Authentication required"}` (`auth.rs:445-450`).

`require_login` (for non-`/api` routes) uses the same loopback/cookie rules and returns the same 401 JSON (`auth.rs:410-425`).

### 3.5 Security notes

- **Open by default on LAN** when no web login is configured; status, files, drives, car controls (BLE), system reboot, terminal (OS password still required), updates, diagnostics all reachable. Docs warn "Anyone on the $SSID wifi network can freely interact … if it isn't secured" (`sentryusb.conf.sample:160-164`).
- **Pre-setup exposure**: `/api/setup/config` GET returns every key (including any secret values present) with `{value, active}`; `PUT` rewrites `sentryusb.conf`; `POST /api/setup/run` runs provisioning (apt, partitioning, writes) — all unauthenticated until setup finishes (`setup.rs:190-253, 442-450`; `auth.rs:391-397`). On a fresh image there are no credentials yet, so this window is inherent to the wizard design.
- **Always-exempt `/api/status`** leaks SSID, signal, IPs, storage health, hostname suffix/device suffix, snapshot counts, CPU temp, etc. to unauthenticated LAN clients (and to any peer once setup is finished) (`status.rs:344-407`).
- **Loopback trust** means any local process (or a reverse proxy/tunnel on the Pi) reaches the API unauthenticated. The code comment explicitly warns that anything relaying remote requests to loopback must enforce login itself (`auth.rs:366-376`).
- **No CSRF token / Origin check** on state-changing endpoints (POST/PUT/DELETE). `SameSite=Strict` blocks cross-site cookie sending in modern browsers; non-browser clients just use the cookie value. Endpoints that accept `Form` (`POST /api/files/download-zip-multi`) or no body are still JSON/plain. For a companion app, holding the cookie is equivalent to being logged in.
- **No `Secure` cookie / no TLS**: credentials and session cookie travel in cleartext on LAN/hotspot. Do not port-forward or expose to the internet without a TLS reverse proxy and additional auth.
- **Login/terminal lockouts** are in-memory and per-peer IP; restart/reset clears them.
- **BLE claim binding**: the BLE GATT daemon requires a PIN claim; with a web login set, claiming must present `WEB_USERNAME/WEB_PASSWORD`; changing the web login resets the BLE claim (`server/ble/sentryusb-ble.py:369-470, 542-700`). The BLE daemon calls the Pi API over loopback, which is why the loopback bypass exists.

---

## 4. Conventions & error format

- Errors are almost always JSON `{"error":"<message>"}` with appropriate 4xx/5xx (`crates/api/src/lib.rs:70-73`). Success is often `{"success":true}` for mutations (`lib.rs:75-78`) or `{"ok":true}` in newer handlers (system, charging, climate, away/travel, cloud).
- Exceptions to JSON errors: `GET /api/files/download`, `download-zip`, `download-zip-multi` return `text/plain` bodies for 400/403/404; media `ServeDir` returns plain status; `/api/logs/*` return `text/plain`; `/api/diagnostics/download` returns `text/plain` attachment.
- Casing is **inconsistent**:
  - snake_case: almost all `/api/*` JSON (`status`, `clips`, `files`, `system`, `ble`, `charging list`, `setup`, `logs`, `storage`, `diagnostics`, `notifications` settings/history).
  - camelCase: drive objects (`DriveSummary`, `Drive`), drive list page wrapper fields (`drives, tags, total, page, limit, revision, capabilities, stats` with camelCase stats keys), battery/temperature/tire series point keys, `CurrentCharge` and `ChargeSessionDetail`/`ChargePoint` (camelCase via `rename_all`), Cloud handler responses (`userId`, `piId`, `pairedAt`, …), `live_status` car sample is snake_case while `DriveStatus` is a mix.
- Timestamps: Unix seconds (`u64`/`i64`), Unix ms (`startMs`, `endMs`, `ts*1000` in series, drive `points` `[lat,lng,timeMs,speedMps]`), RFC3339 (`expires_at` in notifications, `pairedAt` etc.), and `"YYYY-MM-DDTHH:MM:SS.mmm"` local drive start/end strings. No single convention.
- Caching: many handlers have custom TTL/StaleWhileRevalidate caches and `Cache-Control` headers (e.g. `/api/system/rtc-status` `private, max-age=300`, `/api/system/clock-status` `max-age=10`, `/api/system/ssh-pubkey` `max-age=3600`, `/api/setup/config` `private, max-age=30`, `/api/drives/clip-ids` `ETag`+`no-cache` 304 support, `lockchime community images` public max-age=3600, diagnostics `no-store`). Most endpoints have no explicit cache headers.
- Pagination: only a few endpoints (`drives?limit&page`, `clips?limit&before`, `files/ls?offset&limit`, `notifications/history?limit&offset`, `logs/{name}/page?lines&before`, `/api/charging` is unpaginated; `/api/notifications/providers` returns full map).
- Path traversal/validation is done per handler; file API restricts to `ALLOWED_BASES`.

---

## 5. WebSocket API

### 5.1 `/api/ws` (`crates/api/src/router.rs:382-445`, `crates/ws/src/lib.rs`, `crates/api/src/live_status.rs`)

- **Auth**: normal `auth_middleware` applies (path starts with `/api/`). From non-loopback you must send the session cookie in the WebSocket upgrade request (browsers do this automatically same-origin). No token in query string, no subprotocol auth. Loopback is unauthenticated.
- **Server → client messages**: JSON object `{"type": string, "data": any}` (`crates/ws/src/lib.rs:8-14`).
  - Every 30 s: `{"type":"ping","data":null}` (application-level JSON ping, not WS control frame) (`router.rs:418-422`).
  - Broadcasts (see table below).
- **Client → server**: the server ignores message contents entirely; any received frame (including WS pong or text) resets a 60 s read deadline. The web client sends `{"type":"ping"}` every 25 s (`web/src/lib/ws.ts:90-97`); two missed server pings (60 s) close the socket (`router.rs:428-437`).
- **Buffer/lag**: broadcast channel capacity 256; slow clients that lag just skip dropped messages (`router.rs:414`; `ws/src/lib.rs:28-30`).
- **No state replay**: `live_status` sends an immediate snapshot when a client connects (hub wakes `live_status::spawn`), then pushes when a fingerprint changes (checked every 2 s) or at least every 15 s heartbeat (`live_status.rs:19-20, 53-89`). Other topics have no initial snapshot; clients must fetch HTTP state on connect.
- **No client count limit** beyond broadcast subscribers. `has_clients()` used to avoid computing live_status when nobody listens.
- Degraded router mounts the same `/api/ws` (`degraded.rs:105`); only `storage_repair` events flow there.

### 5.2 Message types observed in code (grep `broadcast("`)

| type | Emitted by | `data` shape (examples) |
|---|---|---|
| `live_status` | `live_status.rs:84` | `{"status": <GET /api/status>, "drive": <GET /api/drives/status>, "car": <GET /api/system/ble-latest-sample>}` (`car` omitted if it couldn't be built; normally `{"ts": null}` when no car data) |
| `ping` | `router.rs:419` | `null` |
| `setup_status` | `setup.rs:353` | `{"status":"running"}` |
| `setup_progress` | `setup.rs:360, 399` | `{"message": "..."}` |
| `setup_phase` | `setup.rs:363` | `{"id":"...","label":"..."}` |
| `setup` | `setup.rs:342-346, 373, 400-407` | `{"status":"complete"}` / `{"status":"error","error":"...","kind":"config"|"transient"}` |
| `archive_test_status` | `setup.rs:503-506, 564-567, 654-657` | `{"stage":"installing","package":"cifs-utils"}` / `{"stage":"testing"}` |
| `update_status` | `update.rs` many (`156, 173-196, 328, 347, 443, 466, 518, 539, 595-613, 780`), `auto_update.rs:295`, `auto_update_install.rs:117` | `{"status":"running"|"checking"|"downloading"|"installing"|"complete"|"restarting"|"error", "message"?, "output"?, "error"?, ...progress}` |
| `drive_process` | `crates/drives/src/processor.rs:532-853` | progress events (`running`, counts, etc.) |
| `drive_import` | `drives_handler.rs:1002-1065` | `{"phase":"starting"}` / `{"phase":"progress","routes":N}` / `{"phase":"complete","routes":N,"processedFiles":N,"driveTags":N}` / `{"phase":"error","error":"..."}` |
| `ble_status` | `system.rs:207, 220-223, 258-261` | `{"status":"pairing"}` / `{"status":"waiting","output":"..."}` / `{"status":"error","error":"..."}` |
| `ble_install_status` | `ble.rs:1168-1199` | `{"status":"installing"|"progress"|"done"|"error", "message"?, "already_installed"?, "error"?}` |
| `cloud_status_changed` | `crates/cloud_uploader/src/state.rs` | `{"pairingState":"..."}`, `{"paired":true,...}`, etc. |
| `cloud_sync_changed` | `crates/cloud_uploader/src/state.rs, lib.rs` | `{"running":true|false}` (or `{}`) |
| `storage_repair` | `storage_repair.rs:904, 1186, 1244-1276, 1375, 1459` | `{"status":"running","phase":"...","line":"..."}` / `{"status":"error",...}` / final status records (also `needs_force` escalation) |
| `system_packages_status` | `system_packages.rs:88` | `PackagesState`-shaped progress (`state,message,progress,pending,...`) |
| `wifi_firmware_status` | `wifi_firmware.rs:141` | install state (`state,step,progress,message,...`) |

Also used by the SPA (types listed in `web/src/lib/ws.ts`, subscribed across components): `live_status`, `setup`, `setup_status`, `setup_progress`, `setup_phase`, `update_status`, `drive_process`, `drive_import`, `ble_status`, `ble_install_status`, `cloud_status_changed`, `cloud_sync_changed`, `storage_repair`, `system_packages_status`, `wifi_firmware_status`, `archive_test_status`.

### 5.3 `/api/terminal` WebSocket (`crates/api/src/terminal.rs`)

- Upgrade at `GET /api/terminal`; passes through `auth_middleware` first (so requires a web session cookie unless loopback).
- Then a **second, independent OS-credential auth** over the socket: first text message `{"type":"auth","username":"...","password":"..."}` validated against `/etc/shadow` via Perl `crypt(3)` (`terminal.rs:1-9, 301-360`).
- Server replies `{"type":"auth_ok"|"auth_failed"|"error","data":"..."}`; on success spawns `su -l <username>` attached to a PTY. Client sends `{"type":"input","data":"..."}`, `{"type":"resize","cols":N,"rows":N}`, `{"type":"ping"}`; server streams `{"type":"output","data":"..."}` and `{"type":"exit","data":"Terminal session ended"}` (`terminal.rs:88-298`).
- Rate limit 5 failed auth per 5 min per IP (`terminal.rs:26-57`). High-privilege: a companion app should probably never expose this.

---

## 6. Route inventory

Legend for **Auth**: `public` = always exempt; `pre-setup` = unauthenticated only until setup finished; `session` = session cookie or loopback (or open if no web login set); `loopback-only` = additionally rejects non-loopback peers in handler; `HA-key` = `/api/integration/*` gate (open if integration enabled and no web login, else Bearer access key); `media` = `require_login` on non-`/api` mount.

### 6.1 Status, identity, config

| Method | Path | Auth | Handler (file:line) | Summary |
|---|---|---|---|---|
| GET | `/api/health` | public | `status.rs:1069-1071` | `{"ok":true}` liveness (degraded router returns degraded JSON) |
| GET | `/api/status` | public | `status.rs:344-407` | PiStatus (temp, storage, network, uptime, snapshots, device_suffix) |
| GET | `/api/dashboard-snapshot` | session | `status.rs:1207-1223` | `{status, drive_stats, drive_status}` bundle (used by BLE proxy) |
| GET | `/api/status/storage` | session | `status.rs:633-664` | storage breakdown per virtual disk |
| GET | `/api/profile` | session | `profile.rs:8-23` | active vehicle profile: id, display_name, brand, cameras, grid, filename_regex, segment_seconds, rolling_window_minutes |
| GET | `/api/config` | session | `status.rs:667-691` | `{has_cam,has_music,has_lightshow,has_boombox,uses_ble}` as `"yes"/"no"` |
| GET | `/api/wifi` | session | `status.rs:694-786` | current SSID/connected/source, config_ssid, wlan_country |
| GET | `/api/memory` | session | `memory.rs:9-31` | `{"rss_mb":...,"vsz_mb":...}` |
| GET | `/memory` | media (HTML page) | `memory.rs:34-52`; `router.rs:332-338` | debug HTML page (cookie-gated) |
| GET | `/api/system/version` | session (also degraded) | `update.rs:967-997` | version, binary_version, sbc_model, boot_id, developer_build, device_mark |
| GET | `/api/system/check-internet` | session | `update.rs:82-103` | `{"connected":bool}` (TCP connect 8.8.8.8:443 / 1.1.1.1:443, 2 s race) |
| GET | `/api/system/rtc-status` | session | `system.rs:630-647` | `{"available":bool,"time":"..."}`; `Cache-Control: private, max-age=300` |
| GET | `/api/system/clock-status` | session | `system.rs:650-676` | `{synced,has_rtc,ntp_synced,show_warning}`; `max-age=10` |
| GET | `/api/system/ssh-pubkey` | session | `system.rs:679-689` | `{"public_key":"..."}`; `max-age=3600` |
| POST | `/api/system/ssh-keygen` | session | `system.rs:692-711` | regenerates ed25519 root key; returns `{"public_key":...}` |
| GET | `/api/system/block-devices` | session | `devices.rs:21-140` | `[{path,name,size_gb,model}]` candidate `DATA_DRIVE` disks |
| GET | `/api/config/preference` | session | `preferences.rs:123-138` | no `key`: whole prefs JSON map; with `?key=`: `{key,value,is_set}` |
| PUT | `/api/config/preference` | session | `preferences.rs:141-200` | `{key, value(any JSON), only_if_unset?}`; returns success/conflict JSON |
| GET/PUT | `/api/setup/config` | pre-setup (then session) | `setup.rs:190-253` | full `sentryusb.conf` as `{KEY:{value,active}}`; PUT writes config |
| GET | `/api/system/health-check` | session | `healthcheck.rs:45-...` | `{summary, categories:[{name, items:[{name,status,detail?}]}]}` |

### 6.2 Auth

| Method | Path | Auth | Handler | Summary |
|---|---|---|---|---|
| POST | `/api/auth/login` | public | `auth.rs:527-568` | login, sets cookie |
| POST | `/api/auth/logout` | public | `auth.rs:571-597` | clears session/cookie |
| GET | `/api/auth/check` | public | `auth.rs:600-623` | `{authenticated,auth_required}` |

### 6.3 Setup wizard

| Method | Path | Auth | Handler | Summary |
|---|---|---|---|---|
| GET | `/api/setup/status` | public | `setup.rs:155-187` | `{setup_finished,setup_running,apply_on_restart,boot_id?,error?{kind,message}}` |
| GET | `/api/setup/config` | pre-setup | `setup.rs:190-218` | merged active+commented config map |
| PUT | `/api/setup/config` | pre-setup | `setup.rs:221-253` | `HashMap<String,String>` full config write; mirrors `ARCHIVE_SERVER`; applies hostname immediately after setup; applies `DIRTY_BACKGROUND_BYTES`/`CPU_GOVERNOR`; triggers `integration::reload_setting` |
| POST | `/api/setup/run` | pre-setup | `setup.rs:442-450` | starts `run_full_setup` background; `409` if already running; `{"status":"started"}`; events over WS `setup*` |
| POST | `/api/setup/run-on-restart` | pre-setup | `setup.rs:454-465` | writes `/mutable/sentryusb-apply-on-restart`; `{"status":"pending"}`; conflict if not finished |
| GET | `/api/setup/phases` | pre-setup | `setup.rs:419-439` | `{phases:[...]}` deduped from `/sentryusb/setup-phases.jsonl` |
| POST | `/api/setup/test-archive` | pre-setup | `setup.rs:530-698` | body = config keys (`ARCHIVE_SYSTEM`: cifs/rsync/rclone/nfs + protocol fields); probes mount/ssh/rclone; `200 {success:true}` or `200 {success:false,error}`; progress on WS `archive_test_status` |
| POST | `/api/setup/find-shares` | pre-setup | `setup.rs:1112-1206` | NFS only: body `{ARCHIVE_SYSTEM:"nfs", ARCHIVE_SERVER, NFS_VERSION?}`; `{shares:[{path,clients,allowed:bool|null}], pi_address, version}` or `{error, reason, pi_address}` |
| POST | `/api/setup/preflight` | pre-setup | `setup.rs:1223-...` | body = proposed config; checks `*_SIZE` (`CAM_SIZE`,`MUSIC_SIZE`,`LIGHTSHOW_SIZE`,`BOOMBOX_SIZE`) against backingfiles; `{ok, checked, reason, requested_kb, breakdown}` (+ capacity fields) |

### 6.4 Clips & TeslaCam media

| Method | Path | Auth | Handler | Summary |
|---|---|---|---|---|
| GET | `/api/clips` | session | `clips.rs:127-147` | `?category=SavedClips|SentryClips|RecentClips` (default SavedClips), `limit` (default 20, max 200), `before=<date>`; returns array with one group `[{name, clips:[{date, path:"/TeslaCam/<cat>/<date>", files:[mp4...], event?{timestamp,city,street,reason,camera,latitude,longitude}}], hasMore}]`; newest first; reads `/mutable/TeslaCam` (symlinks into snapshot) |
| GET | `/api/clips/telemetry` | session | `clips.rs:149-292` | `?path=/TeslaCam/<cat>/<event>&file=<camera>.mp4`; parses MP4 at `/mutable/TeslaCam/...` (rejects `..`); returns `{frames:[{t,lat,lng,speed_mps,gear,autopilot,accel_pos,flags,accel_mps2_x,accel_mps2_y,steering_angle_deg}], duration_sec, has_gps, has_autopilot}`; blocking CPU work; 404 if unreadable; 403 traversal |
| GET | `/api/clips/freshness` | session | `clips_refresh.rs:156-167, 303-306` | `{snapshot_ts, refreshing, next_refresh_ts, checked_ts, server_ts}` (unix seconds) |
| POST | `/api/clips/refresh` | session | `clips_refresh.rs:311-...` | starts on-demand snapshot (`make_snapshot.sh`) if conditions/rate limit permit (min interval 180 s), never waits; returns same `Freshness` |
| GET/HEAD | `/TeslaCam/<path>` | media | `main.rs:457-468`; `teslacam_media.rs` | stream MP4s (and any file under the tree) with Range support; index-first rewrite for `[ftyp][free][mdat][moov]` files |
| GET/HEAD | `/fs/<path>` | media | `main.rs:471-478` | ServeDir of `/var/www/html/fs` (music/lightshow/boombox autofs mounts); Range via ServeDir |

Media/range details (`teslacam_media.rs:1-262`):
- For index-last Tesla MP4s (`ftyp` first, middle boxes include `mdat` and no `moov`, final `moov` to EOF, `moov <= 4 MiB`, ≤16 top-level boxes), GET/HEAD are answered by the middleware: `Content-Type: video/mp4`, `Accept-Ranges: bytes`, `ETag: "ix-<size hex>-<mtime nanos hex>"`, `Last-Modified`, single `Range: bytes=...` supported (`206` + `Content-Range`, `416` for unsatisfiable), `If-Range` honored (falls back to full file on mismatch), multi-range or malformed ranges → full `200`, HEAD supported. Body streams from disk with only the patched index (`moov` chunk offsets shifted) cached in memory (up to 256 entries keyed by path/size/mtime). Other files fall through to `ServeDir`, which also handles `Range` and `If-None-Match`/`Last-Modified`.
- Symlinks are followed (by design; `/var/www/html/TeslaCam` is a bind/autofs view of `/mutable/TeslaCam` → snapshot files). Path components with `..` are rejected by the index-first resolver and ServeDir refuses escapes.

### 6.5 Snapshots & storage

| Method | Path | Auth | Handler | Summary |
|---|---|---|---|---|
| GET | `/api/snapshots` | session | `snapshots.rs:151-276` | `{snapshots:[{id:"snap-NNN", cumulative_reclaim_bytes:u64|null, older_count, created_unix}], total_allocated_bytes, sizes_computed_at, sizes_pending}`; oldest-first; measurements async cached (15 min) |
| DELETE | `/api/snapshots/{id}` | session | `snapshots.rs:284-323` | id must start `snap-`, no `/`/`..`; calls `/root/bin/release_snapshot.sh`; `{deleted:id}` |
| GET | `/api/backingfiles/free-space` | session | `snapshots.rs:330-343` | `{total_bytes, used_bytes, available_bytes, mounted, storage_health}` |
| GET | `/api/storage/health` | session (degraded too) | `storage_repair.rs:826-880` | `{state: healthy|unmounted|corrupt|missing_images|not_repairable, external, repairable, repair_blocked, device, fstype, mounted, mountpoint:"/backingfiles", cam_disk_present, dmesg_errors:[], last_repair_log}` |
| GET | `/api/storage/repair` | session (degraded too) | `storage_repair.rs:1147-1156` | `{active, record, saved}` last repair outcome |
| POST | `/api/storage/repair` | session | `storage_repair.rs:924-...` | optional body `{"confirm_destructive":bool}`; xfs_repair flow; progress over WS `storage_repair`; `{status:"started"}`; 409 if busy/DB in use |

### 6.6 File browser / upload / download

`ALLOWED_BASES`: `/mutable`, `/mnt/cam`, `/mnt/cam/TeslaCam`, `/mutable/LicensePlate`, `/mutable/LockChime`, `/mnt/music`, `/mnt/lightshow`, `/mnt/boombox`, `/var/www/html/fs` (`files.rs:24-34`). Paths are lexically normalized and must be equal to or under a base (`files.rs:37-71`). **Not included: any archive mount, `/backingfiles`, `/root`, `/opt`, snapshot directories.** Relative paths are resolved against the first matching base (`files.rs:138-150`).

| Method | Path | Auth | Handler | Summary |
|---|---|---|---|---|
| GET | `/api/files/ls` | session | `files.rs:119-228` | `?path=&offset=&limit=&search=`; returns `{path, entries:[{name,path,is_dir,size,mod_time:"YYYY-MM-DDTHH:MM:SSZ"}], total?}`; dirs first then case-insensitive name sort; `limit>0` enables offset/limit and includes `total`; 403/404/503 errors; autofs dirs may block (spawn_blocking) |
| POST | `/api/files/mkdir` | session | `files.rs:241-251` | `{path}`; `create_dir_all`; `{success:true}` |
| POST | `/api/files/mv` | session | `files.rs:253-264` | `{source,dest}`; rename |
| POST | `/api/files/cp` | session | `files.rs:266-277` | `{source,dest}`; copy |
| DELETE | `/api/files` | session | `files.rs:284-323` | `?path=`; refuses base roots; removes file/dir recursively; tombstones deleted `/mutable/Wraps/*`; schedules snapshot symlink cleanup for SavedClips/SentryClips |
| POST | `/api/files/upload` | session | `files.rs:371-443` | multipart: fields `path` (dest dir, required), `relative_path` (optional, validated relative), `overwrite` (`"true"` to replace; default preserves existing → `409`), `file` (one file). 512 MB body limit. Staged in temp file then published (hardlink/create_new or rename). Response `{name, path, size:"<bytes as string>"}` |
| GET | `/api/files/download` | session | `files.rs:445-473` | `?path=` file; `Content-Disposition: attachment; filename="..."`, `Content-Type: application/octet-stream`, streamed (`ReaderStream`), **no Range support**, 404 for dirs |
| GET | `/api/files/download-zip` | session | `files.rs:475-496` | `?path=` dir; streams stored (no compression) ZIP with data descriptors, ZIP64 for >4 GiB/65535 entries; `Content-Disposition: attachment; filename="<dir>.zip"`; **no Range** |
| POST | `/api/files/download-zip-multi` | session | `files.rs:498-535` | form field `paths` = JSON-encoded array of paths (Form extractor); same streaming ZIP (`download.zip`); 400/403/404 plain text errors |

### 6.7 Logs, diagnostics, health

| Method | Path | Auth | Handler | Summary |
|---|---|---|---|---|
| GET | `/api/logs/bluetooth/bundle` | session (must precede `{name}`) | `ble_debug.rs:404-...` | `text/plain` full BLE diagnostics bundle |
| GET | `/api/logs/{name}` | session (degraded too; `setup` pre-setup) | `logs.rs:36-113` | tail text/plain up to 512 KiB; `name` in archiveloop, setup, diagnostics, syslog, kern, auth, daemon, sentryusb, sentryusb-ble, or `bluetooth` (live text dump); unknown names fall back to `/var/log/<name>`; rejects `..`,`/`,`\`; known-but-missing returns `200 ""` |
| GET | `/api/logs/{name}/page` | session (degraded too) | `logs.rs:129-...` | `?lines=50&before=<offset>&cursor=<id>`; JSON `{content, before:u64|null, has_more}`; newest page first, scroll backwards; 409 on rotation (`cursor` check) |
| GET | `/api/logs/{name}/tail` | session (degraded too) | `logs.rs:352-...` | `?cursor=<opaque>`; JSON `{content, cursor, before, reset, has_more}`; bounded append-only delta for live tailing (cursor binds inode+preceding bytes; rotation yields `reset:true`); `Cache-Control: no-store` |
| GET | `/api/diagnostics` | session (degraded too) | `healthcheck.rs:850-...` | cached diagnostics report (`/tmp/diagnostics.txt`) text |
| POST | `/api/diagnostics/refresh` | session (degraded too) | `healthcheck.rs:572-580` | regenerates report file; `{success:true}` |
| POST | `/api/diagnostics/download` | session (degraded too) | `healthcheck.rs:584-601` | fresh capture as `text/plain` attachment `sentryusb-diagnostics-<UTC>.txt`, `Cache-Control: no-store` |
| GET | `/api/system/health-check` | session | `healthcheck.rs:45-...` | structured health report |

### 6.8 Drives, telemetry, analytics

| Method | Path | Auth | Handler | Summary |
|---|---|---|---|---|
| GET | `/api/drives` | session | `drives_handler.rs:148-225` | Without `limit`: full cached JSON array of `DriveSummary` (camelCase). With `limit`: page envelope `{drives, tags, total, page, limit, revision, capabilities:{additiveTags:true}, stats:{count,totalDistanceMi,totalDistanceKm,totalDurationMs,fsdEngagedMs,fsdDistanceMi,fsdDistanceKm,fsdPercent,fsdDisengagements,autopilotEngagedMs,autopilotPercent,tessieCount}}`. Filters: `from`, `to` (compare `startTime` strings, `to` exclusive), `tag`, `min_distance`, `sort=asc` (default newest first). `limit` clamped 1–100 (default 10 when `limit` given), `page` 1-based |
| GET | `/api/drives/routes` | session | `drives_handler.rs:404-438` | `?starts=<comma list ≤20>&max_points=2..2000` (default 500); cached route previews / `RouteOverview` JSON; when `starts` given `max_points` capped at 100 |
| GET | `/api/drives/clip-ids` | session | `drives_handler.rs:227-272` | `{"<startTime>":["<clip id>",...]}`; `ETag`+`Cache-Control: no-cache`, supports `If-None-Match` → `304` |
| GET | `/api/drives/tags` | session | `drives_handler.rs:440-452` | JSON array of all drive tag strings |
| GET/POST | `/api/drives/process` | session | `drives_handler.rs:522-574` | GET = processing status; POST starts processing new clips: query `post_archive=1` (delegates keep-awake to archiveloop) and optional `archive_cycle=<id>` (409 if stale/cancelled); `409` if importing/processing/archiving; `{success:true}` |
| GET | `/api/drives/status` | session | `drives_handler.rs:455-494` | alias of processing status: `{running, process_eta_seconds, process_eta_state, process_job_id, process_started_at, process_sampled_at, importing, archiving, archive_work_running, process_current?, process_total?, ...archive_status.json fields (phase,current,total,bytes_remaining,...), archive_cycle:{id,cancelling}|null}` |
| POST | `/api/drives/reprocess` | session | `drives_handler.rs:577-611` | reprocess all clips in background; `{success:true}` |
| POST | `/api/drives/check-summon` | session | `drives_handler.rs:614-648` | re-extract summon evidence; `{success:true}` |
| GET | `/api/drives/migration-status` | session | `drives_handler.rs:497-518` | `{active, done, total, pct, error, disk_full}` |
| GET | `/api/drives/stats` | session | `drives_handler.rs:651-679` | cached drive stats JSON + `processed_count` (fields: `latest_drive_end, drives_count, routes_count, processed_count, total_distance_*, total_duration_ms, fsd_*, autosteer_*, tacc_*, assisted_percent`; see `web/src/lib/api.ts:79-100`) |
| GET | `/api/drives/fsd-analytics` | session | `drives_handler.rs:682-744` | `?period=day|week|all` (default/week); `FsdAnalytics` (snake_case) incl. `daily: FsdDayStats[]`; week uses cached JSON |
| GET | `/api/drives/safety-analytics` | session | `drives_handler.rs:747-787` | `?period=day|week|month|all` (default month); `SafetyAnalytics` (camelCase) with `score` breakdown and `daily` |
| GET | `/api/drives/{id}` | session | `drives_handler.rs:275-402` | `{id}` numeric or start-time id; full `Drive` (camelCase) with `points: [[lat,lng,timeMs,speedMps]]`, `gearStates`, `fsdStates`, `fsdEvents`, `clipIds`, tags, FSD/autosteer/TACC stats, safety fields, battery/climate/tire/odometer/location summary; 404 if ambiguous; 409 if changed while loading |
| GET | `/api/telemetry/tire-history` | session | `drives_handler.rs:1438-1519` | `?days=1..365` (default 30); `{points:[{ts(ms),fl?,fr?,rl?,rr?}], days}`; cached 60 s, even-stride ≤2000 pts |
| GET | `/api/drives/{id}/battery-series` | session | `drives_handler.rs:1354-1421` | `{points:[{ts(ms),batteryPct?}]}` within drive clip window |
| GET | `/api/drives/{id}/temperature-series` | session | `drives_handler.rs:1274-1351` | `{points:[{ts(ms),interiorC?,exteriorC?}]}` |
| PUT | `/api/drives/{id}/tags` | session | `drives_handler.rs:1226-1263` | `{tags:[string], add?:bool}` (replace or add); nudges cloud; `{success:true}` |
| DELETE | `/api/drives/data` | session | `drives_handler.rs:1092-1120` | wipe all drive data; `{deleted:true}`; 409 if processing/importing/archiving |
| POST | `/api/drives/bulk-delete` | session | `drives_handler.rs:1129-1223` | `{ids:[string]}`; `{deleted, drives, not_found:[]}` |
| GET | `/api/drives/data/download` | session | `drives_handler.rs:836-894` | streams full export JSON (`Content-Disposition: drive-data.json`) generated to temp file then unlinked |
| POST | `/api/drives/data/upload` | session | `drives_handler.rs:936-1069` | raw body = JSON export; imports on blocking pool; WS `drive_import`; returns `{imported, routes, processedFiles, driveTags}`; 409 if busy |
| GET | `/api/drives/data/import-history` | session | `drives_handler.rs:1072-1089` | `{history:[...]}` last 20 import records |
| POST | `/api/drives/data/export-for-sync` | session | `drives_handler.rs:897-933` | regenerates archive-sync JSON mirror; `{status:"ok",bytes}` |

Drive shapes: `crates/drives/src/types.rs` — `DriveSummary` (line 341, camelCase), `Drive` (line 278, camelCase), `FsdEvent`, `FsdAnalytics` (line 508, snake_case), `SafetyAnalytics` (line 577, camelCase), `RouteOverview` (line 633). `points` in `Drive` are `[lat, lng, timeMs, speedMps]`.

### 6.9 Charging & climate (car controls over BLE)

| Method | Path | Auth | Handler | Summary |
|---|---|---|---|---|
| GET | `/api/charging` | session | `charging.rs:668-686` | `?fresh=true` clears cache; `{"sessions":[ChargeSessionSummary...]}` newest first (`id` = start unix secs; `startMs,endMs,durationSecs,location,locationLat,locationLon,energyAddedKwh,energyUsedKwh,efficiencyPct,peakPowerKw,startSoc,endSoc,startRangeMi,endRangeMi,chargeLimitSoc,tags,cost,rate,currency,fastCharging,costOverridden,atHome`); 15 s SWR cache, SQLite projection |
| GET | `/api/charging/current` | session | `charging.rs:963-998` | `CurrentCharge` camelCase: `charging, soc, limitSoc, limitAdjustable, powerKw, currentA, voltageV, rateMph, energyAddedKwh, minutesToFull, rangeMi, chargingAmps, maxChargingAmps, chargePortOpen, controlsAvailable, controlsValidUntilTs`; 10 s cache |
| GET/PUT | `/api/charging/rates` | session | `charging_rates_editor.rs:18-62` | GET `{document:{<rate pref keys>}}`; PUT body `{expected:<map>, document:<map>}` optimistic concurrency (409 if changed); allowed keys = `RATE_CONFIG_KEYS`; returns `{document}` |
| POST | `/api/charging/action` | session | `charging.rs:1068-1132` | `{action:"start"|"stop"|"setAmps"|"setLimit", value?:int}`; server gates on BLE health + freshness (409) and bounds (setLimit 50–100, setAmps 1..reported max); runs `/root/bin/sentryusb-ble-action <verb>` 30 s timeout; `{ok:true}` or 502 |
| GET | `/api/charging/tags` | session | `charging.rs:1140-1163` | string array, includes derived `Home` if geofence set |
| GET | `/api/charging/home-sessions` | session | `charging.rs:1168-1189` | `{count, home_set}` |
| POST | `/api/charging/bulk-delete` | session | `charging.rs:1255-...` | `{ids:[string]}` start-timestamp ids; `{deleted, sessions}` |
| GET | `/api/charging/{id}` | session | `charging.rs:690-762` | `id=i64` start secs; flattened `ChargeSessionDetail`: summary fields + `avgPowerKw, peakCurrentA, avgCurrentA, peakVoltageV, avgVoltageV, peakRateMph, points:[ChargePoint...]` (camelCase); 404 |
| PUT | `/api/charging/{id}/tags` | session | `charging.rs:1191-1210` | `{tags:[string]}`; `{success:true}` |
| PUT | `/api/charging/{id}/cost` | session | `charging.rs:1220-1246` | `{amount:f64|null}`; null clears override; `{success:true}` |
| POST | `/api/climate/action` | session | `climate.rs:47-104` | `{action:"on"|"off"|"setTemp", value?:f64}` (15.0–28.0 °C, 1 decimal); BLE health gate (409); `{ok:true}` or 502 |

### 6.10 BLE, keep-awake, away mode, travel mode, keep-accessory

| Method | Path | Auth | Handler | Summary |
|---|---|---|---|---|
| GET/POST | `/api/system/ble-enabled` | session | `ble.rs:181-241` | GET `{enabled}`; POST `{enabled:bool}` writes `BLE_ENABLED=yes|no` (auto-selects first external adapter) |
| GET/POST | `/api/system/ble-keep-awake-enabled` | session | `ble.rs:291-363` | GET `{enabled, blocked_by}`; POST `{enabled:bool}` writes `BLE_KEEP_AWAKE_ENABLED`, 409 if another keep-awake provider is configured |
| POST | `/api/system/ble-vin` | session | `ble.rs:367-411` | `{vin}` 17 alphanumeric chars, uppercased; writes `TESLA_BLE_VIN`; `{vin}` |
| GET | `/api/system/ble-connected` | session | `ble.rs:553-614` | `{last_success_ts, seconds_ago, sample_count_10min, radio_owner, archiving, configured, health:{...}}` |
| GET | `/api/system/ble-latest-sample` | session | `ble.rs:785-995` | Latest car sample: `{ts:null}` when none, else `{ts, seconds_ago, battery_pct, interior_temp_c, exterior_temp_c, hvac_on, driver_temp_setting_c, min_avail_temp_c, max_avail_temp_c, tire_fl_psi, tire_fr_psi, tire_rl_psi, tire_rr_psi, odometer_mi, location_name, at_home, field_secs_ago:{battery_pct,interior_temp_c,exterior_temp_c,tires,tire_fl,tire_fr,tire_rl,tire_rr}, sentry_mode, charging_state, shift_state, shift_state_seconds_ago, source, body_controller_seconds_ago}`; coords not returned (only derived `at_home`); 10 s cache |
| POST | `/api/system/ble-force-poll` | session | `ble.rs:1000-1013` | sends SIGUSR1 to `sentryusb-telemetry`; `{queued:true}` |
| GET | `/api/system/ble-adapters` | session | `ble.rs:1027-1069` | `{current:"hci0", default:"hci0", available:[{id,source:"onboard"|"external",address}]}` |
| POST | `/api/system/ble-adapter` | session | `ble.rs:1087-1155` | `{adapter:"hciN"}`; validates sysfs; writes `BLE_ADAPTER`; restarts telemetry + ble services; `{adapter}` |
| POST | `/api/system/ble-install` | session | `ble.rs:1159-1211` | background keypair setup; WS `ble_install_status`; `{status:"started", already_installed}` |
| POST | `/api/system/ble-pair` | session | `system.rs:178-267` | body optional `{"driver_key":bool}` (default Owner); requires BLE enabled + VIN; runs BLE pairing verb (120 s timeout); WS `ble_status`; `{"status":"pairing_started"}` |
| POST | `/api/system/ble-reset-pair` | session | `system.rs:297-334` | clears phone bonds, PIN files, restarts `sentryusb-ble.service`; `{status:"reset", removed_bonds:[], pin_cleared, ble_service_restarted}` |
| GET | `/api/system/ble-status` | session | `system.rs:413-543` | `?quick=true` skips vehicle probe; `{status: not_paired|keys_generated|paired|repair_required, vin, binaries_installed, note?}` |
| POST | `/api/keep-awake/start` | session | `keep_awake.rs:363-375` | `{mode?:"manual"|"auto", duration_min?}` (default manual/10 min); returns status JSON |
| GET | `/api/keep-awake/status` | session | `keep_awake.rs:392-395` | `{state, mode, expires_at?, remaining_sec?}` |
| POST | `/api/keep-awake/heartbeat` | session | `keep_awake.rs:378-384` | `{state:"..."}` |
| POST | `/api/keep-awake/stop`, DELETE `/api/keep-awake` | session | `keep_awake.rs:386-390` | `{success:true}` |
| POST | `/api/away-mode/enable` | session | `away_mode.rs:1111-1184` | `{duration_min:1..1440}`; returns status snapshot; 409 in auto mode; requires AP profile |
| POST | `/api/away-mode/disable`, DELETE `/api/away-mode` | session | `away_mode.rs:1187-1208` | `{success:true}` (no-op in auto mode) |
| GET | `/api/away-mode/status` | session | `away_mode.rs:1211-1238` | `{mode:"manual"|"auto", state:"idle"|"active", has_rtc, ap_starting, ap_on, ap_start_error?, expires_at?, remaining_sec?, enabled_at?, is_home?}` + AP info + auto-mode geofence/GPS freshness fields |
| POST | `/api/away-mode/mode` | session | `away_mode.rs:1246-1344` | `{mode:"auto"|"manual"}`; persists `AWAY_MODE_AUTO_ENABLED`; returns status snapshot |
| GET/PUT | `/api/away-mode/config` | session | `away_mode.rs:1347-1413` | `{home_lat,home_lon,home_radius_m}` (shared center `KEEP_ACCESSORY_HOME_LAT/LON`, radius `AWAY_MODE_HOME_RADIUS_M` 20–2000) |
| GET | `/api/travel-mode/status` | session | `travel_mode.rs:88-90` | `{enabled, half_snapshots, fast_retry, snapshot_interval_sec}` |
| POST | `/api/travel-mode` | session | `travel_mode.rs:108-160` | `{enabled, half_snapshots?, fast_retry?}`; returns `{ok:true,...status}` |
| POST | `/api/system/keep-accessory` | session | `keep_accessory.rs:24-105` | `{"on":bool}`; BLE verb keep-accessory-on/off (30 s); `{ok:true,on}` or 502 |
| GET/PUT | `/api/system/keep-accessory-config` | session | `keep_accessory.rs:111-262` | GET `{enabled,home_lat,home_lon,home_radius_m}`; PUT `{enabled?,home_lat?,home_lon?,home_radius_m?,freeze_home_as?}` → `{ok:true, frozen}` |
| GET | `/api/system/keep-accessory-gps` | session | `keep_accessory.rs:271-279` | `{lat,lon,ts}` or nulls |

### 6.11 Notifications & mobile pairing

| Method | Path | Auth | Handler | Summary |
|---|---|---|---|---|
| POST | `/api/notifications/generate-code` | session | `notifications.rs:206-262` | Mints 6-char code from `ABCDEFGHJKLMNPQRSTUVWXYZ23456789` (no 0/O/1/I/L), 5 min expiry, max 3 active; registers with `POST {SENTRY_NOTIFICATION_URL}/register-code`; returns `{code, expires_at(RFC3339)}`; auto-enables `MOBILE_PUSH_ENABLED=true`; 429 when 3 active, 502 on backend error |
| GET | `/api/notifications/paired-devices` | session | `notifications.rs:310-345` | Proxy `GET {base}/devices?device_id=<id>` with `X-Device-Secret`; backend JSON passed through (or `{raw}`) |
| DELETE | `/api/notifications/paired-devices/{id}` | session | `notifications.rs:348-390` | Proxy `DELETE {base}/devices/{id}?device_id=<id>` with `X-Device-Secret` |
| POST | `/api/notifications/test` | session | `notifications.rs:408-478` | Sends test push to Sentry Connect backend only; records history `type:"test"`; `200 {"status":"ok"}` or `502 {"status":"error","error":...}` |
| POST | `/api/notifications/send` | session | `notifications.rs:741-775` | `{title, message, summary?, type?("start"|"finish"), notification_type?, archive_total_count?}`; gate-checked per type; fans out to all configured providers; returns `{skipped:true,reason:"type_disabled",type}` or `{status:"ok",attempted,providers:[],failed:[]}` |
| GET/PUT | `/api/notifications/settings` | session | `notification_center.rs:185-203` | `NotificationSettings`: booleans `archive_start, archive_complete, archive_error, temperature, keep_awake_failure, update, drives, rtc_battery, music_sync, keep_accessory, storage_repair`; PUT body is that object (stored in prefs `notify_*`) |
| GET | `/api/notifications/settings/check?type=<t>` | session | `notification_center.rs:389-413` | `{type, enabled}` |
| GET/PUT | `/api/notifications/providers` | session | `notification_providers.rs:63-91` | GET `{values:{KEY:value,...}}` scoped to provider keys + `NOTIFICATION_TITLE` (secrets included in plaintext, e.g. tokens/passwords); PUT `{expected:<map>, changes:<map>}` optimistic concurrency (409), auto-sets `*_ENABLED` based on required fields; `Cache-Control: no-store` |
| GET/POST/DELETE | `/api/notifications/history` | session | `notification_center.rs:214-354` | GET `?type=&limit=50&offset=0` → `{events:[NotificationEvent], total, limit, offset}` newest first, max 500 persisted; POST appends `NotificationEvent`; DELETE clears |
| DELETE | `/api/notifications/history/{id}` | session | `notification_center.rs:357-372` | removes one event |

`NotificationEvent` (`notification_center.rs:26-47`): `{id, ts, type, title, message, summary?, provider_errors?:{provider:msg}, providers:[], results:{provider:"ok"|"error"}}`.

**Pairing / push protocol relevant to mobile companions** (`notifications.rs:1-20, 68-127, 264-303`; `crates/notify/src/sentry_connect.rs`):
- Pi persists `notification-credentials.json` at `/root/.sentryusb/notification-credentials.json` (0600, dir 0700): `{"device_id": 64-hex, "device_secret": 128-hex}`, generated randomly once (not hardware-bound).
- Flow: web UI (or app via Pi API) calls `POST /api/notifications/generate-code` → Pi calls `POST {base}/register-code` with `{device_id, device_secret, code, hostname}` → returns `{code, expires_at}` → user enters code in the Sentry Connect app (or app finalizes directly with the backend) → app/backend completes pairing; Pi then lists/removes devices by proxying to backend with `X-Device-Secret`.
- Push send: `POST {base}/send` with headers `X-Device-Secret: <device_secret>` and JSON `{title, message, device_id, notification_type?, live_activity?{action:"start",phase:"archiving",current:0,total,device_name}}` (`live_activity` only for `type:"start"` + `notification_type:"archive_start"` + `archive_total_count`).
- Base URL default `https://notifications.sentry-six.com`, overridable by `SENTRY_NOTIFICATION_URL` env or `sentryusb.conf` (third-party/Android relay supported).
- Wiki describes the app-initiated flow ("The app pairs itself, so there's no code to type") — the Pi still mints/registers the code via the API above (`wiki/Notifications.md:115-118`).
- Push retries for failed mobile sends are persisted (`crates/api/src/push_retry.rs`).

### 6.12 Cloud (Sentry Cloud) pairing

| Method | Path | Auth | Handler | Summary |
|---|---|---|---|---|
| GET | `/api/cloud/status` | session | `cloud.rs:21-39` | `{paired, userId, piId, pairedAt, lastUploadAt, lastUploadError, mutableSync, pendingRouteCount, totalUploadedRouteCount, dekRotationGeneration, cloudBaseUrl, pairingState, pairingError, credentialsLoadError}` |
| GET | `/api/cloud/queue?limit=1..200` | session | `cloud.rs:109-136` | `{entries:[...], pending, limit}` (default 100) |
| POST | `/api/cloud/pair/begin` | session | `cloud.rs:46-62` | `{code}` exactly 6 digits; `202 {"ok":true}` or 400/409 |
| POST | `/api/cloud/pair/cancel` | session | `cloud.rs:64-67` | `{ok:true}` |
| POST | `/api/cloud/unpair` | session | `cloud.rs:69-78` | `{ok:true}` |
| POST | `/api/cloud/upload-now` | session | `cloud.rs:80-83` | nudges uploader; `202 {"ok":true}` |
| POST | `/api/cloud/backfill-ble` | session | `cloud.rs:85-101` | `{ok:true, queued:N}` |

### 6.13 Updates, packages, firmware, backup/restore

| Method | Path | Auth | Handler | Summary |
|---|---|---|---|---|
| POST | `/api/system/update` | session | `update.rs:113-202` | optional body `{"version":"vX.Y.Z"}` (empty = latest); takes update lock; background install; progress over WS `update_status`; `{"status":"started"}`; 409 if already running or startup verification pending; reboots on success |
| GET | `/api/system/update-status` | session | `update.rs:1313-1330` | last cached check JSON from `/tmp/sentryusb-update-check.json` (or `{update_available:false,checked_at:""}`) |
| POST | `/api/system/check-update` | session | `update.rs:1122-1131` | `?include_prerelease=true` (also honors pref `update_channel=prerelease`); returns `{current_version, checked_at, update_available, latest_version, release_url, release_notes, stable:{version,release_url,release_notes,available}, prerelease?:{...}, revert_stable?, revert_prerelease?, error?}` (note: `check_for_update` always `200` with `error` field) |
| POST | `/api/system/after-archive` | loopback-only | `auto_update.rs:222-230` | 403 non-loopback; runs automatic-update coordinator for current archive cycle |
| GET/DELETE | `/api/system/update-file` | session | `update_file.rs:684-711` | GET `{staged: null | {version, developer_build, built_at, commit, note, installed_version, newer_than_installed, board, has_board_build, checksums_ok, boards, files:[{name,size}], size, uploaded_at}}`; DELETE discards staged upload |
| POST | `/api/system/update-file` | session | `update_file.rs:655-680` | raw zip body (no body limit layer; handler streams); validates manifest/board/checksums; returns staged summary or 4xx refusal `{error}`; 409 if install/upload running |
| POST | `/api/system/update-file/install` | session | `update_file.rs:713-741` | installs staged zip and reboots; `{status:"started"}`; 404 if nothing staged |
| GET | `/api/system/packages` | session | `system_packages.rs:238-243` | `PackagesState` + `supported`: `{state:"idle"|"checking"|"installing"|"restart_needed"|"failed", message, progress, updated_at, checked_at, pending:[{name,from,to,boot}], supported}` |
| POST | `/api/system/packages/check` | session | `system_packages.rs:245-284` | `202 {"started":true}`; WS `system_packages_status` |
| POST | `/api/system/packages/install` | session | `system_packages.rs:293-325` | `{include_boot?:bool}`; `202 {"started":true}`; 409 if archiving/running |
| GET | `/api/system/wifi-firmware` | session | `wifi_firmware.rs:304-344` | `{eligible, supported_board, model, running_version, installed_version, target_version, up_to_date, symptom_detected, symptom_detail, can_rollback, reboot_pending, pinned, install:<InstallState>}` |
| POST | `/api/system/wifi-firmware/install` | session | `wifi_firmware.rs:349-385` | `202 {"started":true,"note":...}`; WS `wifi_firmware_status`; Wi-Fi drops ~20 s |
| POST | `/api/system/wifi-firmware/rollback` | session | `wifi_firmware.rs:542-...` | restores stock firmware |
| POST | `/api/system/backup` | session | `backup.rs:562-649` | `?force=1`; builds backup envelope (config, preferences, optional SSH/rclone/BLE keys, notification creds, drive data) to configured `backup_location` (ssd/archive); `{success:true,date,location}` or `{success:true,skipped:true,reason:"no changes detected",...}`; 500 on failure |
| GET | `/api/system/backups` | session | `backup.rs:671-740` | array of `{date, timestamp, location:"ssd"|"archive", size, filename}` merged/deduped, newest first; 60 s cache with background refresh |
| GET | `/api/system/backup/{date}` | session | `backup.rs:746-769` | JSON attachment of `sentryusb-backup-<date>.json` from archive then local; path checks on `date` |
| POST | `/api/system/restore` | session | `backup.rs:803-...` | body = backup envelope `{version,date,timestamp,hostname,config,preferences,drive_data_included,ssh_private_key?,ssh_public_key?,rclone_config?,ble_private_key?,ble_public_key?,notification_credentials?}`; writes config + prefs + keys; returns JSON result |

### 6.14 System control

| Method | Path | Auth | Handler | Summary |
|---|---|---|---|---|
| POST | `/api/system/reboot` | session (degraded too) | `system.rs:15-18` | spawns `reboot`; `{success:true}` |
| POST | `/api/system/shutdown` | session (degraded too) | `system.rs:21-32` | `poweroff`/`shutdown -h now`/`systemctl poweroff`; `{success:true}` |
| POST | `/api/system/toggle-drives` | session | `system.rs:35-60` | toggles USB gadget active state under cycle lock; `{success:true}` or 500 |
| POST | `/api/system/gadget-enable` | session (degraded too) | `system.rs:63-86` | idempotent enable; `{success:true}`; 409 during storage repair |
| POST | `/api/system/gadget-disable` | session (degraded too) | `system.rs:89-104` | idempotent disable; `{success:true}` |
| POST | `/api/system/trigger-sync` | session | `system.rs:108-129` | forces archiveloop into archive cycle via canary files; `{success:true}`; 409 if cycle active |
| POST | `/api/system/cancel-archive` | session | `system.rs:131-155` | `{cycle_id}`; `202 {"success":true}` or 409 if cycle ended |
| POST | `/api/system/speedtest/upload` | session | `system.rs:585-617` | raw body counted/discarded, cap 1 GiB; `{bytes, ms}` |
| GET | `/api/system/speedtest` | session | `system.rs:561-577` | 64 MB `application/octet-stream` stream (1000 × 64 KiB random chunk), `no-cache` |
| GET | `/api/system/ping` | session | `system.rs:621-627` | `{"ok":true}`, `Cache-Control: no-store` |

### 6.15 Lock chime, community, support, preferences

| Method | Path | Auth | Handler | Summary |
|---|---|---|---|---|
| GET | `/api/lockchime/list` | session | `lock_chime.rs:1032-1084` | `{sounds:[{name,size,active,gain_db}], active_name, active_set, active_gain_applied, ass_active_name, ass_active_set, ass_active_gain_applied}` |
| POST | `/api/lockchime/upload` | session | `lock_chime.rs:1086-1174` | multipart raw body, `.wav` ≤1 MB, mono-normalized, duration-limited; `{success:true,name,duration,size}` |
| POST | `/api/lockchime/activate/{filename}` | session | `lock_chime.rs:1176-1242` | copies chime to car image; JSON result |
| POST | `/api/lockchime/activate-ass/{filename}` | session | `lock_chime.rs:1244-1302` | same for ASS chime |
| POST | `/api/lockchime/clear-active`, `/clear-ass-active` | session | `lock_chime.rs:1304-1350` | clear active chime(s) |
| DELETE | `/api/lockchime/{filename}` | session | `lock_chime.rs:1352-1420` | delete chime file |
| PUT | `/api/lockchime/volume/{filename}` | session | `lock_chime.rs:1422-1468` | `{gain_db:float}` clamped |
| GET/PUT | `/api/lockchime/random-config` | session | `lock_chime.rs:1470-1552` | `{enabled,mode,interval,hour,day}` |
| POST | `/api/lockchime/randomize`, `/randomize-on-connect` | session | `lock_chime.rs:1554-1624` | trigger randomization |
| GET | `/api/lockchime/ble-shift-state` | session | `lock_chime.rs:1626-1659` | BLE-derived shift state for chime scheduler |
| GET | `/api/lockchime/community/library` | session | `community.rs:165-171` | proxy `GET https://api.sentry-six.com/lockchime/library` (query passed through, `X-Passcode` forwarded); failure → `{chimes:[],total:0}` 200 |
| GET | `/api/lockchime/community/stream/{code}` | session | `community.rs:173-208` | proxies chime audio bytes |
| POST | `/api/lockchime/community/upload` | session | `community.rs:210-242` | proxy JSON upload |
| POST | `/api/lockchime/community/download/{code}` | session | `community.rs:244-...` | downloads and installs community chime locally |
| POST/PUT/DELETE | `/api/lockchime/community/admin/validate`, `edit/{code}`, `delete/{code}` | session | `community.rs:365-435` | admin proxy (requires `X-Passcode` forwarded) |
| GET | `/api/wraps/library`, `/api/wraps/thumbnail/{code}`, `/api/wraps/preview/{code}` | session | `community.rs:437-463` | library proxy (`wraps` key) / PNG images (`Cache-Control: public, max-age=3600`) |
| POST | `/api/wraps/upload`, `/api/wraps/download/{code}`, admin validate/edit/delete | session | `community.rs:465-676` | proxy/install/admin |
| POST | `/api/support/ai/conversations` | session + Origin/Host/Sec-Fetch-Site checks | `support.rs:639-662` | body `{message(1..5000), clientMessageId, disclosureAccepted:true, disclosureVersion:"rusty-ai-support-2026-10-31-anthropic"}`; proxies `https://api.sentry-six.com/ai-support/conversations` injecting `x-sentry-product: sentry-usb-rusty`, `clientVersion`, `deviceContext`; response headers include conversation token |
| DELETE | `/api/support/ai/conversations/{id}` | session + checks | `support.rs:732-752` | UUID id; proxies DELETE |
| GET/POST | `/api/support/ai/conversations/{id}/messages` | session + `x-auth-token` (conversation token) + origin checks | `support.rs:669-730` | GET `?since=<msg uuid>`; POST `{content, clientMessageId}`; streamed/proxied response (AI_GENERATION_TIMEOUT 120 s) |
| POST | `/api/support/ai/conversations/{id}/file-decisions` | session + token | `support.rs:754-781` | `{messageId, requestIndex, decision, consentVersion}` |
| POST | `/api/support/ai/conversations/{id}/files` | session + token; 3 MB limit | `support.rs:783-820` | multipart file upload to AI support |
| POST | `/api/support/local-actions/{id}` | session + click in authenticated UI | `ai_local_actions.rs:62-...` | allowlisted actions only (`set-archive-sentry-without-recent`, `enable/disable-archive-{saved,sentry,recent,track-mode}`); edits config keys; returns summary JSON; 404 unknown |

### 6.16 Home Assistant integration (`/api/integration/v1/*` and settings routes)

Auth: `integration::gate` runs **before** normal auth for every path under `/api/integration` (`auth.rs:350-356`; `integration/mod.rs:114-173`).
- If `HOME_ASSISTANT_ENABLED` is false (`false/no/off/0`): every `/api/integration/*` returns `404 {"error":"The Home Assistant integration is turned off..."}`. Default is **on**.
- `/api/integration/v1/info` and `/api/integration/v1/pair` are always open.
- If the Pi has **no web login**: all integration routes are open.
- With a web login: `GET`/`HEAD` allowed with `Authorization: Bearer <access_key>`; `POST /api/integration/v1/check-update` and `POST /api/integration/v1/command` allowed with key; anything else 401 with `WWW-Authenticate: Bearer`. A session cookie or loopback does **not** substitute for the key on `/api/integration/*`. Keys are separate from web sessions (stored under `/mutable`, up to 10, revoked when login changes).

| Method | Path | Auth | Summary |
|---|---|---|---|
| GET | `/api/integration/v1/info` | open | `{id, name:"Sentry USB", version, model, api:1, auth_required, car_enabled}`; `id` is stable 10-hex hash (`device_id()`, `integration/reading.rs:166-191`) |
| POST | `/api/integration/v1/pair` | open | `{username?, password?, client_name?, replaces?}`; shared login lockout; `{access_key}` (`Cache-Control: no-store`); 409 if no web login; 401/429 |
| GET | `/api/integration/v1/status` | key when web login | `status_json`: `{id, version, updated_at(RFC3339), units:{fahrenheit,miles,psi}, controls:{charging,climate,sentry}, car:{enabled, battery_level, charge_limit, charging_state, range_km, charger_power_kw, inside_temp_c, outside_temp_c, sentry_mode, charge_port_open, charging_amps, max_charging_amps, climate_on, climate_target_temp_c, tire_pressure_{fl,fr,rl,rr}_bar, odometer_km, bluetooth_connected, data_updated_at}, pi:{archive_state, last_archive_at, storage_free_gb, storage_used_percent, storage_total_gb, storage_reserve_gb, storage_health, cleanup_state, cpu_temp_c, fan_rpm, supply_voltage_v, uptime_s, usb_state, drives_active, last_camera_write_s, wifi_signal_dbm, wifi_rx_mbps, wifi_tx_mbps, wifi_ssid, wifi_ip, snapshot_count, update_available, latest_version}}` (metric units; no car location) (`integration/reading.rs:367-...`) |
| POST | `/api/integration/v1/check-update` | key (or open if no login) | `{update_available, latest_version}`; 502 `{error}`; throttled to 1/min |
| POST | `/api/integration/v1/command` | key | `{command, value?}`; commands: `set_charge_limit` (50–100), `set_charging_amps` (1–80), `start_charging`, `stop_charging`, `open_charge_port`, `close_charge_port`, `climate_on`, `climate_off`, `set_climate_temperature` (15–28), `sentry_on`, `sentry_off`; permission flags `HOME_ASSISTANT_CONTROL_{CHARGING,CLIMATE,SENTRY}` default off; 403 without permission, 400/409 as per underlying handlers (`integration/control.rs:1-200`) |
| GET | `/api/home-assistant` | session (normal) | `{enabled, auth_required, connections:[{id,name,created_at,last_used_at}]}` (`integration/mod.rs:299-327`) |
| DELETE | `/api/home-assistant/connections/{id}` | session (normal) | revokes access key (`integration/mod.rs:329-339`) |

Note: `/api/home-assistant*` routes are in `integration::routes()` and are merged into both full and degraded routers; because they don't start with `/api/integration`, `is_integration_path` is false and they go through normal session auth (`integration/mod.rs:114-116, 344-356`).

### 6.17 Degraded-router-only behaviour

- `/api/health` and `/api/status`: `200 {"degraded":"database_unavailable"|"footage_unavailable","degraded_reason":"..."}` (`degraded.rs:61-68`).
- Allowlist routes listed in section 2; `/api/logs/{name}` there maps to `get_log_tail` (no live bluetooth dump).
- Catch-all `/api/{*rest}` → `503 {"error":<kind>,"reason":...}` (`degraded.rs:70-79, 109`).
- Integration `info`, `pair`, `/api/home-assistant` still work; integration `status` returns 503 via catch-all (test at `degraded.rs:146-159`).

---

## 7. Selected request/response shapes (exact field names)

### 7.1 `GET /api/status` (`PiStatus`, `status.rs:301-342`)

```
cpu_temp: string (millidegrees C as string, e.g. "51234")
num_snapshots: string ("0")
snapshot_oldest / snapshot_newest: string (unix secs as string)
total_space / free_space: string (bytes as string)
uptime: string (seconds as string)
drives_active: "yes"|"no"
udc_state: string
cam_last_write_secs: i64 (-1 unknown)
wifi_adapters: [{device, ssid, ip, freq(Hz string), band?, channel?, connected,
                 strength("52/70"), signal_dbm?, link_rx_mbps?, link_tx_mbps?,
                 rx_bps, tx_bps, rate_state:"live"|"sampling"|"stale"|"disconnected"|"unavailable"}]
wifi_ssid, wifi_freq, wifi_strength, wifi_ip, ether_ip, ether_speed
wifi_signal_dbm?: i32 (omitted if none)
sbc_model: string, fan_speed: string, supply_voltage?: f64 (omitted if none)
wifi_rx_bps, wifi_tx_bps, ether_rx_bps, ether_tx_bps: u64
wifi_rate_state, ether_rate_state: "live"|"sampling"|"stale"|"unavailable"|...
wifi_sample_age_ms?, ether_sample_age_ms?: u64
sampled_at: u64 (unix secs)
storage_health: {state, message, reserve_bytes, free_bytes, total_bytes, cleanup_state, cleanup_sampled_at?}
device_suffix: string (last hostname segment if <=8 chars)
```
Status filesystem snapshot is cached 2 s stale-while-revalidate; network identity cached 10 s; snapshot scan cached 15 s (`status.rs:348-358, 178-192, 797-806`).

### 7.2 `GET /api/status/storage` (`status.rs:609-664`)
`{cam_size, car_downloads_size, car_downloads:[{name,size}], music_size, lightshow_size, boombox_size, snapshots_size, total_space, free_space, storage_health}` (bytes, `i64`).

### 7.3 `GET /api/drives` paged envelope (`drives_handler.rs:175-211`)
```
{ drives: DriveSummary[],
  tags: string[],
  total, page, limit, revision: string(hex fingerprint),
  capabilities: { additiveTags: true },
  stats: { count, totalDistanceMi, totalDistanceKm, totalDurationMs,
           fsdEngagedMs, fsdDistanceMi, fsdDistanceKm, fsdPercent,
           fsdDisengagements, autopilotEngagedMs, autopilotPercent, tessieCount } }
```
`DriveSummary` fields (camelCase, `crates/drives/src/types.rs:341-490`): `id, date, startTime, endTime, durationMs, distanceMi, distanceKm, avgSpeedMph, maxSpeedMph, avgSpeedKmh, maxSpeedKmh, clipCount, pointCount, startPoint, endPoint, tags, fsdEngagedMs, fsdDisengagements, fsdAccelPushes, fsdPercent, fsdDistanceKm, fsdDistanceMi, autosteerEngagedMs, autosteerPercent, autosteerDistanceKm, autosteerDistanceMi, taccEngagedMs, taccPercent, taccDistanceKm, taccDistanceMi, assistedPercent, summon?, batteryPctStart, batteryPctEnd, batteryPctUsed, interiorTempMinC, interiorTempMaxC, exteriorTempAvgC, hvacRuntimeS, tireFlPsi, tireFrPsi, tireRlPsi, tireRrPsi, odometerMiStart, odometerMiEnd, odometerMiDriven, startLocation, endLocation, source, externalSignature, tessieAutopilotPercent, safety* fields, safetyScore`.

### 7.4 `GET /api/drives/{id}` (`Drive`, `types.rs:278-339`)
Summary fields above plus `points: [[lat,lng,timeMs,speedMps],...]`, `gearStates: i32[]`, `fsdStates: i32[]`, `fsdEvents: [{lat,lng,timeMs?,eventType}]`, `clipIds: string[]`, `tempSamples`, telemetry summary fields. Drive detail is resolved from BLOB-free summaries and route BLOBs, then summary headline fields overlay the result; 409 if the underlying route revision changed mid-load.

### 7.5 `GET /api/system/ble-latest-sample` (`ble.rs:961-994`)
See table in 6.10; note `field_secs_ago.tires` duplicates `tire_fl` for older clients; `at_home` is derived and coordinates are never returned. When no state row exists in the last 30 days, exactly `{"ts":null}`.

### 7.6 `GET /api/charging/current` (`charging.rs:768-868`)
`CurrentCharge` (camelCase). `controlsAvailable` requires a fresh (≤120 s) sample plus open port or active charge; `limitAdjustable` requires BLE wake-control health and a known limit (≤7 days old); `controlsValidUntilTs = ts + 120`.

### 7.7 `GET /api/charging` and `/{id}` (`crates/drives/src/charging.rs:62-130`, `api/src/charging.rs:52-64`)
- List: `{"sessions":[...]}` — `ChargeSessionSummary` is `rename_all = "camelCase"` with fields listed in 6.9 (`id` is the start unix timestamp and the key for `/{id}`).
- Detail: flattened summary + `avgPowerKw, peakCurrentA, avgCurrentA, peakVoltageV, avgVoltageV, peakRateMph, points:[{ts(ms), powerKw, currentA, voltageV, rateMph, soc, rangeMi, energyAddedKwh}]`.

### 7.8 Notifications
- `POST /api/notifications/send`: body above; response documented above. If `notification_type` is disabled → `200 {"skipped":true,"reason":"type_disabled","type":"..."}` (no history event).
- `GET /api/notifications/history`: `{events:[{id,ts,type,title,message,summary?,provider_errors?,providers,results}], total, limit, offset}`.
- `GET/PUT /api/notifications/providers`: keys: `PUSHOVER_ENABLED, PUSHOVER_USER_KEY, PUSHOVER_APP_KEY, GOTIFY_ENABLED, GOTIFY_DOMAIN, GOTIFY_APP_TOKEN, GOTIFY_PRIORITY, DISCORD_ENABLED, DISCORD_WEBHOOK_URL, TELEGRAM_ENABLED, TELEGRAM_CHAT_ID, TELEGRAM_BOT_TOKEN, IFTTT_ENABLED, IFTTT_EVENT_NAME, IFTTT_KEY, SLACK_ENABLED, SLACK_WEBHOOK_URL, SIGNAL_ENABLED, SIGNAL_URL, SIGNAL_FROM_NUM, SIGNAL_TO_NUM, MATRIX_ENABLED, MATRIX_SERVER_URL, MATRIX_USERNAME, MATRIX_PASSWORD, MATRIX_ROOM, SNS_ENABLED, AWS_REGION, AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY, AWS_SNS_TOPIC_ARN, WEBHOOK_ENABLED, WEBHOOK_URL, NTFY_ENABLED, NTFY_URL, NTFY_TOKEN, NTFY_PRIORITY, MOBILE_PUSH_ENABLED, NOTIFICATION_TITLE` (`notification_providers.rs:7-24`).

### 7.9 Setup wizard flows
- `GET /api/setup/status` → `{setup_finished, setup_running, apply_on_restart, boot_id?, error?:{kind:"config"|"transient", message}}`; `setup_running` is effective (true if process running OR STARTED marker without FINISHED and no recorded failure).
- Config save: `PUT /api/setup/config` with the complete desired map (values must be single-line; keys must be valid shell identifiers); writes are atomic and preserve comments; setup completion/reboot markers handled by setup runner; progress events on WS (`setup_status`, `setup_phase`, `setup_progress`, `setup`); phases persisted across reboots in `/sentryusb/setup-phases.jsonl`.
- `POST /api/setup/test-archive` accepts config-shaped map; for `cifs`: needs `ARCHIVE_SERVER, SHARE_NAME, SHARE_USER, SHARE_PASSWORD` (+ optional `SHARE_DOMAIN, CIFS_VERSION, CIFS_NOSERVERINO`); `rsync`: `RSYNC_SERVER, RSYNC_USER, RSYNC_PATH` (+`RSYNC_SSH_PORT`); `rclone`: `RCLONE_DRIVE, RCLONE_PATH`; `nfs`: `ARCHIVE_SERVER, SHARE_NAME` (+`NFS_VERSION` `3`|`4.1`).
- `POST /api/setup/find-shares` response `shares: [{path, clients, allowed: bool|null}]`, `pi_address: string|null`, `version:"3"|"4.1"`; errors `{error, reason: "unreachable"|"no_shares"|"version_unsupported"|"not_allowed"|"busy", pi_address}` with 404/502.
- `POST /api/setup/preflight` always 200 with `{ok, checked, reason, requested_kb, breakdown:{KEY:{raw,kb}}}` plus capacity fields when checked.

### 7.10 Home Assistant status/command shapes (good template for a fleet schema)
`integration/reading.rs:367-425` and `integration/control.rs:1-120`: metric units, `null` for unavailable values, `updated_at`, `units`, `controls` capability flags, nested `car` and `pi` objects, no location, no VIN, no raw clip access. Command body `{command, value?}`; each group gated by a config flag; uses the same `charging_action`/`climate_action` handlers as the web UI (so the same BLE health and freshness gates).

---

## 8. Mobile companion notes (what exists today)

- **Discovery/identity**: mDNS host `sentryusb.local` (avahi; wiki/README), BLE advertising `WIFI_SERVICE_UUID` `6e400001-...` and device name derived from hostname/machine-id suffix (`server/ble/sentryusb-ble.py:127-138`). HTTP identity: `/api/system/version` (`version`, `boot_id`, `sbc_model`), `/api/status.device_suffix`, Home Assistant `id` (10-hex stable hash), BLE `DeviceInfoCharacteristic` (hostname, version, device suffix).
- **Pairing/auth options available to a companion now**:
  1. Web-login session cookie (`POST /api/auth/login`) over LAN/AP HTTP — the only general API credential. The cookie is `SameSite=Strict`, no `Secure`, 24 h TTL; store securely on device. `GET /api/auth/check` for state; `POST /api/auth/logout`.
  2. BLE GATT proxy (no network needed, for in-car/on-the-go management): service `6e400010-...`, request characteristic `6e400011-...` takes JSON `{id, method, path, body?, gz?, bin?, zd?, resend?}` where `path` is **relative to `/api`** (default `/status`; e.g. `/drives`, `/status`, `/system/ble-latest-sample`; `body` is sent as JSON, so multipart/binary uploads are not possible through the proxy). Response characteristic `6e400012-...` returns `{id, status, body}` chunked/framed for BLE (optional deflate via `gz`, preset-dictionary binary frames via `bin`/`zd`, replay via `resend`). Unauthenticated peers get `{id, status:403, body:{error:"not_authenticated"}}`. Requires a BLE claim PIN (`AUTH_UUID` `6e400006-...`); if a web login is set, the claim must prove it; an unclaimed Pi serves nothing over BLE. The proxy calls `http://127.0.0.1:<port>/api<path>` (loopback trust) with 15 s timeout, retrying only briefly at daemon boot (`sentryusb-ble.py:929-985, 1719-1950`). Other characteristics: Wi-Fi scan (`6e400002`), Wi-Fi config (`6e400003`), Wi-Fi status (`6e400004`), device info (`6e400005`).
  3. Home Assistant access key (Bearer) — **not** a general mobile credential: only `/api/integration/*` (status in metric units, update check, optional car controls).
  4. Sentry Connect pairing (notifications): Pi-generated 6-char code registered to `notifications.sentry-six.com`, device credentials on Pi; backend push with `X-Device-Secret`; app pairs itself against backend; Pi exposes paired-device list/remove/test via proxies.
  5. Sentry Cloud pairing (6-digit code from sentryusb.com) for cloud history; app can sign in to Sentry Cloud.
- **Live updates**: one WebSocket `/api/ws`; send cookie during upgrade; expect `live_status` immediately (contains status+drive+car) then changes/heartbeat; send `{"type":"ping"}` at ≤30 s intervals; reconnect with backoff (web uses 3 s→30 s). No per-topic subscriptions or resume tokens; on reconnect refetch any non-live topics.
- **Media playback**: build URLs `${origin}${clip.path}/${file}` (`clip.path` is `/TeslaCam/<Category>/<date>`); request with `Cookie: sentryusb_session=...`; use `Range` requests / native AVPlayer/ExoPlayer; server may rewrite index-first and returns ETag/Last-Modified; telemetry overlay via `/api/clips/telemetry?path=<clip.path>&file=<file>`. `/fs/*` for music/lightshow. Snapshot/archived clips are not streamed by a separate endpoint.
- **Controls**: charging/climate/keep-accessory are gated server-side on BLE health/freshness; client should surface 409 messages verbatim; after command, server clears caches.

---

## 9. Gaps for a fleet management web app

1. **Identity & enrollment**: no device registration/token flow, no fleet ID, no pairing code for a general API token (only HA key and notification/cloud codes). `device_id` only in HA integration; `device_suffix` only last hostname segment; no VIN/vehicle name in any unauthenticated/standard API (VIN only in config/ble-status, not in `/api/status`). No inventory of multiple Pis, no grouping, no mTLS/client certs.
2. **Auth for server-to-server**: only per-Pi session cookie (24 h, manual login, no refresh) or HA read-only key. No scoped tokens (read-only vs control), no token revocation for sessions, no CORS (browser fleet app on another origin cannot call Pi directly without a proxy; native/backend proxy needed). No TLS on Pi; no `Secure` cookie; no HSTS; loopback trust is an open door for any local relay.
3. **Versioning/contract**: no `/api/v1` prefix, no OpenAPI/JSON schema, mixed snake_case/camelCase, mixed timestamp formats, inconsistent success envelopes (`success` vs `ok`), plain-text errors on file/media routes, several endpoints return `200` with `{success:false,error}` (setup test-archive) or `{error}` (update check) instead of HTTP error codes.
4. **Aggregation/telemetry history**: `/api/status` is a point-in-time string-heavy snapshot; no time-series endpoint for CPU/temp/storage/network history (only `/api/storage/health` and `/api/telemetry/tire-history`); no fleet rollups; drives endpoints are per-Pi and some (`fsd-analytics?period=day|all`, `safety-analytics`) compute live; `sentryusb.drive-data` export (`/api/drives/data/download`) is a heavy full-DB JSON stream with no delta/updated-since cursor; cloud queue/status is per-Pi; no batch endpoint.
5. **Pagination/filtering**: `/api/charging` unpaginated and unfiltered by date/tag; `/api/drives` only paginates when `limit` is supplied; `/api/snapshots`, `/api/notifications/history` (limit/offset only), `/api/logs` limited; no cursor/ETag for drive list (only clip-ids has ETag); no `If-None-Match` on status/charging/notifications.
6. **WebSocket**: single global broadcast bus; no auth token in URL/subprotocol (cookie only; hard for non-browser clients behind some stacks), no subscribe/filter, no event IDs/resume/replay (lag drops), no SSE fallback; `live_status` only runs while clients connected (fine for app, but no history); no `Last-Event-ID` style recovery.
7. **Control safety/audit**: destructive endpoints (reboot, shutdown, format/delete, update install, storage repair, config PUT, restore) have no confirmation token/role separation and no audit log API; rate limits only on login and terminal; CSRF relies solely on SameSite; no request idempotency except AI support.
8. **Remote access & connectivity**: no relay/tunnel, no NAT traversal, no push for "Pi online/offline" fleet events except notification providers; Away Mode hotspot is manual/geofence; no Wi-Fi provisioning API (Wi-Fi is set via Imager or BLE `WIFI_CONFIG_UUID` characteristic, not HTTP); `/api/wifi` is read-only.
9. **Firmware/update fleet ops**: updates are per-Pi (`POST /api/system/update`, `update-file`), no channel inventory endpoint beyond `check-update`, no rollout control, no staged/batch OTA, no signed update metadata API (uses GitHub releases); `update_status` is WS + `/api/system/update-status` cached check only; boot_id available to detect reboot.
10. **Docs/tests**: no published API documentation (wiki covers features/settings only); API contract discoverable only from source/web client.

---

## 10. Gaps for archived media playback

- **No archive browsing API.** Archive mounts (`/mnt/archive`, CIFS/NFS/rsync/rclone targets) are not in `ALLOWED_BASES` (`files.rs:24-34`) and have no handler. The Pi can only serve:
  - current view `/TeslaCam/<Category>/<date>/<file>` (symlinks into the newest snapshot; `clips.rs` lists `/mutable/TeslaCam`),
  - `/fs/*` (music/lightshow/boombox),
  - `/api/files/download` and zip endpoints under `ALLOWED_BASES` (`/mutable`, `/mnt/cam`, `/mnt/music`, `/mnt/lightshow`, `/mnt/boombox`, `/var/www/html/fs`) — plain stream, **no Range support**, so not suitable for seeking video playback.
- Snapshots are listable (`GET /api/snapshots`) and deletable (`DELETE /api/snapshots/{id}`), but there is no "list clips in snapshot N" or "stream from snapshot N" endpoint. Old snapshot content is only reachable indirectly through `/mutable/TeslaCam` symlinks for the newest snapshot and whatever symlinks remain; deleting snapshots removes those symlinks (`snapshots.rs:278-323`).
- `GET /api/clips` pagination is only `before=<date>` within one category and reads the live `RecentClips/SavedClips/SentryClips` view; no date-range filter, no event-type filter, no total count, no per-file size/duration metadata, no thumbnail endpoint (thumbnails only in community wraps), no clip deletion API (only generic `/api/files` delete, which is limited to allowed bases and `/mutable/TeslaCam` symlinks; deletion triggers symlink cleanup).
- Clip telemetry parsing (`/api/clips/telemetry`) is blocking CPU on the Pi per request and has no cache; no batch telemetry endpoint; no precomputed clip index/DB API (drives DB maps clips to drives via `with_routes_by_files`, but clip lookup from drive detail returns only `clipIds`/point data, and `Drive` does not enumerate clip file paths — the client must map `startTime`/clip times to `/api/clips` entries or use `clipIds` for cloud merge).
- Cloud (Sentry Cloud) intentionally stores drive/charging history, not video (`wiki/Sentry-Cloud.md:18`). Any fleet web app wanting archived video must talk to the user's NAS/rclone target or add a new Pi-side archive endpoint (with Range, thumbnails, auth) — none exists today.
- Multi-camera playback is a client concern: server returns individual MP4 files and per-file SEI telemetry; the web SPA synchronizes 6 cameras client-side (`README.md:115`; `web/src/lib/playbackClock.ts`). Profile endpoint `/api/profile` gives camera list/grid/segment metadata for the active vehicle profile.

---

## 11. Security checklist / notable observations for companion & fleet design

- Treat the Pi API as **LAN-only, cleartext, single-admin**. If a fleet app is cloud-hosted, put a per-Pi agent/relay in front (outbound from Pi, TLS) rather than exposing port 80; the existing outbound patterns are Sentry Cloud uploader and notification push.
- Session cookie is the crown jewel: `HttpOnly`, `SameSite=Strict`, no `Secure`, 24 h, stored server-side and on `/mutable/.sentryusb-sessions.json` (0600). Any script on the Pi (or loopback process) can use the API unauthenticated — so "local-only" is not an authorization boundary.
- State-changing endpoints rely on same-site cookie; if you add a web fleet app on a different origin, do not enable permissive CORS on the Pi without CSRF tokens (none exist).
- `/api/setup/*` and `/api/logs/setup` are unauthenticated until setup completes; `/api/status`/`/api/health`/`/api/setup/status` always are. Don't depend on `/api/status` for secrets; note it exposes SSID/IP/device suffix.
- `/api/terminal` requires web session + OS `/etc/shadow` credentials and spawns `su -l` PTY; rate-limited 5/5 min; do not expose to mobile apps.
- Car controls (`/api/charging/action`, `/api/climate/action`, `/api/system/keep-accessory`, HA `command`) are fail-closed on BLE health/freshness in handler; still no per-user roles.
- Many endpoints shell out (`systemctl`, `apt-get`, `mount`, `xfs_repair`, `reboot`, `sentryusb-ble-action`, `make_snapshot.sh`, `release_snapshot.sh`) — inputs are validated/allowlisted per handler, but this is a high-privilege surface; scope fleet tokens to read-only if you add them.
- Body limit nuance: `DefaultBodyLimit` in Axum applies to buffered extractors (`Bytes`, `String`, `Json`, `Form`, `Multipart`); `body: axum::body::Body` handlers (`/api/drives/data/upload`, `speedtest_upload`, `update-file` upload, `lockchime/upload` is `Bytes` with own cap) should be treated as unbounded at the layer unless the handler caps them — `update-file`/`speedtest` explicitly disable the layer and enforce caps in code; verify `/api/drives/data/upload` before exposing it.
- Logs endpoint: unknown `{name}` resolves to `/var/log/<name>` (readable logs only, traversal blocked). Diagnostics download redacts/sanitizes (`sanitize_diagnostics`); logs are not redacted.
- No `Content-Security-Policy`, no `X-Content-Type-Options`, no HSTS in responses seen in code; static SPA is same-origin only.
- Backup/restore envelope contains secrets (SSH keys, BLE keys, notification creds, config incl. WEB_PASSWORD/SHARE_PASSWORD) — protect downloads (`/api/system/backup/{date}`, `/api/drives/data/download` is data only) accordingly.

---

## 12. Key source file map (for follow-up implementation)

| Area | Files |
|---|---|
| Router/state/middleware/WS | `crates/api/src/router.rs`, `crates/api/src/lib.rs`, `crates/api/src/auth.rs`, `crates/ws/src/lib.rs`, `crates/api/src/degraded.rs` |
| Server assembly/static/media | `crates/sentryusb/src/main.rs`, `crates/sentryusb/src/embed.rs`, `crates/api/src/teslacam_media.rs` |
| Status/live | `crates/api/src/status.rs`, `crates/api/src/live_status.rs`, `crates/api/src/ttl_cache.rs`, `crates/api/src/status/supply_voltage.rs` |
| Clips/media | `crates/api/src/clips.rs`, `crates/api/src/clips_refresh.rs`, `crates/api/src/snapshots.rs` |
| Files | `crates/api/src/files.rs` |
| Drives/analytics | `crates/api/src/drives_handler.rs`, `crates/drives/src/types.rs`, `crates/drives/src/db.rs`, `crates/drives/src/grouper.rs`, `crates/drives/src/charging.rs`, `crates/drives/src/extract.rs`, `crates/drives/src/mp4_samples.rs` |
| Charging/climate/BLE | `crates/api/src/charging.rs`, `crates/api/src/charging_rates_editor.rs`, `crates/api/src/climate.rs`, `crates/api/src/ble.rs`, `crates/api/src/system.rs` |
| Notifications/mobile push | `crates/api/src/notifications.rs`, `crates/api/src/notification_center.rs`, `crates/api/src/notification_providers.rs`, `crates/api/src/push_retry.rs`, `crates/notify/src/sentry_connect.rs`, `crates/notify/src/lib.rs` |
| Setup/config | `crates/api/src/setup.rs`, `crates/config/src/lib.rs`, `crates/setup/src/*`, `pi-gen-sources/00-sentryusb-tweaks/files/sentryusb.conf.sample` |
| Updates/system | `crates/api/src/update.rs`, `crates/api/src/update_file.rs`, `crates/api/src/auto_update.rs`, `crates/api/src/auto_update_install.rs`, `crates/api/src/release_download.rs`, `crates/api/src/system_packages.rs`, `crates/api/src/wifi_firmware.rs`, `crates/api/src/backup.rs` |
| Diagnostics/storage | `crates/api/src/healthcheck.rs`, `crates/api/src/logs.rs`, `crates/api/src/ble_debug.rs`, `crates/api/src/storage_repair.rs`, `crates/api/src/devices.rs` |
| Cloud/HA/other | `crates/api/src/cloud.rs`, `crates/api/src/integration/{mod,keys,reading,control}.rs`, `crates/api/src/preferences.rs`, `crates/api/src/preferences_file.rs`, `crates/api/src/preferences_journal.rs`, `crates/api/src/lock_chime.rs`, `crates/api/src/community.rs`, `crates/api/src/support.rs`, `crates/api/src/ai_local_actions.rs`, `crates/api/src/keep_awake.rs`, `crates/api/src/keep_accessory.rs`, `crates/api/src/away_mode.rs`, `crates/api/src/travel_mode.rs`, `crates/api/src/terminal.rs`, `crates/api/src/profile.rs`, `crates/api/src/memory.rs` |
| BLE GATT proxy (mobile) | `server/ble/sentryusb-ble.py`, `server/ble/sentryusb-ble.service`, `server/ble/sentryusb-telemetry.service` |
| Web client usage reference | `web/src/lib/api.ts`, `web/src/lib/ws.ts`, `web/src/api/*.ts`, `web/src/types/*` |
| Docs/wiki | `README.md`, `wiki/{Notifications,Home-Assistant,Sentry-Cloud,Setup-Wizard-Guide,Settings,Updates,Privacy}.md`, `wiki/Tesla-BLE-Telemetry.md` |

---

*End of report.*
