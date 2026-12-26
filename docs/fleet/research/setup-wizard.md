# Setup wizard & configuration pipeline — Tailscale integration research

Repo: `/home/jlambert/development/personal/sentry-usb-fleet`
Branch: `feat/tailscale-support` (fork of `Sentry-Six/Sentry-USB-Rusty`, upstream main)
Date: 2026-12-26
Scope: read-only survey. No code was modified. No `tailscale`/`headscale`/`wireguard`
references exist anywhere in the tree today (verified by ripgrep over `crates/`,
`web/src/`, `setup/`, `run/`, `image/`, `pi-gen-sources/`).

All paths below are relative to the repo root unless prefixed with `/`.

---

## 0. Executive summary / recommended insertion points

The setup pipeline is a flat `KEY -> value` map (`sentryusb.conf`, shell-`export`
format) that flows:

```
sentryusb.conf  <->  config crate (parse/write)  <->  /api/setup/config (GET/PUT)  <->  web configDraft / SetupWizard formData
        |
        +-- read by setup runner (SetupEnv, active exports only, legacy migration)
             +-- phases -> progress/phase WS events -> /sentryusb/setup-phases.jsonl + /sentryusb/sentryusb-setup.log
```

There is **no schema registry of config keys**. Keys are valid if they are a shell
identifier (`[A-Za-z_][A-Za-z0-9_]*`). Validation is split across three places:
- Rust setup phases (`ConfigError` for user-fixable problems),
- targeted validators in `crates/config/src/lib.rs` (rsync port, NFS version),
- web wizard validation (`web/src/lib/setup/validation.ts`) and `SETTINGS_META`
  (`web/src/lib/settings/meta.ts`) for label / kind (live vs setup) / secret / search.

**Smallest cleanest pattern for Tailscale (recommended):**

1. **Keys** (all `export KEY=value` in `sentryusb.conf`, no legacy aliases needed):
   - `TAILSCALE_ENABLED` (`true`/`false`; absence = off)
   - `TAILSCALE_AUTH_KEY` (secret; `tskey-auth-...`; written only while enrolling; never logged)
   - `TAILSCALE_LOGIN_SERVER` (optional; custom control/login URL for Headscale/self-hosted;
     empty = Tailscale SaaS)
   - `TAILSCALE_HOSTNAME` (optional; Tailscale node name; default to `SENTRYUSB_HOSTNAME`
     or the system hostname; do **not** reuse `SENTRYUSB_HOSTNAME`, which is the mDNS/DNS
     name applied live on save)
   - `TAILSCALE_ADVERTISE_TAGS` (optional, `tag:foo,tag:bar`)
   - `TAILSCALE_ADVERTISE_ROUTES` (optional, CIDR list; note: Tailscale only honors these
     when the node key is tagged / approved)
   - `TAILSCALE_ACCEPT_ROUTES` (`true`/`false`, optional)
   - optional `TAILSCALE_SSH` (`true`/`false`) if Tailscale SSH is wanted
2. **New Rust setup module** `crates/setup/src/tailscale.rs` (declared in
   `crates/setup/src/lib.rs` lines 8-25), with one idempotent `configure_tailscale(env, emitter)
   -> Result<bool>` phase called from `crates/setup/src/runner.rs` **after**
   `configure_avahi`/`configure_ssh` and **before** `crates/readonly::make_readonly`
   (runner.rs lines 276-312), announcing `emitter.begin_phase("tailscale", "Tailscale VPN")`
   only when it has work to do.
3. **Persistent state** for `tailscaled` (`/var/lib/tailscale`, and socket under `/run`):
   bind `/mutable/.tailscale` -> `/var/lib/tailscale` (or a `--statedir`/env override on
   `/mutable/.tailscale`), created before the final reboot that makes root read-only.
   See the `/var/lib/bluetooth` and `/root/.sentryusb` binds in
   `crates/setup/src/readonly.rs::update_fstab` (readonly.rs ~lines 828-886) and the warning
   in section 5.1 about `already_readonly` early-returning on existing installs.
4. **Runtime API** `crates/api/src/tailscale.rs` + routes in `crates/api/src/router.rs`
   (next to the setup and BLE routes, lines ~40-130):
   - `GET /api/system/tailscale/status` (state, tailnet IPv4/IPv6, hostname, control server,
     last error; from `tailscale status --json`, cached).
   - a write/toggle action (like `crates/api/src/ble.rs::ble_enabled_set`, lines 191-238, or
     a background `ble_install`-style action with WS progress, lines 1158-1211) for live
     `up/down` without a setup run. Installation/first enrolment stays in the setup phase.
5. **Web wizard**: add a "Tailscale" section to an **existing** step -- recommend
   `web/src/components/setup/steps/NetworkStep.tsx` (after Hostname, before/after the AP block,
   conditional fields like the AP checkbox lines 114-188) -- **not a new wizard step**, because
   step indices are hard-coded in `web/src/lib/setup/validation.ts::getStepError` (lines 135-155)
   and the count `11` is asserted in `privacy.test.tsx` (e.g. line 85 `Step 2 of 11 · Privacy`).
   Add matching `ReviewStep.tsx` section + sensitive key, `WelcomeStep.tsx` import group/mask
   entry, `meta.ts` entries (secret flag), `network.rows.ts` search rows, `NetworkArea.tsx`
   rows with a status block.
6. **Tests**: Rust unit tests in `crates/config/src/lib.rs` and the new `tailscale.rs`
   (pure arg/validation functions), `crates/api/src/setup.rs` tests for any validator; web
   tests mirroring `home-assistant.test.tsx`, `setup.test.ts`, `settings.test.ts`,
   `networkIntegrations.test.tsx`.

Details and caveats (especially: read-only rootfs, `apt` during setup vs at runtime,
autoremove in `make_readonly`, boot-loop `ConfigError` semantics) are in section 5.

---

## 1. Configuration keys: definition, validation, persistence, read-back

### 1.1 Format and storage locations

- Config is `export KEY=VALUE` lines, bash-sourced by runtime scripts and parsed in Rust.
  `crates/config/src/lib.rs`:
  - `DEFAULT_CONFIG_PATH = "/root/sentryusb.conf"` (line 23)
  - `BOOT_CONFIG_PATH = "/boot/firmware/sentryusb.conf"` (line 26), legacy `/boot/sentryusb.conf` (line 29)
  - `find_config_path()` (lines 37-54): `SENTRYUSB_CONFIG_PATH` env override (off-Pi dev),
    else first existing of `[/root/sentryusb.conf, /boot/firmware/sentryusb.conf, /boot/sentryusb.conf]`,
    else default `/root/sentryusb.conf`.
  - `mutable_dir()` (lines 59-68): `/mutable`, overridable via `SENTRYUSB_MUTABLE_DIR` (off-Pi dev).
- `parse_file(path)` (lines 160-176) returns `(active, commented)` maps. Only `active` exports
  count as user choices for setup (`crates/setup/src/env.rs` lines 157-164 deliberately drops
  commented samples).
- `write_file(path, new_config)` (lines 181-265):
  - rejects keys that are not plain shell identifiers (`is_valid_key`, lines 286-293) -- this is
    the entire "key allowlist" on the write path (a crafted key could inject an export);
  - rejects values containing `\n`/`\r` (lines 199-201);
  - rewrites the file preserving comments; keys present in `new_config` become active `export`s,
    previously active keys left out get commented out (`#export ...`), commented keys that are now
    set are uncommented, unseen keys appended (lines 205-234);
  - atomic write via `<path>.tmp` + `fsync` + `rename` (lines 243-262) to survive power cuts;
  - `quote()` (lines 376-391) single-quotes values containing shell-special characters.
- Sample config for humans / imports:
  `pi-gen-sources/00-sentryusb-tweaks/files/sentryusb.conf.sample` (Home Assistant section at
  lines 259-264; hostname at line 187). `install-pi.sh` embeds a config heredoc around line 776.

### 1.2 Key validation today (three layers, no central schema)

- **Rust `crates/config/src/lib.rs`** has per-feature validators that are also used by the API:
  - `validate_rsync_ssh_port` (lines 82-93), lenient `rsync_ssh_port` (101-103);
  - `validate_nfs_version` + `NfsVersion` enum (lines 106-156);
  - `cifs_noserverino_enabled` (lines 16-20).
  These are the model to copy for Tailscale: a `pub fn validate_tailscale_*` in
  `crates/config/src/lib.rs` (or a `crates/config` helper used by both `crates/setup` and
  `crates/api`) that returns `Result<_, String>` and is called by setup (wrapped in `ConfigError`)
  and by the API test endpoint.
- **Rust setup phases**: structural validation raises `ConfigError` (defined in
  `crates/setup/src/error.rs` lines 13-27) so the boot auto-resume halts rather than looping.
  Examples: `crates/setup/src/verify.rs::check_required_config` (lines 226-243, missing
  `CAM_SIZE`); `crates/setup/src/archive.rs::validate_archive_config` (lines 36-85),
  `validate_wake_apis`/`validate_sentry_case` (lines 176-229);
  `crates/setup/src/network.rs::configure_ap` rejects bad `AP_PASS` with `ConfigError` (lines 27-53).
  `SetupEnv::get_bool` only accepts exact `"true"`/`"false"` (`env.rs` lines 205-211);
  `SetupEnv::is_set` trims and treats empty as unset (lines 200-202).
  Legacy key migration lives in `env.rs` lines 218-263 (`LEGACY_MAP`), mirrored in web
  `web/src/lib/setup/confFile.ts` lines 11-59. (No Tailscale legacy keys needed.)
- **Web wizard** `web/src/lib/setup/validation.ts`: `networkError` (4-8), `storageError` (10-21),
  `archiveError` (23-57), `keepAwakeError` (76-94), `notificationsError` (96-119),
  `securityError` (121-133), and the index-based step gate `getStepError` (135-155), plus
  `configErrors` (161-165) used by Settings' review dialog. Server-side equivalents exist for
  archive port/version (API `setup.rs` lines 610-613, 647-650) and `archive.rs`.
