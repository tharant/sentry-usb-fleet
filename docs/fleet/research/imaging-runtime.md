# Imaging, first boot, install/update, and runtime environment — research for Tailscale integration

Repository: `/home/jlambert/development/personal/sentry-usb-fleet` (fork of
`Sentry-Six/Sentry-USB-Rusty`), inspected at commit `9b1a3f9` (read-only).
External Tailscale/Headscale facts were checked against vendor documentation in
December 2026 and are flagged where the installed version must be verified on
a real Pi.

This document describes how the OS image is built, how setup and updates
work, how services/privileges/configuration are handled, and which Tailscale
constraints follow from the actual code. It ends with a concrete component
placement and test strategy.

---

## 1. Image build and root filesystem layout

### 1.1 Base image and build pipeline

`image/build-image.sh` builds the SD-card image for Raspberry Pi Imager:

- **Base OS**: the newest official **Raspberry Pi OS Lite (64-bit)** entry
  from Raspberry Pi's Imager OS list (`https://downloads.raspberrypi.com/os_list_imagingutility_v4.json`),
  resolved by `image/imager.py` (`BASE_NAME = 'Raspberry Pi OS Lite (64-bit)'`).
  The base URL/SHA/date are read dynamically, so the base tracks Raspberry Pi's
  current release. Current repo references (`readonly.rs` rpi-swap/Trixie
  comments, `image.yml` e2fsprogs comment) indicate **Debian Trixie**; Bookworm
  paths are still handled everywhere (`/boot/firmware` preferred, `/boot` legacy).
  The image is arm64 only (manifest `architecture: "armv8"`); armv7 builds of
  the app exist as a legacy path (`build.sh armv7`, Pi 3A+ 32-bit).
- **Build steps** (`image/build-image.sh`):
  1. Download and SHA-verify base `.img.xz`.
  2. Grow root partition by 2048 MB (`sfdisk`, `resize2fs`) so install fits.
  3. Mount root and boot (`/boot/firmware`), bind `/dev`, `/dev/pts`, proc, sys.
  4. Save `machine-id`, dbus machine-id, SSH host keys, `resolv.conf`; install
     `policy-rc.d` returning 101 so package scripts cannot start services.
  5. In chroot: `apt-get update`, `apt-get full-upgrade`, install the
     preinstalled package list, then run `install-pi.sh` with
     `SENTRYUSB_IMAGE_BUILD=1 SENTRYUSB_RELEASE_TAG=<tag> REPO=...`.
  6. Write `/etc/sentryusb-image` (`SENTRYUSB_IMAGE_VERSION`, `_BASE`, `_BUILT`),
     clean apt/logs/tmp, restore machine-id/dbus id/SSH host keys/resolv.conf.
  7. Shrink root (`resize2fs -M` + 300 MB headroom, `zerofree`), resize the
     partition table, verify disk ID and root start unchanged (so
     `root=PARTUUID` still matches), compress with xz, write `.sha256`.
  8. Emit the `.rpi-imager-manifest` and `sentryusb-imager-os-list.json` with
     `init_format` and device tags copied from the base entry. `capabilities:
     ["user_required"]` makes Imager ask for a user.
- **Preinstalled packages** (`PACKAGES` in `build-image.sh`): `autofs
  avahi-daemon bluez curl dos2unix dosfstools ethtool exfatprogs fdisk iw jq
  net-tools netcat-openbsd ntpsec-ntpdig parted pi-bluetooth python3-dbus
  python3-gi rfkill rsync util-linux wireless-tools xfsprogs zip`.
  `dnsmasq`/`hostapd` are deliberately absent. `tailscale` is not present.
  Note `iptables`/`nftables` are also not in this list.
- **What the image actually contains**: `install-pi.sh` is run inside the
  image chroot at build time, downloading the GitHub release binaries/scripts
  of `<tag>`. So the image already has `/opt/sentryusb/sentryusb-*` (per-CPU
  variants), `/opt/sentryusb/version`, the picker, BLE daemon, gadget shims,
  `envsetup.sh`, runtime-patches helper, `sentryusb.service` enabled,
  `/root/sentryusb.conf` sample, `/sentryusb/WIFI_ENABLED`, and mDNS/Avahi.
- **First boot is left as Pi OS ships** (`SENTRYUSB_IMAGE_BUILD=1`): the
  installer does not change the hostname, does not strip Pi OS auto-expand
  tokens, does not run the picker, and does not start services. Imager's
  Wi-Fi/user/hostname/SSH settings therefore apply on the user's card; each
  card gets its own machine-id/SSH keys. The SentryUSB setup wizard runs
  later, initiated by the user, not by the image.
- `image/build-image.sh` requires root, Linux, an arm64 host or qemu-user
  binfmt for aarch64, and tools `chroot curl dumpe2fs e2fsck losetup python3
  resize2fs sfdisk truncate xz zerofree`.
- `.github/workflows/image.yml` runs on `ubuntu-24.04-arm`, uses the release
  tag's own `install-pi.sh` if it supports `SENTRYUSB_IMAGE_BUILD` (otherwise
  the current checkout's), and can attach the image to a release. Automatic
  builds are gated by repo variable `SENTRYUSB_SD_IMAGE=auto`.
- `pi-gen-sources/` is now only a compatibility path: the picker and the
  sample config are still fetched from there by installers/updaters. The old
  pi-gen build is retired (`pi-gen-sources/Readme.md`).

### 1.2 Root filesystem layout after setup

| Path | Source / contents | Writable at runtime? |
|---|---|---|
| `/` (ext4, partition 2) | Pi OS root, `/opt/sentryusb`, `/root`, `/etc`, `/usr`, `/mutable` and `/backingfiles` mount points | **no** after setup (`ro` in fstab + cmdline.txt) |
| `/boot/firmware` (vfat, partition 1) | Pi OS boot: `config.txt`, `cmdline.txt`, `sentryusb.conf` optionally, setup markers/log | **no**; temporarily remounted rw by setup/updater/WritableRoot |
| `/sentryusb` | symlink to `/boot/firmware` (or `/boot`) | follows boot |
| `backingfiles` partition (XFS, reflink=1) | SD: created by setup as the large partition after root (leaves 300 MiB for mutable); on `DATA_DRIVE` installs: partition 2 of that drive | **yes**, mounted `/backingfiles` |
| `/backingfiles` | `cam_disk.bin`, `music_disk.bin`, `lightshow_disk.bin`, `boombox_disk.bin` (FAT32/exFAT images), `snapshots/`, `apt/` (apt lists/cache for system package UI), drive DB | yes |
| `mutable` partition (ext4, small ~300 MiB on SD) | setup-created, label `mutable` | **yes**, mounted `/mutable` |
| `/mutable` | runtime state: `TeslaCam/` symlink tree, `sentryusb_away_mode.json`, `sentryusb-apply-on-restart`, preferences `.sentryusb_preferences.json`, backups, `system-packages/state.json`, `wifi-firmware/`, update attempts (`sentryusb-updates/`), `.bluetooth`, `.sentryusb`, `configs/`, `var/lib/NetworkManager` backup, etc. | yes |
| `/var/www/html` | on root; `TeslaCam` is a bind mount from `/mutable/TeslaCam` (fstab, written by `teslacam_mount.rs`); `fs` is an autofs mount to `/backingfiles/{music,lightshow,boombox}_disk.bin`; static web UI is **embedded in the binary** (`crates/sentryusb/src/embed.rs`), not served from disk | dirs on ro root |
| `/tmp`, `/var/log`, `/var/tmp`, `/var/spool`, `/var/lib/NetworkManager`, `/var/lib/dhcp`, `/var/lib/dhcpcd`, `/var/lib/ntp`, `/var/lib/systemd/rfkill` | tmpfs entries in `/etc/fstab` (`readonly.rs::update_fstab`) | yes (volatile) |
| `/var/lib/bluetooth` | bind mount from `/mutable/.bluetooth` | yes |
| `/root/.sentryusb` | bind mount from `/mutable/.sentryusb` (mode 0700) for runtime credentials (cloud/notifications) | yes |
| `/run` | tmpfs; used for locks (`/run/sentryusb-rootfs.*`, `/run/sentryusb-filesystem-change.lock`) | yes |

Important runtime directories:
- `/root/bin`: runtime shell scripts (`archiveloop`, `remountfs_rw`,
  `mountoptsforimage`, `envsetup.sh`, `sentryusb-ble.py`, `sentryusb-tesla-telemetry`
  symlink, `sentryusb-ble-action` symlink, etc.).
- `/usr/local/bin`: `sentryusb-pick-binary`, `sentryusb-apply-runtime-patches`,
  `select-ble-adv-mode.sh`, `sentryusb-ble-adv.sh`, `sentryusb-ap-resurrect`.
- `/usr/local/share/sentryusb/ble-native-manifest`.
- `/opt/sentryusb`: per-CPU binaries `sentryusb-linux-arm64-{a53,a72,a76}`,
  `sentryusb-tesla-telemetry-*`, `sentryusb-ble-action-*`, `sentryusb-current`
  symlink, `sentryusb` back-compat symlink, `version`, `active-variant`,
  `.migrated-<version>` marker, update staging.
- `/etc/systemd/system` unit files and drop-ins; `/lib/systemd/system` for
  written units (`sentryusb-archive.service`, `sentryusb-hwclock.service`).
- `/etc/NetworkManager/system-connections/SENTRYUSB_AP.nmconnection` (AP
  profile, 0600, `autoconnect=false`; Away Mode brings it up).
- `/etc/NetworkManager/conf.d/sentryusb-dns.conf` (`dns=none`), dispatcher
  `/etc/NetworkManager/dispatcher.d/50-write-resolv-conf`, and
  `/etc/resolv.conf -> /tmp/resolv.conf`.

### 1.3 Read-only root mechanics

Converted by `crates/setup/src/readonly.rs::make_readonly` (port of
`setup/pi/make-root-fs-readonly.sh`), called near the end of the setup runner:

- Appends `fsck.mode=auto noswap ro` to `cmdline.txt`, removes `fastboot`.
- Adds `,ro` to `/`, `/boot`, `/boot/firmware` fstab entries; adds tmpfs entries
  for volatile directories; installs bind-mount fstab entries for
  `/mutable/.bluetooth -> /var/lib/bluetooth` and
  `/mutable/.sentryusb -> /root/.sentryusb` with
  `bind,nofail,x-systemd.requires-mounts-for=/mutable,...`.
