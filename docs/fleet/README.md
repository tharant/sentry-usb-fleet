# SentryUSB-Fleet — research and delivery plan

Date: 2026-12-26
Fork: `tharant/sentry-usb-fleet` (fresh fork of `Sentry-Six/Sentry-USB-Rusty`, separate from the existing custom fork/worktrees)
Working branch: `feat/tailscale-support`

This directory holds the research and the plan for:

1. Tailscale/Headscale support in the fork (implemented on `feat/tailscale-support`).
2. A companion **fleet web app** and **native iOS/Android apps** for managing a fleet of Sentry USB Pis whose members archive to one central tailnet-accessible archive and whose archived Drives and footage must be viewable directly in the apps.

## Read in this order

| Document | What it answers |
|---|---|
| [PLAN.md](PLAN.md) | The recommended architecture, Pi and service changes, data model, security, roadmap, and decisions |
| [API.md](API.md) | The Pi API deep-dive summary, gaps, and the proposed versioned fleet service API (`/v1`) |
| [NATIVE-APPS.md](NATIVE-APPS.md) | The iOS and Android architecture: playback, sync/offline, maps, push, performance, visual design, and accessibility |
| [WEB-APP.md](WEB-APP.md) | The fleet web app stack, pages, reuse from the Pi SPA, and the Sentry-Manager evaluation |
| [DECISIONS.md](DECISIONS.md) | Calls made in this plan, open questions for Jacob, and immediate next steps |
| [ROLLOUT.md](ROLLOUT.md) | The phased rollout path from single-Pi image validation through fleet operations and native apps |
| `research/api-surface.md` | Full inventory and exact shapes of the Pi's ~180 HTTP/WebSocket routes today |
| `research/archive-media.md` | Archive loop, storage layout, drive data model, branch-only media work, and archived-viewing options |
| `research/setup-wizard.md` | Setup wizard/config pipeline and Tailscale insertion points |
| `research/imaging-runtime.md` | Image build, read-only root, install/update, and Tailscale constraints |
| `research/prior-art.md` | Existing companion/archive branch work, Sentry Connect comparison, fleet requirements, native options |
| `research/sentry-manager.md` | Sentry-Manager deep dive, license analysis, and reuse recommendation |

## Bottom line

- **Sentry-Manager is strong prior art, not our fork base.** It already has a polished archived-footage catalog/Viewer and useful security/notification patterns, but it is an SMB-share NAS archive consumer with no Pi control plane, no S3/per-Pi namespace, no push, and current `lean/`/`web/` code is PolyForm Noncommercial (only the pre-2026-11-13 snapshot and `src/` are MIT). We should borrow patterns and contracts, not fork it.
- **Build a central Rust fleet service beside the archive** (axum + SQLite + OpenAPI 3.1 + worker queue). It owns the per-Pi catalog, media signing/Range/HLS, telemetry/thumbnail jobs, health/heartbeat history, enrollment/tokens, notifications/push, OTA/config orchestration, and audit. Archived Drive viewing must work when the Pi is offline.
- **Give every Pi a stable `pi_id` and a namespace in the shared archive** (`<root>/<pi_id>/...` plus a manifest), and have Pis push status/manifest/events to the fleet service; reconcile by scanning the archive.
- **Web app:** React 19 + Vite + TypeScript + Tailwind, matching the Pi SPA's design system and porting its viewer pieces (`useClipPlayer`, `CameraMatrix`, `TelemetryOverlay`, playback clock, stream health). It talks only to the fleet service (never directly to the archive or Pi in the browser).
- **Native apps:** SwiftUI (iOS/iPadOS) and Kotlin/Compose (Android), generated from the service's OpenAPI spec; AVPlayer/Media3 playback; MapLibre Native with self-hosted tiles; SQLite metadata cache + LRU media cache; self-hosted push (Android UnifiedPush/ntfy, iOS direct APNs from our service, Web Push VAPID). Prefer server-generated faststart/HLS/continuous renditions and fall back to raw clip MP4 Range streaming.
- **Confirmed setup:** both S3-compatible and filesystem archive backends; service at `fleet.lab.tharant.net`; local accounts + TOTP; private-use-only licensing for now with clean-room reimplementation (no Sentry-Manager code copied).
- **Tailscale support is already implemented in this fork** on `feat/tailscale-support`: wizard Network step + Network & Remote Access settings (custom Headscale login server, hostname, one-time auth key, tags, accept routes, MagicDNS), setup-run install/state/join, live status and Connect/Disconnect/Sign out actions. Do not enable Tailscale Serve/Funnel on the Pi while loopback auth trust remains: it would bypass the Pi login.