- **Web Settings metadata** `web/src/lib/settings/meta.ts`:
  - `SettingKind = "live" | "setup"` (lines 7-12): `live` saves immediately on change
    (`PUT /api/setup/config`), `setup` stages and applies through a setup run + restart.
  - `secret` (lines 21-22) makes pending-change lists render dots (`displayValue`, line 228).
  - `displayValue`, `values` label maps, `TEMPERATURE_KEYS`, `SIZE_FIELDS` special cases
    (lines 209-239).
  - Unknown keys fall back by shape: uppercase -> `{kind:"setup", area:"system", label:key}`,
    lowercase -> pref (`settingMeta`, lines 199-205). So a new key *works* without an entry,
    but is untagged, unsorted in the pending list, unlabeled, and not marked secret.
  - `settings.test.ts` (lines 42-99) asserts the exact lists of `setup`, `live`, `pref`,
    `destructive`, and `secret` keys -- **new keys must be added to these lists**.

### 1.3 Persistence / API read-back

- `GET /api/setup/config` (`crates/api/src/setup.rs` lines 189-218): returns every key from
  the config file as `{ KEY: { value, active } }`, including secrets (passwords, tokens), with
  `Cache-Control: private, max-age=30`. The web always reads it with `cache: "no-store"`
  (`device-setup-wizard.test.tsx` asserts this; `configDraft.ts` lines 255-261).
  -> Any `TAILSCALE_AUTH_KEY` stored in `sentryusb.conf` is readable by the authenticated
  web client, exactly like `SHARE_PASSWORD`, `WEB_PASSWORD`, `TESLAFI_API_TOKEN`. This is the
  established (if not ideal) pattern; the UI must still mask it (`SecretInput`, review dots).
- `PUT /api/setup/config` (`setup.rs` lines 221-253):
  1. `mirror_archive_server` derives `ARCHIVE_SERVER` from `RSYNC_SERVER` for rsync (lines 302-325);
  2. computes `hostname_to_apply` (lines 275-281) -- only once `SENTRYUSB_SETUP_FINISHED`
     exists, non-empty and valid per `system::is_valid_hostname`;
  3. in `spawn_blocking`: takes `disk_images::lock_filesystem_change()`, snapshots
     `USE_EXFAT` change record (`record_filesystem_change`, lines 255-268), takes
     `sentryusb_config::rootfs::WritableRoot::acquire()` and calls `write_file`;
     on success applies kernel settings from `DIRTY_BACKGROUND_BYTES`/`CPU_GOVERNOR`
     (`apply_kernel_settings`, lines 470-491);
  4. after write: `crate::integration::reload_setting(&s.auth)` (Home Assistant live toggle,
     `integration/mod.rs` lines 106-112) and `apply_saved_hostname(...)` (lines 286-297) which
     writes `/etc/hostname`, runs `hostnamectl`/`hostname`, edits `/etc/hosts`, restarts Avahi.
  - **This is the hook for a live Tailscale setting**: after `write_file`, a `reload` or apply
    function can react to `TAILSCALE_*` keys without a setup run (compare Home Assistant).
    Anything needing apt/install/systemd unit rewrites belongs to a setup phase instead.
- Backup/restore (`crates/api/src/backup.rs`) backs up the raw config string (lines 111-113)
  and restores by `std::fs::write` under `WritableRoot` (lines 828-837), so new keys are
  automatically included in backups. Restore-triggered re-run goes through the same apply flow.
- Runtime readers of config:
  - Rust daemons call `sentryusb_config::parse_file(find_config_path())` (e.g.
    `crates/api/src/notifications.rs` lines 56-57, `keep_accessory.rs` 114-118,
    `integration/reading.rs` ~207, `archive_runtime::refresh_configured` lines 18-26).
  - Shell runtime scripts source `/root/bin/envsetup.sh` (installed from embedded
    `crates/setup/src/scripts.rs`, which reads `/root/sentryusb.conf`; `run/archiveloop`
    lines 88-90, and re-reads config paths at lines ~850-904 for live toggles).
  - `crates/api/src/status.rs::get_wifi_config` etc. read config for non-secret UI state.
  - There is **no** config key that gets silently dropped; `write_file` comments out whatever
    the PUT body omits, so the Settings `liveSaveBody` (`configDraft.ts` lines 166-177) always
    reads the current active config and overlays the change. The wizard's `buildConfigBody`
    (`web/src/lib/setup/requestBody.ts` lines 26-53) sends the whole form (dropping `_`-prefixed
    UI keys and empty strings) and *derives* `*_ENABLED` for notification providers and
    `HOME_ASSISTANT_ENABLED` at apply time (lines 46-50). A Tailscale checkbox that writes
    `TAILSCALE_ENABLED=true|false` can either write it directly via `onChange` (like
    `HOME_ASSISTANT_ENABLED` in `SecurityStep.tsx` lines 59-62) or be derived in
    `buildConfigBody` (like HA there).

### 1.4 Read-back in the web wizard and Settings

- Wizard bootstrap from existing config: `DeviceSetupWizard.tsx` (lines 11-54) fetches
  `GET /api/setup/config` with `cache: "no-store"`, flattens active entries with
  `activeConfig()` (`configDraft.ts` lines 87-97), and renders `<SetupWizard initialData={{ USE_EXFAT:"false",
  ARCHIVE_SYSTEM:"none", ...config }}>`. `SetupWizard` seeds `formData` via
  `wizardStart(initialData)` (`web/src/lib/setup/defaults.ts` lines 9-32): existing device keeps
  its own values; only a brand-new device gets `WIZARD_DEFAULTS`.
- Settings reads the same endpoint into a module store (`web/src/lib/settings/configDraft.ts`,
  `readConfig` lines 255-261, `load` 272-288, `useSetting` 492-507, `useTypedSetting` 514-523,
  `usePref` 526-533). `useSetting(key)` returns `{ value, saved, staged, ready, set }` and
  `set()` stages for `setup` keys or saves immediately for `live` keys (lines 403-409).
  Settings' `pendingChanges`/`reviewDraft`/`reviewView` (lines 114-233) drive the
  `ReviewDialog` before `applySetup` runs.
- Welcome step config-import display is a manual key list:
  `web/src/components/setup/steps/WelcomeStep.tsx` `CONFIG_GROUPS` (lines 20-70),
  `maskValue` (lines 73-86; regex `/PASS|TOKEN|SECRET|KEY|WEBHOOK/i` already masks any key
  containing `KEY`, so `TAILSCALE_AUTH_KEY` is masked by default), `friendlyLabel` (88-111).

---

## 2. Setup wizard pipeline

### 2.1 Steps, order, conditional behavior

`web/src/components/setup/SetupWizard.tsx` lines 48-62 define a **static** array `steps`:

| idx | id | component | validation |
|----|----|-----------|------------|
| 0 | welcome | `WelcomeStep` | none |
| 1 | privacy | `PrivacyStep` | `getStepError(1,...)` (privacy status) |
| 2 | network | `NetworkStep` | `networkError` |
| 3 | storage | `StorageStep` | `storageError` |
| 4 | community | `CommunityStep` | none |
| 5 | archive | `ArchiveStep` | `archiveError` |
| 6 | keepawake | `KeepAwakeStep` | `keepAwakeError` |
| 7 | notifications | `NotificationsStep` | `notificationsError` |
| 8 | security | `SecurityStep` | `securityError` |
| 9 | advanced | `AdvancedStep` | none |
| 10 | review | `ReviewStep` | none |

- There is **no conditional step list**: every step is always present; conditionality is
  *inside* steps (e.g. `NetworkStep` AP block lines 114-188; `AdvancedStep` Pi-5-only RTC
  lines 229-245, 329-419; `NotificationsStep` provider expansion; `CommunityStep` both-off
  notice lines 110-117).
- `StepProps` (`SetupWizard.tsx` lines 39-46): `data`, `onChange(key,value)`,
  `onBatchChange(updates)`, `setupAlreadyFinished`, `setupStatusKnown`, optional
  `registerBeforeContinue` (used by `PrivacyStep` to persist before advancing).
- Navigation: `selectStep` (lines 263-288) validates every prior step via `getStepError`;
  the Privacy step cannot be skipped on new installs (handled by `_analytics_*` keys and
  `getStepError` case 1, `validation.ts` lines 140-145). The stepper is rendered lines 382-421,
  mobile `<SelectMenu>` lines 384-386. `initialStepId` lets callers jump (used by tests and
  `DeviceSetupWizard` callers).
- Because step indices are literal in `validation.ts` and step count is asserted in tests
  (`privacy.test.tsx` lines 85, 89, 95, 109, 121, 137, 140; `SetupWizard` stepper aria-labels
  `Step N: Title`), **adding a wizard step means updating all of those plus
  `WIZARD_STEP_TARGETS` in `web/src/lib/settings/areas.ts` lines 63-75**. Adding a section to
  `NetworkStep`/`AdvancedStep` avoids all of it.

### 2.2 Form state shape

- `SetupFormData` = flat `Record<string, string>` (`web/src/lib/setup/types.ts` lines 1-4).
  Every key is the literal conf key; UI-only editing keys are prefixed `_` (e.g.
  `_analytics_*`, `_KEEP_AWAKE_METHOD`, `_RTC_TRICKLE_*`, `_community_*`) and are stripped
  by `buildConfigBody` (`requestBody.ts` line 29) and by Settings `liveSaveBody`/`asSaved`
  (`configDraft.ts` lines 173, 248-251). Pref-store-backed values (`_BACKUP_LOCATION`,
  `_community_wraps_enabled`, `_community_chimes_enabled`) are routed by `apply.ts` lines 70-86
  as separate `PUT /api/config/preference` calls, not into sentryusb.conf.
