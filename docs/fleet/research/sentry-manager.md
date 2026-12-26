# Sentry-Manager research: prior art for the Sentry USB fleet web app

Date: 2026-12-26
Repository: <https://github.com/Sentry-Six/Sentry-Manager>
Local clone inspected: `/tmp/opencode/sentry-manager-research` (shallow clone, then
`git fetch --unshallow`; HEAD `89ff56ee`, 2026-12-26T13:42Z; full history 1407 commits)
Method: read-only source, docs, git history and GitHub API inspection. Nothing was run or
built. File paths below are relative to the clone unless prefixed with `FLEET:`
(`/home/jlambert/development/personal/sentry-usb-fleet`).

Related fleet research: `FLEET:docs/fleet/research/prior-art.md`,
`api-surface.md`, `archive-media.md`, `imaging-runtime.md`, `setup-wizard.md`.

---

## 0. Bottom line

**Verdict: Sentry-Manager is excellent reference prior art and a donor of well-tested
patterns/algorithms, but it is not a good base to fork for our fleet web app.**

It is a very mature *single-household NAS archive manager* that already covers a large part
of "view archived Drive footage for multiple cars with the Pi offline": archive scanning and
catalog, multi-vehicle footage list, synced six-camera Viewer, SEI telemetry, drives from
`drive-data.json`, thumbnails/scrub previews, Range media, Recycle Bin, retention policies,
accounts with 2FA, HTTPS, health/alerts, Home Assistant, and a read-only Sentry USB tab. It
is also hardened, heavily tested and actively developed.

But it has **none** of the fleet-control-plane pieces we need, and its assumptions conflict
with ours:

- No Pi identity, enrollment, device tokens, heartbeat, reachability or per-Pi state. It
  never talks to a Pi; it only reads files the Pi wrote onto an SMB share.
- Archive = one mounted **SMB3 share or local folder per vehicle** (kernel CIFS via a root
  supervisor, or a bind mount). No S3/object-store backend, no presigning, no
  `pi_id` namespace, no shared archive root. It explicitly refuses duplicate/nested shares.
- No Pi OTA/config management. Its "updates" are only a check whether a newer Docker image
  of itself exists (it never installs).
- No push notifications to phones or browsers. Notifications are in-app rows plus an MQTT
  alert event. No APNs/FCM/WebPush/UnifiedPush, no per-user delivery preferences/devices.
- No OIDC/Tailscale identity, no scoped API tokens for its own API (cookie sessions only),
  no DB-backed audit trail (only `[audit]` log lines).
- Its server is a single-container app coupled to SMB mounts and a 203-route unversioned
  Node-compatibility API; the current Rust server (`lean/`, 168k LOC) and current `web/` are
  **PolyForm Noncommercial 1.0.0**, not MIT (only the pre-2026-11-13 snapshot at commit
  `0688e30` and `src/` Sentry Studio are MIT).

The highest-value things to take from it are: the **archive-read/catalog design**, the
**CAN Bridge device upload/auth protocol** (a ready-made template for Pi→fleet enrolment,
signed uploads, tokens, cert pinning, resumable chunks), the **Sentry USB share-file
contract** (`.sentryusb/*`, `.sentrymanager/original-checksums.sha256`,
`.sentry-recycle-bin/`), the **account/security model** (2FA, re-confirm, bans, watch-only,
CSRF/CSP), the **notifications condition/dedupe model**, and its **UI/UX behaviour** as a
quality bar for archived viewing and Sentry USB status. Most of this should be reimplemented
or ported with licence care, not forked wholesale.

---

## 1. Repository metadata, maturity, ecosystem

### 1.1 GitHub metadata (2026-12-26)

| Field | Value |
| --- | --- |
| Repo | `Sentry-Six/Sentry-Manager` (organization `Sentry-Six`, id 276115356) |
| Fork of | `skittles-fivem/Sentry-Manager` (created 2026-10-21, 1 star; parent of the current repo) |
| Created | 2026-10-23 |
| Pushed | 2026-12-26 (active today) |
| Stars / watchers / forks | **2** / 2 / 0 (history: repo was created as a fork; workflow notes "Build 32 was the last ChadR23 image" and README credits skittles) |
| Issues | **disabled** (`has_issues: false`); PRs enabled; wiki enabled; no discussions |
| Default branch | `main`; other branches: `release/next-update`, `pr/chufleco-fixes`, `pr/encoder`, `pr/footage-day-list`, `pr/recycle-bin`, `pr/viewer-clock-and-browser-check`, `pr/watch-only-and-accessibility` |
| Tags / releases | `build-52`, `build-53`; 2 GitHub Releases (`build-52` 2026-12-21, `build-53` 2026-12-21) |
| License | `LICENSE` = PolyForm Noncommercial 1.0.0, "Required Notice: Copyright 2025-2026 Jhoan Romero"; GitHub detects `NOASSERTION` |
| Language / size | Rust; repo ~50 MB; `lean/` 168,609 LOC Rust across 295 files; `src/` (Sentry Studio renderer) 4.3 MB; `web/` 1.3 MB vanilla JS; total history from 2026-10-21 |
| History | 1407 commits, 2026-10-21 → 2026-12-26 (~2 months). Recent commits are daily; API page of 100 commits covers ~6 days |
| Contributors (shortlog) | Claude 963, Chad 259, github-actions[bot] 98, Chufleco 58, skittles-fivem 18, Jhoan R. 10, Scott 1 |
| Releases cadence | Image builds (not GitHub releases) come from every push to `main`: `ghcr.io/sentry-six/sentry-manager:{latest,build-N,sha-<sha>}` plus branch tags. README cites "Build 128 · Nov 11, 2026"; build-52 merges "skittles' builds 174–192"; build numbers therefore exceed 190 in ~6 weeks. Changelog: `changelog.json` / `CHANGELOG.md` with plain-language entries per build |
| CI / tests | `.github/workflows/{image,tests,releases,downloads}.yml`. Image workflow runs `cargo test --release --locked` in `lean/`, `node tools/contract/frozen.js` (whole API contract against frozen Node-server answers), `node --test "tools/**/*.test.js"`; 1,564 `#[test]` in `lean/src`, 54 test files, 14 files under `lean/tests`, fixtures under `lean/tests/fixtures/` |
| Dev style | `CLAUDE.md` documents owner rules: work goes to `release/next-update` until owner pushes to `main`; every visible change needs desktop+phone screenshots; changes must append lines to `changelog.json`; no new branches per feature; commit author for 69% of history is "Claude" |

### 1.2 Release/version model

- No semver release tags. `version.json` is stale Studio metadata (`2026.26.35`, 2026-08-10).
  The app identifies itself by image **Build N** (workflow run number) read from the image
  label `org.opencontainers.image.version=build-N` and `/app/BUILD_INFO.json`; commit SHA is
  shown on hover and in `/api/system`.
- Update check asks `ghcr.io` twice a day (and `raw.githubusercontent.com` for missing
  changelog notes); it never installs anything (`docs/updates.md`, `docs/privacy.md`).
  Automatic updates are documented as external Watchtower (`docs/auto-updates.md`).

### 1.3 Ecosystem (Sentry Six)

Per <https://sentry-six.com> and the `Sentry-Six` org repos (2026-12-26):

| Repo | Language | Stars | Role / license |
| --- | --- | --- | --- |
| `Sentry-Six/Sentry-Six` (Sentry Studio) | Rust | 129 | Desktop TeslaCam viewer/exporter, **MIT**; `src/` viewer+converter in Sentry-Manager comes from here |
| `Sentry-Six/Sentry-USB-Rusty` | Rust | 125 | The Pi firmware we forked; **PolyForm Noncommercial** |
| `Sentry-Six/Sentry-Manager` | Rust | 2 | This repo; **PolyForm Noncommercial** (earlier MIT) |
| `Sentry-Six/Sentry-Drive` | Rust | 12 | Desktop drive history/FSD analytics, **MIT** |
| `Sentry-Six/Dash-USB` | Rust | 9 | GM Surround Vision archiver, PolyForm NC |
| `Sentry-Six/Sentry-USB-Home-Assistant` | Python | 1 | HA integration reading Pi status over LAN |
| `Sentry-Six/unraid-templates` | Python | 0 | Unraid Community Applications templates |
| Sentry Connect | app | — | iOS 18+ and Android 12+ companion app (App Store / Play, `com.chufleco.sentryconnect`), direct-to-Pi dashboard/clip viewer/drives/file browser/BLE/push; **not** a fleet/central-archive app |
| Sentry Cloud | service | — | Optional encrypted drive/charging-history sync for Sentry USB; no video; separate account/terms |

Sentry-Manager credits Sentry Studio (MIT) and skittles for turning it into a server app;
`CLAUDE.md` says everything must stay in one container (no external services/containers),
with one owner-approved opt-in exception for feedback/diagnostics reports to a private
receiver — disabled in this build (`docs/security.md`, `docs/privacy.md`).

### 1.4 License detail (important for reuse)

Git history of `LICENSE`:

1. `2026-10-21` initial commit: **MIT**, "Copyright (c) 2025-2026 Chad and Scott Vandereems".
2. `2026-11-13` `0688e30` (`Merge Sentry Six touch fixes (#10)`): last MIT commit.
3. `2026-11-13` `5f68d43e` "License: PolyForm Noncommercial 1.0.0, as Sentry USB": current
   licence; `NOTICE` splits the repo:
   - **Earlier releases up to and including `0688e30` remain MIT**; code carried over from
     them keeps the MIT notice (MIT copyright Chad and Scott Vandereems).
   - **`src/`** (Sentry Studio viewer and converter) stays **MIT**.
   - `dbc/` CAN databases: MIT (per-file licences).
   - Material Symbols SVG paths: Apache-2.0.
   - **"If a file is not listed below, it is original work of the Sentry Manager authors
     and is covered by the PolyForm Noncommercial License 1.0.0."**