- Disables `apt-daily*.timer`, `man-db.timer`, `dpkg-db-backup.timer`,
  `e2scrub_all.timer`; removes `triggerhappy`, `logrotate`, `dphys-swapfile`;
  replaces rsyslog with `busybox-syslogd` and installs `ntp`; marks networking
  packages manual so autoremove cannot kill Wi-Fi.
- Moves `fake-hwclock.data`, `/etc/resolv.conf`, NetworkManager connection
  profiles, BlueZ bonds, `/root/.sentryusb` to `/mutable` or tmpxfs patterns as
  above.
- Disables `systemd-resolved`; configures NM `dns=none` plus hooks
  (NetworkManager dispatcher, dhcpcd hook, dhclient hook) that rewrite
  `/tmp/resolv.conf` with DHCP DNS; seeds `nameserver 1.1.1.1` via tmpfiles.d.
- Disables OS swap (`rpi-swap` drop-in: `Mechanism=none`, or `Mechanism=zram` on
  <=1.2 GB RAM boards), removes old `/var/swap`, masks unused boot services
  (`systemd-binfmt.service`, `rpi-eeprom-update.service`), disables cloud-init
  after its first boot finishes.
- Early-returns if root is already read-only and `cmdline.txt` has `ro`
  (`already_readonly`), so re-running setup does not redo destructive work.

Runtime writes to root/boot are coordinated by
`crates/config/src/rootfs.rs::WritableRoot`: it takes two `flock`s under `/run`
(`.lock`, shared `.holders`), records what was read-only (`.state`), remounts
rw, and the last holder puts back the exact prior state. Used by settings
writes (`setup.rs::save_setup_config`, hostname), OTA updater, system-packages
install, setup run, startup migration, `sentryusb writable-root`, etc.
`remountfs_rw` (shell) remains as an unguarded legacy helper used by BLE PIN
save and startup migration; avoid it for new code.

`make_readonly` runs before optional `UPGRADE_PACKAGES` and before the final
`SENTRYUSB_SETUP_FINISHED` marker write, so all new system provisioning that
writes `/etc`, `/usr`, systemd unit enablement, etc. must happen **before**
`make_readonly` in the setup order, or at runtime under `WritableRoot`.

### 1.4 Web assets and release binaries

- Web UI is built by `web` (`npm run build`), copied to
  `crates/sentryusb/static/` by `build.sh`, optionally pre-compressed to
  `.gz`/`.br`, and embedded at compile time (`crates/sentryusb/src/embed.rs`).
  There is no nginx; `sentryusb.service` explicitly stops/disables nginx.
- Release assets per CPU suffix: `sentryusb-<suffix>`,
  `sentryusb-tesla-telemetry-<suffix>`, `sentryusb-ble-action-<suffix>`.
  Suffixes: `linux-arm64-a53`, `linux-arm64-a72`, `linux-arm64-a76`,
  `linux-armv7`, `linux-amd64` (dev/native). `sentryusb-pick-binary` runs as
  `ExecStartPre` every start and symlinks the best variant to
  `sentryusb-current`, recording the detected variant in
  `/opt/sentryusb/active-variant`.
- `install-pi.sh` (aarch64) downloads all three arm64 suffixes for each
  component (9 assets); armv7 downloads one set. This is why first install from
  the one-liner is network-heavy; the SD image already embeds them.

---

## 2. Install and update paths

There are four ways code/config reaches a device:

### 2.1 `install-pi.sh` (fresh host or SD image chroot)

- Runs as root, strict `set -Eeuo pipefail`.
- Ensures root/boot writable (respects pre-existing read-only install via
  `remountfs_rw` or `mount -o remount,rw`); warns to reboot on exit if it had
  to unlock a read-only install.
- Creates `/sentryusb` symlink; detects userspace arch via
  `dpkg --print-architecture` falling back to `uname -m`; rejects armel/armv6.
- Resolves release tag: `SENTRYUSB_RELEASE_TAG`, else GitHub API
  `releases/latest`, else redirect URL. Downloads each asset with 5 attempts,
  staging as `.<name>.new` in `/opt/sentryusb`, `chmod +x`, then `mv` (same
  filesystem, atomic). Writes `/opt/sentryusb/version`.
- Installs scripts from `raw.githubusercontent.com/<repo>/<SOURCE_REF>/...`
  where `SOURCE_REF="${RELEASE_TAG:-main}"` (release installs never mix scripts
  from moving `main`; local-binary development installs follow `main`).
- Installs `sentryusb.service` (enabled; in image build not started and
  `daemon-reload` skipped), BLE daemon + unit + D-Bus policy + apt deps
  (`python3-dbus python3-gi bluez`), gadget curl shims, XFS repair tool cache
  preparation (`timeout 240`), `envsetup.sh`, `remountfs_rw` stub, root
  `.bashrc` tip, `sentryusb-apply-runtime-patches` (and runs it once),
  `sentryusb-ap-resurrect` service, Rock 4C+ special-casing (rfkill/dtc/dwc3
  overlay/BT firmware/SSH), BLE advertising selector/helper units, sample
  config `/root/sentryusb.conf` (download, offline fallback), `/sentryusb/WIFI_ENABLED`,
  hostname `sentryusb` + `/etc/hosts` (skipped for image build), Avahi install
  and IPv4-only config, and disables Pi OS auto-expand (non-image build).
- Failure behavior: asset downloads retry 5x and abort on failure; most
  optional pieces (`xfs` tool, patches, BLE helper, sample config, avahi
  script) warn and continue. Network required: GitHub release API/redirects,
  `github.com` release downloads, `raw.githubusercontent.com`, apt for BLE deps
  and avahi. It has a `SENTRYUSB_IMAGE_BUILD=1` mode used by the image builder
  that skips service start, picker run, hostname change, and cmdline stripping.

### 2.2 Setup runner (`crates/setup`, replaces legacy `setup/pi/setup-sentryusb`)

`crates/api/src/setup.rs` starts `sentryusb_setup::runner::run_full_setup` in a
background tokio task; the web wizard saves config via `PUT /api/setup/config`
and calls `POST /api/setup/run` (or `POST /api/setup/run-on-restart`, which
leaves `/mutable/sentryusb-apply-on-restart` for `auto_resume_setup` at next
start). The runner is idempotent and resumable across required reboots using
markers on `/sentryusb`:

- `SENTRYUSB_SETUP_STARTED`, `SENTRYUSB_SETUP_FINISHED`,
  `SENTRYUSB_SETUP_ERROR` (JSON `{kind: "config"|"transient", message}`),
  `setup-phases.jsonl` (UI phase ledger), `sentryusb-setup.log`,
  `last-data-drive`.
- `auto_resume_setup` resumes only if started && !finished && failure is not
  `config`. A config error is left for explicit retry. `get_setup_status`
  returns `setup_finished`, `setup_running`, `apply_on_restart`, `boot_id`,
  and optional error.
- Order (`runner.rs`): ensure boot rw → detect env (`env.rs`: Pi model, boot/
  cmdline/config paths, disk, config map with legacy-key migration) → early
  verify (hardware, XFS reflink support, required config `CAM_SIZE` etc.) →
  WiFi regulatory US → disable OS auto-expand → dwc2 overlay (reboots if
  changed) → verify UDC → root shrink (initramfs resize, bounded attempts,
  reboots) → verify disk space → hostname + timezone (geo-IP for `auto`;
  network required for auto tz) → `apt-get update` (3 retries; skipped if apt
  lists touched within 6h; **fails setup on a first run without internet**) →
  cmdline modules `dwc2,g_ether` (reboot if changed) → required packages
  (`install_required_packages`: binaries `dos2unix parted fdisk curl rsync
  setsid jq ntpdig nc` mapped to packages; via `apt_install`) → runtime scripts
  (`scripts.rs` embeds `run/*`) → UAS quirks → partitioning (SD or external
  `DATA_DRIVE`; skip if already finished & same drive) → mount partitions →
  disk images → fstab image entries / drive dirs → archive config →
  Samba → WiFi AP (only if `AP_SSID` + valid `AP_PASS`; deconfigures when SSID
  unset) → SSH hardening → Avahi → automount (autofs) → TeslaCam web mount
  (apt networking tools, nginx stop/disable, fstab bind) → RTC → Tesla BLE
  config → disable OS swap / remove swap file → disable unused boot services →
  **`make_readonly`** → optional `UPGRADE_PACKAGES` (`apt-get upgrade`, 600s) →
  write `last-data-drive`, ensure boot rw, clear STARTED/ERROR, write FINISHED,
  reboot in 5 s.
- Network requirements: apt mirrors for package phases; `sentryusb.com` for
  timezone auto; archive test calls happen from wizard endpoints, not
  necessarily during setup. Offline behavior after setup finished: `apt-get
  update` failure is tolerated and the run continues so a queued "apply on
  restart" in the car doesn't brick; a new package it actually needs still
  fails.
- apt helper: `crates/setup/src/apt.rs::apt_install` runs
  `apt-get -y install <pkgs>` with timeout; on failure it logs "Refreshing
  package index and retrying...", runs `apt-get update` (300 s), and retries
  once. `update_package_index` uses 3 attempts + `--allow-releaseinfo-change`.
  `DEBIAN_FRONTEND` is not set in `apt.rs`; callers like `samba` set it
  manually. Runtime package installs (`setup.rs::ensure_mount_helper`) add
  `-o DPkg::Lock::Timeout=180 install -y --no-install-recommends`, under
  `WritableRoot`, 240 s timeout.
- Package upgrade UI (`crates/api/src/system_packages.rs`): apt lists/cache
  redirected to `/backingfiles/apt`, state and log under
  `/mutable/system-packages/`; check uses `apt-get -s --with-new-pkgs upgrade`
  (5 min); install runs `dpkg --configure -a`, then `apt-get -y --with-new-pkgs
  ... upgrade` (40 min), holds boot packages (kernel/firmware/bootloader
  prefixes, `bluez-firmware`, `wireless-regdb`) unless `include_boot`; ends
  `restart_needed` and expects a reboot; removes old versioned kernels; holds
  `WritableRoot` for the install. `apt_available()` requires `/usr/bin/apt-get`
  and `/backingfiles`.
- Rollback/markers: setup has no file-level rollback; it relies on idempotent
  phase checks, `RESIZE_RESULT`/`RESIZE_ATTEMPTED`/`RESIZE_ATTEMPTS` markers,
  refusal to repartition if FINISHED exists, and a failure state persisted for
  UI. `system_packages` treats an interrupted install as `failed` and tells the
  user to install again (which starts with `dpkg --configure -a`). Wi-Fi
  firmware installer (`wifi_firmware.rs`) is the model for a survivable,
  detached, state-persisted runtime install with backup/rollback and
  `dpkg-divert`.

