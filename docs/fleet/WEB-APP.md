# Fleet web app plan (and Sentry-Manager evaluation)

Date: 2026-12-26
Detailed Sentry-Manager report: [research/sentry-manager.md](research/sentry-manager.md)

## 1. Should we start from Sentry-Manager?

**Short answer: no — use it as prior art and a donor of patterns, not as the base.**

Sentry-Manager (`Sentry-Six/Sentry-Manager`, fork of `skittles-fivem/Sentry-Manager`) is a mature, fast-moving single-container NAS archive manager. It already offers multi-vehicle archived viewing with a synced six-camera Viewer, SEI telemetry, `drive-data.json` support, map, scrub previews, thumbnails, Range media, recycle/retention policies, accounts with TOTP 2FA, health checks, Home Assistant MQTT, and a read-only Sentry USB tab driven by `.sentryusb/*` share files. It also contains an excellent CAN Bridge upload/auth protocol.

It is not a good fork base for our fleet app because:

1. **Different product centre of gravity.** It is an archive consumer on SMB shares; it never talks to a Pi and has no Pi identity, enrollment, tokens/heartbeat/probes, OTA/config control, push delivery, or fleet inventory. Those are most of what we need to add.
2. **Archive model conflict.** It assumes one SMB3 share or local folder per vehicle, flat TeslaCam root, one `drive-data.json` per root, refuses duplicate/nested shares, and has no S3/object-store/presign or per-`pi_id` namespace. Our design needs one shared archive with `<pi_id>/` namespaces and a service-owned catalog.
3. **Stack/API mismatch.** It has a 203-route unversioned Node-compat API frozen against removed Node-server goldens, cookie-only auth, and 67 hand-written vanilla JS web files (plus the Sentry Studio renderer via Electron shim) with no build system. We want a versioned OpenAPI service + React/Vite web app.
4. **License.** Current `lean/` Rust (added one day after relicensing) and current `web/` are **PolyForm Noncommercial 1.0.0** with `Required Notice: Copyright 2025-2026 Jhoan Romero`, despite `lean/Cargo.toml` declaring MIT. Only the snapshot up to commit `0688e30` (2026-11-13) and `src/` (Sentry Studio) are MIT. Our Pi fork is also PolyForm NC, so noncommercial reuse with notices is possible, but copying current PolyForm code into anything that may be commercial or re-licensed is unsafe. `src/` and the MIT snapshot are usable with notices.
5. **We already have a closer base.** `sentryusb-companion` is MIT, small, Rust/axum, and already implements the signed media job/serve pattern; our existing fork branches have `archive_media`, `drive_media`, `clip_index`, S3 wizard, API tokens, and viewer work to port.

### What to take from Sentry-Manager

| Area | Take | How |
|---|---|---|
| Catalog/scanner | `catalog_files` style keyed by `(pi_id,key)`, light rescan by folder mtime, unsettled window, day index, codec/duration cache, open-fd path containment | Reimplement in fleet service; MIT snapshot has older JS equivalents if useful |
| `drive-data.json` | Streaming tokenizer for large files, bounded route/tag memory, grouping/Park split/FSD stats | Reimplement or use MIT snapshot algorithm as reference; our `crates/drives` already owns grouper |
| Telemetry/MP4 | SEI extraction for H.264/HEVC/AV1, sample tables, telemetry paging, speed index, scrub previews | Extend our `crates/drives` extractor or reference MIT Sentry Studio `src/` parsers |
| Media serving | Range with bounded 1 MiB writes, 404/206 semantics, derivative cache quotas | Reimplement with axum/tower-http or S3 presign |
| Sentry USB share contract | `.sentryusb/device-status.json` (schema 1), `archive-status.json`, `car-files.tsv`, `drive-data.json` coexistence, `.sentrymanager/original-checksums.sha256` / `.sentry-recycle-bin` patterns | **Adopt/align**. Add writers to our Pi fork if not already upstream; never delete `.sentryusb`/`drive-data.json`; keep derivatives outside originals |
| Device channel | CAN Bridge pattern: one-time code, per-device bearer shown once/SHA-256 at rest/first-use binding, pinned TLS, resumable SHA-256 chunks, idempotency, 408/409/413/429/503, tombstones, ECDSA/Ed25519 signed log + TOFU trust | Reimplement for Pi→fleet (`/v1/edge`) |
| Auth/security UX | scrypt, `__Host-` cookie, CSRF header+Origin, re-confirm window, TOTP+recovery, bans, trusted-proxy/Tailscale range client address, CSP/security headers, watch-only | Implement same semantics in our service; add OIDC/Tailscale identity, scoped app tokens, per-Pi/vehicle roles, DB audit |
| Notifications | Condition table with dedupe key partial unique index, resolve/read/dismiss, hysteresis thresholds, grace windows, muted kinds | Reuse design; add push fan-out/APNs/FCM/UnifiedPush/WebPush/preferences/delivery log |
| Health/status | Structured health categories, write probes, 24 h stats pattern, Sentry USB status card fields | Reimplement for Pi heartbeat/probe + archive checks |
| Deployment | Root supervisor + unprivileged app, caps drop, no-new-privileges, PUID/PGID, TLS/proxy modes | Checklist only if mounting NFS/SMB; prefer S3/Garage and own Docker/compose/systemd |
| UX behavior | Multi-camera sync, lead clock/drift, telemetry overlay, day/drive cards, scrub previews, moments, Sentry USB status line, watch-only, 24 h clock, mobile frame stepping | Quality bar/acceptance reference; reimplement in React |

Do not bring over: the legacy 203-route API/frozen contract, converter/encoder/CAN DBC/nodes/Stream Deck/UI-pack subsystems, SMB-only vehicle/share model, cookie-only auth, or current PolyForm code into a potentially commercial component.