Consequences and gotchas:

- The **Rust server `lean/` was first added 2026-11-14** (`38e59aee`), one day *after* the
  relicence, and is **not** listed in `NOTICE`. It is PolyForm Noncommercial despite
  `lean/Cargo.toml` declaring `license = "MIT"` (line 6) — that looks like an
  inconsistency/omission in the manifest; `NOTICE` is explicit that unlisted files are
  PolyForm. Do not treat `lean/` as MIT.
- Current `web/` (67 files) includes post-relicence changes, so at HEAD it is PolyForm
  (original authors). The **MIT snapshot at `0688e30`** contains: 114 Node server files
  (~37.3k LOC), 50 `web/` files (~14.8k LOC), 111 `src/` files (~64.7k LOC), 172
  `examples/` UI-pack files (~38k LOC), tests/fixtures and docs.
- PolyForm Noncommercial 1.0.0 permits noncommercial use of any kind, including changes and
  new works; distribution requires passing on the terms and any `Required Notice:` lines
  (i.e. "Required Notice: Copyright 2025-2026 Jhoan Romero" if copying current PolyForm
  code). It is **not** an open-source licence and forbids commercial use. Our
  Sentry-USB-Rusty fork is itself PolyForm Noncommercial, so a noncommercial fleet app
  could incorporate PolyForm code with notice compliance — but anything that may become
  commercial, or be relicensed, must not copy current PolyForm code.
- Safer reuse split:
  - **MIT snapshot `0688e30`** (`git show 0688e30:<path>`): usable with the MIT notice
    (Chad and Scott Vandereems) in any project.
  - **Current `src/`** (Sentry Studio): MIT, usable with notice.
  - **Current `lean/`**, current `web/`, Dockerfile, tools/docs: PolyForm; only copy into
    a noncommercial project with `Required Notice:` + licence text, or reimplement the
    idea/pattern from scratch.

---

## 2. Stack, deployment, data layout

### 2.1 Process and runtime

- One Docker image, `ghcr.io/sentry-six/sentry-manager` (amd64 + arm64), Debian 13 slim,
  ~205 MB (jellyfin-ffmpeg8 + cifs-utils + openssl + tini + fonts; `FFMPEG=0` slim build
  documented in `lean/README.md`).
- **Two binaries** (`lean/Cargo.toml`):
  - `sentry-lean-supervisor` (root): mounts/unmounts SMB shares via `mount.cifs`, holds the
    local CA key in root-only `/data/tls`, starts the app as `PUID:PGID` with `setpriv`,
    restarts it, exports TLS material to the app over an fd-3 link. Never loads code/data
    from `/data` (`lean/src/supervisor/`).
  - `sentry-lean` (app, unprivileged PUID:PGID, `no_new_privs`, no capabilities): everything
    else. No Node.js at runtime; Node 22 only for dev/test tools.
- Rust dependencies (axum 0.7, tokio, **rusqlite bundled**, serde, sha2/hmac, scrypt,
  rustls 0.23 with `aws_lc_rs` + `prefer-post-quantum`, hyper 1, tokio-rustls, p256/ed25519/
  x25519-dalek/aes-gcm/hkdf, x509-parser, chrono/chrono-tz, brotli, flate2, ureq).
- ffmpeg (jellyfin-ffmpeg8) is used for encoder, export rendering, scrub previews and
  thumbnails; the app calls it as a subprocess.
- **One HTTP/HTTPS origin, port 9000** (`PORT`); optional **device port 10000** (`CAN_PORT`)
  that only serves the CAN Bridge upload API and only while uploads are enabled.
- HTTPS is on by default: own local CA (ECDSA P-384) + server cert in `DATA/tls`, optional
  Let's Encrypt ACME (built into the Rust app, ports 80/443 → 9000), optional own cert
  files, or `TLS_MODE=off` + `TRUST_PROXY=true` behind a reverse proxy. Plain HTTP on 9000
  redirects to HTTPS; HSTS is omitted on purpose. Post-quantum X25519MLKEM768 always
  preferred; optional ML-DSA-65 certificate (Chrome 150+) via `data/tls/pq-ca.crt`.
- Frontend: **plain JavaScript, no build step** — `web/` pages (67 files) plus the Sentry
  Studio renderer (`src/renderer`, vanilla JS + vendored MapLibre + protobuf.js) embedded
  in the browser through `web/electronApiShim.js` and `web/studioEmbed.css`. Five built-in
  UI packs (Sentry default, Aurora, Daylight, Flux, Horizon) plus the legacy "Original"
  fallback (`/original`, `DEFAULT_UI`), all stored as zip packs under `data/ui-packs/`
  (`docs/interface-packs.md`, `examples/ui-packs/`).

### 2.2 Docker / env

`docker-compose.yml`:

- `./data:/data` (DB, accounts, settings, logs, thumbnails, caches, CA/TLS, snapshots),
  optional powercap ro, optional `/dev/dri` or NVIDIA GPU.
- Ports `9000:9000` and `10000:10000`; `restart: unless-stopped`; `stop_grace_period: 1m`.
- Caps: `cap_drop: ALL` then `SYS_ADMIN, DAC_READ_SEARCH, DAC_OVERRIDE, SETUID, SETGID,
  SETPCAP, CHOWN, KILL`; `no-new-privileges:true`; `apparmor:unconfined`.
- Env (`.env.example`, `docs/settings.md`): `TZ`, `UI_USERNAME`/`UI_PASSWORD` (or one-time
  setup code printed in `docker logs`), first-vehicle vars (`VEHICLE_NAME`, `SMB_SHARE`,
  `SMB_USERNAME`, `SMB_PASSWORD`, `SMB_DOMAIN`, `SMB_VERSION` 3.x only, `SMB_ENCRYPT`,
  `SMB_PORT`, or `FOOTAGE_PATH`/`FOLDER_ROOTS`), `PUID`/`PGID` (1000), TLS vars
  (`TLS_HOSTNAMES`, `TLS_CERT_FILE`, `TLS_KEY_FILE`, `TLS_MODE`, `TLS_ACME_DOMAIN`,
  `TLS_ACME_EMAIL`, `TLS_ACME_STAGING`, `TRUST_PROXY`, `TRUSTED_PROXIES`,
  `TRUSTED_HOSTS`), `SENTRY_TAG`, `DEFAULT_UI`, `UPDATE_CHECK`, `EXPORT_ENCODER`,
  `CPU_ENCODER_PRESET`, `SCRUB_PREPARE_DAYS`, `EXTRA_ROOTS`, `SCAN_INTERVAL_MINUTES`
  (15), `CAN_PORT`, `REPORTS_URL`/`REPORTS_PUBLIC_KEY`/`REPORTS` (reporting disabled in
  this build).
- `docs/truenas.md` covers TrueNAS SCALE custom app; `docs/USER-GUIDE.md` covers Linux,
  Synology, Unraid and Windows; `truenas/` holds a chart/values.

### 2.3 Data folder (`DATA_PATH=/data`)

- `manager.db` — SQLite (WAL), rusqlite, schema below.
- `logs/manager.log` (rotated ~5 MB + archive, searchable, redacted); `tls/` (CA/cert, ACME
  account key/state, post-quantum CA); `arrival-checksums/<car>.json|.log`; `can/<key>/`
  (CAN logs + trust.json + index); `drive-data/<car>.json` (boiled-down cache of the huge
  `drive-data.json` on the share); `speeds/`, `telemetry/`, `scrub/`, `thumbnails/`,
  `clip-thumbnails/`, `exports/`, `ui-packs/`, `can-index/`, `node-work/`,
  `converter-temp/`, `stats-history.json` (24 h of server stats), DB snapshots
  (`manager-YYYY-MM-DD*.db` daily + manual).

---

## 3. Architecture and API

### 3.1 Code layout (`lean/src/`, 168.6k LOC)

Each area is a module with its own `ctx.rs` trait implemented on core's `AppState`, wired in
`src/wire/mod.rs` and exposed through `src/wire/routes.rs` (generated from
`docs/api-contract.json`).