- `SetupWizard` keeps `formData` in state + `formDataRef` (lines 75-80, 112-118) so
  `handleApply` can blur the active input first, wait one animation frame, then read the ref
  (lines 216-225). Any Tailscale field must commit through `onChange` like the rest; if you
  add a debounced/blur-commit input, mirror that pattern.
- `WIZARD_DEFAULTS` (`defaults.ts` lines 9-27) pre-populates defaults so untouched defaults
  still reach the file. Tailscale should probably default to *unset/off* (no default entry).
- Settings draft is a separate module store (`configDraft.ts` lines 13-19, 65-82) with a
  serialized save queue (lines 67-82) and `rebaseDraft` (156-158); `markApplied()` (448-456)
  after a successful setup run.

### 2.3 Sending fields to the API and starting setup

- `applySetup(data, onConfigSaved?, when = "now")` in `web/src/lib/setup/apply.ts` (54-108):
  1. `buildConfigBody(dataToSave)` (`requestBody.ts` lines 26-53): drop `_`/empty, append `G`
     to bare numeric size fields (line 31-37), convert temperature thresholds to milli-degC
     (lines 38, 15-20), derive provider `*_ENABLED` and `HOME_ASSISTANT_ENABLED` (lines 46-50).
  2. `preflightSetup(configData)` -> `POST /api/setup/preflight` (lines 31-44). Rejection is a
     `{status:"space"}` outcome and nothing is saved. Preflight body keys handled:
     `CAM_SIZE/MUSIC_SIZE/LIGHTSHOW_SIZE/BOOMBOX_SIZE` (`crates/api/src/setup.rs` lines 1223-1342).
  3. `PUT /api/setup/config` with the whole body (lines 63-68).
  4. Preference writes for `_BACKUP_LOCATION`, `_community_*` (lines 70-86).
  5. `when === "restart"`: `POST /api/setup/run-on-restart` (lines 88-95) -> `{status:"pending"}`.
     Otherwise `onConfigSaved?.()` then `POST /api/setup/run` (lines 97-104) -> `{status:"started"}`.
  Failures return `{status:"error", message}`; `SetupWizard.doApply` (lines 199-213) shows
  `saveError` or `spaceRejection` and `reset()`s the monitor.
- `handleApply` (lines 216-245) first checks `setupStatusKnown` / `privacyReviewed`, then
  `getStepError` for every step (jumping to the first invalid), then
  `detectDestructiveChanges(data, originalDataRef.current)`
  (`web/src/lib/setup/destructive.ts` lines 29-97: DATA_DRIVE added/changed, USE_EXFAT change,
  size changes). Destructive changes open a confirmation dialog (lines 291-345) with
  "Skip Data-Affecting Changes" (`revertDestructiveChanges`) or "Delete Data & Apply All".
- Settings' `useApplyFlow.ts`: `review()` -> `check()` reloads config, runs `configDraft.review()`
  and `preflightSetup(buildConfigBody(draft))`; `run()` -> `applySetup(draft, markApplying)`;
  `applyLater()` -> `applySetup(draft, undefined, "restart")`; `retry()`; `runNow()` (starts a
  setup run with nothing staged, used by the Settings shell `runSetup` for restored configs or
  storage repair). `Settings.tsx` lines 112-114 wires `runSetup: () => void runNow()` into
  `SettingsShellContext`.

### 2.4 Backend: markers, run lifecycle, resume, apply-on-restart

Markers (`crates/api/src/setup.rs` lines 17-32, `crates/setup/src/runner.rs` lines 18-29):

| path | meaning |
|---|---|
| `/sentryusb/SENTRYUSB_SETUP_STARTED` (also checked on `/boot/firmware`, `/boot`) | run in progress; triggers resume after a reboot |
| `/sentryusb/SENTRYUSB_SETUP_FINISHED` | first setup completed at least once |
| `/sentryusb/SENTRYUSB_SETUP_ERROR` | JSON `{kind:"config"|"transient", message}` from last failure |
| `/sentryusb/setup-phases.jsonl` | append-only phase ledger `{id,label}` (deduped by id) |
| `/sentryusb/last-data-drive` | DATA_DRIVE that last completed setup (swap detection) |
| `/mutable/sentryusb-apply-on-restart` | "apply at next restart" pending flag (on `/mutable`, no rw root needed) |
| `/sentryusb/sentryusb-setup.log` | timestamped setup log (`/api/logs/setup` serves it) |

- `POST /api/setup/run` (`setup.rs` 441-450) -> `spawn_setup(hub)` (328-411):
  `SETUP_RUNNING.swap(true)` guard; acquires `WritableRoot` for the whole task (fails closed
  with a WS `setup` error if the lock can't be held); clears failure marker and
  apply-on-restart marker; broadcasts `setup_status {status:"running"}`; builds
  `make_emitter` (`runner.rs` 35-67) whose closures write the log and `setup-phases.jsonl`
  and broadcast `setup_progress {message}` / `setup_phase {id,label}`; awaits
  `run_full_setup`; on `Ok` broadcasts `setup {status:"complete"}`; on `Err` classifies via
  `SetupFailure::from_error` (downcasts `ConfigError` -> `kind:"config"`, else `"transient"`,
  lines 75-82), writes the error marker, appends `ERROR: setup failed: ...` to the log,
  broadcasts `setup_progress` and `setup {status:"error", error, kind}`.
- `GET /api/setup/status` (154-187): `{setup_finished, setup_running, apply_on_restart, boot_id?, error?}`.
  `setup_running` is `SETUP_RUNNING || (!finished && started && no failure)`. `error` only
  reported when `failure_applies(running, finished)` (never while running or after finish).
  `boot_id` (from `crates/api/src/update.rs::read_boot_id`, line 960) lets the UI detect the
  final reboot even if it missed the offline window.
- `GET /api/setup/phases` (413-439): reads `setup-phases.jsonl`, dedups by `id` (`dedup_phases`).
- `POST /api/setup/run-on-restart` (452-465): requires `is_setup_finished()`, writes
  `APPLY_ON_RESTART_MARKER`, returns `{status:"pending"}`.
- Startup resume `auto_resume_setup(hub)` (`setup.rs` 133-152; called at
  `crates/sentryusb/src/main.rs` line 400):
  - resumes if `started && !finished && failure is not config`;
  - otherwise if `apply_on_restart_pending()` and the marker could be removed and setup is
    finished, starts a run ("Applying the settings saved for this restart");
  - otherwise leaves `kind:"config"` failures visible for manual retry.
  `should_apply_on_restart(finished, marker_removed)` (41-43) prevents an unremovable marker
  from causing a run+reboot every boot.
- `SETUP_ERROR_MARKER` writes in the API happen under `WritableRoot` (122-125); the runner
  clears it on its next run (`runner.rs` lines 104, 339). On failure the API only clears
  best-effort (boot partition is usually read-only at that point -- comment 127-131).

### 2.5 Runner phases (`crates/setup/src/runner.rs::run_full_setup`, lines 77-360)

Order (each phase is idempotent and only calls `emitter.begin_phase` when it will do work):

1. root check (`am_root`), `readonly::ensure_boot_rw()`, detect resume/finished, remove
   FINISHED + ERROR markers, write STARTED, truncate phases ledger only on first run
   (`!resuming && !partitions_exist()`, lines 93-113), remount `/` rw (121).
2. `SetupEnv::detect().await` (`env.rs` 119-185): Pi model, `/sentryusb` symlink, cmdline/config
   paths, boot disk/root partition, config parse + legacy migration, `DATA_DRIVE`.
3. `verify::early_verify` (skipped on resume, 138-140): hardware support, XFS/reflink, required
   config (`check_required_config`), disk space. `verify_udc` after dwc2 overlay (162).
4. `configure_wifi_regulatory` (142-143), `disable_os_auto_expand` (145-148).
5. `configure_dwc2_overlay` (150-155): if changed -> **reboot and return**.
6. `check_root_shrink` (164-167): initramfs shrink flow, **reboots internally**, returns true
   if it rebooted.
7. `verify_disk_space` (169-176).
8. `system::configure_hostname` + `configure_timezone` (178-185), emitting `system_basics`
   retroactively if either changed.
9. `update_package_index` (187-197): if it fails and `already_finished`, logs and continues
   (so a settings-only re-run offline in the car proceeds); on a first install it errors.
10. `fix_cmdline_modules` (199-204): if changed -> **reboot and return**.
11. `system::install_required_packages` (206-207; `which`-based, `apt_install`).
12. `scripts::install_runtime_scripts` (209-210; embedded `/root/bin/*` scripts, skipped if
    byte-identical).
13. `fix_uas_quirks` (212-213), partitioning skipped when `already_finished &&
    data_drive_unchanged && partitions_exist()` (217-241), `mount_partitions` (243), disk
    images (246-250), `update_image_fstab_entries`, `initialize_drive_directories` (249-250).
14. `archive::configure_archive` gated on `CONFIGURE_ARCHIVING` (default true) (252-255),
    `system::configure_samba` (257-258).
15. WiFi AP: `configure_ap` only if `AP_SSID` non-empty and `AP_PASS` length >= 8; if no `AP_SSID`,
    `deconfigure_ap` (260-271).
16. `system::configure_ssh` (273-274), `configure_avahi` (276-277),
    `automount::configure_automount` (279-281), `teslacam_mount::configure_web_mount` (283-286),
    `system::configure_rtc` (288-289), `archive::configure_tesla_ble` (291-292).
17. swap/boot-service cleanup (294-309), **`readonly::make_readonly`** (311-312) -- this is the
    point after which the Pi's fstab/cmdline make root read-only at the next boot; root is
    still writable in this run.
18. optional `apt-get upgrade` when `UPGRADE_PACKAGES=true` (314-323; phase `upgrade_packages`).
19. write `last-data-drive`, `ensure_boot_rw`, remove STARTED/ERROR, write FINISHED
    (325-346), log "Setup Complete", **auto-reboot in 5 s** via `systemctl reboot` (348-357).

Phase functions live in:
- `crates/setup/src/system.rs` -- hostname/`apply_hostname` (12-60), `is_valid_hostname` (23-28),
  Avahi (62-229), SSH (231-289), Samba (291+), `install_required_packages` (497-531),
  timezone (534+), RTC (849+).
- `crates/setup/src/network.rs` -- AP configure/deconfigure (27-171), NM/networkd/hostapd paths,
  `network/networkd.rs`, `network/ap_profile.rs`.
- `crates/setup/src/archive.rs` -- `ArchiveSystem` (14-33), validation (36-85),
  rsync host key (87-160), `ensure_rsync` (162-174), BLE install/configure (230-310),
  archive configure (312-367), rclone on `/mutable` (369-436), mount helpers/fstab (538-760).
- `crates/setup/src/scripts.rs` -- embedded runtime scripts to `/root/bin/`.
- `crates/setup/src/apt.rs` -- `apt_install(progress, packages, timeout)` with one-shot
  `apt-get update` + retry on failure (lines 23-43). Comment says *every* apt-get install in
  this crate should go through it.
- `crates/setup/src/verify.rs` -- early verify, UDC, disk space.
- `crates/setup/src/readonly.rs` -- read-only rootfs construction, fstab tmpfs/binds.
- `crates/setup/src/automount.rs`, `teslacam_mount.rs`, `disk_images.rs`, `partition.rs`.
- `crates/setup/src/emitter.rs` -- `SetupEmitter { progress(msg), begin_phase(id,label) }`.

### 2.6 Progress events (WebSocket) and UI

- WS hub: `crates/ws/src/lib.rs` -- `Hub::broadcast(type, data)` (lines 50+) sends
  `{type, data}` JSON to `/api/ws` subscribers; skipped if no clients.
- Events emitted during setup: `setup_status {status}`, `setup_progress {message}`,
  `setup_phase {id,label}`, `setup {status: complete|error, error?, kind?}`.
- Other feature-specific events used as models: `archive_test_status {stage, package?}`
  (`crates/api/src/setup.rs` 503-507, 564-567, 654-657; consumed via
  `wsClient.subscribe("archive_test_status", ...)` in
  `web/src/components/settings/areas/footage/useArchiveTest.ts` lines 41-51 and in
  `web/src/components/setup/steps/ArchiveStep.tsx` ~lines 128-160),
  `ble_install_status` (`crates/api/src/ble.rs::ble_install` 1158-1211, broadcasts
  `installing`/`progress`/`done`/`error`), and `system_packages_status`
  (`crates/api/src/system_packages.rs` `step()` ~line 90).
- `web/src/components/setup/useSetupMonitor.ts`:
  - `SetupPhase = "idle" | "applying" | "running" | "rebooting" | "finalizing" | "complete" | "error"`.
  - polls `/api/status` for device IP (lines 33-48, stored in `sessionStorage`
    `sentryusb_device_ip`);
  - polls `/api/setup/status` every 3 s while `running`/`rebooting` (50-91): `data.error` ->
    `error`; `setup_finished` -> `finalizing` (captures `boot_id`); `setup_running` false while
    `running` -> `rebooting`; fetch failure while `running` -> `rebooting`;
  - `finalizing` waits for a new `boot_id` via `createFinalRebootWatch`
    (`web/src/lib/finalReboot.ts` lines 20-47) before `complete` (96-110);
  - WS listener for `setup_status`/`setup` messages (112-164) maps `running/complete/rebooting/error`.
- `SetupRunScreen.tsx`: renders progress for `applying|running|rebooting|finalizing`,
  success for `complete` (`SetupProgress complete`), error panel with Back / Retry (lines 21-104).
- `SetupProgress.tsx`: polls `/api/logs/setup` every 2 s (102-119) and `/api/setup/phases`
  every 4 s (124-149) plus raw WebSocket `/api/ws` for `setup_phase` / `setup_progress`
  (151-204); parses log lines/levels (16-58); stale warning after 5 min (70, 217-225, 266-284);
  phase list and log two-column UI (289-377).

### 2.7 Errors, retries, reboots, re-run/apply-on-restart

- Errors: `ConfigError` (user-actionable) blocks auto-resume; transient errors resume on boot.
  Frontend surfaces `error.kind` on `App.tsx`'s `setup_error` screen ("Setup needs a
  configuration fix" vs "Setup hit a problem", with "Open setup to fix" -> `DeviceSetupWizard`,
  or "Retry setup" -> `POST /api/setup/run`; `web/src/App.tsx` lines ~165-225, 264-271).
  In the wizard, `SetupRunScreen`'s Retry calls `handleApply` again (`SetupWizard.tsx` lines 356,
  216-245). Settings' `useApplyFlow.retry()` (127-142) re-runs `applySetup`.
