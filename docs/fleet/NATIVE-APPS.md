# Native iOS and Android app plan

Date: 2026-12-26
Scope: native apps for iPhone/iPad (SwiftUI) and Android phones/tablets (Kotlin + Jetpack Compose) that manage a Sentry USB fleet and play archived Drives/footage from the central tailnet archive. They use the fleet service API in [API.md](API.md); they never hold archive credentials and never require the originating Pi to be online for archived playback.

## 1. Architecture choice

| Option | Fit | Verdict |
|---|---|---|
| A. Native UI per platform + generated OpenAPI clients (Swift OpenAPI Generator on iOS, Kotlin + kotlinx.serialization/Ktor or OkHttp on Android); shared OpenAPI spec, fixtures, design tokens | Best platform polish and lowest initial risk; AVPlayer/ActivityKit/Widgets and Media3/WorkManager are first class; no FFI/build chain overhead | **Start here** |
| B. Kotlin Multiplatform shared core (networking, repositories, sync, cache, playback clock) + SwiftUI/Compose UI | Shares domain logic/sync when duplication becomes painful; adds KMP/Swift interop and build complexity | **Introduce in Phase 2.5/3 if needed** (keep modules isolated so it can be lifted) |
| C. Rust core via UniFFI | Max reuse of Pi/service parsing crates; heaviest cross-compilation/packaging, FFI and binary size | Defer; service owns parsing/telemetry anyway |
| D. PWA/WebView shell | Fastest but weaker background/push/player/battery and not "beautiful native" | Not for the native apps |

**Recommendation:** native UI first with a strict shared contract:
- `openapi/fleet-v1.yaml` (OpenAPI 3.1) → Swift client (`swift-openapi-generator` + URLSession transport) and Kotlin client (Ktor/OkHttp + kotlinx.serialization, generated or thin hand-written facade).
- Shared test fixtures (DriveMedia/timeline/telemetry JSON, small MP4/HLS fixtures) and design tokens (colors, spacing, typography, icon names) kept in a small cross-platform package/repo.
- Each platform owns: UI, navigation, playback adapters, map, push, secure storage, cache DB, background tasks.
- Keep a clean internal boundary (`FleetAPI`, `FleetRepository`, `DrivePlaybackEngine`, `MediaCache`, `SyncEngine`) so a KMP module can replace the shared parts later without rewriting UI.

### Minimum OS targets

- iOS 18+ / iPadOS 18+ (SwiftUI, Observation, Swift concurrency, ActivityKit, MapLibre Native, Swift OpenAPI Generator); iPhone + iPad adaptive layouts, landscape.
- Android 12+ (API 31+) / minSdk 26 where reasonable, target latest; Material 3 + Compose, Media3 ExoPlayer, WorkManager, MapLibre Native Android, UnifiedPush/self-hosted ntfy (no FCM).

## 2. App information architecture

Bottom/tab navigation (iPhone) and sidebar (iPad/tablet):
1. **Fleet** — dashboard/list of Pis with live status, archive attached state, alerts, quick filters (online/offline, archive degraded, updates available, storage low), search. Card per Pi: name/vehicle, last seen, version, archive state, storage, temperature, active job/update badge.
2. **Pi detail** — tabs/sections: Overview (health, storage, network, BLE/vehicle, Tailscale/tailnet address, version), Drives (archived + local fallback), Activity/events, Updates, Settings/Config (role-gated), Danger zone (reboot/revoke, re-confirm).
3. **Drives / Archive** — cross-fleet or per-Pi chronological drive list with date range, map preview, tags/places, FSD/speed summary, footage availability badges; pull-to-refresh; cached; cursor pagination/search. Day cards or timeline list with drive duration/distance/FSD%.
4. **Drive viewer** — the hero screen: map route + telemetry overlay + multi-camera grid/single camera + unified scrubber/timeline + chapters/moments + playback controls + camera selector + download/export/share; offline-aware states.
5. **Activity/Jobs** — archive/processing/manifest sync, telemetry/thumbnail/rendition prep, OTA jobs.
6. **Notifications** — alerts/events list, notification preferences, test push.
7. **Settings** — account/security (biometric lock, token/session), server/tailnet connection, offline storage & cache budget, map tiles, push devices, theme/appearance, about/diagnostics (redacted).

iPad/Android tablet: split view (fleet/drives list left, viewer/detail right); keyboard shortcuts (space play/pause, arrows step, F camera focus, Esc exit focus); multiwindow support if straightforward.

## 3. Drive viewer design (performance + beauty)

### 3.1 Playback sources