| Area | Files | Contents |
| --- | --- | --- |
| `core/` | config, db, auth, accounts, access, client_addr, tls, acme, body, log, events, activity, http, server, routes, state, supervised, changelog | AppState, SQLite (`manager.db`), accounts/2FA/sessions/bans/access rules, TLS+ACME, request dispatch/security checks, `/api/events` SSE hub, jobs/notifications core, core routes |
| `supervisor/` | root supervisor | SMB mount helper, PUID drop, TLS export, restarts |
| `footage/` | vehicles, share, smb, scanner, catalog, inventory, mdb, bin (Recycle Bin), bin_journal, policies, names, safe_fs, integrity, stars, tz, routes | Vehicles (SMB/folder), share health/remount/write checks every 30 s, footage scans and SQLite catalog, recordings/days, Recycle Bin + journal, retention policies, protect/stars, integrity check |
| `arrival/` | engine, record, index, holds, routes | Sentry USB share checksum record: hashes every arrived clip and writes/appends `.sentrymanager/original-checksums.sha256` |
| `viewer/` | drives, drive_data, speed_index, speed_entry, speed_reader, telemetry_api, studio, scrub, places, recording_place, archive_gap, clock_back, work_limits, routes | Drives (own grouper, or Sentry USB `drive-data.json`), streaming tokenizer for >1 GiB `drive-data.json`, speed index (per-minute speed/GPS/accel from SEI), full telemetry API, Studio file routes, scrub previews/filmstrips, places/geocode-from-events, archive gap analysis, clock-back handling |
| `converter/` | ~70 files: jobstore, scanner, service (lanes), auto_convert, benchmark, preview, staging, recovery, verifier, telem writers, mp4w, h265/av1 | H.265/AV1 encoder (NVIDIA, AMD incl. APUs, Intel, CPU; helper servers), job store/persistence, automatic conversion, benchmark/speed test, in-place replace safety (staging + ownership + journal), telemetry copy/verify, preview generation |
| `ops/` | notifications (notes), health, snapshots, updates, metrics, reports/scrub, stats/*, power, gpu, sensors, diag, zip | In-app notifications + rules, health checks, DB snapshots/restore, image update check, Prometheus `/metrics`, opt-in reports (off in this build), server monitor (CPU/GPU/disk/network/power/sensors/processes, 24 h history + CSV), support bundle |
| `ui/` | html, http, packs, settings, exporter, translations, zip | Serves `web/` and Sentry Studio pages, injects early-data/CSP, UI packs, settings/dashboards, exports, static gzip/brotli |
| `can/` | ~20 files + dbc/ (440 KB) | CAN Bridge upload API (port 10000 + web port), ECDSA-signed log chain/trust, DBC decoding, index, search, sync to footage, Stream Deck live stats, car-data in Viewer |
| `nodes/` | main_side, worker, pin, client, benchmark, lanes, routes, serve | Helper encoder servers: pairing via one-time code + pinned cert, per-node tokens, `/node/v1/*` worker API, remote encode slots |
| `mqtt/` | ha, proto, tests | MQTT client for Home Assistant discovery/state/commands |
| `app.rs`, `api.rs`, `media.rs`, `mp4.rs`, `sei.rs`, `telemetry.rs`, `thumbnails.rs`, `jobs.rs` | | App wiring, Range media send (1 MiB chunks), MP4 box parser (`moov`-only sample index, keyframes), SEI reader (H.264, H.265 compat NAL, AV1 mdat), full telemetry reader, ffmpeg thumbnails |

### 3.2 API surface

From `docs/api-contract.md` + `docs/api-contract.json` (machine-readable): **203 server
routes** (183 in the router, 20 hand-answered), **194 under `/api/`**, 168 distinct paths.
By access: **admin 102, signed-in 82, public 7**, plus token routes (can-token 3,
can-now-token 2, node-token 6, metrics-token 1). **821 UI call sites** across 7 interfaces
(214 distinct calls); contract check proves 0 UI calls without a route.

- API is **unversioned** (`/api/...`), JSON mostly, errors `{"error": "..."}`; success
  often `{"success":true}` or `{"ok":true}`. Casing/timestamps are as varied as the Node
  server was (catalog/drive fields camelCase, others snake_case, timestamps in ms, s, or
  local ISO).
- Contract doc is frozen to the old Node server's behaviours ("defined `server/index.js:NNNN`"
  line numbers are historical; new routes documented in `docs/api-contract.md` and
  maintained in `lean/src/wire/routes.rs`). `tools/contract/` records/replays the contract
  against frozen fixtures (`lean/tests/fixtures/`).
- **Access model**: `Access::Public` vs `Access::SignedIn`; "admin" is not a role flag but
  `accounts::viewer_may(method, path)` (watch-only accounts get 403 on mutating/admin
  paths); admins outside the home network can be restricted (`HOME_NETWORK_ONLY`); some
  routes require **password re-confirmation** within the last 10 minutes (`🔑` in the
  contract: adding/changing/deleting vehicles, cert names, permanent delete, policy
  loosening, accounts/2FA, tokens...).
- **CSRF/security on every non-GET**: `X-Requested-With: sentry-six-manager` and
  same-origin `Origin` required (`lean/src/core/server.rs`); security headers include CSP
  with `frame-ancestors 'self'`, `X-Content-Type-Options: nosniff`, `no-store` defaults.
- **Live updates**: SSE `GET /api/events` (signed-in; `hello` then `changed {topics:[...]}`
  batched in 400 ms, topics `bin, can, carData, interface, inventory, jobs, notifications,
  vehicles`, `: ping` every 20 s, max 200 streams, 503 beyond). Second SSE
  `/api/converter/events?client=<id>` for encoder progress (IPC payloads, 28
  `POST /api/converter/invoke/:name` channels).
- **Token routes** (non-cookie, own checks, before host/session checks):
  - CAN Bridge: `Authorization: Bearer <token>` on `/api/can/logs/{ping,status,<name>}`
    (port 10000, HTTPS only); per-car, write-only, SHA-256 stored, shown once.
  - Stream Deck: `GET /api/can/now[/:stat]?token=` (or Bearer), read-only live CAN stats,
    link+pin cert flow.
  - Helper nodes: `/node/v1/{pair,info,jobs,slots}`; `/node/v1/pair` public one-time code,
    others node-token over HTTPS with pinned certs.
  - Prometheus: `/metrics` Bearer token, off by default (404 while off).
- **Public routes (7)**: `/healthz`, `/api/auth/{me,login,2fa/code,setup}`,
  `/api/can/now/ca.crt` (only while a Stream Deck link is on), etc.
- **Auth routes**: local accounts, `POST /api/auth/login|logout|confirm|password|setup`,
  TOTP `/api/auth/2fa/{start,enable,disable,code}`, sessions list/end/end-others,
  `GET/POST/PATCH/DELETE /api/accounts`.
- **Media/telemetry for archived viewing**:
  - `GET /api/media?path=<rel>` (signed-in): plain Range server; answers at most 1 MiB per
    write "so six cameras never hog a connection"; opened read-only, no symlinks, checked
    inside the vehicle folder via open fd (`lean/src/media.rs`). No index-first rewrite
    (unlike the Pi's `IndexFirstMedia`); the browser/Sentry Studio player handles
    index-last Tesla MP4s via Range.
  - `GET /api/scrub?path=` (JPEG scrub previews), `GET /api/telemetry?path=` (full
    per-frame telemetry from SEI), `POST /api/telemetry/speeds` / `GET /api/speeds/status`
    (speed index), `/api/vehicles/:id/recordings[/:rid][/thumbnail]`, `/days`, `/hours`,
    `/drives`, `/driving`, `/moments`, `/event-map`, `/archive-gaps`, `/integrity`,
    `/exports` (rendered MP4), `/api/studio/*` file routes, `/api/places*`, `/api/stars`.
- **Vehicles/archive routes**: `GET/POST/PUT/DELETE /api/vehicles[/:id]` (admin 🔑 for
  mutations), `/test-smb`, `/reconnect`, `/scan`, policy preview/run, `/protect`, `/trash*`,
  Recycle Bin `/api/bin*` (permanent delete/empty need 🔑), `/api/snapshots*` DB backup
  restore (🔑), `/api/sentryusb` + `/api/vehicles/:id/sentry-usb` + `/record`.
- **CAN Bridge**: `/api/can/{clip,raw,search,signals,id-events,settings,files,tokens,
  pairing/*,keep,vehicle-map,vehicle-signals,viewer-car-data,stream-deck*,export/*,enable,
  disable}` and device routes `/api/can/logs/{ping,status,:name}`.
- **Health/ops**: `/api/health`, `/api/health/run`, `/api/logs*` (admin), `/api/stats*`
  (server monitor + 24 h history + CSV), `/api/snapshots`, `/api/metrics/*`,
  `/api/mqtt` (GET/PUT admin), `/api/reports/*`, `/api/system`, `/api/updates*`,
  `/api/changelog`, `/api/ui-packs*`, `/api/settings*`, `/api/jobs*`.

---

## 4. Data model / database

`manager.db` SQLite, created with `CREATE TABLE IF NOT EXISTS` + ad-hoc `ALTER TABLE ADD
COLUMN` (no migration framework; schema in `lean/src/core/db.rs`, catalog tables in
`footage/catalog.rs`):

| Table | Columns (abridged) | Purpose |
| --- | --- | --- |
| `settings` | `key TEXT PRIMARY KEY, value TEXT` (JSON) | KV store for **vehicles list** (incl. SMB creds), stars, node/worker configs, notification rules, dismissed alerts, read marks, cookies suffix, UI/dashboard settings, etc. |
| `users` | `username, salt, hash, created_at` | scrypt password hashes |
| `sessions` | `token_hash, username, created_at, expires_at` (+ `ALTER`: agent, ip, seen_at...) | cookie sessions; survives restarts; snapshot restore never re-signs a signed-out device |
| `protected` | `vehicle_id, rel, created_at` | protected recordings (incl. stars) |
| `bin_items` | `id, vehicle_id, label, category, start_at, bytes, files JSON, trashed_at, reason` + index `(vehicle_id, category, start_at)` | Recycle Bin metadata (files live on the share under `.sentry-recycle-bin/<item>/<rel>.binned`) |
| `jobs` | `id, type, vehicle_id, status, title, detail, started_at, finished_at, result JSON, external_id, idle_ms` | activity/job history for UI |
| `jobs_cleared` | `external_id, cleared_at` | hide cleared jobs |
| `notifications` | `id, kind, level, vehicle_id, title, message, created_at, updated_at, resolved_at, read_at, dedupe_key` + partial unique index on open `dedupe_key` | in-app alerts; conditions re-raised on every check, dismissed state in settings |
| `catalog_files` | `vehicle_id, rel, size, mtime_ms, ctime_ms, birthtime_ms, kind, type, day, camera, event_id` PK `(vehicle_id, rel)` WITHOUT ROWID + index `(vehicle_id, day)` | footage catalog (scan result) |
| `clip_codecs` | `vehicle_id, rel, size, mtime_ms, codec` | codec cache (h264/h265/av1 detection) |
| `catalog_dirs` | `vehicle_id, rel, mtime_ms` | light-rescan directory mtimes |
| `catalog_scans` | `vehicle_id, format, root, started_ms, scanned_at, files, bytes` | scan metadata |

Other state lives in JSON files or on the share: `drive-data/<car>.json` cache, speed index
files under `speeds/`, `telemetry/`, `scrub/`, CAN logs + `trust.json` per car key,
`arrival-checksums/<car>.json|.log`, `stats-history.json`, `data/tls/*`, and on the
vehicle share: `.sentry-recycle-bin/` (Manager-owned), `.sentrymanager/original-checksums.sha256`
(Manager-written checksum lines for Sentry USB verification), plus Sentry USB's
`.sentryusb/*` and `drive-data.json` (read-only).

---

## 5. Feature inventory

- **Viewer**: Sentry Studio's renderer served on the web: six cameras (HW3 4-cam / HW4 6-cam
  layout selected from footage), synced playback with telemetry dashboard (speed, gear,
  Autopilot/FSD, blinkers, steering, G-force, brake/accel), GPS route on MapLibre map, drag
  timeline scrub with per-second preview frames, moments (hard braking/swerves/fastest
  stretches), stars/protect, "pick up where you left off", zoom stills, PiP, frame-by-frame
  on phones, places search, drives tab, exports with burned-in time/speed, day-in-numbers,
  and optional CAN car-data bar (Horizon UI, off by default). Map tiles come from the
  browser to OpenFreeMap and Google satellite (`docs/privacy.md`) — not sentryusb.com.
- **Encoder**: H.265/AV1 conversion on NVIDIA/AMD/Intel/CPU, helper-server nodes, automatic
  conversion (hours/price/space rules, pause/resume/retry, crash recovery, staging + journal
  for in-place replace), benchmark/speed test, telemetry copy+verification, in-place
  "replace originals" with checksum record for Sentry USB.
- **Export**: server-rendered MP4 of a Viewer selection (all or one camera, timestamp/speed
  burn-in, dashboards, blur zones? — blur is listed as not in web version).
- **Footage**: per-vehicle day cards (thumbnail, drives/events, size, encoded badge),
  play day, delete day/through date to Recycle Bin, recording list, files with codec,
  protect, hours view, Sentry USB last-activity line and details, "waiting for Sentry USB"
  / "Pi missed snapshots" / "car didn't record" tags derived from `.sentryusb` files and
  CAN data.
- **Recycle Bin & policies**: moved-to-trash on schedule by size/age rules (per vehicle),
  `policy/preview`/`run`, empty/delete/restore with conflict handling, never permanent
  delete unless emptied by hand or configured policy; protected/starred always kept.
- **Drives**: from Manager's own grouper (5 min gap, 2 s Park split) or from Sentry USB's
  `drive-data.json` (streaming tokenizer >1 GiB, cached, grouped like Sentry USB/Studio,
  FSD/TACC stats, route drawing, tags), place names from event.json/saved places, CAN tags.
- **Overview / Nerd stats**: server monitor (CPU per-core, GPU, power/energy, RAPL
  optional, memory, disks, shares answer time, network, sensors/fans, top processes, 24 h
  history + CSV, alerts), logs viewer (redacted, downloadable, archive/clear).
- **Health**: structured checks (failing share, read-only share, space, folder permissions,
  database, TLS, disk almost full, memory...), startup check banner, critical update bar,
  support bundle zip, database snapshots (daily/manual/restore with password).
- **Notifications**: in-app alerts with rules to mute kinds (`share, storage, server,
  health, conversion, update, archive`), dismiss/resolve semantics with dedupe keys and
  hysteresis, read marks per account (watch-only read only their own), history in DB, MQTT
  alert event; **no external push/email/webhook** in this build.
- **Sentry USB tab**: read-only display for each vehicle from `.sentryusb/device-status.json`
  (Pi version, storage total/used/free, car drive sizes, CPU temp, battery/charging,
  interior/exterior temp, tire pressures + state, parked/driving — never location/VIN),
  `.sentryusb/archive-status.json` (last archive, transfer state/ETA, verification counts,
  snapshots), `.sentryusb/car-files.tsv` (what the car wrote; explains missing minutes) and
  `drive-data.json`. "There is no pairing and no link: everything comes from the share"
  (`docs/sentry-usb.md`).
- **CAN Bridge**: Screenmate app uploads per-minute CAN logs over HTTPS to port 10000 with
  per-car tokens; ECDSA P-256 signatures in sidecars, first-signed-log TOFU key pairing and
  manual trust, hash chain with gap/mismatch/reorder/restart reporting, tombstones,
  resumable chunks, limits (connection/time/size/rate), live stats for Stream Deck, car
  data overlaid on Viewer, retention rules tied to footage, delete-with-footage.
- **Helper servers (nodes)**: pairing with one-time code shown on node + pinned cert
  authority/fingerprint, per-node token, remote encode jobs/slots, benchmark, picture check.
- **Home Assistant**: MQTT discovery; server device (alerts, health, footage sizes, share
  states, conversion state, update entity, alert event) + per-vehicle device (share
  connected, size, scan, Sentry USB state, Sentry USB car data/CAN values, location when
  CAN GPS is heard); limited controls (conversion pause, auto-convert, clips at once, scan,
  reconnect, health check, update check, clear jobs), all audited; nothing that deletes.
- **Accounts**: admin + watch-only; per-account TOTP 2FA (10 recovery codes); sessions with
  device/IP/last-used; password confirmation window; bans; home-network rules; audit lines.
- **UI packs**: zip overrides for `web/` + `studio/`, built-ins Sentry/Aurora/Daylight/
  Flux/Horizon, upload/download, `/original` fallback.
- **Reports**: opt-in encrypted feedback/diagnostics with scrubbing/anon mode — disabled in
  this build (no receiver/key). **Metrics**: optional Prometheus text on `/metrics`, token
  shown once.

---

## 6. Authentication and security model (summary)

- **Accounts**: local only; scrypt `N=16384, r=8, p=1, dkLen=64`, 32-hex salt stored as
  text; usernames case/space-insensitive; roles `admin` / `viewer` (watch-only);
  `viewer_may(method,path)` denies mutating/admin routes, logs, snapshots, support bundle.
  Always at least one admin.
- **Sessions**: opaque random token; SHA-256 stored in DB; cookie `__Host-sm_session_<letters>`
  (Secure) over HTTPS or `sm_session_<letters>` on plain HTTP; `<letters>` random per server
  so multiple instances on one host don't collide; `HttpOnly; SameSite=Strict`; sessions
  persisted across restarts; list/end/end-others; restore snapshot doesn't re-sign
  signed-out devices.
- **CSRF**: every non-GET requires `X-Requested-With: sentry-six-manager` and same-origin
  `Origin`; cookies `SameSite=Strict`; CSP `frame-ancestors 'self'` etc.
- **Password re-confirmation**: 10-minute window (`/api/auth/confirm`); required for
  high-impact operations (vehicles/shares, TLS names, permanent deletes/bin empty, policy
  loosening, accounts/2FA, CAN trust/tokens, UI packs upload/activate, snapshot restore,
  reports).
- **Rate limiting / bans**: sign-in throttle doubling 30 s → 15 min per address/account;
  bans 10 failures/60 min → 1 h, doubling per ban within a week up to 24 h; IPv6 keyed by
  /64; stored in DB; home-network addresses exempt by default; admin Unban; both audited.
- **Home network / proxy trust**: home = loopback + RFC1918 + link-local + ULA; Tailscale
  ranges `100.64.0.0/10` and `fd7a:115c:a1e0::/48` only when "Count Tailscale as the home
  network" is ticked (CGNAT caveat); admin-added ranges (max 32, no wider than /8 or /32
  IPv6). `TRUST_PROXY` + `TRUSTED_PROXIES` (explicitly mentions proxies reached over
  Tailscale `100.64.0.0/10`); rightmost untrusted `X-Forwarded-For` is the client.
  `TRUSTED_HOSTS` for DNS-rebinding protection.
- **2FA**: per-account TOTP (RFC 6238, authenticator apps) + 10 one-time recovery codes;
  optional rules "require 2FA from outside home", "require 2FA everywhere" (enforceable
  only when the admin's own account has it); pending sign-in cookie.
- **HTTPS/TLS**: own local CA + cert (ECDSA P-384), optional Let's Encrypt, own cert files,
  `TLS_MODE=off` for proxies; post-quantum KEX + optional ML-DSA-65 cert; cert fingerprint
  shown in logs/login page; CA can only cover private/local names.
- **Root separation**: supervisor has a small non-Turing-complete job surface (mount SMB,
  keep CA, drop privileges, restart app); app runs unprivileged with no caps and
  `no_new_privs`; image has no setuid/setgid binaries; shares mounted
  `nosuid,nodev,noexec`; symlinks never escape a share; SMB 3 only (1/2 refused), signed
  always/encrypted by default, guest refused, passwords only in a root-only file never
  echoed to the page.
- **Audit**: `[audit]` lines in `logs/manager.log` with actor and address (sign-ins,
  confirmations, vehicle changes, cert names, permanent deletes, clears, CAN trust/tokens,
  MQTT commands, etc.), never passwords; no audit table/API, no per-footage-view logging.
  Logs redact likely passwords and are viewable/downloadable by admins.
- **Secrets handling**: SMB/credentials stored in `settings` JSON inside `manager.db`
  (password not returned by API; `passwordSet` flags); reports scrub secrets; `data/` is
  root-only? (`0700`/`0600` for DB/TLS as per `server/index.js` comments); TLS private key
  root-only.
- **No**: OIDC/passkey/Tailscale identity, API tokens for the app's own API, per-vehicle
  ACLs (every signed-in account sees every vehicle, watch-only is global), per-device
  revocation UI beyond sessions, CSRF token (header+origin instead), rate limit on general
  API.

---

## 7. Integrations in detail

### 7.1 Sentry USB (`docs/sentry-usb.md`, `lean/src/can/sentry_usb.rs`,
`lean/src/arrival/`, `lean/src/viewer/drive_data.rs`)

- **Read-only, share-local, no pairing/network link.** Requires Sentry USB
  `v3.28.10-test.5`+ (device-status at test.35, car-files at test.27, older checksums at
  test.5). Manager reads on every scan and when the tab opens (re-read only on size/mtime):
  - `.sentryusb/device-status.json` (schema 1, ≤16 KiB, atomic write): `written_unix`,
    `version`, `storage{total_bytes,used_bytes,free_bytes}`, `drives[{name,size_bytes}]`,
    `cpu_temp_c`, `car{battery{pct,charging,at}, interior{c,at}, exterior{c,at}, tires{fl,fr,rl,rr:{kpa,at},state}, drive{state,since,at}}`; never place/odometer/VIN.
  - `.sentryusb/archive-status.json` (≤256 KiB): `archive`, `verification`,
    `auto_delete_enabled`, `transfer` (state, range, `expectedFinishAt`, measured
    `transfer.arrived.bytesPerSecond`), optional `snapshot_interval_s` and `snapshots[]`
    (last 7 days, ≤1000) for missed-snapshot analysis; state `transferring` holds off
    flagging/conversion of clips in the range.
  - `.sentryusb/car-files.tsv` (≤32 MiB): clips the car wrote (flat `RecentClips/` names
    on the car vs dated share folders), matched by name not size; yields per-day
    `Pi missed` / `Car didn't record` / `Unknown` / `On its way` / `Deleted in Manager`.
  - `drive-data.json` at the share root (can exceed 1 GiB): streamed tokenizer (1 MiB
    chunks, one route at a time), boiled down to a few numbers per segment and cached in
    `data/drive-data/<car>.json`; drives and FSD/TACC stats come from it when present, with
    Park-2s splits and gap grouping.
- **Writes on shares (coexistence protocols)**:
  - `.sentrymanager/original-checksums.sha256` at share root: `sha256sum` lines (64 hex,
    two spaces, path from share root), appended + fsynced *before* in-place conversion,
    kept ≥30–45 days, pruned by write-new+rename. Used by Sentry USB to verify converted
    clips instead of re-reading/re-sending them; Manager also writes a line for every
    arrived clip (after full arrival) so the Pi can verify without reading the share back.
    Written only when a `.sentryusb/` folder exists at the share root.
  - `.sentry-recycle-bin/<item>/<path>.binned`: Manager's Recycle Bin on the share;
    restore/delete semantics in DB + journal.
  - Never indexes/converts/flags dots, `*.mp4.mismatch-*`, `.sentryusb-partial/`,
    `.sentryusbtmp/`, `.sentryusb/*` (except the three intentional reads).
- **Note for our fork**: a grep of `FLEET:` at `9b1a3f9` (and the current working tree)
  finds **no writers or readers of `.sentryusb/device-status.json`,
  `.sentryusb/archive-status.json`, `car-files.tsv`, or `.sentrymanager/`**. Those are
  newer Sentry USB behaviours described by Sentry-Manager docs (test builds / newer
  upstream than our fork point). Confirm against a newer `Sentry-Six/Sentry-USB-Rusty`
  before relying on this contract; implementing the writers on our fork would immediately
  make Sentry-Manager (or a ported catalog) able to show our Pi status.

### 7.2 CAN Bridge upload API (`docs/can-bridge-api.md`) — device-auth template

- Dedicated port 10000 (off by default, closed when disabled; `/api/can/logs/*` on 9000
  also works). Admin enables in hidden Nerd settings; creating a token requires password
  and shows address, token once (store SHA-256), server cert SHA-256 fingerprint to pin.
- **Token**: one per car (`vehicleKey`), SHA-256 only at rest, max 20, revocable
  independently; first upload binds an unbound token to that car key; wrong-car requests
  403 `wrong_car`, `status` answers `forbidden` for other keys.
- **Transport**: HTTPS only (`403 https_only` on plain HTTP), self-signed cert allowed and
  pinned by SHA-256, `Expect: 100-continue` handled before body read; connection limits per
  address (6 untokened / 32 tokened, 256 total; 503 `too_many_connections` + `Retry-After:
  5`), request/body timeouts (15 s first byte/TLS, 20 s headers, 120 s idle, 2 min no-data,
  10 min overall → `408 timed_out`), upload rate 1200/10 min per token, 20 wrong tokens/10
  min per address.
- **Upload**: `POST /api/can/logs/<name>` raw chunk with `Upload-Offset`, `Upload-Length`,
  `Upload-SHA256`; 200 `{received,length,complete:false}` / 201 complete, idempotent
  `"already": true` for same bytes, 409 `exists_different`/`busy`/`offset_mismatch`,
  422 `sha256_mismatch`, 413/507/429/503 codes; `/status` reports per-name
  `complete|partial|missing|invalid|forbidden`, received/length/size and integrity check;
  `/ping` returns limits and `formats`; names `<vehicleKey>_<UTC ts>_<seq>.log.xz` +
  `.json` sidecar; 16 unfinished uploads/car, dropped after 2 days; 200k logs/car cap.
- **Integrity/pairing**: sidecar has ECDSA P-256 signature over
  `canbridge-log-sig-v1\n<key>\n<name>\n<sha256>\n<length>\n<index>\n<prev_name>\n<prev_sha256>\n`;
  first signed log pins the key (TOFU; fingerprint shown for manual compare); other keys
  are kept but not trusted until the admin trusts the fingerprint; hash-chain gaps/
  mismatches/duplicates/restarts tracked; tombstones for purposeful deletes so a bridge is
  never asked to resend; "Use anyway" override per log/kind; rules re-judged on update.
- **Storage/retention**: `<data>/can/<vehicleKey>/` exactly as received; logs paired to
  footage by minute; retention tied to footage keep/recycle-bin; delete-with-footage;
  not-linked-after-N-days; never deletes while share/scan untrusted, pending sidecars, or
  Sentry USB says footage is still uncopied.

This entire contract is almost exactly the shape a Pi→fleet-service channel needs
(heartbeat, manifests, telemetry sidecars, signed archive events), with `vehicleKey`
renamed `pi_id` and the archive index on the service side.

### 7.3 Helper nodes (`lean/src/nodes/`, contract `/api/nodes*` + `/node/v1/*`)

- Main and worker both run Sentry-Manager; worker shows a one-time pairing code, main
  posts `/node/v1/pair` (HTTPS only), both sides pin the other's certificate fingerprint /
  CA; per-node token; main sends remote encode jobs (`/node/v1/jobs`, `/slots`), worker
  polls/streams results; revoke; benchmark; picture check; node power/GPU telemetry.
  Another ready pattern for "device joins a central server by code, then authenticates
  with a pinned TLS identity + token".

### 7.4 Home Assistant (`docs/home-assistant.md`, `lean/src/mqtt/`)

Off until configured: broker host/port/TLS/user/password (password never returned),
topics prefix `homeassistant` + own `sentry-manager/<server|vehicle_id>/<entity>/{state,attributes,set}`;
server and vehicle devices via MQTT discovery; values on change + every 30 s; when stopped
marks entities unavailable; alert event topic; controls opt-in per group; commands audited,
refused if control off. No inbound HA API; HA is a display/control surface only.

### 7.5 What it does **not** integrate with

- **Sentry Connect / Sentry Cloud**: no pairing, no relay, no cloud upload, no mobile push.
- **APNs/FCM/WebPush/UnifiedPush/ntfy/email/webhooks**: none. (Reports are a separate
  opt-in diagnostics path, disabled in this build.)
- **S3/Garage/object storage**: none; archive must be a kernel-mounted SMB3 share or a
  container-local folder. No SigV4/presigning, no HTTP object client for footage.
- **Tailscale API/MagicDNS/tsnet**: none; only the 100.64/10 home-network option and
  trusted-proxy guidance. No tailscale serve/funnel handling.
- **Sentry USB APIs**: none (no HTTP calls to the Pi at all, other than nothing — the Pi
  pushes CAN logs only via the CAN Bridge app, not Sentry USB).
- **OIDC/SSO/Passkeys/LDAP**: none.

---

## 8. Gap analysis against our fleet web app requirements

Requirements from `FLEET:docs/fleet/research/prior-art.md` §2.2–§4:

| Our need | Sentry-Manager today | Verdict |
| --- | --- | --- |
| Fleet inventory of Pis on one tailnet | "Vehicles" = one footage source (SMB share/folder) each, stored in `settings` JSON, id slug from name; multiple vehicles supported on one server, but no Pi identity or tailnet awareness | Partial (cars), no (Pis) |
| Device enrollment/auth (stable `pi_id`, pairing code, per-Pi token, revocation) | None for Sentry USB. CAN Bridge + node pairing are excellent templates but scoped to CAN uploads/encoders | Missing (templates exist) |
| Central tailnet-accessible archive shared by all Pis | One SMB3 share or folder per vehicle; refuses duplicate/nested; flat TeslaCam layout; no per-Pi namespace; no S3/object store; no tailnet discovery; archive must be mounted in the container | Not compatible |
| Per-Pi archived Drive catalog (pi_id + key) | SQLite catalog keyed `vehicle_id`; scans only mounted root; works with Pi offline once files are on the share. No `pi_id` provenance and no `drive-data.json` namespacing/merging (one file per vehicle root) | Good design, wrong key model |
| View any archived Drive + footage per member | Strong for mounted share: catalog → recordings/days → drives → synced six-camera Viewer with SEI telemetry, map, scrub previews, thumbnails, moments, stars, exports, Range media (`/api/media`). No S3 presign/proxy, no HLS/continuous files, no index-first rewrite (Pi has it; Manager doesn't need it for browser Range), browser map tiles go to OpenFreeMap/Google | Strong reference/partial reuse |
| Telemetry for archived/converted clips | Server-side SEI extraction from share files, on demand/cached: H.264 SEI, H.265 compat NAL, AV1 mdat (`src/sei.rs`, `src/telemetry.rs`); speed index per minute; full `/api/telemetry` | Strong reference, but PolyForm (port or reimplement) |
| Health / status per Pi | Share reachability/read-only/write-check every 30 s, disk-space alerts, Sentry USB tab data read from `.sentryusb/device-status.json` + `archive-status.json`; server monitor 24 h history; alerts + in-app notifications. No Pi heartbeat/last-seen, no reachability probe of Pi, no time-series store for per-Pi metrics (stats history is server-local JSON) | Partial (status from files); no heartbeat/time-series |
| Push notifications | In-app notifications (DB, rules, dedupe, resolve/dismiss/hysteresis) + HA MQTT alert event. No phone/web push | Missing (condition/dedupe model reusable) |
| OTA updates for Pis | None (own Docker image update check only; never installs) | Missing |
| Config management for Pis | None (own env/settings only; vehicle share settings, policies, encoder settings) | Missing |
| Audit | `[audit]` log lines (who/address/action) searchable/downloadable by admins; no table/API/retention, no footage-view audit | Partial (pattern only) |
| Auth for users/apps | Local accounts, admin/watch-only, TOTP 2FA + recovery, sessions, re-confirm, bans, CSRF/CSP, HTTPS own CA/ACME, proxy trust, Tailscale range as home. No OIDC/passkey/Tailscale identity, no API tokens for app, no per-vehicle roles | Strong pattern, no fleet tokens |
| Tailnet deployment | Just an HTTPS LAN app; use Tailscale for network reach + `TRUST_PROXY`/`TRUSTED_PROXIES` for 100.x; treats 100.64/10 as home only if ticked; no tsnet/MagicDNS | Partial |
| Mobile/native clients | None (responsive web; Sentry Connect is separate, direct-to-Pi) | Out of scope |
| Licence fit for our fork | Current `lean/` + `web/` PolyForm NC (compatible only with noncommercial derivative; NOTICE requirements); MIT only in `0688e30` snapshot + `src/` | Constraint, not blocker for reference |

---

## 9. Build on it vs reference prior art

### 9.1 Why not fork it as the fleet web app base

1. **Different product centre of gravity.** Sentry-Manager is an archive *consumer* on a
   NAS: one household, shares mounted, no device control plane. Our app is a fleet
   *controller + archive viewer*: Pi identity/enrolment/tokens, tailnet heartbeat/health,
   central archive namespace+catalog, OTA/config, self-hosted push, multi-user roles.
   Bolting those onto Manager would mean rewriting its storage, auth, notification and
   vehicle models.
2. **Archive model conflict.** One SMB share/folder per vehicle with a flat TeslaCam root
   and one `drive-data.json` per root; refuses nested/duplicate shares; no S3/object store
   or per-Pi namespace or tailnet archive endpoint. Our prior-art plan is a central
   archive (Garage/S3 or NFS/SMB) with `<pi_id>/` namespaces and a service-owned catalog
   that works with Pis offline. Retrofitting that into Manager's `Vehicle.root` + share
   supervisor model is invasive.
3. **No device or push subsystems.** Enrolment, per-Pi tokens/revocation, heartbeat,
   OTA/config, APNs/FCM/UnifiedPush/WebPush are all new; Manager's notifications are
   in-app rows + MQTT. We would be adding most of the fleet app, not reusing it.
4. **Tech/API mismatch.** Frontend is 67 hand-written vanilla JS files plus the Sentry
   Studio renderer through an Electron shim, with five UI packs and no build system; API
   is an unversioned 203-route contract frozen to a removed Node server with inconsistent
   casing/timestamps and cookie-only auth. Our prior-art recommendation is a Rust axum
   fleet service with versioned OpenAPI + a new React 19/Vite web app; adopting Manager's
   UI/API means inheriting its conventions and its tests/goldens.
5. **Licence and velocity.** Current server/web are PolyForm NC (despite `lean/Cargo.toml`
   claiming MIT) with a Required Notice, and the project moves fast under owner-controlled
   `release/next-update` rules (daily builds, 6 UIs, 168k LOC Rust + converter/CAN/nodes
   subsystems we don't need). Maintaining a fork would be costly and legally constrained
   if the fleet app is ever more than noncommercial. The repo also has a single container
   "no external services" rule that conflicts with a tailnet service that talks to Pis
   and push providers.
6. **We already have a closer service base.** `sentryusb-companion` is MIT, Rust/axum,
   small, and already implements the signed media job/serve pattern; our fork has the
   unmerged branch work (`archive_media`, `drive_media`, `clip_index`, S3 wizard, API
   tokens, companion proxy). Starting from those + Manager's proven designs is lower risk.

### 9.2 What is genuinely worth reusing (with licence and how)

| Area | What to take | Source | Licence / action |
| --- | --- | --- | --- |
| Archive scanning/catalog | `footage/scanner.rs` (light rescan by folder mtime, 2 h unsettled window), `catalog` tables (`catalog_files`, `clip_codecs`, `catalog_dirs`, `catalog_scans`), day/recording grouping, archive-gap logic, safe-fs/open-fd checks | `lean/src/footage/*`, `lean/src/viewer/archive_gap.rs`; MIT-era equivalents in `0688e30:server/{scanner,catalog,archiveGap}.js` | Prefer MIT snapshot for code; current Rust is PolyForm (port with notice only if noncommercial). Reimplement schema ideas in our service keyed by `(pi_id, key)` |
| `drive-data.json` handling | Streaming tokenizer for >1 GiB file (one route at a time, bounded route/tag size, cache version), drive grouping with Park-2 s split, FSD/TACC stats | `lean/src/viewer/drive_data.rs` (PolyForm); earlier `0688e30:server/driveData.js` (MIT) | MIT snapshot or port idea; our fork already emits the file |
| Telemetry/MP4 readers | `mp4.rs` box/`moov`-only sample index + keyframes; `sei.rs` H.264/HEVC/AV1 SEI extraction; `telemetry.rs` full per-frame read with paging; speed index concept | `lean/src/{mp4,sei,telemetry}.rs`, `viewer/speed_*` (PolyForm); Sentry Studio `src/` MIT equivalents (`dashcam-mp4.js`, `seiExtractor.js`) | `src/` is MIT at HEAD; use it as algorithm reference or dependency with MIT notice. Our `crates/drives` already has H.264 SEI; extend to HEVC/AV1 for converted clips |
| Media serving | `/api/media` Range server with 1 MiB write chunks, open-fd containment, 404/206 semantics; scrub previews/thumbnails via ffmpeg | `lean/src/media.rs`, `thumbnails.rs`, `viewer/scrub.rs` (PolyForm) | Reimplement in our service (axum/tower-http ServeFile or S3 presign); note Pi already has index-first media |
| Sentry USB share contract | `.sentryusb/device-status.json` schema, `archive-status.json` fields, `car-files.tsv`, `.sentrymanager/original-checksums.sha256` format, `.sentry-recycle-bin` layout, "waiting for Sentry USB"/"Pi missed snapshots" rules | `docs/sentry-usb.md`, `lean/src/can/sentry_usb.rs`, `arrival/*` | Docs describe an interop contract; reimplement on our Pi/service. Add writers to our fork and read in fleet service; keep checksum protocol if archive tooling ever rewrites clips |
| Device upload/auth protocol | Per-car bearer token (shown once, SHA-256 at rest, first-use binding, revoke), HTTPS + cert fingerprint pin, resumable offset/length/SHA-256 chunk upload, idempotent "already", 409/429/503 backoff, tombstones, signed-log chain + TOFU key pairing with manual trust | `docs/can-bridge-api.md`, `lean/src/can/*`, `nodes/pin.rs` | Reimplement pattern for Pi→fleet channel; do not copy PolyForm code unless noncommercial+notice. Great blueprint for `POST /v1/pis/{id}/...` manifests/heartbeat/telemetry |
| Node pairing | One-time code + mutual cert pinning + per-node token + revoke | `lean/src/nodes/*` | Pattern for service-initiated Pi enrolment |
| Auth/security UX | scrypt params, `__Host-` cookie w/ per-server suffix, re-confirm window, TOTP+recovery, bans thresholds, home-network/Tailscale-range logic, `TRUST_PROXY` client-address algorithm, CSRF header+Origin, CSP `frame-ancestors`, security headers, watch-only `viewer_may` | `lean/src/core/{auth,accounts,access,client_addr,http,server}.rs`, `docs/security.md`; MIT-era `0688e30:server/{auth,accounts,access,clientAddress}.js` | MIT snapshot usable directly for JS; Rust is PolyForm. Implement our own with same semantics, plus OIDC/Tailscale identity, per-Pi/app tokens, DB audit |
| Notifications model | `notifications` table (dedupe_key partial unique index, resolve/read/dismiss), condition classes (`share:`, `readonly:`, `space:`), 10-min share grace, hysteresis (space alerts at 10%/5%, clear at 11%/6%), muted kinds, per-account read marks | `lean/src/ops/notes.rs`, `core/db.rs` | PolyForm pattern; reimplement schema/ideas in fleet service and add push delivery |
| Health checks/alerts sources | Health categories (share, write, space, folder permissions, db, tls, disk, memory), startup check banner, support bundle redaction, metrics text endpoint | `lean/src/ops/{health,diag,stats}`, `docs/security.md` | Pattern; write own for Pi heartbeat/tailnet probes |
| Deployment shape | Root supervisor + unprivileged app, cap drop + no-new-privileges + no setuid, PUID/PGID, own CA/ACME or proxy mode, Docker healthcheck, compose layout | `Dockerfile`, `docker-compose.yml`, `lean/src/supervisor/*` | Copy structure ideas; files at HEAD PolyForm (write our own; MIT-era Node Dockerfile at `0688e30` if useful) |
| UI/UX reference | Multi-camera Viewer sync + telemetry overlay + timeline scrub, moments, drives list, footage day cards, Sentry USB status line/details, Recycle Bin/policies review, alerts/health views, watch-only behavior, 24 h clock preference, mobile frame stepping | `web/*`, `src/renderer/*`, docs/images, `docs/overview-and-footage.md` | UX/behaviour reference; `src/` renderer MIT if borrowed; current `web/` PolyForm. Our React app reimplements |
| Docs as spec | `docs/api-contract.json` (route inventory + access/confirm flags), `docs/sentry-usb.md`, `docs/can-bridge-api.md`, `docs/security.md`, `docs/vehicles-and-shares.md`, `docs/home-assistant.md`, `docs/privacy.md` | `docs/*` | PolyForm at HEAD (docs), but facts/contracts can inform our own docs; MIT at `0688e30` includes older docs |

### 9.3 What not to take

- The 203-route Node-compat API and `tools/contract` frozen goldens (wrong scope/versioning;
  would lock us to legacy semantics).
- Converter/Encoder/nodes/CAN DBC/Stream Deck/UI packs/Reports subsystems — not fleet
  scope; huge maintenance surface.
- SMB-only archive assumption and root supervisor mounting shares (unless our fleet service
  also mounts NFS/SMB for archive read; then supervisor pattern is worth copying, not
  code).
- Cookie-only user auth / no scoped tokens / no audit DB / no push.
- Any current PolyForm code into a potentially commercial or MIT-relicensed component.

---

## 10. Integration and porting notes for the fleet service

Assuming the prior-art architecture: Rust axum fleet service + SQLite + OpenAPI 3.1; web
app React/Vite; central archive (S3/Garage or NFS/SMB) with `<pi_id>/` namespaces; Pi fork
with branch work rebased; native clients later.

1. **Storage abstraction first (Manager's missing piece).** Model the archive as
   `ArchiveBackend` (S3 ListObjectsV2 + SigV4 presign, or filesystem/NFS/SMB walk +
   Range). Manager's catalog scanner is filesystem-specific; keep its scan ideas (folder
   mtime short-circuit, 2 h unsettled window, `catalog_files` per `(pi_id,key)`, `day`
   index, codec cache) but source entries from the backend manifest pushed by the Pi
   after archive, with periodic reconciliation scan as fallback. Do not copy Manager's
   `Vehicle.root`/share model.
2. **Per-Pi identity and namespace.** Manager has no `pi_id`; add `pi_id` in the Pi config
   and archive prefix, write `<pi_id>/pi.json` + manifest, ingest into service. Map
   Manager's `vehicle_id` concepts to `pi_id`; keep human "vehicle/car" display name and
   timezone as attributes, not identity. Read `drive-data.json` per `pi_id` using the
   streaming tokenizer approach (Manager's tokenizer is a good reference for >1 GiB files
   and partial route reads; cache boiled-down routes with version + size/mtime).
3. **Sentry USB share contract.** If we adopt the same conventions, Sentry-Manager (or its
   patterns) and our service interoperate with Sentry USB:
   - Pi → archive writes: `.sentryusb/device-status.json` (schema 1; 5-min/archive
     start-end/≤1-min-on-change; atomic tmp+rename), `.sentryusb/archive-status.json`
     (transfer range, verification, snapshots), `.sentryusb/car-files.tsv` every 10 min.
     Our fork at `9b1a3f9` does not write these yet — check upstream newer builds or add
     them (low risk, small files) so both Sentry-Manager and our fleet service can show
     Pi status, storage, car BLE telemetry and archive progress without a Pi link.
   - If the service ever rewrites clip originals in place, write
     `.sentrymanager/original-checksums.sha256` before replacing (sha256sum format, fsync,
     ≥45-day retention) or avoid in-place rewrites and store derivatives outside the
     archive root. Never delete Sentry USB's `.sentryusb/` files or `drive-data.json`; ignore
     dots/`.sentryusb*`/`.mismatch-*` when indexing. Recycle bin on share is
     `.sentry-recycle-bin/`; our service can keep trash in the archive namespace instead if
     retention is service-managed, but coordinate with Sentry USB auto-delete/verification
     (it checks the share copy's hash).
4. **Pi→fleet channel (new API).** Reuse the CAN Bridge protocol shape:
   - Enrolment: one-time code (Pi-initiated like notifications `generate-code`, or
     service-initiated like node pairing), exchange for per-Pi token; token shown once,
     SHA-256 at rest, `last_used` throttled; bind token to `pi_id` on first use; revoke per
     Pi; HTTPS only (Tailscale HTTPS cert or pinned self-signed fingerprint), resumable
     uploads with `Upload-Offset/Length/SHA-256`, idempotent answers, 408/409/413/429/503
     semantics, connection/rate limits, tombstone-friendly delete semantics. Sign
     manifests/telemetry sidecars with a per-Pi key (ED25519/ECDSA P-256) and pin the key
     on first signed upload (TOFU) with manual trust UI, exactly like CAN Bridge's
     `trust.json`; this gives tamper evidence and survives service DB loss.
   - Endpoints to add: `POST /v1/enroll/...`, `POST /v1/pis/{id}/heartbeat` (status,
     storage, version, update channel, uptime, archive state, Sentry USB info), `PUT
     /v1/pis/{id}/manifest` (clip inventory + drive summaries or drive-data chunk),
     `POST /v1/pis/{id}/events` (archive start/finish/fail, drives mapped), `GET
     /v1/pis/{id}/commands` (OTA/config pull or long-poll/WS), with per-Pi token scopes.
   - Heartbeats become the fleet status/time-series store (Manager's `stats-history.json`
     24 h pattern is a minimal example; use SQLite samples + retention/downsampling).
5. **Archived viewing.** Reuse Manager's proven behaviours:
   - Catalog → recordings/days/hours → drives (from `drive-data.json` when present, else
     grouper) → per-clip camera sources; expose a `DriveMedia`-style response with
     `pi_id`, key, UTC/local times, thumbs, telemetry URL, signed URL expiry
     (companion/MIT branch already define this).
   - Media: Range serving with bounded write chunks (Manager uses 1 MiB per write to stop
     six cameras starving one connection); index-first rewrite (our Pi has it) or
     faststart/continuous derivatives; S3 presign short TTL or service proxy; HLS/720p
     later per prior-art.
   - Telemetry: extract SEI once at ingest or lazily, cache keyed by `(pi_id,key,etag)`,
     support H.264 + H.265 + AV1 (converted clips) — Manager's `sei.rs`/`telemetry.rs` or
     Sentry Studio's MIT JS parsers are references; our `crates/drives` parser needs HEVC/
     AV1 coverage.
   - Thumbnails/scrub previews: ffmpeg one-frame and scrub strips, cache under service
     data with LRU cap (Manager: scrub ~1 MB/min of footage, default prepare newest 2 days,
     cap ~1 GB).
   - Map: Manager uses browser-fetched OpenFreeMap/Google tiles; our no-cloud promise says
     self-host tiles/MapLibre Native (prior-art), so do not copy the tile behaviour.
6. **Auth model.** Take Manager's account hardening (scrypt, `__Host-` cookie per server,
   CSRF header+Origin, re-confirm window, TOTP+recovery, login bans with home exemption,
   strict home-network/Tailscale-range + `TRUST_PROXY` client address logic, CSP) but add:
   OIDC/Tailscale identity or device-code flow for users, scoped bearer tokens for the web
   app/native clients, per-Pi tokens, per-vehicle/driver roles (Manager's watch-only is
   global), DB audit table with query API/UI and footage-view audit, and keep TLS
   termination at the tailnet service (Tailscale certs or homelab proxy; own CA optional
   for LAN fallback). Manager's "count Tailscale as home network" + `TRUSTED_PROXIES`
   logic is directly relevant if the service is behind `tailscale serve`/proxy on 100.x.
7. **Notifications/push.** Reuse the condition/dedupe/hysteresis rules:
   - `notifications` table with `dedupe_key` partial unique index over open rows,
     `resolved_at`/`read_at`, condition classes (down/space/etc.), 10-min share grace,
     space thresholds with clear hysteresis, muted kinds per user, per-account read marks
     (watch-only only own). Manager's `NOTIFY_KINDS` (`share, storage, server, health,
     conversion, update, archive`) map to fleet alert kinds (pi_offline, archive_stale,
     storage_low, ota_failed, ...).
   - Add delivery: WebPush (VAPID) for the web app, APNs (p8, mutable-content/Live
     Activities) for iOS, FCM and/or UnifiedPush/ntfy for Android with self-hosted relay
     override (Sentry USB's `SENTRY_NOTIFICATION_URL` pattern), per-user/Pi/type
     preferences, quiet hours, retry/backoff, delivery log, test button. Accept both
     Pi-originated events (heartbeat/event upload) and service-detected events (offline,
     stale, update); dedupe them in the same condition store to avoid double alerts.
8. **Health/status.** Manager's structured health checks and share write-probe are
   reference for service-side checks (archive reachable/writable, DB, disk, TLS); add
   per-Pi `last_seen`, heartbeat source vs probe provenance ("stale badge"), tailnet
   reachability probe (bounded timeout), Pi metrics samples (temp, storage, uptime,
   version, update available, BLE link, archive queue/errors) from heartbeat. Manager's
   Sentry USB tab fields are a ready schema for the Pi status card.
9. **OTA/config.** Nothing to port from Manager. Use Rusty's `check-update`/`update`/
   `update-file`/`boot_id` and add signed release manifests + channels/cohorts/windows/
   rollback/audit per prior-art §3.6–3.7. Manager's admin re-confirm, job history and
   changelog/build-label UX are nice precedents for rollout UI.
10. **Audit.** Manager's `[audit]` lines show which actions deserve audit; store them in
    SQLite (`audit` table) with actor (user/Pi/service), target Pi, action, outcome,
    request id, source address/tailnet identity, timestamp; include footage views/exports
    per prior-art §3.8. Never log secrets/media content.
11. **UI/UX and Viewer.** Use Sentry-Manager as a concrete quality bar for: multi-camera
    sync (six tiles, front lead, drift correction, prefetch), timeline scrub with
    per-second preview frames, moments/chapters, telemetry overlay + car-data bar, drives
    list with FSD/TACC route drawings, footage day cards with Sentry USB status line
    ("last archive … verified … re-encoded on server", "sending … expected by", "not heard
    from since"), Recycle Bin/policy preview flows, watch-only mode, 24 h clock setting,
    mobile frame stepping. Our React app can mirror these behaviours using our own API.
    Manager's Viewer is Sentry Studio (`src/`, MIT) — if we ever want its renderer, it is
    MIT-licensed with notice, but it is vanilla JS + Electron shim, not React; likely
    better as behaviour reference.
12. **Deployment.** If the fleet service mounts an NFS/SMB archive, Manager's
    supervisor/unprivileged-app split, cap list, no-setuid image, `PUID/PGID`, `TRUST_PROXY`
    and own-CA/proxy modes are a good checklist (write our own Dockerfile/compose; HEAD
    files PolyForm, MIT-era Node Dockerfile at `0688e30` is MIT). For S3/Garage over
    tailnet no SMB caps are needed; terminate TLS at the service (Tailscale certs) and
    keep tokens HTTPS-only.
13. **Licence hygiene for any copied code.**
    - MIT snapshot `0688e30`: include MIT copyright notice (Chad and Scott Vandereems)
      and permission text in a NOTICE/third-party file; keep commit SHA provenance.
    - Current PolyForm (`lean/`, `web/`, docs): only if fleet app remains noncommercial;
      include `Required Notice: Copyright 2025-2026 Jhoan Romero` + PolyForm Noncommercial
      1.0.0 text; do not copy into MIT/Apache components; do not assume `Cargo.toml`
      `license = "MIT"` is authoritative (NOTICE says otherwise).
    - `src/` Sentry Studio: MIT notice; `dbc/`: per-file MIT; Material Symbols:
      Apache-2.0.
    - Safer default: reimplement patterns, keep fleet service under our chosen licence,
      and credit Sentry-Manager/Sentry Six in docs.

---

## 11. Concrete recommendation and next steps

**Recommendation:** treat Sentry-Manager as **reference prior art + pattern/protocol
donor**, not a fork base. Build the fleet service in our own repo (Rust axum + SQLite +
OpenAPI, starting from `sentryusb-companion` and the unmerged `sentry-usb-fleet` branch
work), and borrow from Sentry-Manager in this order:

1. **Now (Phase 1 design inputs):**
   - Adopt/align the **Sentry USB share-file contract** (`.sentryusb/device-status.json`,
     `archive-status.json`, `car-files.tsv`, `drive-data.json`) and the
     `.sentrymanager/original-checksums.sha256` / `.sentry-recycle-bin/` coexistence rules
     in the fleet design; add the writers to our Pi fork (check newer upstream Rusty
     first). This gives free status/health/car data for the fleet UI even before a
     heartbeat channel exists.
   - Copy (conceptually) the **catalog schema and scanner rules** (light rescan, codec
     cache, day index, open-fd path safety) but key by `(pi_id, key)` and feed from S3
     list/manifest.
   - Copy the **`drive-data.json` streaming tokenizer + grouping/Park split/FSD stats**
     design.
   - Design the **Pi↔service channel** from the CAN Bridge protocol (token lifecycle,
     enrollment code, signed uploads/TOFU trust, resumable chunks, limits, tombstones)
     and node pairing.
   - Design **notifications** around Manager's condition/dedupe/hysteresis table and add
     push providers.
2. **Phase 1 web app (our own stack):** fleet dashboard (Pi heartbeat/status/Sentry USB
   card), archive catalog, drives/footage pages, archived playback via our media API
   (Range/presign), telemetry sidecars (H.264/HEVC/AV1), thumbnails/scrub previews,
   accounts + OIDC/Tailscale identity + scoped tokens + audit. Use Manager's
   Viewer/Footage/Drives/Sentry USB UX screenshots and docs as the acceptance reference;
   do not copy its vanilla JS UI or its API.
3. **Phase 2+:** native clients from our OpenAPI; push fan-out; OTA/config with signed
   manifests/channels; health time-series/alert rules; audit UI; Tailscale ACL/tag
   guidance; optional map tile self-hosting.
4. **Optional upstream/community:** Sentry-Manager and Sentry USB share the same
   ecosystem. If our fork adds `.sentryusb/device-status.json` etc., Sentry-Manager
   gains richer Sentry USB tab data for our Pis; conversely a future Manager could be
   told about a fleet service (`FLEET_URL`), but its one-container/SMB-only rules mean
   fleet control belongs in our service, not in Manager.

**Open things to verify before implementation:**

- Confirm whether a newer `Sentry-Six/Sentry-USB-Rusty` (post `9b1a3f9`) already writes
  `.sentryusb/device-status.json`, `archive-status.json`, `car-files.tsv`; if so, rebase
  those commits instead of writing them again.
- Decide fleet app licence/business intent (noncommercial vs possible commercial) before
  copying any PolyForm code; if noncommercial, still record Required Notice/attribution.
- Confirm central archive backend (S3/Garage vs NFS/SMB) and whether the service will
  mount NFS/SMB or only talk S3 — decides whether Manager's supervisor/cifs patterns are
  relevant to our deployment.
- Ask the Sentry-Manager owner/skittles if the CAN Bridge/Sentry USB share contracts are
  stable/frozen; they are documented precisely in `docs/sentry-usb.md` and
  `docs/can-bridge-api.md` and versioned (device-status schema 1, CAN formats
  `canbridge-candump-xz/1`, `canbridge-columns-xz/2`).

---

## 12. Key references (clone `=/tmp/opencode/sentry-manager-research`)

- Repo meta/docs: `README.md`, `LICENSE`, `NOTICE`, `CLAUDE.md`, `version.json`,
  `docker-compose.yml`, `.env.example`, `docs/{settings,security,vehicles-and-shares,
  overview-and-footage,sentry-usb,can-bridge-api,home-assistant,updates,privacy,
  interface-packs,development}.md`, `docs/api-contract.{md,json}`,
  `CHANGELOG.md`/`changelog.json`, `.github/workflows/image.yml`.
- Server: `lean/Cargo.toml`, `lean/README.md`, `lean/PORT_PLAN.md`,
  `lean/src/core/{README.md,db.rs,auth.rs,accounts.rs,access.rs,client_addr.rs,events.rs,server.rs,http.rs,routes.rs,config.rs,tls.rs,acme.rs}`,
  `lean/src/wire/{mod.rs,routes.rs}`,
  `lean/src/footage/{vehicles.rs,share.rs,scanner.rs,catalog.rs,bin.rs,policies.rs,smb.rs,inventory.rs,integrity.rs,routes.rs}`,
  `lean/src/arrival/{engine.rs,record.rs,routes.rs}`,
  `lean/src/viewer/{drive_data.rs,speed_index.rs,telemetry_api.rs,scrub.rs,archive_gap.rs,drives.rs,routes.rs}`,
  `lean/src/media.rs`, `lean/src/mp4.rs`, `lean/src/sei.rs`, `lean/src/telemetry.rs`,
  `lean/src/thumbnails.rs`, `lean/src/can/{sentry_usb.rs,routes.rs}`,
  `lean/src/nodes/{README.md,pin.rs,worker.rs,main_side.rs}`,
  `lean/src/ops/{notes.rs,health.rs,updates.rs,stats/mod.rs,stats/history.rs}`,
  `lean/src/mqtt/{ha.rs}`, `lean/src/supervisor/`,
  `lean/src/ui/{html.rs,packs.rs}`.
- Frontend: `web/` (67 files; `electronApiShim.js`, `app.js`, `sentryUsb.js`,
  `viewerMap.js`, `scrub.js`, `drives.js`, `footageDays.js`, `login*.html/js`),
  `src/renderer/` (Sentry Studio viewer/encoder, MIT), `examples/ui-packs/`.
- Tests: `lean/src/**` 1,564 `#[test]`, `lean/tests/*.rs` (14 files), `lean/tests/fixtures/`,
  `tools/contract/`, `tools/bench/`.
- Git history facts: `0688e30` (last MIT, 2026-11-13), `5f68d43e` (PolyForm, 2026-11-13),
  `38e59aee` (first `lean/` commit, 2026-11-14), `06cd83ea` (Node server removed,
  2026-11-19), `89ff56ee` (HEAD, 2026-12-26).
- Upstream/ecosystem: `skittles-fivem/Sentry-Manager`, `Sentry-Six/Sentry-USB-Rusty`,
  `Sentry-Six/Sentry-Six` (Sentry Studio, MIT), `Sentry-Six/Sentry-Connect` (app),
  <https://sentry-six.com>, <https://opencollective.com/sentry-six>.
