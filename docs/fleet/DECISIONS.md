# Decisions, open questions, and next steps

Date: 2026-12-26

## Calls made in this plan (reviewable/correctable)

1. **Fork strategy:** fresh fork `tharant/sentry-usb-fleet`, independent of the existing custom fork/worktrees; Tailscale work lives on `feat/tailscale-support`, fleet docs under `docs/fleet/`.
2. **Tailscale security:** no Tailscale Serve/Funnel to the Pi while loopback auth trust remains; no userspace networking; kernel TUN direct tailnet access; MagicDNS off by default on the Pi because NetworkManager owns DNS; auth keys one-time and deleted; state on `/mutable/.tailscale`.
3. **Sentry-Manager and licensing (private-use-only for now):** not a fork base. Use only as reference for patterns, protocols, and UX behavior; **do not copy Sentry-Manager code or assets** (including its PolyForm current code and its MIT snapshot), to stay safe and considerate while the eventual license is undecided. Any reuse will be a clean-room reimplementation from descriptions/contracts. All fleet work stays private until licensing is chosen.
4. **Backend shape:** a central Rust fleet service (axum 0.8 + SQLite WAL + OpenAPI 3.1 + persistent job queue) on the tailnet next to the archive; it owns catalog/indexer, media delivery (S3 presign or filesystem Range proxy, HLS/faststart/continuous renditions), telemetry/thumbnail/scrub workers, enrollment/tokens/heartbeat/health, notifications/push, OTA/config, and audit.
5. **Archive layout:** one shared archive root with `<pi_id>/` namespace + manifest + `.sentryusb` status files; derivatives outside Pi namespaces; explicit legacy root adoption for one Pi. Archive backend abstraction supports S3/Garage and filesystem (mounted NFS/SMB/rsync); S3 presign preferred, filesystem Range proxy fallback.
6. **Archived viewing independence:** archived Drive listing/playback must work with the originating Pi offline; Pi is an edge capture/enrollment/heartbeat/manifest source and optional live/local fallback.
7. **API contract:** `/v1` versioned JSON API, consistent snake_case + RFC3339 UTC, cursor pagination, ETags, structured errors, scoped bearer tokens, idempotency keys, signed short-lived media URLs with separate signing secret; OpenAPI spec generates clients.
8. **Web app:** React 19 + Vite + TypeScript + Tailwind matching Pi SPA; MapLibre GL with self-hosted tiles; same HTTPS origin as service; reuse/port Pi viewer engine; no direct browser access to archive/Pi in primary flow.
9. **Native apps:** SwiftUI (iOS 18+) and Kotlin/Compose (Android 12+), generated OpenAPI clients; start without KMP/Rust FFI, keep boundaries so a KMP core can be introduced later; AVPlayer/Media3; HLS/continuous preferred with MP4 Range fallback; MapLibre Native self-hosted tiles; SQLite metadata + LRU media cache; **self-hosted push** (Android via UnifiedPush/ntfy or self-hosted ntfy provider, no FCM/Google dependency; iOS uses APNs direct from our fleet service with our own p8 key, no Sentry Six cloud relay; Web Push VAPID from our service); push/notification preferences server-side.
10. **Design:** dark-first design tokens shared across web/iOS/Android; adaptive layouts; accessibility, reduced motion, haptics; self-hosted map tiles; no third-party analytics by default.
11. **Roadmap order:** Phase 0 consolidate branch work into fork → Phase 1 namespace + fleet service + web archived viewing → Phase 2 native viewer apps → Phase 3 fleet ops (health/push/OTA/config/audit) → Phase 4 scale/polish.
12. **Testing bar:** Pi Rust/shell/web tests, service integration with MinIO/Garage + filesystem fixtures + fake Pi, OpenAPI contract tests, native unit/UI/playback/performance tests, real-Pi validation.

## Decisions confirmed by Jacob (2026-12-26)