## 2. Recommended web app

### 2.1 Stack

- **React 19 + Vite + TypeScript + Tailwind 4**, matching the Pi SPA so design tokens and viewer code can be ported directly; React Router; existing icon/component patterns; minimal new dependencies (TanStack Query only if it earns its place; otherwise a small typed fetch/cache layer).
- **MapLibre GL** with self-hosted vector tiles/PMTiles (no Google/third-party default).
- **Video:** HTML5 video with HLS (`hls.js` if browser native HLS insufficient) for service-rendered HLS/continuous renditions; MP4 Range fallback; shared playback clock/drift logic ported from `web/src/lib/playbackClock.ts`, `streamHealth.ts`, `viewerEngine.ts`, `hooks/useClipPlayer.ts`, `TelemetryOverlay`, `CameraMatrix`.
- **Served by the fleet service** (embedded/static assets) on the same HTTPS origin as the API, so media/signed URLs never hit mixed-content or CORS issues. No direct browser calls to the Pi API or archive endpoint in the primary flow; optional live Pi fallback is proxied by the service.
- **Auth:** service session cookie (`__Host-`, HttpOnly, Secure, SameSite=Lax/Strict) + CSRF header/Origin checks; optional OIDC/Tailscale identity behind trusted proxy; scoped bearer tokens for API/CLI. Web app never sees archive credentials.

### 2.2 Pages

1. **Fleet dashboard** — Pis online/offline, archive attached/degraded, storage/temperature alerts, updates/rollouts, active jobs, recent archive activity, event feed, search across drives/places/tags.
2. **Pi detail** — status/health/metrics charts, storage breakdown, network/tailnet info, version/update, config profile/diff (admin), activity/audit for this Pi, dangerous actions with re-confirm, enroll/revoke token.
3. **Archive drives** — per-Pi or cross-fleet list with date range, tags/places, FSD/distance/duration, footage availability (`archived`, `preparing`, `unarchived`, `missing`), map previews, cursor pagination, saved filters.
4. **Drive viewer** — route map + synchronized camera matrix/focused camera + telemetry/FSD overlay + unified scrubber with chapter/speed/FSD ticks and scrub previews + camera selector + download/export (async job) + share link (scoped) + provenance (Pi, archive state, last archived).
5. **Jobs/activity** — telemetry/thumbnail/rendition/HLS generation, archive reconciliation, download exports; progress and retry.
6. **Notifications** — alerts list/dedupe states, preferences, push devices (web push VAPID), quiet hours, test.
7. **Updates/OTA** — release channels, rollouts, target status/versions/boot IDs, pause/retry/rollback, upload fork build, safety gates.
8. **Config** — schema-driven form, profiles/templates, diff review, apply now/next restart, redacted history (secrets never shown; re-enter to change).
9. **Audit** — filterable append-only log (actor, action, Pi, outcome, source, time), export.
10. **Settings/users** — account, TOTP, roles/access, app tokens, archive roots, map tile config, service diagnostics.

### 2.3 Viewer implementation notes

- Reuse the Pi SPA's proven sync engine: lead camera clock, dual-buffer prefetch, drift correction, stall detection/drop-camera recovery, seek grace, telemetry prefetch, 66 ms clock subscription; add URL/HLS refresh before expiry and fallback sources.
- Prefer service-side HLS/continuous per-drive per-camera renditions (720p/ABR on constrained links; 2×3 mosaic option) for cross-minute seeking; fall back to clip playlist when renditions are pending. Show rendition preparation state with auto-upgrade.
- All camera tiles lazy-mount; single lead camera + filmstrip by default on narrow windows/low bandwidth; grid on wide screens; keyboard shortcuts and URL deep links (`/pis/:piId/drives/:driveId?t=...&camera=...`).
- Draw telemetry/map from drive-level data immediately; upgrade when sidecars/tiles arrive; never block first frame on overlay.
- Offline-friendly web: metadata cached (IndexedDB/service worker optional later), clear stale/offline badges; downloads via service jobs.

### 2.4 Web performance and quality

- Target cached list/search < 200 ms interaction; first frame < 2 s on tailnet; 60 fps scrub/UI; virtualized lists; lazy charts/maps; paginated normalized data; no giant JSON blobs in memory; bundle splitting by route.
- Accessibility: keyboard navigation, focus management, ARIA labels, contrast, reduced motion, screen reader-friendly player controls; responsive from phone to desktop.
- Testing: happy-dom/node component tests as on the Pi SPA, viewer playback fixture tests with mock service, accessibility tests, contract tests against OpenAPI.

## 3. Deployment

- Static web assets built into the fleet service binary/image (single HTTPS origin on tailnet; Tailscale cert or homelab reverse proxy).
- Strict CSP (`default-src 'self'`, media-src signed service origin/`blob:` as needed), HSTS, security headers, Origin/CSRF validation on mutations.
- No CORS wildcard for APIs; if S3 direct presigned media is ever used from the web app, restrict bucket CORS to the web origin and require HTTPS (otherwise use the service proxy/HLS endpoint to avoid mixed content).

## 4. Acceptance criteria for Phase 1 web app

- Fleet dashboard lists enrolled Pis with live/stale status and archive-attached state.
- Selecting an offline Pi still lists its archived drives and plays a drive with synced cameras, telemetry overlay, map route, and scrubbing; missing/unstreamable states are explicit.
- Two Pis archive to the same root without overwriting metadata; cross-Pi search/switch works; secrets/archive creds never appear in browser responses/devtools.
- Admin can enroll/revoke a Pi, apply a config profile with diff and audit, and start/pause an OTA rollout (Phase 3 UI); all mutations audited.