### 2.3 In-app OTA (`crates/api/src/update.rs`, `update_file.rs`, `auto_update*`)

- Version tracked in `/opt/sentryusb/version` (fallback
  `/root/.sentryusb_version`). Update check hits
  `https://api.github.com/repos/<owner>/Sentry-USB-Rusty/releases?per_page=20`
  and caches in `/tmp/sentryusb-update-check.json`.
- Install (`update.rs::install`): resolves suffix from `active-variant` or
  picker; looks up release; probes main asset reachability over GitHub; acquires
  `WritableRoot`; downloads `sentryusb-<suffix>` into
  `/opt/sentryusb/.sentryusb-update.new`, `chmod +x`, runs `--help` (15 s) to
  verify executable; moves atomically to `/opt/sentryusb/sentryusb-<suffix>`
  (or legacy `sentryusb`); refreshes bundled archive scripts via
  `sentryusb refresh-archive-scripts`; optionally installs telemetry sampler
  and BLE-action binaries + `/root/bin` symlinks; writes release tag to
  `/opt/sentryusb/version`; downloads `setup/pi/apply-runtime-patches.sh` from
  the release tag (`raw.githubusercontent.com`), validates `chmod +x` +
  `bash -n`, atomically replaces `/usr/local/bin/sentryusb-apply-runtime-patches`,
  runs it (30 s); reports warnings over WS; then reboots.
- `update_file.rs` (Install from file): uploads a zip to `/backingfiles`
  staging (or `/mutable` fallback), manifest format 1 with version, board
  programs, optional `source.tar.gz`; strict validation (sizes, sha256,
  safe names, no symlinks/path traversal, entry count); keeps source tar for
  migration; same install path (`Origin::File`). Limits 512 MB zip, 256 MB
  per program, 32 MB source, 64 entries, 24 h stale cleanup; refuses while
  upload/install running.
- Automatic stable updates (`auto_update.rs`, `auto_update_install.rs`):
  triggered by `POST /api/system/after-archive` from archiveloop only after a
  successful non-empty archive cycle with reachability/car-parked checks;
  downloads components to `/opt/sentryusb/stage-<id>/`, verifies SHA256 and
  ELF arch, writes a crash-durable attempt receipt in
  `/mutable/sentryusb-updates/attempt.json`, arms a shutdown receipt (systemd
  run unit), reboots, and verifies on next boot (binary SHA, boot id, migration
  success). Never auto-replays a failed/interrupted attempt.
- Startup migration (`crates/sentryusb/src/migrate.rs`): on first boot per
  installed version (marker `/opt/sentryusb/.migrated-<version>`), downloads
  the release tarball (or uses kept `source.tar.gz`) and updates
  `/root/bin/*`, archive scripts, `setup-sentryusb`, `envsetup.sh`,
  `sentryusb-ble.py`, BLE unit, apt deps, Avahi service, etc.; runs under
  `WritableRoot::hold_without_unlocking`; retries transient failures 3x;
  re-applies runtime patches afterwards; also refreshes tzdata and XFS tool
  cache (background).
- Runtime patches (`setup/pi/apply-runtime-patches.sh`) are the hook for
  install-time modifications that must survive OTA updates. Every patch is
  idempotent and detection-gated; the script is run by `install-pi.sh` and
  after every OTA binary swap; must complete within the updater's 30 s
  timeout. It currently handles BLE fixes, archive script refresh,
  status-led drop-in, inode reserve cap, fstab bind `nofail`, watchdog/BFQ,
  WiFi rfkill, rclone migration, snapshot eviction, `MALLOC_ARENA_MAX=2`,
  WiFi powersave off, swap off, archive service shutdown, boot services off,
  etc. If a Tailscale install-time artifact is added (e.g. a unit drop-in),
  this is the place for an OTA-surviving patch, but **only** if the
  prerequisite binary exists; do not download/install tailscale from this
  script because of the 30 s timeout.
- Update network needs: GitHub API + release downloads + raw GitHub for
  runtime patches (unless update file carries source). Offline: install fails
  before remounting if main asset probe fails; update file flow uses local
  source.

### 2.4 Shell setup (`setup/pi/setup-sentryusb`, `configure.sh`) and generic installer

- `setup/pi/setup-sentryusb` is the legacy bash setup path (still installed as
  `/root/bin/setup-sentryusb` and mirrored by `configure.sh`); the Rust runner
  replaced it for the wizard, but many scripts remain and some legacy unit
  text is duplicated in `configure.sh` (tests assert the archive unit matches
  between `crates/setup/src/system.rs`, `setup/pi/configure.sh`, and
  `apply-runtime-patches.sh`).
- `setup/generic/install.sh` is for non-Pi/DietPi-like hosts: creates
  `/sentryusb` symlink, shrinks root via initramfs if needed, seeds sample
  config on `/sentryusb`, and writes `/etc/rc.local` that curls the setup
  script. Not used by the Pi image or `install-pi.sh`.
- Headless/offline: there is no supported offline setup; first setup needs
  internet for apt (`update_package_index` fails if not already finished).
  The image build preinstalls most tools to reduce first-boot downloads.

---

## 3. First boot and setup flow (before and during the web wizard)

### 3.1 Boot sequence on a fresh image card

1. Pi OS boots from `/boot/firmware`; Imager settings (`init_format` /
   cloud-init) apply Wi-Fi credentials, user, hostname, SSH enablement on the
   card's first boot; root grows to fill the card (Pi OS auto-expand).
   `readonly.rs` notes cloud-init applies these and is disabled only once its
   `instance/boot-finished` exists.
2. `sentryusb.service` is enabled and starts automatically. Unit:
   `After=mutable.mount backingfiles.mount`, `Wants=` those mounts (so missing
   partitions do not prevent start), `Conflicts=nginx.service`,
   `ExecStartPre=... stop/disable nginx`, `ExecStartPre=pick-binary`,
   `ExecStart=/opt/sentryusb/sentryusb-current --port 80`, `Restart=always`
   5 s, `Environment=RUST_LOG=info`, `MALLOC_ARENA_MAX=2`, logs to journal.
   No `User=` → runs as root. On a fresh card `backingfiles`/`mutable` do not
   exist yet, so the server starts without them; the DB open failure path
   (`main.rs`) would normally enter degraded mode, but for a fresh card
   `/backingfiles` is absent until setup runs; wizard is served before setup
   finishes because setup status is not started/finished.
3. `sentryusb` binary starts as root, binds `[::]:80` (IPv6 unspecified,
   dual-stack), serves embedded SPA. It does **not** run the first setup
   automatically: `auto_resume_setup` only starts a run if
   `SENTRYUSB_SETUP_STARTED` exists without FINISHED, or if
   `/mutable/sentryusb-apply-on-restart` exists. No STARTED marker exists on
   a fresh image.
4. `install-pi.sh` already installed Avahi and `sentryusb.service`; it set
   `/sentryusb/WIFI_ENABLED` (marker only) and created `/root/sentryusb.conf`
   from the sample. In the image build it skipped hostname setting, so before
   setup the Pi's name is whatever Imager set (Imager default
   `raspberrypi`; manifest text says finish at `http://sentryusb.local`, so
   users are expected to set the hostname to `sentryusb` in Imager or the
   wizard later sets `SENTRYUSB_HOSTNAME` default `sentryusb` during setup).
   After setup, `configure_hostname` sets `/etc/hostname`, `/etc/hosts`,
   `/etc/hostname` and restarts Avahi; `apply_hostname` can also be called at
   runtime under `WritableRoot` when hostname is saved in settings.
5. Web auth: `init_auth` reads `WEB_USERNAME`/`WEB_PASSWORD` from active
   config. If either is blank, auth is disabled (`auth_required() == false`)
   and everything is open. Fresh sample config has neither set, so the device
   is open on the LAN until the user sets a password in the wizard/settings.
   If both set, login cookie `sentryusb_session` (24 h TTL, sessions persisted
   in `/mutable/.sentryusb-sessions.json` 0600, login rate limit 5 fails/5 min).
   `auth_middleware` exempts loopback (`127.0.0.1`/`::1`), `/api/status`,
   `/api/health`, `/api/setup/status`, `/api/auth/{login,logout,check}`, and
   all `/api/setup/*` + `/api/logs/setup` until setup is finished. **Important
   comment at `auth.rs:366-373`: anything that relays remote requests to
   loopback (a tunnel or reverse proxy) must enforce login itself or the
   loopback bypass becomes an open door** (BLE bridge does this; Tailscale
   Serve/Funnel would be such a relay).
6. SSH: setup's `configure_ssh` sets `PermitRootLogin prohibit-password`,
   `UsePAM yes`, removes legacy password-lockout lines; user password access
   stays. SSH keys live at `/root/.ssh` (backup includes private keys).
7. Hostname/mDNS: Avahi service XML `_sentryusb._tcp` + `_http._tcp` with
   machine-id suffix; Avahi config forced IPv4-only (`use-ipv6=no`,
   `publish-aaaa-on-ipv4=no`, `publish-workstation=no`).