- Reboots: mid-setup reboots are *expected* at dwc2 overlay, root shrink, cmdline modules
  (and the final 5 s reboot). The UI treats a dropped `/api/setup/status` as `rebooting` and
  resumes when the server is back; `deviceIp` fallback link is shown
  (`SetupRunScreen.tsx` 44-53, `SetupProgress.tsx` 272-280).
  Because any setup run ends with a reboot, **a new Tailscale phase that completes normally
  needs no special reboot logic** -- just make it idempotent and let the final reboot apply it.
  If a phase needs a reboot before a later phase (e.g. adding a kernel module for `tun`), it
  must follow the dwc2/cmdline pattern: emit progress, call `reboot().await`, `return Ok(())`
  (the STARTED marker + resume replays the phase and then skips it).
- Re-run against a finished install: `already_finished` captured before removing FINISHED
  (runner 100); partition step skipped (222-241); `update_package_index` failure tolerated
  (188-197); `device-setup-wizard.test.tsx` + `SetupWizard` banner "Your data is safe"
  (`SetupWizard.tsx` 447-462) explain that only settings change.
- Apply-on-restart: `POST /api/setup/run-on-restart` writes the `/mutable` marker; the next
  boot's `auto_resume_setup` sees it and runs setup (then the run's own final reboot).
  `useApplyFlow.applyLater` and `RestartPendingBar` (`PendingBar.tsx` 19-32) show "Restart
  pending / Restart now" (`runSetup` -> `runNow`). `status.apply_on_restart` drives it.
  Note `run-on-restart` is rejected before first setup finishes (`setup.rs` 458-460).

---

## 3. Existing integration patterns and the cleanest Tailscale end-to-end design

### 3.1 Patterns in the tree

| Feature | Config keys | Setup-time action | Runtime action | Settings UI | Tests |
|---|---|---|---|---|---|
| NFS/SMB/rsync archive | `ARCHIVE_*`, `SHARE_*`, `NFS_VERSION`, `RSYNC_*`, `RCLONE_*` | `archive.rs` phases, `apt` helpers (`ensure_mount_helper` API 495-522), fstab writes | `run/` scripts + `archive-control.sh`; `POST /api/setup/test-archive`, `/find-shares` | `FootageArea` + `ArchiveDestination`, `useArchiveTest.ts` | `archive-compatibility.test.tsx`, `setup.test.ts` |
| Notification providers | `*_ENABLED` + provider fields | none (no setup phase) | read config per send; `PUT /api/setup/config` or scoped `notification_providers.rs` | `NotificationsArea`, `services.ts`, `ServiceRow`, test send | `setup.test.ts`, `settings.test.ts`, area tests |
| SSH | none (hardening only) | `system::configure_ssh` (231-289) | `generate_ssh_key` API (`system.rs` 691-715) | `NasSSHKey.tsx`, security area | setup tests |
| WiFi AP | `AP_SSID`, `AP_PASS`, `AP_IP` (`_AP_ENABLED` derived) | `network::configure_ap` / `deconfigure_ap`, `apt iw` | Away Mode/travel mode APIs | `NetworkArea`/`HotspotRows` | `networkIntegrations.test.tsx`, `setup.test.ts` |
| Tesla BLE | `TESLA_BLE_VIN`, `BLE_ENABLED`, `BLE_KEEP_AWAKE_ENABLED` | `archive::configure_tesla_ble` (286-310), `install_tesla_ble_binaries` (237-284) | `POST /api/system/ble-install` async WS `ble_install_status`; `ble_enabled_set` writes config (`ble.rs` 191-238) | `CarArea` rows, `BlePairButton` | ble/area tests |
| Home Assistant | `HOME_ASSISTANT_ENABLED` (+ control perms) | none | `integration::reload_setting` called from `save_setup_config` (`setup.rs` 246); `Access` atomic in `AuthState`; `/api/integration/*` gated in `auth_middleware` | `IntegrationsArea.tsx` (rows + `RowSwitch`, conditional rows, `HomeAssistantConnections`) | `home-assistant.test.tsx`, `networkIntegrations.test.tsx` |
| System packages / update | none | optional `apt-get upgrade` | `system_packages.rs`: apt lists on `/backingfiles/apt`, `WritableRoot` held across install, WS `system_packages_status`, restart-needed | `UpdatesArea`, `SystemPackages`, `useSystemPackages` | `UpdatesArea.test.tsx` |

Notable small helpers worth copying:
- `crates/api/src/ble.rs::ble_install` (1158-1211): immediate `{status:"started"}` response,
  background task, WS progress, `already_installed` fast path.
- `crates/api/src/setup.rs::ensure_mount_helper` (495-522): existence check -> broadcast
  installing -> `WritableRoot::acquire()` -> `apt-get -o DPkg::Lock::Timeout=180 install -y
  --no-install-recommends pkg` with 240 s timeout.
