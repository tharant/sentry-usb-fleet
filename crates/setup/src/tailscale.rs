//! Tailscale client provisioning and status.
//!
//! The Pi keeps its root filesystem read-only, so tailscaled's state lives on
//! the writable `/mutable` partition and is bind-mounted over the package's
//! default `/var/lib/tailscale` (the same pattern as BlueZ bonds). Enrollment
//! keys are never written to `sentryusb.conf`; the API stages them in a 0600
//! file under `/mutable/.tailscale` and this module consumes and removes the
//! file after `tailscale up`.

use std::fs;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Serialize;
use tokio::io::{AsyncBufReadExt, AsyncRead};
use tokio::process::Command;

use crate::SetupEmitter;
use crate::env::SetupEnv;
use crate::error::ConfigError;

pub const STATE_DIR: &str = "/mutable/.tailscale";
pub const ENROLL_KEY_PATH: &str = "/mutable/.tailscale/enroll-key";
const STATE_MOUNT: &str = "/var/lib/tailscale";
const CACHE_MOUNT: &str = "/var/cache/tailscale";
const FSTAB_PATH: &str = "/etc/fstab";
const DROP_IN_DIR: &str = "/etc/systemd/system/tailscaled.service.d";
const DROP_IN_PATH: &str = "/etc/systemd/system/tailscaled.service.d/10-sentryusb.conf";
const KEYRING_PATH: &str = "/usr/share/keyrings/tailscale-archive-keyring.gpg";
const APT_LIST_PATH: &str = "/etc/apt/sources.list.d/tailscale.list";

const DROP_IN: &str = "[Unit]
After=mutable.mount
Requires=mutable.mount

[Service]
Restart=on-failure
";

const FSTAB_BIND: &str = "/mutable/.tailscale /var/lib/tailscale none \
bind,nofail,x-systemd.requires-mounts-for=/mutable,x-systemd.before=tailscaled.service 0 0\n";

const FSTAB_CACHE: &str = "tmpfs /var/cache/tailscale tmpfs nodev,nosuid,mode=0750 0 0\n";

/// `tailscale status --json` and systemd state, shaped for the web UI.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct TailscaleStatus {
    pub installed: bool,
    pub enabled: bool,
    pub service_enabled: bool,
    pub service_active: bool,
    /// Running, NeedsLogin, Stopped, NoState, Starting, or empty when unknown.
    pub backend_state: String,
    pub auth_url: Option<String>,
    pub hostname: Option<String>,
    pub dns_name: Option<String>,
    pub tailscale_ips: Vec<String>,
    pub online: bool,
    pub version: Option<String>,
    pub health: Vec<String>,
    pub login_server: Option<String>,
    pub tailscale_hostname: Option<String>,
    pub advertise_tags: Vec<String>,
    pub accept_routes: bool,
    pub accept_dns: bool,
    pub enrollment_key_saved: bool,
    pub error: Option<String>,
}

/// The bits of `tailscale status --json` the UI reads.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedStatus {
    pub backend_state: String,
    pub auth_url: Option<String>,
    pub hostname: Option<String>,
    pub dns_name: Option<String>,
    pub tailscale_ips: Vec<String>,
    pub online: bool,
    pub health: Vec<String>,
}