1. **Archive backends — both.** Phase 1 supports the archive abstraction for both S3-compatible (Garage/MinIO, presigned direct Range) and filesystem archives (mounted NFS/SMB/rsync target, authenticated Range proxy/HLS from the service). Tests cover both from the start; neither is deferred.
2. **Service host — `fleet.lab.tharant.net`.** The fleet service/API/web app base URL is `https://fleet.lab.tharant.net` (TLS via homelab reverse proxy and/or Tailscale HTTPS cert; service bound on the tailnet). Pi fleet config and app defaults point at this hostname; configurable per install for LAN/testing.
3. **User auth — local accounts + TOTP.** Phase 1 ships local users (scrypt/argon2), sessions, TOTP with recovery codes, roles (`owner/admin`, `viewer`, vehicle/Pi-scoped `driver`), scoped app tokens, and audit. OIDC/Tailscale identity is optional later, not a dependency.
4. **Licensing — private-use-only for now; safe and considerate.** Keep fleet service/web/native repos private while the eventual FOSS license is undecided. Do not copy Sentry-Manager code or assets (including its MIT snapshot) or other unclear-license material; reimplement patterns from public contracts/descriptions. Keep third-party dependencies to well-known permissive licenses and track notices. The fork itself remains subject to upstream's PolyForm Noncommercial terms for upstream code; our original additions stay private until a license is chosen.
5. **Push — self-hosted.** No Google FCM dependency: Android uses UnifiedPush/self-hosted ntfy; the fleet service also speaks ntfy directly and integrates with the Pi's existing ntfy/webhook providers. iOS uses direct APNs from our own fleet service with our own p8 key (Apple is required for iOS push) and no Sentry Six relay. Web uses Web Push (VAPID) from our service. Notifications/preferences/delivery log stay in our service. (iOS distribution channel/Apple developer account remains to confirm later.)

## Remaining smaller decisions (proposed defaults unless you want to change them)

1. **Pi change location:** keep fleet/Tailscale changes in `sentry-usb-fleet` fork for now; upstream only if/when licensing and upstream stance are clear. Port existing branch work into this fork on focused branches.
2. **Map tiles:** self-host Protomaps/PMTiles on the homelab, exposed over the tailnet; app config supports a custom style URL; offline region caching for pinned drives.
3. **Archive retention/verification:** start read-only — catalog and verify/checksum without deleting archive files; deletion/retention policy via explicit service actions later.
4. **Scope of live Pi controls in v1:** Phase 1 = fleet status + archived viewing + basic enrollment/heartbeat; car controls and full OTA/config stay Phase 3 (read-only status/version/update inventory in Phase 1).
5. **Repo layout:** new private repo `sentryusb-fleet-service` for service + web + OpenAPI; separate private native repos (or one mobile monorepo) later. `sentry-usb-fleet` remains the Pi firmware fork.

## Immediate next steps after approval

1. Consolidate existing Pi branch work into `sentry-usb-fleet` on focused branches/PRs, starting with `archive_media` + `drive_media` + `clip_index` + API token scopes; verify tests and document divergences from old fork.
2. Add Pi-side `PI_ID`, per-Pi archive namespace/adoption, manifest + `.sentryusb` status files, and fleet enrollment/heartbeat config (files/env, never secrets in `sentryusb.conf`).
3. Stand up the private `sentryusb-fleet-service` skeleton: axum, SQLite migrations, OpenAPI 3.1, local auth+TOTP/roles/scoped tokens, config with `fleet.lab.tharant.net`, both archive backends (S3 presign + filesystem Range), catalog/indexer, media API, telemetry/thumbnail worker, self-hosted push (ntfy/UnifiedPush, APNs, Web Push) scaffolding, tests with MinIO/Garage + filesystem fixtures.
4. Build Phase 1 web app (fleet dashboard, Pi status, archive drives, Drive viewer) and validate archived playback with a Pi powered off.
5. Start Phase 2 native app skeleton (SwiftUI + Compose) against the generated clients and shared fixtures; implement fleet list, drives, Drive viewer/playback engine, offline cache, then self-hosted push/enrollment.

## Verification status of the Tailscale branch (for reference)

- Rust: `cargo test -p sentryusb-config` (43 pass), `cargo test -p sentryusb-setup` (112 pass), `cargo test -p sentryusb-api tailscale` (1 pass); `cargo clippy -p sentryusb-setup -p sentryusb-api -p sentryusb-config --no-deps --all-targets -- -D warnings` clean.
- Full `cargo test -p sentryusb-api` has one unrelated existing environment failure (`storage_repair::tests::marker_roundtrip`, which assumes the temp dir is not its own mount point on this workstation).
- Web: `npm test` (326 pass), `npm run lint`, `npm run build`, `tsc -b --noEmit` pass.
- Not yet hardware-tested on a Pi: tailscaled install/start, state persistence across read-only reboot, Headscale login, auth-key enrollment, Tailscale package update behavior.