- `crates/setup/src/archive.rs::ensure_pkg` (559-579) and `apt::apt_install` (23-43).
- `crates/api/src/notification_providers.rs::scoped/patch` (lines 20-60): if a new endpoint
  needs to write only Tailscale keys, implement a scoped allowlist + optimistic `expected`
  check like this rather than dumping through the generic config PUT.
- `web/src/lib/setup/homeAssistant.ts`: one tiny module exporting the setting name, hint, and
  parser (`homeAssistantEnabled`), imported by `defaults.ts`, `requestBody.ts`, `SecurityStep`,
  `ReviewStep`, `IntegrationsArea.tsx`. A `tailscale.ts` module should do the same
  (`TAILSCALE_SETTING`, `tailscaleEnabled`, validation helpers) so wizard and Settings agree.

### 3.2 Recommended Tailscale end-to-end shape

**A. Rust config crate (`crates/config/src/lib.rs`)**

- Constants: `TAILSCALE_ENABLED_KEY = "TAILSCALE_ENABLED"`, `TAILSCALE_AUTH_KEY`,
  `TAILSCALE_LOGIN_SERVER_KEY`, `TAILSCALE_HOSTNAME_KEY`, `TAILSCALE_ADVERTISE_TAGS_KEY`,
  `TAILSCALE_ADVERTISE_ROUTES_KEY`, `TAILSCALE_ACCEPT_ROUTES_KEY`.
- `tailscale_enabled(config) -> bool` using the existing `cifs_noserverino_enabled` truth set
  (lines 16-20) or a shared helper; absent = off (recommended, unlike HA which defaults on).
- `validate_tailscale_login_server(&str) -> Result<Option<String>, String>`: empty OK; must be
  `https://host[:port][/path]` (parse with `url` if already a dependency, else manual ASCII
  check like `validate_share_server` in `crates/api/src/setup.rs` lines 717-734 -- no shell
  metacharacters/whitespace, length bound). Reject non-http(s) schemes so the value is safe to
  pass as a single argv element.
- `validate_tailscale_hostname`: DNS label rule (`1..=63`, `[A-Za-z0-9-]`, no leading/trailing
  `-`). `config` must not depend on `setup`, so copy/move the pure predicate from
  `sentryusb_setup::system::is_valid_hostname` (lines 23-28) or expose it from `config`.
- `validate_tailscale_tags` (`tag:` prefix, comma-separated, each a DNS-ish label) and
  `validate_tailscale_routes` (comma-separated CIDRs parsed via `std::net::IpAddr` +
  prefix length 0-32/128) -> `ConfigError` in setup, `400` in API.
- Unit tests next to the existing ones (lines 398-670) covering default/off, malformed values,
  round-trip through `write_file`/`parse_file`.

**B. Rust setup crate (`crates/setup/src/tailscale.rs`, exported in `lib.rs`)**

- `pub async fn configure_tailscale(env: &SetupEnv, emitter: &SetupEmitter) -> Result<bool>`:
  1. If disabled: if a previous install exists (unit present and `tailscale` binary present),
     optionally `tailscale down` + `systemctl disable --now tailscaled` (compare
     `network::deconfigure_ap` for the "unchecking must actually undo" pattern), announce phase
     only if work was done, return.
  2. Validate keys -- user-config problems -> `ConfigError` (so auto-resume halts and the
     wizard shows "needs a configuration fix").
  3. Idempotency check: if `tailscale` present and `tailscale status --json` reports
     `BackendState == "Running"` and current hostname/login server/tags match config -> return
     `Ok(false)` without announcing a phase (so a config-only re-run doesn't re-light it and
     doesn't log in again).
  4. `emitter.begin_phase("tailscale", "Tailscale VPN")`; progress lines.
  5. Install if missing: **`crates/apt.rs::apt_install`** on `tailscale` (note Debian base may
     not ship it -- see section 5.4) or install a bundled static binary; `apt-mark manual
     tailscale` so `make_readonly`'s `apt-get autoremove --purge` (readonly.rs ~lines 84-90)
     cannot sweep it. (Alternatively install after `make_readonly` -- but then the root is ro
     and `make_readonly`'s package removal pass has already run; ordering before it plus
     `apt-mark manual` matches how `install_required_packages` works.)
  6. State dir: ensure `/mutable/.tailscale` exists mode `0700` (copy BlueZ block in
     `readonly.rs` lines 200-222) and the `/var/lib/tailscale` bind entry exists (see 5.1), or
     pass `--statedir=/mutable/.tailscale` in a systemd drop-in. Create `/var/lib/tailscale`
     and `/run/tailscale` dirs before root goes ro.
  7. Write a drop-in or env file the daemon reads for control URL / socket, then
     `systemctl enable --now tailscaled`.
  8. Enrol: `tailscale up --authkey <key> [--login-server <url>] [--hostname <name>]
     [--advertise-tags=...] [--advertise-routes=...] [--accept-routes] [--ssh]` via
     `sentryusb_shell::run_with_timeout`. Pass args as `&[&str]`, never a shell string, so
     values cannot be interpreted. **Never** `emitter.progress` the auth key; log only
     "Enrolling with auth key" and redact any command output lines containing `tskey-`.
     Use a bounded timeout; a failed enrol due to network is transient (no `ConfigError`) or
     config (bad key format -> `ConfigError` before calling).
  9. Optional: clear `TAILSCALE_AUTH_KEY` from the config file after successful enrolment so the
     one-time key doesn't linger (re-enrolment uses a new key; `tailscaled` persists node
     credentials under the state dir). If cleared, do it under `WritableRoot`; alternatively
     leave it (matches how `SHARE_PASSWORD` persists) -- decide explicitly and test it.
- Pure helper functions (`up_args(&config) -> Vec<String>` / redaction) unit-tested without
  root.
- Call from `runner.rs` right after `configure_avahi` (line 277) or after `configure_ssh`
  (line 274), always before `make_readonly` (line 312). Rationale: network stack is configured
  (Avahi/NM), systemd units and fstab are writable, and the final reboot applies the read-only
  fstab. Do not put it after `make_readonly` where the package autoremove pass has already run.

**C. Rust API (`crates/api/src/tailscale.rs`, routes in `router.rs`)**

- `GET /api/system/tailscale/status`: run `tailscale status --json` (short timeout, cached ~5 s
  via `ttl_cache` or a `OnceLock`/mutex like `NetSampler`) -> `{installed, enabled,
  backend_state, online, self: {hostname, tailscale_ips, tags}, control_server, error}`.
  Never return the auth key. On a non-installed Pi return `{installed:false}` (like
  `system_packages.rs::apt_available` guards).
- `POST /api/system/tailscale/apply` (or `.../up`, `.../down`): reads saved config, validates,
  runs the same helpers in the background, broadcasts
  `tailscale_status`/`tailscale_action_status` WS progress (model on `ble_install`), returns
  immediately. Toggle off = `tailscale down` (and disable unit if desired). Toggle on after a
  setup run = `tailscale up` with saved settings (no setup run needed if already installed).
  Hold `WritableRoot` only when writing config/state under `/root` or `/etc`; `tailscale up`
  itself talks to the daemon socket and writes `/mutable` state.
- Optionally `POST /api/setup/test-tailscale` mirroring `test_archive` (validate + optional
  reachability check of the login server), if the wizard needs a "Test" button.