8. Time: setup's legacy `curlwrapper` retried with `sntp -S time.google.com
   || ntpdig -S time.google.com` before retrying; runtime `ntp` is installed
   during `make_readonly`; fake-hwclock state on `/mutable`; optional Pi 5 RTC
   / DS3231 configured (`sentryusb-hwclock.service`). The Rust setup does
   `update_package_index` without explicit clock sync; TLS/apt on a freshly
   powered Pi without RTC can fail until NTP catches up. Any Tailscale TLS
   connection has the same dependency; tailscaled retries and should be
   treated as asynchronous.
9. Network/AP: setup's `configure_ap` (and `configure-ap.sh`) only installs the
   `SENTRYUSB_AP` profile (NetworkManager keyfile, `autoconnect=false`,
   `method=shared`, no gateway/DNS options for clients) or legacy
   hostapd/dnsmasq/ifupdown; **Away Mode owns bringing the AP up** via
   `/mutable/sentryusb_away_mode.json` and a dispatcher script (or
   `/usr/local/bin/sentryusb-ap-resurrect` on ifupdown, or `networkd-ap.sh` on
   Armbian). `archiveloop` periodically cycles Wi-Fi (`wifi_cycle`) tearing
   down `ap0` to let `wlan0` scan. Tailscale connectivity must tolerate this
   radio cycling and the AP/hotspot states.
10. Setup wizard UI (`web/src/components/setup/`): `App.tsx` fetches
    `/api/setup/status`; if `setup_finished` false it shows `SetupWizard`
    (not finished, no error) or `SetupRunScreen`/error states. Wizard steps:
    Welcome (import `.conf` / restore backup), Privacy, Network, Storage,
    Community, Archive, Keep Awake, Notifications, Security, Advanced, Review.
    `DeviceSetupWizard` loads `/api/setup/config` and overlays
    `{ USE_EXFAT: "false", ARCHIVE_SYSTEM: "none", ...config }`; new installs
    use `WIZARD_DEFAULTS` in `web/src/lib/setup/defaults.ts` (`CAM_SIZE 40`,
    `ARCHIVE_SYSTEM cifs`, `USE_EXFAT true`, etc.). No Tailscale settings
    exist yet.
    Apply (`web/src/lib/setup/apply.ts`): preflight (`POST
    /api/setup/preflight`) → `PUT /api/setup/config` → preference PUTs →
    `POST /api/setup/run` (or `run-on-restart`) → monitor `/api/setup/status`
    and WebSocket, wait for final reboot.
11. Imager/wizard seed config: **none**. The Imager manifest only carries
    `init_format` so Pi OS applies Wi-Fi/user/hostname/SSH; it does not write
    a SentryUSB config. A user *can* place a config at
    `/boot/firmware/sentryusb.conf` (or `/sentryusb/sentryusb.conf`) because
    `find_config_path()` checks `/root/sentryusb.conf`, then
    `/boot/firmware/sentryusb.conf`, then `/boot/sentryusb.conf`; the wizard's
    `GET /api/setup/config` reads whichever exists first. The wizard also
    allows importing a local `.conf` in the Welcome step. Do not rely on this
    for secrets (see §5.4).

### 3.2 Where a Tailscale install/join task fits

Two separable tasks:

- **System provisioning** (install/update tailscale, ensure tun module,
  persistent state bind mount, `/etc/default/tailscaled` or drop-in flags,
  enable `tailscaled`, mark package manual, optional firewall packages): fits
  as a setup phase **after** network/SSH/Avahi and **before** `make_readonly`,
  idempotent, skipped when already installed. It also must be callable at
  runtime for devices that finished setup before this feature existed
  (setup is read-only by then) — i.e. expose the same idempotent provisioning
  function through an API action under `WritableRoot`, like `wifi_firmware`
  and `setup.rs::ensure_mount_helper`. Do not make first-boot/setup fail
  when Tailscale is not configured; installation should only happen when the
  user enables it (or as an optional setup field).
- **Join/authenticate** (compute login server, auth key or interactive URL,
  `tailscale up`, wait for `Running`): belongs in an async API operation
  driven from the Settings UI (and optionally a wizard step calling that
  endpoint directly), **not** as a blocking phase of `run_full_setup`.
  Interactive login blocks on a human opening a URL on another device; setup
  already reboots automatically 5 s after finishing. A background task with
  WebSocket status and state persisted under `/mutable` (mirroring
  `wifi_firmware.rs`/`system_packages.rs`) lets the user disconnect and
  reconnect while auth proceeds.

Rough durations (to show progress/timeouts; verify on hardware):
- Package install: adding Tailscale's apt keyring/repo + `apt-get update` +
  `apt-get install tailscale` is typically tens of seconds on a fast Pi and
  a few minutes on a Zero 2 W over Wi-Fi; the repo's apt timeouts are 300–600 s
  (`apt_install`), 240 s for mount helpers, 5/40 min in system packages.
- Static binary: downloading a ~30–60 MB tarball over 2.4 GHz Wi-Fi is roughly
  1–3 min; verify with a pinned checksum and size like `wifi_firmware.rs`.
- `tailscale up --auth-key=file:...`: returns within a few seconds after
  `tailscaled` is running and control server reachable; allow 15–30 s, and
  retry on TLS/clock/network errors.
- Interactive `tailscale up --login-server ...`: blocks indefinitely by
  default (unless `--timeout`), waiting for the user to approve in the
  browser/Headscale; the API should return the `AuthURL`/URL immediately and
  poll `tailscale status --json` (e.g. every 2–3 s) until `Running`, with a
  UI timeout/cancel.
- Initial connectivity (DERP handshake, peer map) usually seconds after auth;
  in the car without internet it never completes and must show "waiting for
  network" rather than fail setup.

---

## 4. Systemd, privileges, configuration, secrets, logging, diagnostics

### 4.1 Unit inventory and patterns

Units written/installed by the repo (see `install-pi.sh`, `setup/pi/*.service`,
`server/ble/*.service`, `crates/setup/src/*.rs`, `apply-runtime-patches.sh`):

- `sentryusb.service` (root, port 80, `Restart=always`, `ExecStartPre` picker,
  `ExecStopPost` LED restore, `After/Wants mutable.mount backingfiles.mount`,
  `Conflicts=nginx.service`).
- `sentryusb-archive.service` (`/bin/bash /root/bin/archiveloop`,
  `DefaultDependencies=no`, `After=mutable.mount backingfiles.mount ...`,
  `Conflicts/Before=shutdown.target`, `TimeoutStopSec=25`, `ExecStopPost`
  disable gadget, `WantedBy=backingfiles.mount`).
- `sentryusb-ble.service` (Python BlueZ GATT daemon, root, `Restart=always`,
  `StartLimitBurst=20/120s`, journal, `WantedBy=multi-user.target`).
- `sentryusb-tesla-telemetry.service` (sources `/root/sentryusb.conf` and
  `/boot/firmware/sentryusb.conf` with `set -a`, execs
  `/root/bin/sentryusb-tesla-telemetry`).
- `sentryusb-ble-mode.service`, `sentryusb-ble-adv.service` (BLE adv selector
  and raw-HCI helper), `sentryusb-ap-resurrect.service`,
  `sentryusb-hwclock.service`, `rfkill-unblock-bluetooth.service`,
  `rfkill-unblock-wifi.service` (Rock 4C+), avahi service XML, plus tmpfs/
  bind mounts generated from `/etc/fstab` (`mutable.mount`,
  `backingfiles.mount`, `var-www-html-TeslaCam.mount`).
- All units run as root (no `User=` anywhere). There is no `DynamicUser`,
  capability bounding, or sandboxing in existing units; new units should
  follow the existing simple style, but tailscaled's vendor unit should be
  respected rather than rewritten.
- Services are enabled with `systemctl enable` after writing files, then
  `daemon-reload`; in the image build `policy-rc.d` prevents start and
  `daemon-reload` is skipped. Some services are started/restarted
  immediately (`sentryusb`, `avahi`, `bluetooth` reload, etc.).
- `apply-runtime-patches.sh` modifies already-installed artifacts
  idempotently at OTA time (drop-ins, unit text, fstab options); tests assert
  its unit/swap/fstab text matches the Rust modules. It runs with a 30 s
  timeout from the updater and must not assume network beyond local files.

### 4.2 Privilege and filesystem-write model

- Everything, including the setup runner, the HTTP server, OTA updater,
  package UI and BLE daemon, runs as **root**. There is no privilege
  separation. Web auth is the only gate for the API (plus loopback bypass).
- Root writes use `WritableRoot` (flock-coordinated, restores prior ro state)
  or setup-before-`make_readonly`. Raw `mount -o remount,rw`/`remountfs_rw`
  bypasses coordination and should be avoided for new features.
- Setup must run as root (`runner.rs::am_root`); the server checks nothing
  else.
- Long-running root writes on `/mutable`/`/backingfiles` are safe without
  `WritableRoot` (writable partitions). Only `/` and boot need the guard.
- `WritableRoot::acquire()` fails closed if `/run` lock files cannot be
  created; callers must check `is_held()` and refuse the write (as update.rs
  and setup.rs do).

### 4.3 Configuration and secrets handling

- `sentryusb.conf` (`/root/sentryusb.conf`, fallback `/boot/firmware/sentryusb.conf`,
  `/boot/sentryusb.conf`): bash-sourced `export KEY=VALUE` lines.
  `sentryusb-config::write_file` is atomic (tmp+fsync+rename), validates keys
  (`[A-Za-z_][A-Za-z0-9_]*`), rejects newlines in values, quotes values,
  preserves comments. **It does not set restrictive file modes** (created via
  `File::create`, typically 0644), and `GET /api/setup/config` returns active
  values (including `WEB_PASSWORD`, `AP_PASS`, `SHARE_PASSWORD`, tokens) to
  any authenticated/loopback caller. Backups (`/mutable/backups/*.json`,
  optionally synced to archive) embed the raw config, SSH private keys,
  rclone config, BLE private key, and notification credentials.
- Therefore **never store a Tailscale/Headscale auth key in `sentryusb.conf`,
  preferences, or backup-included files**. Prefer ephemeral runtime use:
  receive it in a POST body (authenticated/loopback), write it to a 0600 file
  under `/run` (tmpfs) or `/mutable/.sentryusb` (0700 dir) only for
  `tailscale up --auth-key=file:<path>`, then delete immediately; do not echo
  it in logs, WebSocket progress, error strings, diagnostics, or support
  uploads. The node identity lives in `tailscaled`'s state file (0600, see
  §5.2) and is itself a credential: keep it out of backups, UI downloads, and
  support bundles.
- Existing secret patterns to mirror:
  - `/mutable/.sentryusb` bound over `/root/.sentryusb`, dir 0700
    (`readonly.rs`), notification credentials JSON there.
  - `/mutable/.sentryusb-sessions.json` 0600 (auth sessions).
  - NetworkManager AP `.nmconnection` 0600 (`configure-ap.sh`).
  - `wifi_firmware.rs`: pinned HTTPS URL + SHA256 + size, state JSON and
    backup under `/mutable/wifi-firmware`, detached background task,
    `dpkg-divert` to survive package upgrades, rollback on failure.
  - `sentryusb-pick-binary` records only a variant name (non-secret).
  - `envsetup.sh` reads config into env; avoid exporting auth keys into
    long-lived service environments.
- Preferences (`/mutable/.sentryusb_preferences.json`) are separate from
  `sentryusb.conf`; `GET/PUT /api/config/preference`; settings UI uses them
  for non-config data. Could hold non-secret Tailscale toggles (login server
  URL, options) but config keys/backup behavior should be reviewed; a
  dedicated state file under `/mutable/tailscale/state.json` is cleaner and
  matches `system_packages.rs`/`wifi_firmware.rs`.

### 4.4 Logging and diagnostics

- Rust services use `tracing_subscriber` with `RUST_LOG` (default
  `sentryusb=info,sentryusb_api=info,sentryusb_drives=info,tower_http=info`),
  stdout/journal (`StandardOutput=journal`, `StandardError=journal`).
- Log viewer API (`crates/api/src/logs.rs`) whitelists `archiveloop`, `setup`,
  `diagnostics`, `syslog`, `kern`, `auth`, `daemon`, `sentryusb`,
  `sentryusb-ble`, plus live `bluetooth`; unknown names map to
  `/var/log/<name>` with path-separator rejection. On read-only root `/var/log`
  is tmpfs (busybox-syslogd), so journal is the durable-ish place (and
  journald storage on Pi OS may also be affected by ro root; verify). Tailscale
  logs to journal under `tailscaled`; to surface them in Logs UI either add a
  whitelisted viewer endpoint that shells `journalctl -u tailscaled` (bounded)
  or configure tailscaled file logging; do not dump state or auth keys.
- Diagnostics (`crates/api/src/healthcheck.rs::DIAGNOSTICS_SCRIPT`, run via
  `POST /api/diagnostics/refresh`/download; `/tmp/diagnostics.txt`) collects
  system status, services list (`sentryusb`, `sentryusb-archive`,
  `sentryusb-telemetry`, `sentryusb-ble`, `avahi-daemon`, `bluetooth`),
  journal excerpts, network, etc., then sanitizes control chars. The script
  explicitly avoids dumping Wi-Fi secrets (`hostapd`/Netplan/NM profiles).
  If adding Tailscale diagnostics, include `systemctl status tailscaled`,
  `tailscale status --json` (or `tailscale status`), `tailscale ip`,
  `ip addr show tailscale0`, and recent journal; exclude auth keys/state
  contents; be careful support upload sends diagnostics to a remote assistant.
- Health check (`GET /api/system/health-check`) builds categories (Hardware,
  Storage, etc.) and checks services with `systemctl is-active`; a Tailscale
  health item could show daemon state and connectivity.
- `crates/sentryusb/src/main.rs` emits boot-phase timing logs
  (`boot_phase=... elapsed_ms=...`) and handles graceful shutdown.
- UI: System/Settings has areas; NetworkArea sections `Connection`, `Hotspot`,
  `Away Mode`, `Sentry Cloud`; Updates area shows SystemPackages; Integrations
  area exists. Tailscale card naturally fits NetworkArea (Connection or a new
  "Remote access" group) or Integrations.

---

## 5. Tailscale technical constraints in this repo

Vendor facts below are from `tailscale.com/kb` (Jan 2026 docs), `pkgs.tailscale.com/stable`
(checked Dec 2026), and Headscale docs search results. Anything marked
**[verify]** must be checked on the target Pi OS/version and chosen package.

### 5.1 Packages and architectures

- Tailscale officially supports Raspberry Pi OS and Debian. Their package
  server publishes:
  - **Debian** repos for Bookworm (oldstable), Trixie (stable), Forky, Sid,
    etc. (used by 64-bit Pi OS, `dpkg --print-architecture = arm64`).
  - **Raspbian** repos for Bookworm, Bullseye, Trixie (32-bit Pi OS,
    `armhf`).
  Keyring + list setup (per Tailscale docs):
  `https://pkgs.tailscale.com/stable/<debian|raspbian>/<codename>.noarmor.gpg`
  → `/usr/share/keyrings/tailscale-archive-keyring.gpg`, and
  `<codename>.tailscale-keyring.list` → `/etc/apt/sources.list.d/tailscale.list`,
  then `apt-get update && apt-get install tailscale`.
  The image base is dynamic (currently Trixie-era); derive codename from
  `/etc/os-release` and map `ID`/`VERSION_CODENAME` to `debian` vs `raspbian`
  (armhf always raspbian; arm64 Pi OS uses debian). **[verify]** exact repo
  that resolves on the current 64-bit Pi OS image and whether `raspbian/trixie`
  provides armhf packages for Pi 3A+ legacy builds.
- Static binaries are also offered at `pkgs.tailscale.com/stable/#static`
  (`tailscale_<version>_<arch>.tgz`, e.g. arm64/arm), with the same systemd
  unit in a `systemd/` directory; each file has a `.sha256` sibling. This is
  attractive for a pinned, self-contained install (like `wifi_firmware.rs`),
  but adds a custom updater path and bypasses Debian package integration.
  **[verify]** static archive architecture names and size/checksums for the
  chosen version, and whether Tailscale's static build needs any host
  libraries (it is Go, mostly static; systemd unit still references
  `/usr/sbin/tailscaled`, `/var/lib/tailscale`).
- Current `PACKAGES` in the image does not include `iptables`/`nftables`;
  Tailscale's Linux netfilter integration may need one of them (or
  `--netfilter-mode=off`/`nodivert` with manual rules). **[verify]** whether
  `tailscaled` ships/uses embedded nftables or requires the host package on
  Pi OS Lite.
- `tailscale` is not matched by `system_packages::is_boot_package` (prefixes
  are `linux-image*`, `firmware-*`, `raspi-firmware`,
  `raspberrypi-bootloader`, `raspberrypi-kernel`, `rpi-eeprom`, plus
  `bluez-firmware`/`wireless-regdb`), so it would be in the ordinary upgrade
  group. If installed as an apt dependency/auto package, add it to the
  `apt-mark manual` protection list in `readonly.rs::make_readonly` (otherwise
  its `apt-get autoremove --purge` could remove it). Package upgrade install
  ends with `restart_needed`; tailscaled likely should be restarted after an
  upgrade (verify package maintainer script behavior; may need explicit
  `systemctl restart tailscaled` when `dpkg` postinst doesn't).

### 5.2 Daemon, state, sockets, and read-only root

- Standard Debian package unit behavior (from Tailscale docs): `tailscaled`
  runs as root, state at `/var/lib/tailscale/tailscaled.state`, socket at
  `/run/tailscale/tailscaled.sock`, port 41641/UDP for direct connections,
  flags from `/etc/default/tailscaled` (`PORT`, `FLAGS`). CLI accepts
  `--socket=<path>`. State file contains node keys/preferences; treat as a
  secret (0600), and deleting it makes the Pi a new device (new IP/identity).
  **Cloning a card with state would clone the node identity** — image build
  must not bake Tailscale state; `tailscale logout` before cloning or
  per-device auth should be documented.
- On SentryUSB's read-only root, `/var/lib/tailscale` is on the root
  filesystem and cannot be written after setup. Options:
  1. Bind mount `/mutable/.tailscale` → `/var/lib/tailscale` in `/etc/fstab`
     (mirroring `.bluetooth`/`.sentryusb`): create source dir 0700 on
     `/mutable`, add
     `bind,nofail,x-systemd.requires-mounts-for=/mutable,x-systemd.before=tailscaled.service`.
     Keep `.tailscale` dot-prefixed so it stays hidden when the card is read
     on a computer (same rationale as `.bluetooth`/`.sentryusb`). This is the
     most repo-consistent choice.
  2. Set `FLAGS="--state=/mutable/.tailscale/tailscaled.state ..."` in
     `/etc/default/tailscaled` (or a drop-in) so no `/var/lib` write is needed.
     Also consider `--statedir=` per `tailscaled` docs; verify what else
     tailscaled writes under `/var/lib/tailscale` or `/var/cache/tailscale`
     (certs? Taildrop? Serve state?) before choosing. **[verify]**
  3. `/run/tailscale` is on tmpfs and recreated at boot; ensure the unit
     creates it (vendor unit usually has `RuntimeDirectory=tailscale`/
     `StateDirectory` — verify; `StateDirectory=` with ro root may attempt
     mkdir on root and fail if bind mount isn't already in place; ensure
     ordering with `mutable.mount`).
- Ensure fstab entry is added **before** `make_readonly` for new setups, and
  for existing installs it must be added under `WritableRoot` (as a runtime
  provisioning step or an `apply-runtime-patches.sh` patch like
  `apply_fstab_bind_nofail`). Mount point `/var/lib/tailscale` must exist on
  the read-only root before the bind (systemd cannot create it on ro root;
  missing `nofail` fstab entries caused the historical #158 emergency-mode
  bug — see comments in `readonly.rs`).
- The daemon must start after `mutable.mount` (state) and after networking is
  up; SentryUSB's network is NetworkManager/cloud-init on fresh cards, and
  `archiveloop` cycles Wi-Fi later. `tailscaled` should be enabled but must
  not be a hard dependency for SentryUSB services; it should retry on its own
  when Wi-Fi comes back.
- Read-only root and config files: `/etc/default/tailscaled`, unit enable
  symlinks, apt keyring/list, and any `/etc/sysctl.d` file must be written
  during setup (pre-readonly) or under `WritableRoot` at runtime. Logs go to
  journal; `/var/log` is tmpfs (busybox-syslogd), so do not expect a
  persistent tailscaled file log unless configured on `/mutable`.
- `tailscaled` requires `/dev/net/tun` unless run with
  `--tun=userspace-networking`. Pi OS ships the `tun` module; verify
  `/dev/net/tun` exists on Pi Zero 2 W/Pi 4/Pi 5 images, add
  `/etc/modules-load.d/tun.conf` (`tun`) or `modules-load=dwc2,g_ether,tun`
  to `cmdline.txt` (note `fix_cmdline_modules` rewrites modules-load; update
  it rather than appending a second modules-load parameter). If `/dev/net/tun`
  is absent, report clearly; do not silently fall back to userspace mode for
  production (subnet router/exit node/Serve/tun features differ, and
  `tailscale0` won't exist). In containers/QEMU smoke tests without TUN,
  userspace mode is acceptable only for CLI/auth-path tests.
- Kernel netfilter/forwarding: default `--netfilter-mode=on` installs rules
  in kernel; verify whether Pi OS Lite has `iptables`/`nftables` binaries
  tailscaled needs, and add the package to image `PACKAGES`/setup packages if
  required. If advertising subnet routes or an exit node, forwarding sysctls
  (`net.ipv4.ip_forward=1`, `net.ipv6.conf.all.forwarding=1`) must be
  persisted before readonly; this is a bigger security/performance decision
  and should be opt-in.

### 5.3 DNS conflict (critical, repo-specific)

SentryUSB actively manages DNS:
- `/etc/resolv.conf` is a symlink to `/tmp/resolv.conf` (tmpfs, reset every
  boot).
- NetworkManager is set `dns=none`; a dispatcher (`50-write-resolv-conf`)
  writes DHCP DNS servers to `/tmp/resolv.conf`; dhcpcd/dhclient hooks do the
  same; tmpfiles.d seeds `1.1.1.1`; `systemd-resolved` is disabled.
- On a read-only root, `tailscaled`'s default `--accept-dns=true` will try to
  manage `/etc/resolv.conf` (either overwrite it or talk to a resolver
  manager) and conflict with this setup. **Default to
  `tailscale up --accept-dns=false`**. With that, the Pi can reach peers by
  Tailscale IP and other nodes can reach the Pi via MagicDNS/its name, but
  MagicDNS names will not resolve *from* the Pi unless SentryUSB integrates
  `nameserver 100.100.100.100` into `/tmp/resolv.conf` via the NM dispatcher
  and ensures ordering with DHCP writes. If MagicDNS resolution from the Pi
  is required, implement it explicitly in the dispatcher hook (append
  `100.100.100.100` after DHCP servers, never replace them) and verify
  `tailscaled` isn't also trying to manage resolv.conf. Tailscale's quad100
  DNS address is `100.100.100.100` (from docs).
- Archive reachability probes (`archive-is-reachable.sh` / Rust) and `ping`
  use hostnames; with `--accept-dns=false`, they keep using LAN DNS. If the
  user uses Tailscale names for the archive server, they need MagicDNS
  integrated or IP addresses. Keep this explicit in the UI help text.

### 5.4 Authentication flows and secret handling

- **Interactive login** (both Tailscale SaaS and Headscale):
  `tailscale up --login-server <url>` prints a login URL (or `--qr` shows a
  QR); it blocks until the user approves or `--timeout` expires (`0s` =
  forever by default). The login URL is also exposed via `tailscale status
  --json` (`AuthURL` field when `BackendState` is `NeedsLogin`/similar;
  `--json` is explicitly "subject to change"). Capture/serve the URL to the
  web UI, poll status JSON, and never block the HTTP request. Tailscale
  interactive login opens `login.tailscale.com`; Headscale opens the
  Headscale URL's registration page showing an auth identifier to approve on
  the server.
- **Auth key / preauth key**: `tailscale up --login-server <url>
  --auth-key=<key>`; Tailscale docs state a value beginning with `file:` is
  read from a file. Headscale docs show the same flag (their docs write
  `--authkey` in one snippet; use the canonical `--auth-key` and verify the
  installed version accepts it/`--authkey` alias). Headscale preauth keys are
  typically single-use and valid one hour by default, so generate/use them
  just-in-time; a failed attempt may consume the key. Do not persist the key
  after success. Passing via `file:` avoids it appearing in `ps` argv (it is
  still readable by root in `/proc`, but avoids shell history/journal/logs
  from command lines). Never run it through a shell string; invoke
  `Command::new("tailscale")` with args, or `--socket=` explicit path.
- **Switching control servers / Headscale**: a node previously logged in to
  Tailscale SaaS retains its login until `tailscale logout`; run logout
  before pointing at Headscale. Changing Headscale's `server_url` does not
  update clients already configured with the old URL; run
  `tailscale up --login-server <new> --force-reauth` (Headscale docs). Store
  the login server URL as non-secret config/state (validate it is an
  `https://` URL with no credentials/query/newlines; show it in UI). If the
  user clears/changes it while connected, require logout/`--force-reauth`.
- **`tailscale status --json`** is the natural status source: check
  `BackendState` (`Running`, `Stopped`, `NeedsLogin`, ...), `AuthURL`, `Self`
  (DNSName, TailscaleIPs), `Health`, `MagicDNSSuffix`, peers. Guard JSON
  parsing against missing/renamed fields (version drift) and cap output size.
  Avoid shelling out in request handlers synchronously; use
  `sentryusb_shell::run_with_timeout` with short timeouts (2–5 s) and cache
  briefly (like `status.rs` network cache).
- **Hostname**: pass `--hostname=$SENTRYUSB_HOSTNAME` (or `tailscale set
  --hostname=`) so MagicDNS matches `sentryusb.local`; when
  `apply_hostname` changes the name at runtime, update Tailscale too (only if
  installed/connected). Tailscale may sanitize names; verify collisions.
- **Tags/ACLs**: use `--advertise-tags=tag:sentryusb` only if the user's
  tailnet policy defines `TagOwners` for it; Headscale supports ACL tags and
  preauth keys with tags. Tagged auth keys are safer than user-owned keys
  because they don't expire with a user device and can be scoped in ACLs.
  This is a control-server policy action; SentryUSB should let the user pass
  tags/options, not assume them. Document that tailnet ACLs still govern
  which peers can reach port 80/22/other services.
- **Key expiry / unattended devices**: Tailscale devices expire unless the
  admin disables key expiry per machine; Headscale has its own expiry policy.
  A dashcam in a car must not silently expire; UI should surface expiry/warn
  and allow re-auth; document "disable key expiry" for the Pi (vendor docs
  recommend this for servers/Pis). This is a runtime/admin behavior, not
  something SentryUSB can silently override.

### 5.5 Serve, Funnel, and the loopback auth bypass (critical)

- `tailscale serve` can reverse-proxy `http://127.0.0.1:80` to the tailnet
  with Tailscale-managed HTTPS (default `--https=443`, target
  `http://127.0.0.1:80`; `--http` for plain HTTP; `-bg`/`--bg` for persistent
  Serve across reboots/restarts) or TCP forwarders. `tailscale funnel` does
  the same publicly and only works on Tailscale's hosted control plane
  (allowed ports 443/8443/10000); Headscale does not provide Funnel. Automatic
  HTTPS certs for Serve rely on Tailscale's control-plane DNS/Let's Encrypt
  integration; Headscale nodes typically cannot obtain those certs via
  `tailscale cert`/Serve HTTPS (verify with the installed Headscale version;
  plan for HTTP Serve or a user-provided cert/reverse proxy in Headscale
  deployments). `tailscale serve status --json` and `tailscale funnel status
  --json` report config; `serve reset` clears it.
- **Critical repo-specific issue**: `sentryusb` listens on `[::]:80`. The
  auth middleware trusts all loopback connections and explicitly notes that
  any tunnel/reverse proxy relaying remote requests to loopback opens the API
  (`crates/api/src/auth.rs:366-374`). `tailscale serve` (and `funnel`)
  connects to `http://127.0.0.1:80` **from the Pi itself**, so the HTTP
  connection's peer address is loopback → every request from a tailnet peer
  (or the internet with Funnel) bypasses web login entirely, and `/TeslaCam`
  plus `/fs` login gates also bypass via `require_login`'s `is_loopback`
  check. Additionally, setup endpoints are unauthenticated while `!setup_is_finished()`.
  Therefore **do not enable Serve to localhost:80** until the auth model is
  fixed. Safe options:
  1. Recommend tailnet peers connect directly to `http://<tailscale-ip>`
     (the client connects from a non-loopback source, so auth works normally)
     and avoid Serve/Funnel initially.
  2. If Serve is offered, first change auth: e.g. add a config flag that
     disables the loopback bypass when Serve is enabled (breaks archiveloop
     curl shims and other local helpers unless they get a loopback secret),
     or have the reverse proxy target a separate loopback listener that
     injects a trusted header/token, or run SentryUSB behind a dedicated
     authenticated proxy. This needs careful design and tests; Funnel should
     remain off/unsupported until then.
  3. At minimum require `WEB_USERNAME`/`WEB_PASSWORD` to be set before
     enabling Serve, and reject API/setup calls from loopback when a
     `Tailscale-Serve` proxy marker/header or source is present — but note
     Tailscale Serve connects to 127.0.0.1 without a reliable client-IP
     extension unless PROXY protocol (`--proxy-protocol=2`) is enabled and
     the server is taught to parse/trust it. Treat this as a prerequisite,
     not a checkbox.

### 5.6 Subnet routers, exit nodes, MagicDNS, ACLs

- **Subnet router** (`--advertise-routes=<cidr>`): advertises the Pi's local
  LAN (home Wi-Fi) to the tailnet; requires route approval in Tailscale admin
  or Headscale (`headscale routes enable ...`), IP forwarding sysctls, and
  netfilter rules; `--snat-subnet-routes` controls masquerade. On SentryUSB
  the Pi is often a car appliance on a hotspot or a home Pi behind NAT; it
  can be useful to reach the home NAS/web UI, but it adds forwarding and
  firewall state on a read-only-root device and interacts with Away Mode/AP
  shared networking (`ipv4.method=shared` already enables forwarding for the
  hotspot). Default off; opt-in with explicit UI warning and tests.
- **Exit node** (`--advertise-exit-node`): same forwarding/firewall needs and
  route approval; not suitable as a default for a battery/thermally
  constrained Pi and car Wi-Fi; skip or opt-in only.
- **Using an exit node / accepting routes** on the Pi (`--exit-node`,
  `--accept-routes`): would route the Pi's traffic (archive uploads, cloud,
  update checks, NTP) through the tailnet; on a dashcam this can break
  archive reachability and Sentry Cloud. Default `--accept-routes=false`,
  `--exit-node=` empty; if exposed, warn loudly and verify archive probes
  still work. `--exit-node-allow-lan-access` if needed.
- **MagicDNS**: Tailscale SaaS and Headscale both offer MagicDNS (Headscale
  has its own DNS config); enable per user choice, but remember §5.3 (Pi's
  resolver is managed by SentryUSB; `--accept-dns=false` by default). Device
  name via `--hostname`.
- **ACLs**: control-server side; Headscale ACLs are separate from Tailscale's
  hosted policy. SentryUSB can't enforce them; document that tailnet ACLs
  should restrict who may reach port 80 (and 22) and that the web login is a
  second layer (especially after Serve).
- **HTTPS certs**: Tailscale SaaS can issue certs for `*.ts.net` via control
  plane; Headscale generally does not provide this integration; use HTTP over
  tailnet, Serve HTTP, or user-managed reverse proxy/cert. Verify.
- **DERP / Headscale**: Headscale deployments need their own DERP relay
  (`derp_urls` in Headscale config) or embedded DERP; clients reach the
  control `server_url` over HTTPS and DERP over HTTPS. Network requirements:
  outbound HTTPS to login server + DERP; outbound UDP 41641 optional for
  direct connections (falls back to DERP). The Pi must have working DNS +
  accurate clock for TLS.
- **Container/VM**: `tailscaled` needs `/dev/net/tun` and
  `CAP_NET_ADMIN`/root for tun mode; in Docker/QEMU without it use
  `--tun=userspace-networking` (no `tailscale0`, no subnet router/exit node;
  Serve can still proxy but verify). SentryUSB itself runs on bare Pi; this is
  for CI/emulation only.

### 5.7 Update behavior

- If installed via apt: Tailscale package updates can flow through
  Settings → Updates (`system_packages.rs`), which already supports non-boot
  packages, keeps apt lists on `/backingfiles`, and holds `WritableRoot`
  during install. After an upgrade, the UI says restart to finish; verify
  whether the package restarts `tailscaled` (Debian maintainer scripts often
  do via `deb-systemd-invoke`), and consider explicitly restarting/checking
  `tailscale status` post-boot. Do not put tailscale in the boot-package
  hold list; it is not kernel/firmware.
- If installed from static binary: nothing updates it automatically. Add a
  dedicated pinned updater (version check + checksum + replace under
  `WritableRoot` + restart) or accept manual updates; document that SentryUSB
  OTA updates do not touch it. The `wifi_firmware.rs` pattern (pinned URL/SHA,
  `/mutable` state, detached install, rollback, `dpkg-divert` if replacing a
  packaged file) is the best model.
- OTA of SentryUSB itself only replaces `/opt/sentryusb` binaries, runs
  `apply-runtime-patches.sh`, and runs startup migration; it will not
  install Tailscale. Startup migration only updates files listed in its
  script; if a Tailscale unit/drop-in/fstab entry is managed by setup, it
  should be idempotently enforced in a runtime provisioning function and/or
  `apply-runtime-patches.sh` patch (e.g. fstab `nofail` repair) so upgrades
  cannot silently break it. Remember the updater invokes the patch script
  with a 30 s timeout and it runs after every OTA.
- Image rebuilds: add any needed packages to `image/build-image.sh::PACKAGES`
  (or let the setup/runtime installer fetch them) so first-boot setup has
  fewer downloads; never put a tailnet auth key or tailscaled state in the
  image. If preinstalling the `tailscale` package into the image, remember
  `policy-rc.d` prevents service start during the chroot and `install-pi.sh`
  image mode does not start services; enabling the unit in the image is fine,
  but state dir/bind mount must exist before boot after setup (fresh image
  does not have `/mutable` until setup runs! See below).
- **Fresh-image ordering caveat**: before setup, `/mutable` does not exist.
  If `tailscale` is preinstalled and `tailscaled` enabled in the image, it
  would start on first boot before setup creates `/mutable`/the bind mount.
  Either do not enable `tailscaled` until setup/API provisioning, or make its
  unit conditional on `mutable.mount` (and accept that it is inactive until
  setup); do not let it run with `/var/lib/tailscale` missing on a fresh card.

### 5.8 Failure/offline behavior and observability

- Tailscale must be strictly optional: a missing binary, no `/dev/net/tun`, no
  internet, TLS/clock failure, unreachable Headscale, or expired auth key must
  never fail `sentryusb.service` startup, setup, archive, or OTA. Model status
  states (`not_installed`, `installing`, `installed_idle`, `needs_login`,
  `connecting`, `running`, `error`) and persist to `/mutable` like
  `system_packages`/`wifi_firmware`, broadcasting over WS.
- `check_internet` (`/api/system/check-internet`) probes `8.8.8.8:443` and
  `1.1.1.1:443`; Tailscale UI should not block on its own probes if the Pi
  is offline. `tailscaled` retries control connections itself.
- Time sync: no RTC on most Pis; fake-hwclock persists approximate time.
  Tailscale TLS can fail with "certificate not yet valid" until NTP syncs;
  the UI should show "waiting for clock/network" rather than a permanent
  error; optionally trigger `timedatectl`/wait for NTP before first `up`.
- Away Mode / AP: while the hotspot is up, the Pi may have no internet (or
  shared wlan0); Tailscale peers could reach the Pi via its cellular-backed
  DERP? No—DERP requires the Pi to have internet; if only AP is up with no
  uplink, tailscaled will be disconnected. If the Pi is on home Wi-Fi or
  tethered, it works. Document this and test Away Mode/Travel Mode.
- `archiveloop` Wi-Fi cycling tears down `ap0` and may briefly bounce `wlan0`;
  `tailscaled` should reconnect, and the archive reachability checks /
  `tailscale status` should not be invoked synchronously in a way that stalls
  archiveloop.

---

## 6. Concrete recommendation

### 6.1 Component placement

1. **New setup/system-provisioning module** (`crates/setup/src/tailscale.rs`,
   exported from `crates/setup/src/lib.rs`, using `crate::apt::apt_install`
   and emitting phases/progress):
   - Detect architecture/userspace (`dpkg --print-architecture` like
     `install-pi.sh`/picker) and OS release (`/etc/os-release` `ID`/
     `VERSION_CODENAME`) to choose Debian vs Raspbian repo (or pinned static
     tarball).
   - Idempotent `provision(emitter) -> bool`: if `tailscale` not installed,
     add keyring/list (verify fingerprint/HTTPS; ideally pin expected keyring
     SHA256 in code, like `wifi_firmware.rs`), `apt-get update`, install
     `tailscale` (and `iptables`/`nftables` if needed), mark manual; create
     `/mutable/.tailscale` 0700; add `/var/lib/tailscale` bind fstab entry with
     `nofail,x-systemd.requires-mounts-for=/mutable,x-systemd.before=tailscaled.service`
     (ensure mountpoint dir exists while root rw); add `tun` to
     `/etc/modules-load.d/tun.conf` or integrate into `fix_cmdline_modules`;
     write `/etc/default/tailscaled` or a drop-in if flags needed (state/socket
     paths; avoid `--login-server` here—it belongs to `up`); ensure
     `daemon-reload` + `enable tailscaled` only if configured, or leave
     disabled until join; never write auth keys.
   - Call it from `runner.rs` before `make_readonly` (only when the user
     opted in, e.g. `TAILSCALE_ENABLED=true` in config or a setup step flag;
     if no opt-in, keep it off by default). Also expose the same function for
     runtime provisioning (e.g. a small binary/subcommand or move shared
     logic into a library both setup and API can call; avoid duplicating
     fstab/unit text).
2. **New API module** (`crates/api/src/tailscale.rs`, registered in
   `crates/api/src/router.rs`):
   - `GET /api/system/tailscale` → state from `/mutable/tailscale/state.json`
     plus parsed `tailscale status --json` (bounded timeout; cached 2–5 s):
     installed version, daemon active, BackendState, AuthURL, Self IPs/DNS
     name, login server, last error.
   - `POST /api/system/tailscale/install` (or auto-provision inside
     `/connect`) → `WritableRoot` + provisioning; async task with WS status
     `tailscale_status`; returns 202. Guard `RUNNING` atomic like
     `system_packages.rs`; reject while archive/update running if needed.
   - `POST /api/system/tailscale/connect` body `{login_server?: url,
     auth_key?: string, options?: {accept_dns?: bool, hostname?: string,
     advertise_routes?: [], exit_node?: string, ssh?: bool, tags?: []}}`
     → validate login server URL (https, no userinfo/newline), reject
     secrets in logs; if auth_key present, write to a 0600 temp file under
     `/run` (or `/mutable/.sentryusb`), run `tailscale up --login-server
     ... --auth-key=file:<path> --hostname=... --accept-dns=false ...` with a
     bounded timeout (30 s), delete the file in all paths; if no auth key, run
     `tailscale up --login-server ... --hostname=... --accept-dns=false` in
     the background, capture/poll `AuthURL`, broadcast `{login_url}` and
     wait/poll status until `Running` or cancelled; never return the auth
     key in JSON/WS/logs.
   - `POST /api/system/tailscale/down|logout|forget` → `tailscale down` /
     `logout` (and optional remove state with confirmation); `PATCH` or
     `PUT /status` for non-secret settings (`login_server`, flags) stored in
     `/mutable/tailscale/state.json` (0600 if it ever includes anything
     sensitive; otherwise 0644 under `/mutable`).
   - Optional `POST /api/system/tailscale/serve` — **only after fixing auth**
     (§5.5); for Headscale, default to HTTP or disable with an explicit
     explanation.
   - Never allow arbitrary `--advertise-routes`/exit node without warning;
     if implemented, validate CIDRs and only expose in an "Advanced" UI.
   - Do not expose tailscaled state/auth key through logs/diagnostics/backup.
     Add redaction tests.
3. **Web UI**:
   - Settings → Network → new "Tailscale" group/card (next to Sentry Cloud),
     or a dedicated modal like `WifiFirmwareModal`; show status (daemon,
     login server, node IP/DNS name, auth state), "Set up / Connect" flow
     with two modes: "Sign in with browser" (shows login URL + copy/open, QR
     optional, cancel) and "Use auth/preauth key" (password-style
     `SecretInput` component, never prefilled/echoed, cleared after submit),
     login server field prefilled `https://controlplane.tailscale.com`,
     advanced options collapsed (hostname default from `SENTRYUSB_HOSTNAME`,
     accept DNS off with note, tags, subnet routes/exit node off).
   - Add a short `NetworkStep` or `AdvancedStep` mention only if the user can
     skip Tailscale; do not put the auth key into `SetupFormData`/config PUT.
     A wizard step can call the dedicated API endpoint after setup, or simply
     point to Settings after setup (least invasive).
   - Use `networkIntegrations.test.tsx`-style happy-dom tests; add rows to
     `network.rows.ts` for search.
4. **Systemd**:
   - Use the distro/vendor `tailscaled.service`; add a drop-in only for
     required ordering/environment (`After=mutable.mount`, `Requires=
     mutable.mount`? Prefer `After=` + bind `x-systemd.requires-mounts-for`
     and `Wants=mutable.mount` rather than hard `Requires` so a missing
     footage drive cannot prevent tailscale from starting; verify unit
     sandboxing/ProtectSystem settings from the package don't block
     `/mutable/.tailscale` or `/run/tailscale`; package may set
     `ProtectSystem=full` or `StateDirectory=tailscale` — verify and override
     in drop-in if needed).
   - Do not modify the vendor unit in place; write a drop-in
     `/etc/systemd/system/tailscaled.service.d/sentryusb.conf` before
     `make_readonly`/under `WritableRoot`, and add an
     `apply-runtime-patches.sh` repair patch if it can drift.
   - If static binary: own unit modeled on vendor file with explicit
     `--state=/mutable/.tailscale/tailscaled.state --socket=/run/tailscale/tailscaled.sock`,
     `ExecStartPre`/`RuntimeDirectory`, `Restart=always`; enable only after
     provisioning.
5. **Diagnostics/health/logs**:
   - Add Tailscale service state + `tailscale status --json` summary (no
     secrets) to diagnostics; add a bounded journal view; add health-check
     item for daemon/connection when enabled.
   - Add `tailscaled` logs to Logs UI via a dedicated endpoint that runs
     `journalctl -u tailscaled -n 200 --no-pager` (bounded, read-only).
6. **Runtime patches / OTA**:
   - If setup-created fstab/unit drop-ins need to survive updates, add
     idempotent detection-gated patches (fstab bind with `nofail`,
     drop-in presence) following `apply_fstab_bind_nofail` and the matching
     Rust tests that assert patch and Rust text stay identical. Do not install
     packages from this 30 s-timeout script.
   - If apt package: `system_packages.rs` handles upgrades automatically; add
     a post-upgrade/restart check for `tailscaled` state and optionally a
     note in UI. If static binary: add pinned version/checksum updater or
     document manual updates.
7. **Image build**:
   - No secret/config in image. Optional: add `iptables`/`nftables` to
     `PACKAGES` if required, and preinstall the Tailscale apt repo keyring/list
     (not auth/state) to shorten first-use install; or leave installation to
     the setup/API provisioning path. Do not enable `tailscaled` in the image
     before `/mutable` exists (see §5.7).
   - Remember `image/build-image.sh` restores machine-id/SSH keys; tailscaled
     state is absent by construction — keep it that way.

### 6.2 Test strategy

Follow the repo's existing test patterns:

- **Rust unit tests** (module `#[cfg(test)]`, like `system.rs`, `readonly.rs`,
  `rootfs.rs`):
  - Pure helpers: login-server URL validation; auth-key file lifecycle
    (writes 0600, deleted on success/failure/timeout, never in `Debug`/error
    strings); `tailscale status --json` parser fixtures (Running, NeedsLogin
    with AuthURL, Stopped, malformed/unknown fields); hostname mapping from
    `SENTRYUSB_HOSTNAME`; fstab bind line with `nofail` and ordering; units/
    drop-in text; option→argument builder ensuring `--auth-key=file:` and
    `--accept-dns=false` defaults; redaction of secrets in logs/progress.
  - State machine tests: install/connect/down/timeout/cancel transitions with
    temp `/mutable` dirs (`SENTRYUSB_MUTABLE_DIR` or parameterized dirs, as
    `rootfs.rs` does).
  - Patch-text consistency tests if `apply-runtime-patches.sh` gets Tailscale
    patches (assert Rust constants appear in the script, like
    `archive_service_tests`/`swap` tests).
  - Auth test: ensure a synthetic non-loopback peer and any future
    proxy/Serve handling cannot bypass login (and document the current
    loopback behavior in a dedicated test when fixing Serve).
- **Shell harnesses** (`test/tailscale-*.test.sh`):
  - Extract provisioning functions from `setup/pi/apply-runtime-patches.sh`
    (as `boot-services-off.test.sh`/`fstab-bind-nofail.test.sh` do) and run
    with fake `findmnt`/`mount`/`systemctl`/`apt-get` in `PATH`, fake
    `/etc/systemd/system`/`/mutable` roots via env overrides; assert
    idempotency, no writes on no-op, remount ro restoration, no plaintext
    auth key in any generated file/log, `nofail` preserved.
  - If `install-pi.sh` or setup scripts change, add cases to
    `test/install-pi-safety.test.sh`-style tests and the CI list in
    `.github/workflows/build.yml` plus `check.sh` ShellCheck list.
  - Add a `bash -n` and `shellcheck` entry for any new/changed shell script.
- **Web tests** (`web/src/.../*.test.tsx` with happy-dom, run via
  `npm test` / `npm run lint` / `npm run build`):
  - Card renders not-installed/running/needs-login/error states; login URL
    display and copy; auth key input is `type=password`/`SecretInput`, not
    present in DOM after submit, not in fetched config/GET response; login
    server validation; advanced options are off by default; no fetch of
    secrets into localStorage/preferences. Add `network.rows.ts` search rows
    and tests like `networkIntegrations.test.tsx`.
  - API contract tests with mocked `fetch` (same harness pattern).
- **API/integration tests**:
  - Router/auth tests for new endpoints: require session unless loopback,
    reject when setup not finished? (Tailscale setup/join should be gated behind
    finished setup or auth; do not let an unauthenticated pre-setup caller
    install packages). Test concurrent connect/install lock.
- **QEMU / real hardware validation** (no QEMU system harness currently in
  repo; `build-image.sh` only needs qemu-user binfmt):
  - Build the SD image with `image/build-image.sh` on arm64 (or qemu-user
    binfmt) and boot under `qemu-system-aarch64` (virt machine, virtio-net)
    for CLI/daemon smoke tests; without TUN use `--tun=userspace-networking`
    only for install/status/auth-URL parsing, not tun/netfilter validation.
  - On real Pi (Pi 4/5 and Pi Zero 2 W, plus a 32-bit armv7 Pi 3A+ if
    supported):
    1. Fresh SD image, Imager Wi-Fi/user/hostname, open wizard, complete
       setup; verify read-only root, `/mutable` and bind mounts, then enable
       Tailscale against Tailscale SaaS (interactive + auth key) and a
       self-hosted Headscale (`--login-server` HTTPS; interactive approval +
       preauth key). Confirm `/dev/net/tun`, `tailscale0`, `tailscale status
       --json`, MagicDNS reachability from another node, auth works from
       non-loopback peer, and reboot persistence with root `ro`.
    2. Verify no files are written to `/` after setup during connect/reboot
       (`find / -xdev -newer ...` or test root ro); state only under
       `/mutable/.tailscale`; `WritableRoot` restores ro after provisioning.
    3. Offline/no-Wi-Fi boot and Away Mode/Travel Mode: tailscaled retries,
       doesn't block boot, recovers when Wi-Fi returns; archive reachability
       still works; Wi-Fi cycle doesn't wedge tailscaled.
    4. Clock skew (power-on without RTC): TLS failure surfaces as waiting/
       retry, recovers after NTP.
    5. Upgrade paths: OTA SentryUSB update (runtime patches/migration don't
       break fstab/drop-in), `system_packages` tailscale upgrade + reboot,
       install from file, uninstall/logout; confirm auth key never appears in
       logs/journal/diagnostics/backups/support upload.
    6. Headscale-specific: changing `server_url` requires `--force-reauth`;
       Serve/Funnel limitations (HTTPS certs, Funnel unavailable); ACL/tag
       behavior; route approval.
    7. Serve security test: demonstrate current loopback bypass through
       `tailscale serve --http=80 localhost:80` (or whatever implementation),
       then verify the fix blocks unauthenticated API access.
    8. Performance/memory on Pi Zero 2 W (1 GB), SD wear on `/mutable`,
       tailscaled CPU during Wi-Fi cycling.

---

## 7. Open items that need runtime verification

1. Exact current Pi OS base release/codename in `image/imager.py` lookup and
   matching Tailscale repo URL (`debian/trixie` vs `raspbian/trixie` for
   arm64/armhf); whether `tailscale` is installable offline after image build
   if preinstalled.
2. Tailscale package version available for that release; whether its systemd
   unit uses `StateDirectory`/`RuntimeDirectory`/sandboxing incompatible with
   read-only root and a bind-mounted `/var/lib/tailscale`; what other paths it
   writes (certs/cache/state).
3. Whether `tailscaled` needs `iptables`/`nftables` binaries on Pi OS Lite
   with default `--netfilter-mode=on`; behavior with `off`/`nodivert`.
4. `tun` module/`/dev/net/tun` presence on all supported boards (Pi 3A+,
   Zero 2 W, 4, 5, Rock 4C+ Armbian/DietPi) and whether `modules-load=tun`
   works alongside `dwc2,g_ether`.
5. `tailscale up --auth-key=file:` and `--login-server` behavior on the
   installed version; Headscale `--authkey` alias/acceptance; `status --json`
   field names (`AuthURL`, `BackendState`, `Health`); `tailscale set
   --hostname`; `tailscale up --timeout` semantics for interactive flows.
6. Serve/Funnel with Headscale: HTTP Serve support, HTTPS cert issuance,
   `serve status --json`; Tailscale SaaS cert issuance behind
   `sentryusb.service` port 80.
7. Package upgrade/restart behavior of `tailscaled` under
   `system_packages.rs` (does dpkg restart it? does it need a reboot?).
8. Behavior of journald `/var/log` on read-only root for tailscaled logs
   (tmpfs vs persistent) and how to surface them safely.
9. `/etc/resolv.conf` interaction if `--accept-dns=true` is ever allowed;
   design of MagicDNS opt-in in the NM dispatcher (DHCP + `100.100.100.100`
   ordering).
10. Interaction with NetworkManager `dns=none`, cloud-init first boot on a
    fresh image, and AP/Away Mode radio cycling; measure auth/connect times
    and failure recovery on real Pi Zero 2 W.

---

## 8. Key file index (for implementation)

- Image: `image/build-image.sh`, `image/imager.py`, `.github/workflows/image.yml`, `BUILD.md`.
- Installer: `install-pi.sh`, `pi-gen-sources/00-sentryusb-tweaks/files/sentryusb-pick-binary`, `setup/generic/install.sh`.
- Setup runner: `crates/setup/src/{runner,system,readonly,apt,scripts,env,verify,partition,disk_images,automount,teslacam_mount,archive,network}.rs`, `setup/pi/setup-sentryusb`, `setup/pi/configure*.sh`, `setup/pi/apply-runtime-patches.sh`.
- API: `crates/api/src/{setup,system,update,update_file,update_attempt,auto_update,auto_update_install,system_packages,wifi_firmware,auth,healthcheck,logs,status,router}.rs` (`auto_update.rs` pulls in `auto_update_install.rs` via `#[path]`).
- Runtime config/rootfs: `crates/config/src/{lib,rootfs}.rs`.
- Binary/startup/migration: `crates/sentryusb/src/{main,migrate,embed}.rs`, `crates/sentryusb/static/` (build output).
- Web: `web/src/components/setup/*`, `web/src/lib/setup/*`, `web/src/pages/settings/areas/{NetworkArea.tsx,network.rows.ts}`, `web/src/components/settings/areas/network/*`, `web/src/lib/settings/*`, `web/src/api/*`.
- Tests/CI: `test/*.test.sh`, `test/*.test.py`, `.github/workflows/build.yml`, `.github/workflows/web-checks.yml`, `check.sh`, `BUILD.md#Testing`.