The service returns `DriveMedia` with renditions + clip fallbacks:
- **Preferred:** drive-wide HLS VOD per camera (faststart fMP4/TS segments, 720p/ABR profile; optional 1080p/original) generated on demand/cached by the service. AVPlayer (`AVPlayerItem`) and Media3 ExoPlayer play HLS natively; seeking anywhere across the drive timeline is a segment seek.
- **Fallback:** per-clip MP4 with HTTP Range (index-first/faststart). Clients map drive timeline ms → clip file time; prefetch next clip; refresh signed URLs when `<5 min` to expiry using `server_now` (account for device clock skew).
- **Mosaic:** service optionally provides a 2×3 mosaic/ABR rendition; clients can show a single stream for low-bandwidth/older devices. Otherwise clients compose 1–6 native players.

### 3.2 Synchronization & transport

- **One master clock** (`PlaybackClock`): monotonic playback time in drive ms, play/pause/seek/rate, chapter/moment jumps, scrubbing state. All camera players and the map/telemetry overlay observe it.
- **Lead camera** drives time (front if present, else first available). Other cameras drift-correct when off by > ~0.2–0.3 s (seek/rate nudge) and follow play/pause/seek; guard loops during seeks.
- **iOS:** one `AVPlayer` per camera (or one per active tile) with `AVPlayerLayer`/`AVPlayerViewController` only for focused view; `addPeriodicTimeObserver` at 4–10 Hz for UI/telemetry; `preferredForwardBufferDuration`, `automaticallyWaitsToMinimizeStalling = false` when appropriate; `AVPlayerItem` KVO for status/failed/access-log; `AVAudioSession` configured for silent/ambient playback (videos have no audio; keep silent switch respected and avoid interrupting music by default).
- **Android:** Media3 `ExoPlayer` per tile with shared `PlayerControl`/clock; `DefaultLoadControl` tuned for tailnet; `SurfaceView`/`TextureView` pooling; `MediaItem` HLS/MP4; `SeekParameters.CLOSEST_SYNC`/exact as needed; lifecycle-aware release; audio attributes silent/focus-none so playback does not duck music.
- **Resource discipline:** phone defaults to single lead camera + small filmstrip/toggle to grid; grid limited on low-memory devices; offscreen players released; paused when app backgrounded (unless explicit download); thermal/battery throttling.
- **States:** show per-camera badges (`Archived`, `On Pi`, `Preparing…`, `Archive can't stream`, `Missing`), and drive-level banner when archive is degraded/unavailable. Expired URL → transparent refresh and retry (one attempt) without recreating the player when possible; on failure show retry/fallback source (HLS ↔ MP4 ↔ local Pi).

### 3.3 Unified timeline and telemetry overlay

- Timeline in drive ms ± pad: chapter ticks (drive start/end, FSD transitions, max speed, moments), clip boundaries, buffered ranges, bookmark/tag markers, speed trace strip (canvas/CoreGraphics/Compose Canvas), scrub preview thumbnails (sprite sheet from service).
- Scrub interaction: 60/120 fps scrub with haptics; debounce seeks (e.g. 80–120 ms) while previewing frame; release commits seek; arrow keys/frame-step buttons on keyboard/accessibility.
- Overlay: speed (km/h or mph from user units), gear, blinkers, brake/accelerator, steering, AP/FSD/TACC state, IMU G-force indicator; render above video in SwiftUI/Compose using the same telemetry frames as Pi (`/telemetry` schema) with interpolation between frames; hide gracefully when no SEI (`has_autopilot=false` or empty). Drive-level points/fsdStates serve map/scrubber before sidecar is ready.
- Map: MapLibre Native with self-hosted vector tiles/PMTiles (style configurable in settings; no silent third-party tile usage). Route polyline with speed-colored or glow segments, start/end markers, moving position puck synced to raw clock, follow-camera toggle, geofence/home marker optional. Cache tiles for pinned drives offline.
- Telemetry/map overlay should never block video start: render skeleton/map from drive metadata immediately, upgrade as sidecars/tiles load.

### 3.4 Offline and caching

- **Metadata cache** (SQLite: GRDB/SQLite.swift on iOS, Room on Android; WAL): fleet/Pi summaries, drive summaries/routes, clip manifest, telemetry sidecars, thumbnails/scrub sprite references, notification/event history, sync cursors/ETags. Delta sync on foreground/background opportunistically; display `last_synced` and `offline` badges.
- **Media cache** (app-scoped directory, LRU by bytes, user “Keep offline” pins): downloaded HLS/MP4 renditions/thumbnails; per-drive/camera optional; background download via `URLSession` background tasks (iOS) and WorkManager + foreground service with progress notification (Android); resume on interruption; verify size/checksum where available; enforce storage budget setting (e.g. default 2–5 GB, configurable) and evict on low disk.
- **Background sync:** iOS `BGAppRefreshTask`/`BGProcessingTask` + optional silent push for metadata; Android WorkManager periodic sync + worker for downloads. No background playback beyond user-initiated downloads; no always-on location.
- **Offline viewing:** cached metadata lets fleet/drives load instantly offline; cached drive media plays; uncached media shows “Needs connection to fleet service/archive” with retry. Signed URL refresh only needed online; downloaded media is stored in protected app container (FileProtection/encrypted at rest via platform).