- Auth: every new `/api/system/*` route is automatically behind the web login once setup is
  finished (`auth_middleware`, `crates/api/src/auth.rs` lines 342-405; setup endpoints are
  exempt only until the FINISHED marker exists). No extra work unless an unauthenticated
  endpoint is desired (don't).

**D. Web wizard (post-imaging initial setup)**

- Put it in `NetworkStep.tsx` as a new `<section>` "Tailscale" after the Hostname block
  (lines 83-99) or after AP (line 188). Use the AP section as the template:
  - checkbox `Enable Tailscale` bound to `TAILSCALE_ENABLED` (`data.TAILSCALE_ENABLED === "true"`),
    defaulting off;
  - conditional block when enabled:
    - `Tailscale Auth Key` -- `Field` with `type="password"` -> `SecretInput` (existing `Field`
      in `NetworkStep.tsx` lines 6-55 already routes `type="password"` through `SecretInput`);
      hint "Used once to join your tailnet; leave blank to reuse an existing login" and inline
      error for format if you validate.
    - `Login Server (optional)` -- `TAILSCALE_LOGIN_SERVER`, placeholder
      `https://headscale.example.com`, hint "Leave empty for Tailscale; set for Headscale or
      another coordination server."
    - `Device Name (optional)` -- `TAILSCALE_HOSTNAME`, placeholder default hostname.
    - Optional/collapsible fields (`<details>` like `AdvancedStep.tsx` line 422):
      `Advertise Tags`, `Advertise Routes`, `Accept Routes` checkbox.
  - Unchecking should batch-clear dependent keys (`onBatchChange({ TAILSCALE_AUTH_KEY:"", ... })`)
    or leave them (AP clears them at lines 118-124). Clearing avoids sending stale secrets to
    a disabled integration; either is fine but be consistent with tests.
- `validation.ts`: add `tailscaleError(data)` and call it from `getStepError` **in the same
  case index as the step it lives in** (e.g. case 2 -> `networkError(data) ?? tailscaleError(data)`)
  and add it to `configErrors` (lines 161-165) so Settings' review dialog catches it too.
  Mirror the backend rule in `crates/config` so both say the same thing.
- `ReviewStep.tsx`: add a `Tailscale` section to `sections` (lines 5-53) with the new fields;
  add `"TAILSCALE_AUTH_KEY"` to `sensitiveKeys` (lines 56-59) so it renders bullets; add a
  `formatReviewValue` branch for `TAILSCALE_ENABLED` ("Enabled"/"Disabled") if you want
  friendly display (lines 55-89). The filter at lines 116-118 hides unset fields.
- `WelcomeStep.tsx`: add keys to the `network` group `CONFIG_GROUPS` (lines 21-24) and friendly
  labels (lines 88-111); `maskValue` already masks `TAILSCALE_AUTH_KEY` via the `KEY` regex
  (line 81) -- add it to the explicit list (lines 74-80) for clarity.
- `defaults.ts`: do not add a default (off unless saved). `requestBody.ts`: no change needed if
  the checkbox writes `TAILSCALE_ENABLED` directly; if you derive it, add a line like HA's
  (line 50).

**E. Web Settings (already-finished setup / post-imaging later)**

- Add a `Tailscale` `SettingsGroup` to `NetworkArea.tsx` (after `Connection`/`Hotspot`, before
  or after `Sentry Cloud`, lines 26-48) -- this is "Network & Remote Access", the natural home
  (alternatively `IntegrationsArea.tsx` with Home Assistant; Network is recommended because
  Tailscale is remote access and the hostname row is already there).
- Rows (copy `HotspotRows.tsx` lines 11-46 for switch + conditional inputs + `RowError` +
  `SecretInput`, and `ConnectionRows.tsx::HostnameRow` lines 90-125 for typed/blur validation):
  - `Tailscale` switch (`RowSwitch`, `SettingRow settingKey="TAILSCALE_ENABLED"`), on change
    stage the config key (if `setup` kind) or save live (if `live` kind).
  - When on: auth key (`SecretInput`), login server, device name, tags, routes, accept routes.
  - A status block (`SettingsBlock id="tailscale-status"`, like `SettingsBlock` usage in
    `NetworkArea.tsx` lines 42-47 or `HomeAssistantConnections.tsx`): poll
    `GET /api/system/tailscale/status` every few seconds (Settings already polls `/api/status`
    every 4 s in `Settings.tsx` lines 46-56; either add fields to `PiStatus` in
    `web/src/lib/api.ts` lines 27-77 or use a dedicated endpoint with `wsClient.subscribe`).
    Show: installed/not installed, BackendState (Running/NeedsLogin/Stopped), tailnet IP(s),
    hostname as seen in the tailnet, control server, last error; plus a "Reconnect" /
    "Disconnect" `RowButton` calling the action endpoint (model on `SendTestButton.tsx` /
    `ArchiveNowButton.tsx` with `aria-live="polite"` status).
- `meta.ts`: add entries for all keys:
  - `TAILSCALE_ENABLED`: decide `live` vs `setup`. Recommended: **`setup`** if the daemon
    install/enrolment is done by the setup phase (so turning it on shows the "Restart" tag and
    goes through Review & apply -> setup run -> final reboot, matching AP/archive), **or**
    `live` if you add a `save_setup_config` hook (`reload_setting`-style) that immediately
    runs `tailscale up/down` and the package is guaranteed present. The simplest correct
    first cut is `setup` for enable/install/hostname/login-server/tags/routes, with a separate
    live status card and optional live up/down action. `TAILSCALE_AUTH_KEY` must be
    `secret: true`. Label/area: `network`. Add `values: ON_OFF` for the switch.
  - `settings.test.ts` lines 42-99: add keys to the appropriate `setup`/`live` lists and add
    `TAILSCALE_AUTH_KEY` to the secret list (lines 75-77).
- `network.rows.ts` (lines 3-19): add search rows with the same ids as the `SettingRow id`s
  (`tailscale`, `tailscale-auth-key`, `tailscale-login-server`, `tailscale-hostname`,
  `tailscale-tags`, `tailscale-routes`, `tailscale-status`) and keywords
  (`tailscale headscale vpn tailnet wireguard remote access`). Rows not listed here are not
  searchable (`SettingsRows.tsx` comments lines 30-31; `useShown` lines 46-54).
- `areas.ts`: no new `AreaId` needed; add `wizardStepTarget` only if a new wizard step is added
  (not recommended).
- `summaries.ts`: optionally mention Tailscale state in the Network area summary.

**F. Already-finished setup entry points**

- Settings is the normal path for an already-set-up Pi: Settings draft -> Review dialog ->
  `applySetup` (`PUT /api/setup/config`, `POST /api/setup/run` or `/api/setup/run-on-restart`)
  -> `SetupRunScreen` via `useApplyFlow`/`useSetupMonitor` -> final reboot -> `finish()` reloads
  config.
- `DeviceSetupWizard.tsx` is used in the wizard's "re-run against this device" path (it loads
  `GET /api/setup/config` as `initialData`) and from `App.tsx` "Open setup to fix" after a
  config error (lines ~183, 268-271). So a Tailscale field added to a wizard step is also
  editable there, seeded from saved config.

---

## 4. Where Tailscale UI lives, secret handling, status checks, tests

### 4.1 Secret input and leak surfaces (existing conventions)

- `web/src/components/setup/SecretInput.tsx` lines 14-39: password input + show/hide button
  with `aria-label` ("Show secret"/"Hide secret") and `aria-pressed`. Used by
  `NetworkStep`/`SecurityStep` `Field type="password"`, `ArchiveStep`, `NotificationsStep`,
  `HotspotRows.tsx` line 36.
- `meta.ts` `secret: true` -> Settings pending list shows `HIDDEN_VALUE` dots
  (`displayValue` line 228). Add for `TAILSCALE_AUTH_KEY`.
- `ReviewStep.tsx` `sensitiveKeys` (lines 56-59) -> bullets. Add.
- `WelcomeStep.tsx` `maskValue` (lines 73-86) -> masked import preview (already via KEY regex).
- `GET /api/setup/config` returns all values to the authenticated browser; there is no server
  redaction. Do not log the auth key in `emitter.progress`, `tracing::info`, setup log, WS
  broadcasts, or error strings (the setup failure message is persisted to
  `SETUP_ERROR_MARKER` and streamed on WS in `setup.rs` 375-407). Redact `tskey-...` from any
  command stderr surfaced via `sentryusb_shell::run*` (`crates/shell/src/lib.rs` returns
  `CommandError { code, stderr }`; `clean_stderr` lines 63-83 does not redact secrets).
- Backup JSON includes the raw config string (`backup.rs`), so the key is backed up with the
  rest -- same as other secrets.

### 4.2 Conditional display

- Wizard: checkbox gates sub-fields (`NetworkStep.tsx` 57-58, 114-188; `AdvancedStep.tsx`
  Drive Map 453-473). Keep `TAILSCALE_*` sub-fields hidden when disabled so the Review step
  doesn't show stale values (Review filters empty values, lines 116-119).
- Settings: `IntegrationsArea.tsx` 31-54 and `HotspotRows.tsx` 29-43 show rows only when the
  switch is on (`haOn && homeAssistant.ready`). Follow that; also disable controls until
  `useSetting(...).ready` (loaded), as all rows do.
