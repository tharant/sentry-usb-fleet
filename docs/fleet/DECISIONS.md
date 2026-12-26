# Decisions, open questions, and next steps

Date: 2026-12-26

## Calls made in this plan (reviewable/correctable)

1. **Fork strategy:** fresh fork `tharant/sentry-usb-fleet`, independent of the existing custom fork/worktrees; Tailscale work lives on `feat/tailscale-support`, fleet docs under `docs/fleet/`.
2. **Tailscale security:** no Tailscale Serve/Funnel to the Pi while loopback auth trust remains; no userspace networking; kernel TUN direct tailnet access; MagicDNS off by default on the Pi because NetworkManager owns DNS; auth keys one-time and deleted; state on `/mutable/.tailscale`.
3. **Sentry-Manager:** not a fork base. Use as reference/donor of patterns and protocols; reimplement in our own service. Avoid copying current PolyForm code unless the project remains noncommercial and notices are included; MIT snapshot `0688e30` and `src/` are usable with notice.
4. **Backend shape:** a central Rust fleet service (axum 0.8 + SQLite WAL + OpenAPI 3.1 + persistent job queue) on the tailnet next to the archive; it owns catalog/indexer, media delivery (S3 presign or filesystem Range proxy, HLS/faststart/continuous renditions), telemetry/thumbnail/scrub workers, enrollment/tokens/heartbeat/health, notifications/push, OTA/config, and audit.
5. **Archive layout:** one shared archive root with `<pi_id>/` namespace + manifest + `.sentryusb` status files; derivatives outside Pi namespaces; explicit legacy root adoption for one Pi. Archive backend abstraction supports S3/Garage and filesystem (mounted NFS/SMB/rsync); S3 presign preferred, filesystem Range proxy fallback.
6. **Archived viewing independence:** archived Drive listing/playback must work with the originating Pi offline; Pi is an edge capture/enrollment/heartbeat/manifest source and optional live/local fallback.
7. **API contract:** `/v1` versioned JSON API, consistent snake_case + RFC3339 UTC, cursor pagination, ETags, structured errors, scoped bearer tokens, idempotency keys, signed short-lived media URLs with separate signing secret; OpenAPI spec generates clients.
8. **Web app:** React 19 + Vite + TypeScript + Tailwind matching Pi SPA; MapLibre GL with self-hosted tiles; same HTTPS origin as service; reuse/port Pi viewer engine; no direct browser access to archive/Pi in primary flow.
9. **Native apps:** SwiftUI (iOS 18+) and Kotlin/Compose (Android 12+), generated OpenAPI clients; start without KMP/Rust FFI, keep boundaries so a KMP core can be introduced later; AVPlayer/Media3; HLS/continuous preferred with MP4 Range fallback; MapLibre Native self-hosted tiles; SQLite metadata + LRU media cache; APNs + FCM/UnifiedPush abstraction; push/notification preferences server-side.
10. **Design:** dark-first design tokens shared across web/iOS/Android; adaptive layouts; accessibility, reduced motion, haptics; self-hosted map tiles; no third-party analytics by default.
11. **Roadmap order:** Phase 0 consolidate branch work into fork → Phase 1 namespace + fleet service + web archived viewing → Phase 2 native viewer apps → Phase 3 fleet ops (health/push/OTA/config/audit) → Phase 4 scale/polish.
12. **Testing bar:** Pi Rust/shell/web tests, service integration with MinIO/Garage + filesystem fixtures + fake Pi, OpenAPI contract tests, native unit/UI/playback/performance tests, real-Pi validation.

## Open questions for Jacob

1. **Archive backend first:** is the central archive Garage/S3-compatible, an NFS/SMB NAS share, or both? This decides whether Phase 1 prioritizes presigned S3 media or the filesystem Range proxy/mount.
2. **Service host & URL:** where should the fleet service run (homelab VM/CT/Docker host) and what hostname/TLS (Tailscale cert `fleet.<tailnet>.ts.net` vs reverse proxy)?
3. **User auth:** local accounts + TOTP first, or OIDC/Tailscale identity (e.g. Pocket ID/Authelia) from day one? Roles needed (owner/admin, viewer, vehicle-scoped driver)?
4. **License/business intent:** will the fleet service/apps remain noncommercial (PolyForm-compatible) or possibly commercial/permissive? Affects any Sentry-Manager code reuse and our repo licenses.
5. **Pi change location:** keep Pi fleet/Tailscale changes in `sentry-usb-fleet` fork only, or upstream the generally useful pieces (Tailscale, archive namespace/manifest, API tokens)? Existing branch work (`archive_media`, `drive_media`, `clip_index`, S3 wizard, F10) needs a consolidation decision.
6. **Push on Android / app distribution:** FCM (Google dependency) vs self-hosted UnifiedPush/ntfy; iOS TestFlight/internal vs App Store; Apple/Google developer accounts available?
7. **Map tiles:** self-host Protomaps/PMTiles on homelab vs another self-hosted style; offline region expectations?
8. **Archive retention/verification:** should the fleet service own retention/deletion/verification policy, or leave archive files untouched and only catalog them (recommended first: read-only catalog + explicit delete actions later)?
9. **Scope of live Pi controls in v1:** archive viewing and fleet status first; are car controls (climate/charging/keep-awake) or OTA/config in Phase 1 or Phase 3?
10. **Mobile repo layout:** separate iOS/Android repos, one mobile monorepo, or monorepo with service/web/OpenAPI?

## Immediate next steps after approval

1. Decide the open questions above (at least #1 archive backend, #2 service host, #3 auth, #4 license).
2. Consolidate existing Pi branch work into `sentry-usb-fleet` on focused branches/PRs, starting with `archive_media` + `drive_media` + `clip_index` + API token scopes; verify tests and document divergences from old fork.
3. Add Pi-side `PI_ID`, per-Pi archive namespace/adoption, manifest + `.sentryusb` status files, and fleet enrollment/heartbeat config (files/env, never secrets in `sentryusb.conf`).
4. Stand up the fleet service skeleton (`sentryusb-fleet-service` repo): axum, SQLite migrations, OpenAPI 3.1, auth, config, archive backend abstraction + catalog/indexer, media API, telemetry/thumbnail worker, tests with MinIO/Garage + filesystem fixtures.
5. Build Phase 1 web app (fleet dashboard, Pi status, archive drives, Drive viewer) and validate archived playback with a Pi powered off.
6. Start Phase 2 native app skeleton (SwiftUI + Compose) against the generated clients and shared fixtures; implement fleet list, drives, Drive viewer/playback engine, offline cache, then push/enrollment.

## Verification status of the Tailscale branch (for reference)

- Rust: `cargo test -p sentryusb-config` (43 pass), `cargo test -p sentryusb-setup` (112 pass), `cargo test -p sentryusb-api tailscale` (1 pass); `cargo clippy -p sentryusb-setup -p sentryusb-api -p sentryusb-config --no-deps --all-targets -- -D warnings` clean.
- Full `cargo test -p sentryusb-api` has one unrelated existing environment failure (`storage_repair::tests::marker_roundtrip`, which assumes the temp dir is not its own mount point on this workstation).
- Web: `npm test` (326 pass), `npm run lint`, `npm run build`, `tsc -b --noEmit` pass.
- Not yet hardware-tested on a Pi: tailscaled install/start, state persistence across read-only reboot, Headscale login, auth-key enrollment, Tailscale package update behavior.