## 4. Networking, auth, and security

- **Endpoints:** single base URL per user (e.g. `https://fleet.tailnet.ts.net`); tailnet reachability assumed. Support LAN fallback only if user configures it; app shows connectivity diagnostics (tailnet/service reachable, archive attached, Pi online).
- **Transport:** HTTPS preferred (Tailscale cert/reverse proxy). If cleartext tailnet fallback is used, iOS ATS exception scoped to `.ts.net`/tailnet IP ranges via `NSAllowsLocalNetworking`/exception domains (do not disable ATS globally); Android `network_security_config` cleartext allowlist for tailnet domains/IPs only.
- **Auth:** user login (local account + TOTP) → short-lived access token/refresh token or session cookie stored in Keychain (iOS, `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`) / EncryptedSharedPreferences/Keystore-backed DataStore (Android). Scoped bearer tokens for the app; biometric prompt (Face ID/Touch ID/BiometricPrompt) optional app lock; tokens never in logs/analytics/crash reports; logout/revoke clears local cache optionally.
- **No archive credentials** on device. Media URLs are short-lived signed URLs/HLS; refresh before expiry; do not persist signed URLs in caches (store stable resource IDs and re-fetch).
- **Enrollment QR:** add-Pi flow scans QR (AVFoundation / ML Kit or ZXing) from the Pi/Settings screen containing service URL + one-time code; pairs Pi with user/service; confirm name/VIN.
- **Privacy:** no third-party analytics/crash SDK by default; redacted diagnostics export; push payloads contain only minimal summaries; cache can be wiped per Pi/global; screenshots/recording opt-out in secure screens optional.

## 5. Push notifications and live activities

- Service owns push fan-out and is self-hosted: app registers its endpoint (APNs device token on iOS for direct APNs from our service; UnifiedPush distributor endpoint/ntfy topic on Android; Web Push subscription on web) with `/v1/push/devices`, per-user/Pi/event preferences stored server-side and cached locally.
- **iOS:** APNs token-based (p8 on service), Notification Service Extension for mutable-content (e.g. thumbnail preview if opted in), categories with actions (“Open drive”, “Acknowledge”, “Snooze”), ActivityKit Live Activity for archive/OTA progress and “archive ready” with Dynamic Island/compact presentation; update via ActivityKit push tokens; respect quiet hours/focus.
- **Android:** notification channels (alerts, archive, updates, fleet), UnifiedPush via self-hosted ntfy distributor (no Google FCM dependency); `WorkManager` for retries/background sync; optional foreground progress notification for downloads.
- **In-app notification center** with open/resolved/dismissed states mirrors service condition store; dedupe with push so the same alert does not re-alert.

## 6. Maps and tiles

- MapLibre Native (iOS/Android), not Google Maps SDK; no API key/cloud dependency.
- Self-hosted vector tiles/PMTiles (Protomaps/OpenStreetMap-derived) served from homelab/tailnet or bundled small region; settings allow URL/style override and offline region cache for pinned drives.
- Route rendering: GeoJSON from drive `points`; speed-gradient or FSD-colored segments, start/end pins, moving puck, follow mode, speed/heading; map and scrubber share clock; graceful no-GPS state.

## 7. Visual design (“beautiful” with substance)

- **Language:** extend the Sentry USB dark-first aesthetic (deep slate/near-black surfaces, subtle glass/elevated cards, blue/emerald accents, amber warnings, crisp typography, generous spacing) with platform-native navigation/gestures and dynamic type.
- **Design tokens:** shared JSON/design file: color roles (surface, elevated, border, accent, success/warning/danger, telemetry colors), spacing scale, radii, typography roles (SF Pro/Dynamic Type on iOS; Roboto/Material 3 on Android), elevation/blur, icon set (SF Symbols/Material Symbols or shared icon SVGs), motion durations/easing.
- **Motion:** restrained spring transitions (drive cards → viewer hero animation), shared element preview for thumbnails, smooth timeline scrub, subtle map route draw-on, Live Activity/Widget progress; honor Reduce Motion.
- **Drive viewer beauty:** immersive edge-to-edge video, floating glass transport/timeline, collapsible map/telemetry panel, adaptive camera grid with focus animation, thumbnails/skeleton loaders, polished empty/error/offline states with clear next actions.
- **Fleet dashboard:** glanceable health ring/cards, status color-coded with text+icon (not color alone), sparkline for temperature/storage history, last-seen relative time, archive-attached pill, update/rollout badge.
- **Widgets/Live Activities (phase 4):** home/lock screen widgets for fleet status/archive progress; iOS Live Activity; Android app widgets; CarPlay/Android Auto read-only fleet/drive status (no video playback while driving).
- **Accessibility:** Dynamic Type/font scaling, screen reader labels/actions, contrast, captions/labels for telemetry values, hit targets ≥44 pt, focus order, keyboard/switch access, reduce motion, haptics toggle. Localization-ready strings (at least English initially, structure for more).