- Conditional visibility based on Pi capability: `AdvancedStep` fetches `/api/status` to
  detect Pi 5 (lines 236-245). A Tailscale section may show an informational callout when
  `GET /api/system/tailscale/status` reports `installed:false` ("Will be installed during
  setup" vs "Not installed -- run setup / install").

### 4.3 Status / connection checks

- Backend status endpoint as in 3.2 C (pure JSON, cache short). `tailscale status --json`
  returns `BackendState`, `Self.HostName`, `Self.TailscaleIPs`, `CurrentTailnet`, `Health`,
  `Version`; `tailscale ip -4` is simpler if only IP is needed. Use
  `sentryusb_shell::run_with_timeout(Duration::from_secs(5), "tailscale", &["status","--json"])`
  and tolerate `tailscale` missing (binary existence check first).
- In Settings, model the "Test connection" UX on `useArchiveTest.ts` (lines 53-69) +
  `ArchiveStep` result state, or a simpler status card like `HomeAssistantConnections.tsx`
  (fetch on mount and when the switch changes, `key={saved}` remount trick at
  `IntegrationsArea.tsx` line 52). For long-running connect/install, use
  `wsClient.subscribe("tailscale_status", ...)` (`web/src/lib/ws.ts` lines 116-135;
  `useArchiveTest.ts` lines 41-51 shows unsubscribe handling).
- If a status field is added to `PiStatus` (`web/src/lib/api.ts` lines 27-77), it rides the
  existing 4 s Settings poll and `GET /api/status` (`crates/api/src/status.rs::get_status`);
  a dedicated endpoint is less invasive and easier to test.

### 4.4 Tests to add

Rust (`cargo test`; crates have inline `#[cfg(test)] mod tests`):
- `crates/config/src/lib.rs`: Tailscale key defaults/parse/validate/round-trip tests (follow
  `nfs_version_round_trips_through_the_config_file` lines 608-622 and `ssh_port_*` 624-669).
- `crates/setup/src/tailscale.rs`: redaction helper, `up` argument builder (login server,
  hostname, tags, routes, accept-routes), idempotency predicate, disabled/deconfigure decision
  -- pure functions so no Pi needed.
- `crates/api/src/setup.rs` (or `tailscale.rs`): validator -> 400, status JSON shape with a
  mocked command if factored behind a helper; `setup.rs` tests at lines 1344-1778 show the
  style (pure functions, `tempfile`).

Web (`npm test` in `web/` -> `web/scripts/test-web.mjs` runs every `src/**/*.test.ts(x)` with
`node --import tsx --test`; UI tests use `happy-dom` + `react-dom/client` or
`renderToStaticMarkup`):
- `web/src/components/setup/tailscale.test.tsx` (copy `home-assistant.test.tsx`): parser
  defaults, toggle writes `true`/`false` (and clears/keeps sub-fields), fields hidden when off,
  inline errors shown, `ReviewStep` shows Tailscale section with auth key as bullets, no
  `tskey` leak in rendered preview.
- `web/src/lib/setup/setup.test.ts`: `tailscaleError` cases in the validation test (lines 11-51),
  step gate (`getStepError`), `buildConfigBody` includes the keys/derived enabled flag if any
  (lines 148-167).
- `web/src/lib/settings/settings.test.ts`: add the new keys to the `setup`/`live` arrays and
  `TAILSCALE_AUTH_KEY` to the secret list (lines 42-99); `displayValue` secret test (104-110).
- `web/src/components/settings/areas/network/networkIntegrations.test.tsx`: switch stages
  (and does not save) in `harness` (lines 30-91), conditional rows, status fetch/error, search
  row presence for `NetworkArea` group list (lines 164-178).
- `web/src/components/setup/privacy.test.tsx`: only if the step count/order changes -- avoid by
  not adding a step.
- `web/src/components/setup/device-setup-wizard.test.tsx`: only if `WIZARD_DEFAULTS` changes
  (tests assert exact `wizardStart()` object, lines 85-90, 57, 81, 108).

Other repo checks: `check.sh` exists at root; `BUILD.md`/`CONTRIBUTING.md` may list required
commands.

---

## 5. Constraints and gotchas

### 5.1 Read-only root filesystem (most important for Tailscale)

- `crates/setup/src/readonly.rs::make_readonly` (lines 21-430) is a port of
  `make-root-fs-readonly.sh`. It:
  - disables timers (`apt-daily*`, `man-db`, `dpkg-db-backup`, `e2scrub_all`, lines 33-43);
  - `apt-mark manual` protects networking packages (lines 60-78), then
    **`apt-get remove -y --purge triggerhappy logrotate dphys-swapfile` and
    `apt-get -y autoremove --purge`** (lines 84-92) -- anything installed as an auto dependency
    (including a Tailscale package pulled in during setup) can be removed here unless
    `apt-mark manual` is run;
  - sets cmdline `fsck.mode=auto noswap ro` (lines 113-121);
  - moves persistent state onto `/mutable`: BlueZ `/var/lib/bluetooth` bind
    (`/mutable/.bluetooth`), `/root/.sentryusb` bind (`/mutable/.sentryusb`), plus tmpfs entries
    for `/var/log`, `/var/tmp`, `/tmp`, `/var/spool`, `/var/lib/ntp`,
    `/var/lib/NetworkManager`, `/var/lib/dhcp`, `/var/lib/dhcpcd`,
    `/var/lib/systemd/rfkill` (`update_fstab`, lines 753-900);
  - redirects `/etc/resolv.conf` -> `/tmp/resolv.conf` with NM/dhcpcd/dhclient hooks and
    disables `systemd-resolved` (lines 280-340) -- Tailscale MagicDNS interacts with DNS:
    `tailscaled` normally needs to manage resolv.conf (`--accept-dns`). On this system
    `/etc/resolv.conf` is a symlink to `/tmp/resolv.conf` rewritten by the NM dispatcher on
    every DHCP up. Tailscale's DNS override will either be overwritten at DHCP renew or fight
    the dispatcher unless `--accept-dns=false` is set or the dispatcher is taught about
    `100.100.100.100`. **Decide explicitly**: for a headless fleet device, `tailscale up
    --accept-dns=false` is the least invasive (MagicDNS names won't resolve locally, but the
    tailnet IP works); document it. This is a real integration constraint worth surfacing in
    the PR.
- `WritableRoot` (`crates/config/src/rootfs.rs` lines 181-243): any runtime write to `/` or
  `/boot` (config save, apt install, systemd unit edits, `/etc` edits) must hold
  `WritableRoot::acquire()` and drop it. It uses flock files under `/run`, remounts rw and
  restores ro when the last holder leaves. `spawn_setup` holds one for the whole setup run
  (`setup.rs` line 338); `save_setup_config` holds one around `write_file`
  (`setup.rs` line 234); `ensure_mount_helper` around apt (`setup.rs` line 509); BLE install
  (`archive.rs` line 250) etc.
- Because `make_readonly` only takes effect at the next boot (fstab/cmdline), setup-time edits
  in the same run are fine; but **directories that will be mount points must exist before
  root goes ro** (comment in `readonly.rs` ~lines 846-850 about #158: systemd can't create a
  missing mount point on a ro root; missing bind without `nofail` drops to Emergency Mode).
  For Tailscale: create `/var/lib/tailscale` and `/mutable/.tailscale` in setup, add the fstab
  bind with `bind,nofail,x-systemd.requires-mounts-for=/mutable,x-systemd.before=tailscaled.service`
  (same shape as `/root/.sentryusb` ~line 870), and run `systemctl daemon-reload`.
- `tailscaled` also writes its socket to `/run/tailscale` (tmpfs `/run`, writable -- fine) and
  logs to journald/busybox syslog (`/var/log` tmpfs -- fine).
- `tailscale` needs `/dev/net/tun` (kernel `tun` module). Check whether it loads on the image;
  if not, `modules-load`/`/etc/modules` must be set up during setup (root writable then). Avoid
  userspace-networking mode unless TUN is impossible.
- `readonly::already_readonly(env)` (lines 433-446) early-returns on re-runs of an already
  read-only system, so **fstab changes for existing installs must not live only in
  `make_readonly`**. If you add the Tailscale bind in `readonly.rs::update_fstab`, existing
  read-only installs will never run it (that function is only reached from `make_readonly`).
  Put the state dir + bind entry in the always-run Tailscale phase itself (it only runs when
  Tailscale is enabled, on every setup run regardless of `already_readonly`), and ensure root
  is rw (`runner.rs` remounted `/` rw at line 121; `spawn_setup` holds `WritableRoot`).

### 5.2 Config allowlists / scoping

- `PUT /api/setup/config` accepts any valid shell-identifier key (no whitelist); `write_file`
  rejects non-identifier keys and newline values (`crates/config/src/lib.rs` 189-201). A new
  key needs no server-side registration.
- `notification_providers.rs` has its own strict allowlist (`allowed`, lines 20-27) because it
  is a scoped writer; if Tailscale gets a dedicated save endpoint, copy that pattern
  (allowlist + `expected` conflict check + newline rejection).
- Web allowlists that do **not** automatically pick up a new key:
  `SETTINGS_META` (unknown keys still work but unlabeled/untagged/not-secret),
  `WelcomeStep` `CONFIG_GROUPS`/`friendlyLabel`, `ReviewStep` `sections`/`sensitiveKeys`,
  `network.rows.ts` search rows, `settings.test.ts` expectations.
- `sentryusb.conf.sample` should document the new keys (Home Assistant block is the model,
  lines 259-264). `install-pi.sh` config heredoc (around line 776) if defaults/comments belong
  there too.

### 5.3 Setup phases, reboots, idempotency, boot-loop safety

- A phase that always announces itself makes the wizard show it on every config-only re-run;
  the convention (runner.rs header lines 1-7) is: check idempotency first, only call
  `begin_phase` when doing work. If Tailscale is enabled and already running with matching
  settings, return `Ok(false)` silently.
- Any phase needing a reboot returns `Ok(())` after `reboot()` (which itself sleeps 5 s and
  falls back to `reboot -f`, runner.rs 373-385) -- the STARTED marker left in place causes
  auto-resume on the next boot, and the phase must then see its change is already applied.
- User-config problems (`TAILSCALE_LOGIN_SERVER` malformed, bad tags/routes, missing auth key
  when required) must return `ConfigError` -- otherwise a transient classification causes an
  auto-resume/re-run every boot (setup.rs `should_auto_resume` lines 114-116,
  `SetupFailure::from_error` 75-82). Network failures during enrol are transient and should
  be logged as progress/phase failure; consider whether a failed enrol should fail setup
  (transient, auto-resumes next boot and retries) or just warn and finish (less boot-loop
  risk when offline at install time -- e.g. setup run in a car with no internet). Existing
  precedent: `trust_rsync_host_key` warns instead of failing when the server is unreachable
  (`archive.rs` ~lines 105-130). Recommend: install/enable is a hard failure if apt fails;
  `tailscale up` failure (no internet) warns and leaves the service enabled so enrollment
  succeeds later -- or retry via the runtime action endpoint / next setup run.
- `make_readonly`'s package prune runs before the final reboot; see 5.1 for `apt-mark manual`.

### 5.4 apt usage

- Setup-time installs: `crates/setup/src/apt.rs::apt_install` (with retry on 404), used by
  `install_required_packages` (`system.rs` 497-531), `archive::ensure_pkg`,
  `network::configure_ap` (`iw`), `archive::install_tesla_ble_binaries` (bluez/pi-bluetooth).
- Runtime installs: `crates/api/src/setup.rs::ensure_mount_helper` (495-522) and
  `crates/api/src/system_packages.rs` (apt lists under `/backingfiles/apt`, state/log under
  `/mutable/system-packages`, `WritableRoot` held for the duration, final `restart_needed`
  because replaced libraries stay open). The API's runtime `apt-get` calls use
  `-o DPkg::Lock::Timeout=180` to wait behind concurrent setup/dpkg locks
  (`setup.rs` line 515).
- Debian base images in this project do **not** ship Tailscale by default (no Tailscale repo
  key/source in `image/` or `pi-gen-sources/`, no tailscale references anywhere). Options:
  (a) add Tailscale's apt repo + signing key during setup (network required at setup time --
  conflicts with "setup run offline after first install" tolerance only for first install),
  (b) vendor static `tailscale`/`tailscaled` binaries into the image (matches how the BLE
  binaries "ship with the image", `archive.rs` line 296 comment), or (c) download the static
  tarball at setup time. Decide in the design; the report just notes the constraint.
- `apt-get` needs network and the package index; `runner.rs` refreshes the index once
  (lines 187-197) and tolerates failure only when `already_finished`. A Settings-time apt
  install therefore needs its own `apt-get update`/retry (`apt_install` does that) and
  network.

### 5.5 Network prerequisites

