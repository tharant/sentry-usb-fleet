# SentryUSB-Fleet rollout phases

Date: 2026-12-27
Status: execution roadmap
Related: [README.md](README.md), [PLAN.md](PLAN.md), [DECISIONS.md](DECISIONS.md)

This is the phased path from the current fork/service state to a fleet of Pis that capture,
archive to one central tailnet archive, and are managed from web and native apps.

## Current state (end of Phase 0)

- Fork `tharant/sentry-usb-fleet` on branch `feat/fleet-agent`: Tailscale/Headscale setup +
  settings/API/wiki, archive-media S3 presigning + wizard, drive media endpoint, clip index,
  API tokens with read-only fleet/media scopes, fleet enrollment/heartbeat agent.
- Private service `tharant/sentryusb-fleet-service` on `feat/phase-1-skeleton`: local users +
  TOTP + scoped tokens + audit, filesystem archive catalog (including legacy flat-root adoption),
  DriveMedia + Range streaming, S3 SigV4 presign builder, Pi edge enrollment/heartbeat/commands/
  events/manifest, probe + thumbnail jobs/worker, push-device scaffold, OpenAPI draft, and a
  React/Vite fleet web MVP (login, fleet, Pi drives, synchronized camera viewer).
- Not yet: hardware validation of Tailscale on a Pi, fork release/image artifacts, S3 catalog
  listing, Pi-side per-Pi namespace/manifest writers, full drive grouper, telemetry/HLS workers,
  real push transports, native apps.

## Phase 1 — Hardware validation + single-Pi collection (immediate)

Goal: a Pi in the car capturing and archiving footage with Tailscale connected.

- Build frontend + aarch64 release binaries from `feat/fleet-agent` (or this branch).
- Build/deploy an SD image or test install; flash a test Pi.
- Run the setup wizard: set web username/password, enable Tailscale (auth key or browser sign-in,
  optional Headscale login server), configure the archive target, finish setup.
- Validate: Tailscale joins and survives reboot with state on `/mutable/.tailscale`; the Pi web UI
  is reachable over the tailnet; archive loop moves clips; a drive records and processes.
- Exit criteria: one real drive archived from a Pi with Tailscale connected and `/mutable/.tailscale`
  state persisting across at least one reboot.

## Phase 2 — Fork release + flashable image

Goal: repeatable SD image for any test/fleet Pi.

- Support local-binary/local-source image builds (no private GitHub release fetch in the image
  chroot), and/or publish fork release artifacts (a53/a72/a76, telemetry, ble-action).
- Build `.img.xz` + sha256 (and manifest where applicable); fresh-flash test with Raspberry Pi
  Imager/Wi-Fi settings.
- Exit criteria: a freshly flashed image boots to the wizard, joins Tailscale, and archives.

## Phase 3 — Fleet service deployment at `fleet.lab.tharant.net`

Goal: the central service runs on the tailnet beside the archive.

- Deploy `sentryusb-fleet-service` with HTTPS (reverse proxy or Tailscale cert), local admin +
  TOTP, audit, and the central archive (mounted filesystem root and/or S3 config).
- Implement S3 `ListObjectsV2` catalog scan so S3/Garage archives index without a filesystem mount.
- Enroll the Pi with a one-time code (`/api/fleet/enroll`); validate heartbeat, drive list,
  DriveMedia, Range streaming, probe/thumbnail jobs, and the web viewer.
- Exit criteria: web app lists the Pi's drives and plays archived footage with the Pi offline.

## Phase 4 — Multi-Pi archive correctness

Goal: several Pis can share one central archive without collisions.

- Pi: opt-in `PI_ID` archive namespace (`<archive>/<pi_id>/...`) across rclone/rsync/CIFS/NFS and
  drive-data/backup sync; write `clip-manifest.json` + `.sentryusb/{device-status,archive-status}.json`
  + `car-files.tsv`; legacy-root migration/adoption.
- Service: ingest `drive-data.json`/manifest, replace provisional 5-minute drive grouping with the
  full grouper, per-Pi metadata isolation, reconciliation scan.
- Exit criteria: two Pis archive to one root; both catalogs and metadata stay isolated and viewable.

## Phase 5 — Archived viewing quality + fleet operations

- Telemetry sidecars, auto thumbnail/scrub worker enqueue, faststart/HLS/continuous renditions,
  map/route/FSD overlay and unified timeline in the web viewer.
- Real self-hosted push (ntfy/UnifiedPush, direct APNs, Web Push), health history/alerts,
  config profiles/diff/apply, OTA channels/rollouts, audit UI, retention/verification.
- Exit criteria: fleet dashboard alerts on offline/stale/low-storage; safe cohort OTA; config
  template apply with audit; mobile/web push works without third-party cloud relays.

## Phase 6 — Native iOS/Android apps

- SwiftUI + Kotlin/Compose clients generated from OpenAPI: fleet list, Pi detail, archived drive
  viewer (AVPlayer/Media3), MapLibre Native maps, offline metadata/media cache, enrollment QR,
  self-hosted push; polish/performance/accessibility pass.
- Exit criteria: view any archived drive/footage for any fleet member on iPhone/iPad/Android with
  the Pi offline and the central archive attached.