## 8. Platform project structure

### iOS (SwiftUI)
```
SentryFleet/
  App/ (entry, environment, deep links, router)
  Features/Fleet, PiDetail, Drives, Viewer, Activity, Notifications, Settings, Enrollment
  Core/API (generated client + auth/refresh), Models, Repository, Sync (delta/ETag), Cache (GRDB), MediaCache, Playback (AVPlayer engine, clock, drift), Telemetry, Maps, Push (APNs, ActivityKit), Security (Keychain), DesignSystem
  Tests/ (unit, snapshot, playback fixtures, UI flow tests)
```
- Swift concurrency (`async/await`, actors for playback clock/cache), Observation for state, `NavigationStack`/`NavigationSplitView` adaptive, `AVPlayer`/`AVPlayerItem`, MapLibre Native via Swift Package, GRDB, Keychain, BackgroundTasks, ActivityKit, UserNotifications, AVFoundation QR scanner.
- Package dependencies kept minimal; generated client via Swift OpenAPI Generator (or hand-written URLSession client if spec tooling is awkward) with pluggable transport for tests.

### Android (Kotlin + Compose)
```
app/
  ui/ (theme/design system, fleet, pidetail, drives, viewer, activity, notifications, settings, pairing)
  data/ (api generated/ktor, repositories, paging, sync, Room DB, DataStore, media cache)
  playback/ (Media3 ExoPlayer engine, clock, drift, HLS/MP4 source, telemetry)
  map/ (MapLibre Native)
  push/ (UnifiedPush/ntfy, WorkManager)
  security/ (Encrypted storage/Keystore)
```
- Compose Material 3, Navigation Compose, Paging 3, Room, WorkManager, Media3, Coil for images, kotlinx.serialization/Ktor or Retrofit+OkHttp, Hilt/Koin DI (keep simple), MapLibre Native Android, CameraX/ML Kit or ZXing for QR optional.
- Modularize `:core:api`, `:core:data`, `:core:designsystem`, `:core:playback`, feature modules so KMP/shared code can slot in later.

## 9. Performance targets and practices

- Cold start < 2 s to cached fleet; cached lists render in < 100 ms; drive viewer controls appear immediately (metadata) while media loads; first frame < 1–2 s on tailnet with HLS/faststart; seek < 500 ms typical; 60 fps (120 ProMotion where supported) scrolling/scrub/animations; no main-thread network/DB/ffprobe work.
- Memory: release offscreen players/large buffers; cap image/thumbnail cache; lazy grids; avoid full-drive JSON blobs in memory (stream/paginate, store normalized SQLite).
- Network/battery: delta sync/ETag, conditional requests, debounce, exponential backoff, batch telemetry frames, avoid polling while backgrounded, coalesce signed URL refreshes; use HTTP/2/3 multiplexing.
- Diagnostics: in-app connection check (tailnet/service/archive reachability), request IDs in errors, redacted logs export; no secrets in logs.

## 10. Testing and release

- Unit tests for API/repository/sync/clock/drift/telemetry math/cache eviction; fixture playback tests with small generated MP4/HLS + mock service; snapshot tests of key screens/states; UI tests for pairing, fleet list, open drive, scrub/seek, camera focus, offline cache, deep link, push action; accessibility audits; performance tests (XCTMetric/benchmark) on low-end devices.
- CI: build/test for both platforms with generated clients; contract check against OpenAPI spec/fixtures; lint/format; release lanes (TestFlight/App Store for iOS, signed APK/AAB internal track for Android); versioning/changelog; privacy manifests (iOS) and data safety (Android).
- Acceptance demo: service + archive with Pi A offline; iPhone/iPad and Android open fleet, select Pi A, list drives from cache/online, play archived drive with synced cameras, telemetry overlay, map route, scrub previews, switch camera, pin/download for offline, revoke/rotate token, receive push for archive failure/complete.