- Tailscale needs outbound HTTPS to the control plane (Tailscale SaaS or the configured
  `TAILSCALE_LOGIN_SERVER`) plus DERP relays (HTTPS/UDP 41641 for direct connections). The
  Pi has WiFi configured at imaging time (NetworkStep is informational, `NetworkStep.tsx`
  62-81) and/or AP/Away Mode; setup does not configure WiFi client credentials. Setup may
  run with no internet; see 5.3 for handling enrol failure.
- `GET /api/setup/config` and other API calls are on the LAN / AP; Tailscale itself can be
  used to reach the web UI once up (Tailscale IP:80) -- that is presumably the motivation.
- DNS: see 5.1 (`resolv.conf` -> `/tmp/resolv.conf`, systemd-resolved disabled, NM dispatcher
  rewrites DNS on DHCP events). `--accept-dns=false` avoids the conflict; if MagicDNS is
  desired, the NM dispatcher script (`NM_DISPATCHER_SCRIPT` in readonly.rs lines ~917-940)
  or tailscale's `--accept-dns` needs coordination (e.g. prepend `100.100.100.100`).

### 5.6 Hostname handling

- `SENTRYUSB_HOSTNAME` is the Pi's system/DNS/mDNS name: applied at save time once setup is
  finished (`setup.rs::hostname_to_apply` 275-297; validation `system::is_valid_hostname`
  lines 23-28; Settings row `ConnectionRows.tsx::HostnameRow` lines 90-125; `meta.ts` marks it
  `live` line 143); during setup `system::configure_hostname` applies it (`env.get(...,
  "sentryusb")`, lines 13-19). Tests in `setup.rs` 1410-1425.
- Tailscale has its own node name (`tailscale up --hostname`). Keep `TAILSCALE_HOSTNAME`
  separate; default to `SENTRYUSB_HOSTNAME` if empty at the time `tailscale up` is invoked
  (and re-apply when `SENTRYUSB_HOSTNAME` changes, since `apply_saved_hostname` runs on save --
  if Tailscale hostname follows the system name, you may need to call `tailscale set
  --hostname=...` there). Validate with the same DNS-label rule (Tailscale lowercases and may
  append `-1` on collision; it rejects invalid names).
- Wizard `AdvancedStep`/`NetworkStep` already validate `SENTRYUSB_HOSTNAME`? It does not
  (no client-side hostname validation in `networkError`; backend `apply_saved_hostname` skips
  invalid names). For `TAILSCALE_HOSTNAME`, validate client-side to avoid confusing failures.

### 5.7 Localization and accessibility

- No i18n/localization framework: all UI strings are inline English (e.g. `SetupWizard.tsx`,
  step files). Keep Tailscale copy plain English in the same style; no translation files to
  update.
- Accessibility conventions to follow:
  - step header announces changes: `aria-live="polite"` (`SetupWizard.tsx` line 383);
    stepper buttons have `aria-label="Step N: Title"` and `aria-current="step"` (388-395);
  - errors: `role="alert"` (`SetupWizard.tsx` 476, `RowError` component in
    `SettingsRows.tsx` lines 221-224, `DeviceSetupWizard.tsx` line 41);
  - inputs: `aria-label` on every control that lacks a `<label htmlFor>` (e.g.
    `ConnectionRows.tsx` 117, `HotspotRows.tsx` 31-41), `aria-invalid` on invalid inputs
    (`controls.tsx` line 41), `SecretInput` show/hide button has `aria-label`/`aria-pressed`;
  - switches: `RowSwitch` (`SettingsRows.tsx` 246-257) is `input type=checkbox role=switch
    aria-label=...`; the row's visible label is not programmatically tied to it, hence the
    required `label` prop -- keep it matching the row label;
  - status regions: `role="region" aria-label=...` (`PendingBar.tsx` 21, 38, 51), `aria-live`
    for async button status (`SendTestButton.tsx` line 23, `ArchiveNowButton.tsx` line 30);
  - tests assert `role="alert"`, `input[role="switch"][aria-label="..."]`, button textContent.

---

## 6. File-by-file change checklist (suggested)

Rust:
- `crates/config/src/lib.rs` -- Tailscale constants + validate/parse helpers (+ tests).
- `crates/setup/src/tailscale.rs` (new) + `crates/setup/src/lib.rs` (`pub mod tailscale;`).
- `crates/setup/src/runner.rs` -- call `tailscale::configure_tailscale(&env, &emitter).await?`
  after `configure_avahi`/`configure_ssh`, before `make_readonly`.
- `crates/setup/src/readonly.rs` -- if state bind is placed here (prefer in the Tailscale phase
  for already-read-only installs); at minimum coordinate the `/mutable/.tailscale` bind with
  the Tailscale phase.
- `crates/api/src/tailscale.rs` (new) + `crates/api/src/lib.rs` (`pub mod tailscale;`) +
  `crates/api/src/router.rs` routes (`/api/system/tailscale/status`, action endpoints, maybe
  `/api/setup/test-tailscale`).
- `crates/api/src/setup.rs` -- if adding a live-apply hook after `write_file` (like
  `reload_setting` line 246) or a test endpoint; tests for validators.
- `web/...` (listed in 3.2 D-E and 4.4).
- Docs: `pi-gen-sources/00-sentryusb-tweaks/files/sentryusb.conf.sample`, `install-pi.sh`
  (if sample embedded), `docs/`/`wiki/` if there is a setup/feature doc (check `wiki/`).

---

## 7. Quick answers to the five questions

1. **Config keys**: untyped `KEY -> value` exports in `sentryusb.conf` (`/root/sentryusb.conf`,
   fallback boot partition); parsed/written in `crates/config/src/lib.rs` (`parse_file` 160-176,
   `write_file` 181-265, atomic tmp+fsync+rename, key = shell identifier, values quote/escape,
   no newlines). Validation is per-feature (`crates/config` validators, setup `ConfigError`s,
   web `validation.ts`, `SETTINGS_META`). Read back via `GET /api/setup/config` (`setup.rs`
   189-218, returns `{key:{value,active}}` including secrets), into wizard `formData`
   (`DeviceSetupWizard`/`wizardStart`) and Settings `configDraft` store.

2. **Wizard**: static 11-step list (`SetupWizard.tsx` 48-62), conditional blocks inside steps
   only; flat `SetupFormData` string map with `_`-prefixed UI keys; `buildConfigBody`
   (`requestBody.ts` 26-53) -> `POST /api/setup/preflight` -> `PUT /api/setup/config` -> prefs
   -> `POST /api/setup/run` (or `/run-on-restart`) (`apply.ts` 54-108). Backend `spawn_setup`
   (`setup.rs` 328-411) runs `runner::run_full_setup` (sequential phases in `runner.rs`
   77-360, idempotent, `begin_phase` only on work), emits WS `setup_status`/`setup_progress`/
   `setup_phase`/`setup` (hub in `crates/ws`) and persists phases/log; UI `useSetupMonitor`,
   `SetupRunScreen`, `SetupProgress`. Errors are `ConfigError` (halts auto-resume) vs
   transient; mid-flow reboots leave STARTED for `auto_resume_setup` on boot
   (`setup.rs` 133-152); run ends with a 5 s auto-reboot; re-runs skip partitions when
   `already_finished`; "apply at next restart" uses `/mutable/sentryusb-apply-on-restart`.

3. **Pattern**: per-feature key constants + small Rust module + phase (archive/AP/BLE) or
   live toggle hooked after `PUT /api/setup/config` (Home Assistant `reload_setting`;
   hostname `apply_saved_hostname`; kernel settings). Settings meta chooses staged (`setup`,
   restart) vs immediate (`live`). Cleanest Tailscale: config validation helpers +
   `crates/setup/src/tailscale.rs` phase (install/enable/enrol, before `make_readonly`) +
   runtime status/action API with WS progress (BLE/mount-helper pattern) + wizard section in
   `NetworkStep` + `SettingsGroup` in `NetworkArea` with `meta.ts`/rows entries and a status
   card. Initial wizard path vs finished path share the same `SetupWizard`/`applySetup` and
   Settings `configDraft`/`useApplyFlow` machinery; `DeviceSetupWizard` seeds the wizard from
   saved config for re-runs.

4. **UI location**: wizard -- `NetworkStep.tsx` section after Hostname (conditional like AP
   lines 114-188), not a new step (index/count coupling in `validation.ts`, `areas.ts`,
   `privacy.test.tsx`); Settings -- `NetworkArea.tsx` new `SettingsGroup title="Tailscale"`
   with rows in `HotspotRows`/`ConnectionRows` style, search entries in `network.rows.ts`,
   metadata in `meta.ts` (`secret: true` for auth key), status card polling
   `/api/system/tailscale/status`; secrets through `SecretInput`, `ReviewStep.sensitiveKeys`,
   `WelcomeStep.maskValue`, no logging of keys. Tests: `tailscale.test.tsx`,
   `setup.test.ts`, `settings.test.ts`, `networkIntegrations.test.tsx`, Rust unit tests.

5. **Constraints**: read-only root (`/mutable` for state; fstab bind + dirs before ro; root
   must not be relocked until reboot after apt replacements; `resolv.conf`/DNS hook conflict ->
   consider `--accept-dns=false`; `/dev/net/tun`); no central key allowlist but manual web
   lists; setup reboots at dwc2/root-shrink/cmdline and final reboot; `apt` via `apt_install`
   with retry, `apt-mark manual` to survive `make_readonly`'s autoremove, Tailscale not in base
   repo; network required for enrol (offline re-runs tolerated for `already_finished` only);
   `SENTRYUSB_HOSTNAME` is system/mDNS name, keep `TAILSCALE_HOSTNAME` separate; no i18n, follow
   existing a11y patterns (`aria-live`, `role="alert"`, `role="switch"`, `aria-label`,
   `aria-invalid`).