pub fn parse_status_json(raw: &str) -> Result<ParsedStatus, String> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid status JSON: {e}"))?;
    let text = |key: &str| {
        value
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let backend_state = text("BackendState").unwrap_or("").to_string();
    let auth_url = text("AuthURL").map(str::to_string);
    let self_node = value.get("Self");
    let hostname = self_node
        .and_then(|n| n.get("HostName"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let dns_name = self_node
        .and_then(|n| n.get("DNSName"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().trim_end_matches('.'))
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let ips = self_node
        .and_then(|n| n.get("TailscaleIPs"))
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let online = self_node
        .and_then(|n| n.get("Online"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let health = value
        .get("Health")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok(ParsedStatus {
        backend_state,
        auth_url,
        hostname,
        dns_name,
        tailscale_ips: ips,
        online,
        health,
    })
}

/// True when both binaries from the distribution package are present.
pub fn installed() -> bool {
    [
        "/usr/bin/tailscale",
        "/usr/sbin/tailscale",
        "/usr/local/bin/tailscale",
    ]
    .iter()
    .any(|p| Path::new(p).exists())
        && ["/usr/sbin/tailscaled", "/usr/bin/tailscaled"]
            .iter()
            .any(|p| Path::new(p).exists())
}

fn read_os_release_field(field: &str) -> Option<String> {
    let text = fs::read_to_string("/etc/os-release").ok()?;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key == field {
            return Some(value.trim().trim_matches('"').to_string());
        }
    }
    None
}

/// Pick the Tailscale package repository for this board/OS.
fn apt_repo_base(codename: &str, arch: &str) -> Result<String, String> {
    let flavor = match arch {
        "aarch64" | "x86_64" => "debian",
        "armv7l" | "armv6l" => "raspbian",
        other => {
            return Err(format!(
                "Tailscale packages are not available for this CPU architecture ({other})"
            ));
        }
    };
    if !matches!(codename, "bullseye" | "bookworm" | "trixie") {
        return Err(format!(
            "Tailscale packages are not available for this OS release ({codename})"
        ));
    }
    Ok(format!(
        "https://pkgs.tailscale.com/stable/{flavor}/{codename}"
    ))
}

async fn install_tailscale(emitter: &SetupEmitter) -> Result<()> {
    let codename = read_os_release_field("VERSION_CODENAME")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ConfigError(
                "Could not read this system's Debian release name to install Tailscale".into(),
            )
        })?;
    let arch = sentryusb_shell::run("uname", &["-m"])
        .await
        .unwrap_or_default()
        .trim()
        .to_string();
    let base = apt_repo_base(&codename, &arch).map_err(ConfigError)?;
    emitter.progress(&format!(
        "Adding the Tailscale package repository ({codename}, {arch})..."
    ));

    let key_url = format!("{base}.noarmor.gpg");
    let list_url = format!("{base}.tailscale-keyring.list");
    let key_tmp = "/tmp/sentryusb-tailscale-archive-keyring.gpg";
    let _ = fs::remove_file(key_tmp);

    let _ = fs::create_dir_all("/usr/share/keyrings");
    sentryusb_shell::run_with_timeout(
        Duration::from_secs(60),
        "curl",
        &["-fsSL", "--max-time", "45", "-o", key_tmp, &key_url],
    )
    .await
    .context("could not download the Tailscale archive key")?;
    fs::copy(key_tmp, KEYRING_PATH).with_context(|| format!("could not write {KEYRING_PATH}"))?;
    let _ = fs::set_permissions(KEYRING_PATH, fs::Permissions::from_mode(0o644));
    let _ = fs::remove_file(key_tmp);

    let list = sentryusb_shell::run_with_timeout(
        Duration::from_secs(60),
        "curl",
        &["-fsSL", "--max-time", "45", &list_url],
    )
    .await
    .context("could not download the Tailscale package list")?;
    let _ = fs::create_dir_all("/etc/apt/sources.list.d");
    fs::write(APT_LIST_PATH, list).with_context(|| format!("could not write {APT_LIST_PATH}"))?;
    let _ = fs::set_permissions(APT_LIST_PATH, fs::Permissions::from_mode(0o644));

    emitter.progress("Refreshing the package index...");
    sentryusb_shell::run_with_timeout(
        Duration::from_secs(300),
        "apt-get",
        &["-o", "DPkg::Lock::Timeout=120", "update"],
    )
    .await
    .context("apt-get update failed after adding Tailscale")?;

    emitter.progress("Installing Tailscale...");
    crate::apt::apt_install(
        |m| emitter.progress(m),
        &["tailscale"],
        Duration::from_secs(600),
    )
    .await
    .context("failed to install Tailscale")?;
    // read-only setup prunes auto-installed packages later; keep Tailscale.
    let _ = sentryusb_shell::run("apt-mark", &["manual", "tailscale"]).await;
    Ok(())
}

fn is_mount_point(path: &str) -> bool {
    fs::read_to_string("/proc/self/mounts")
        .map(|m| m.lines().any(|l| l.split_whitespace().nth(1) == Some(path)))
        .unwrap_or(false)
}

fn fstab_has_mountpoint(fstab: &str, mountpoint: &str) -> bool {
    fstab.lines().any(|line| {
        let line = line.trim();
        if line.starts_with('#') || line.is_empty() {
            return false;
        }
        line.split_whitespace().nth(1) == Some(mountpoint)
    })
}

fn add_tailscale_fstab_entries(mut fstab: String) -> String {
    if !fstab_has_mountpoint(&fstab, STATE_MOUNT) {
        if !fstab.is_empty() && !fstab.ends_with('\n') {
            fstab.push('\n');
        }
        fstab.push_str(FSTAB_BIND);
    }
    if !fstab_has_mountpoint(&fstab, CACHE_MOUNT) {
        if !fstab.is_empty() && !fstab.ends_with('\n') {
            fstab.push('\n');
        }
        fstab.push_str(FSTAB_CACHE);
    }
    fstab
}

/// Make `/var/lib/tailscale` a bind mount of `/mutable/.tailscale` and give
/// the cache a tmpfs, so tailscaled works across the read-only root reboot.
pub async fn ensure_persistent_state(emitter: &SetupEmitter) -> Result<()> {
    fs::create_dir_all(STATE_DIR).with_context(|| format!("could not create {STATE_DIR}"))?;
    let _ = fs::set_permissions(STATE_DIR, fs::Permissions::from_mode(0o700));

    // A previous layout (or a package that started before setup) may have
    // written state on the root filesystem; carry it onto /mutable first.
    if !is_mount_point(STATE_MOUNT)
        && Path::new(STATE_MOUNT).exists()
        && !Path::new(STATE_MOUNT).is_symlink()
    {
        let has_root_state = Path::new("/var/lib/tailscale/tailscaled.state").exists();
        let has_mutable_state = Path::new("/mutable/.tailscale/tailscaled.state").exists();
        if has_root_state && !has_mutable_state {
            let _ = sentryusb_shell::run(
                "bash",
                &["-c", "cp -a /var/lib/tailscale/. /mutable/.tailscale/"],
            )
            .await;
        }
    }
    if Path::new(STATE_MOUNT).is_symlink() {
        let _ = fs::remove_file(STATE_MOUNT);
    }
    fs::create_dir_all(STATE_MOUNT).with_context(|| format!("could not create {STATE_MOUNT}"))?;
    let _ = fs::set_permissions(STATE_MOUNT, fs::Permissions::from_mode(0o700));
    fs::create_dir_all(CACHE_MOUNT).with_context(|| format!("could not create {CACHE_MOUNT}"))?;
    let _ = fs::set_permissions(CACHE_MOUNT, fs::Permissions::from_mode(0o750));

    let fstab = fs::read_to_string(FSTAB_PATH).unwrap_or_default();
    let updated = add_tailscale_fstab_entries(fstab.clone());
    if updated != fstab {
        fs::write(FSTAB_PATH, &updated)
            .with_context(|| format!("could not update {FSTAB_PATH}"))?;
        emitter.progress("Added Tailscale's persistent state mount to /etc/fstab.");
    }

    if !is_mount_point(STATE_MOUNT) {
        sentryusb_shell::run("mount", &["--bind", STATE_DIR, STATE_MOUNT])
            .await
            .context("could not bind-mount Tailscale's state directory")?;
    }
    if !is_mount_point(CACHE_MOUNT) {
        let _ = sentryusb_shell::run(
            "mount",
            &[
                "-t",
                "tmpfs",
                "-o",
                "nodev,nosuid,mode=0750",
                "tmpfs",
                CACHE_MOUNT,
            ],
        )
        .await;
    }
    Ok(())
}

fn write_drop_in() -> Result<()> {
    fs::create_dir_all(DROP_IN_DIR).with_context(|| format!("could not create {DROP_IN_DIR}"))?;
    let existing = fs::read_to_string(DROP_IN_PATH).unwrap_or_default();
    if existing != DROP_IN {
        fs::write(DROP_IN_PATH, DROP_IN)
            .with_context(|| format!("could not write {DROP_IN_PATH}"))?;
        let _ = fs::set_permissions(DROP_IN_PATH, fs::Permissions::from_mode(0o644));
    }
    Ok(())
}

/// Write an enrollment key for the next setup run. The file is mode 0600
/// inside a 0700 directory and is consumed (deleted) by the setup runner.
pub fn store_enrollment_key(key: &str) -> std::io::Result<()> {
    fs::create_dir_all(STATE_DIR)?;
    fs::set_permissions(STATE_DIR, fs::Permissions::from_mode(0o700))?;
    let tmp = format!("{ENROLL_KEY_PATH}.tmp");
    let _ = fs::remove_file(&tmp);
    {
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(key.trim().as_bytes())?;
        let _ = file.sync_all();
    }
    fs::rename(&tmp, ENROLL_KEY_PATH)?;
    let _ = fs::set_permissions(ENROLL_KEY_PATH, fs::Permissions::from_mode(0o600));
    Ok(())
}

pub fn clear_enrollment_key() {
    let _ = fs::remove_file(ENROLL_KEY_PATH);
}

/// Read and remove the staged enrollment key, if there is one.
pub fn take_enrollment_key() -> Option<String> {
    let raw = fs::read_to_string(ENROLL_KEY_PATH).ok();
    let _ = fs::remove_file(ENROLL_KEY_PATH);
    raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

struct TempKeyFile {
    path: String,
}

impl TempKeyFile {
    fn write(key: &str) -> std::io::Result<Self> {
        use std::io::Write;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = if Path::new("/run").exists() {
            "/run"
        } else {
            "/tmp"
        };
        let path = format!(
            "{dir}/sentryusb-tailscale-{}-{nonce}.key",
            std::process::id()
        );
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        file.write_all(key.trim().as_bytes())?;
        let _ = file.sync_all();
        Ok(Self { path })
    }
}

impl Drop for TempKeyFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

async fn wait_for_daemon(attempts: u32) -> bool {
    for _ in 0..attempts {
        if sentryusb_shell::run_with_timeout(
            Duration::from_secs(5),
            "tailscale",
            &["status", "--json"],
        )
        .await
        .is_ok()
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    false
}

/// Run `tailscale up` with a one-time key kept in a 0600 file (never argv).
pub async fn up_with_auth_key(
    settings: &sentryusb_config::TailscaleSettings,
    auth_key: &str,
    timeout: Duration,
) -> Result<String, String> {
    let key_file = TempKeyFile::write(auth_key)
        .map_err(|e| format!("could not stage the Tailscale auth key: {e}"))?;
    let mut args = sentryusb_config::tailscale_up_args(settings, Some(&key_file.path));
    args.push("--timeout=60s".into());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = sentryusb_shell::run_with_timeout(timeout, "tailscale", &refs).await;
    drop(key_file);
    result.map_err(|e| e.to_string())
}

/// Start the browser sign-in flow just long enough to surface its URL, but
/// leave it running when called from the API so the login can complete.
async fn prime_login(
    settings: &sentryusb_config::TailscaleSettings,
    wait: Option<Duration>,
) -> Option<String> {
    let args = sentryusb_config::tailscale_up_args(settings, None);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut child = Command::new("tailscale")
        .args(&refs)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let stderr = child.stderr.take()?;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    async fn forward<R: AsyncRead + Unpin>(
        reader: R,
        tx: tokio::sync::mpsc::UnboundedSender<String>,
    ) {
        let mut lines = tokio::io::BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if tx.send(line).is_err() {
                break;
            }
        }
    }
    tokio::spawn(forward(stdout, tx.clone()));
    tokio::spawn(forward(stderr, tx));

    let Some(wait) = wait else {
        // API path: leave the process running until sign-in completes or
        // the daemon is stopped; the status endpoint reports AuthURL.
        tokio::spawn(async move {
            while let Some(line) = rx.recv().await {
                if extract_url(&line).is_some() {
                    tracing::info!("Tailscale sign-in URL is available in /api/tailscale/status");
                }
            }
            let _ = child.wait().await;
        });
        return None;
    };

    let deadline = tokio::time::sleep(wait);
    tokio::pin!(deadline);
    let mut found = None;
    loop {
        tokio::select! {
            _ = &mut deadline => break,
            line = rx.recv() => match line {
                Some(line) => {
                    if let Some(url) = extract_url(&line) { found = Some(url); break; }
                }
                None => break,
            },
            _ = child.wait() => break,
        }
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
    found
}

fn extract_url(line: &str) -> Option<String> {
    line.split_whitespace()
        .find(|word| word.starts_with("http://") || word.starts_with("https://"))
        .map(|word| {
            word.trim_matches(|c| matches!(c, '"' | '\'' | ',' | '.'))
                .to_string()
        })
        .filter(|url| url.len() > 8)
}

pub async fn check_status() -> TailscaleStatus {
    let config_path = sentryusb_config::find_config_path();
    let config = sentryusb_config::parse_file(config_path)
        .map(|(active, _)| active)
        .unwrap_or_default();
    let settings_result = sentryusb_config::validate_tailscale_settings(&config);
    let settings = settings_result.clone().unwrap_or_default();

    let installed = installed();
    let mut status = TailscaleStatus {
        installed,
        enabled: settings.enabled,
        login_server: settings.login_server.clone(),
        tailscale_hostname: settings.hostname.clone(),
        advertise_tags: settings.advertise_tags.clone(),
        accept_routes: settings.accept_routes,
        accept_dns: settings.accept_dns,
        enrollment_key_saved: Path::new(ENROLL_KEY_PATH).exists(),
        ..TailscaleStatus::default()
    };
    if let Err(error) = settings_result {
        status.error = Some(error);
    }
    if !installed {
        return status;
    }

    status.service_enabled = sentryusb_shell::run("systemctl", &["-q", "is-enabled", "tailscaled"])
        .await
        .is_ok();
    status.service_active = sentryusb_shell::run("systemctl", &["-q", "is-active", "tailscaled"])
        .await
        .is_ok();
    if let Ok(version) =
        sentryusb_shell::run_with_timeout(Duration::from_secs(5), "tailscale", &["version"]).await
    {
        status.version = version
            .lines()
            .next()
            .map(|l| l.trim().to_string())
            .filter(|s| !s.is_empty());
    }
    match sentryusb_shell::run_with_timeout(
        Duration::from_secs(5),
        "tailscale",
        &["status", "--json"],
    )
    .await
    {
        Ok(raw) => match parse_status_json(&raw) {
            Ok(parsed) => {
                status.backend_state = parsed.backend_state;
                status.auth_url = parsed.auth_url;
                status.hostname = parsed.hostname;
                status.dns_name = parsed.dns_name;
                status.tailscale_ips = parsed.tailscale_ips;
                status.online = parsed.online;
                status.health = parsed.health;
            }
            Err(error) => status.error = Some(error),
        },
        Err(error) => {
            if status.service_active {
                status.error = Some(error.to_string());
            }
        }
    }
    status
}

/// API helper: start `tailscale up` in the background without an auth key.
pub async fn begin_browser_login() -> Result<(), String> {
    let config_path = sentryusb_config::find_config_path();
    let (active, _) = sentryusb_config::parse_file(config_path)
        .map_err(|e| format!("could not read configuration: {e}"))?;
    let settings = sentryusb_config::validate_tailscale_settings(&active)?;
    if !settings.enabled {
        return Err("Enable Tailscale and apply the settings first".into());
    }
    if !installed() {
        return Err("Tailscale is not installed yet. Apply the Tailscale settings first.".into());
    }
    prime_login(&settings, None).await;
    Ok(())
}

pub async fn configure(env: &SetupEnv, emitter: &SetupEmitter) -> Result<bool> {
    let settings =
        sentryusb_config::validate_tailscale_settings(&env.config).map_err(ConfigError)?;

    if !settings.enabled {
        let installed_now = installed();
        let service_enabled = installed_now
            && sentryusb_shell::run("systemctl", &["-q", "is-enabled", "tailscaled"])
                .await
                .is_ok();
        let service_active = installed_now
            && sentryusb_shell::run("systemctl", &["-q", "is-active", "tailscaled"])
                .await
                .is_ok();
        if service_enabled || service_active {
            emitter.begin_phase("tailscale", "Tailscale VPN");
            emitter.progress("Disabling Tailscale...");
            let _ = sentryusb_shell::run("tailscale", &["down"]).await;
            let _ = sentryusb_shell::run("systemctl", &["disable", "--now", "tailscaled"]).await;
        }
        clear_enrollment_key();
        return Ok(false);
    }

    let mut announced = false;
    let mut announce = |what: &str| {
        if !announced {
            emitter.begin_phase("tailscale", "Tailscale VPN");
            announced = true;
        }
        emitter.progress(what);
    };

    if !installed() {
        announce("Installing Tailscale...");
        install_tailscale(emitter).await?;
    }

    // Stop tailscaled before changing the state mount if the bind is not in
    // place yet; a fresh install usually is not running, but a re-run may be.
    if !is_mount_point(STATE_MOUNT)
        && sentryusb_shell::run("systemctl", &["-q", "is-active", "tailscaled"])
            .await
            .is_ok()
    {
        let _ = sentryusb_shell::run("systemctl", &["stop", "tailscaled"]).await;
    }
    ensure_persistent_state(emitter).await?;
    write_drop_in()?;

    announce("Starting Tailscale...");
    let _ = sentryusb_shell::run("systemctl", &["daemon-reload"]).await;
    let _ = sentryusb_shell::run("systemctl", &["enable", "tailscaled"]).await;
    sentryusb_shell::run_with_timeout(
        Duration::from_secs(30),
        "systemctl",
        &["restart", "tailscaled"],
    )
    .await
    .context("could not start tailscaled")?;
    if !wait_for_daemon(30).await {
        return Err(
            ConfigError("Tailscale started but its daemon did not become ready".into()).into(),
        );
    }

    if let Some(key) = take_enrollment_key() {
        announce("Joining the tailnet with the enrollment key...");
        match up_with_auth_key(&settings, &key, Duration::from_secs(75)).await {
            Ok(_) => {
                emitter.progress("Tailscale joined the tailnet.");
            }
            Err(error) => {
                return Err(
                    ConfigError(format!("Tailscale could not join the tailnet: {error}")).into(),
                );
            }
        }
    } else {
        let current = check_status().await;
        if current.backend_state == "Running" {
            announce("Tailscale is connected.");
        } else {
            announce(
                "Tailscale enabled. Sign in from Settings → Network & Remote Access to finish joining.",
            );
            if let Some(url) = prime_login(&settings, Some(Duration::from_secs(5))).await {
                emitter.progress(&format!("Tailscale sign-in URL: {url}"));
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sentryusb_config::{
        TAILSCALE_ACCEPT_DNS_KEY, TAILSCALE_ACCEPT_ROUTES_KEY, TAILSCALE_ADVERTISE_TAGS_KEY,
        TAILSCALE_ENABLED_KEY, TAILSCALE_HOSTNAME_KEY, TAILSCALE_LOGIN_SERVER_KEY,
    };

    #[test]
    fn parses_running_status() {
        let raw = r#"{
            "BackendState": "Running",
            "AuthURL": "",
            "Health": [],
            "Self": {
                "HostName": "sentryusb-01",
                "DNSName": "sentryusb-01.tailnet.ts.net.",
                "TailscaleIPs": ["100.64.0.10", "fd7a:115c:a1e0::10"],
                "Online": true
            }
        }"#;
        let parsed = parse_status_json(raw).unwrap();
        assert_eq!(parsed.backend_state, "Running");
        assert_eq!(parsed.auth_url, None);
        assert_eq!(parsed.hostname.as_deref(), Some("sentryusb-01"));
        assert_eq!(
            parsed.dns_name.as_deref(),
            Some("sentryusb-01.tailnet.ts.net")
        );
        assert_eq!(
            parsed.tailscale_ips,
            vec!["100.64.0.10", "fd7a:115c:a1e0::10"]
        );
        assert!(parsed.online);
    }

    #[test]
    fn parses_needs_login_status() {
        let raw = r#"{
            "BackendState": "NeedsLogin",
            "AuthURL": "https://login.tailscale.com/a/abcdef",
            "Self": {"HostName": "sentryusb-01", "Online": false, "TailscaleIPs": []}
        }"#;
        let parsed = parse_status_json(raw).unwrap();
        assert_eq!(parsed.backend_state, "NeedsLogin");
        assert_eq!(
            parsed.auth_url.as_deref(),
            Some("https://login.tailscale.com/a/abcdef")
        );
        assert!(!parsed.online);
        assert!(parse_status_json("not json").is_err());
    }

    #[test]
    fn extracts_url_from_tailscale_output() {
        assert_eq!(
            extract_url("To authenticate, visit: https://login.tailscale.com/a/abc123"),
            Some("https://login.tailscale.com/a/abc123".into())
        );
        assert_eq!(
            extract_url("Open http://headscale.local/register/xyz."),
            Some("http://headscale.local/register/xyz".into())
        );
        assert_eq!(extract_url("no link here"), None);
    }

    #[test]
    fn chooses_tailscale_package_repo_for_arch_and_release() {
        assert_eq!(
            apt_repo_base("bookworm", "aarch64").unwrap(),
            "https://pkgs.tailscale.com/stable/debian/bookworm"
        );
        assert_eq!(
            apt_repo_base("trixie", "armv7l").unwrap(),
            "https://pkgs.tailscale.com/stable/raspbian/trixie"
        );
        assert!(apt_repo_base("bookworm", "riscv64").is_err());
        assert!(apt_repo_base("stretch", "aarch64").is_err());
    }

    #[test]
    fn adds_tailscale_fstab_entries_once() {
        let base = "proc /proc proc defaults 0 0\n".to_string();
        let once = add_tailscale_fstab_entries(base.clone());
        assert!(once.contains(STATE_MOUNT));
        assert!(once.contains(CACHE_MOUNT));
        assert!(once.contains("nofail"));
        let twice = add_tailscale_fstab_entries(once.clone());
        assert_eq!(once, twice);
        // Existing entries for the mount points are left alone.
        let existing = "LABEL=foo /var/lib/tailscale ext4 defaults 0 0\n";
        assert_eq!(
            add_tailscale_fstab_entries(existing.to_string())
                .matches("/var/lib/tailscale")
                .count(),
            1
        );
    }

    #[test]
    fn parse_fixture_uses_expected_keys() {
        let mut cfg = sentryusb_config::SetupConfig::new();
        cfg.insert(TAILSCALE_ENABLED_KEY.into(), "true".into());
        cfg.insert(
            TAILSCALE_LOGIN_SERVER_KEY.into(),
            "https://headscale.example.com".into(),
        );
        cfg.insert(TAILSCALE_HOSTNAME_KEY.into(), "sentryusb-01".into());
        cfg.insert(TAILSCALE_ADVERTISE_TAGS_KEY.into(), "tag:sentryusb".into());
        cfg.insert(TAILSCALE_ACCEPT_ROUTES_KEY.into(), "true".into());
        cfg.insert(TAILSCALE_ACCEPT_DNS_KEY.into(), "true".into());
        let settings = sentryusb_config::validate_tailscale_settings(&cfg).unwrap();
        assert!(settings.enabled);
        assert_eq!(
            settings.login_server.as_deref(),
            Some("https://headscale.example.com")
        );
    }
}
