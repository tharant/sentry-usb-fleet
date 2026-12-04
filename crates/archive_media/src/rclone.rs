//! Reading and editing rclone's INI config file.
//!
//! The file is flat INI: `[remote]` sections holding `key = value` lines,
//! with `#`/`;` comments and blank lines between them. S3 credentials live
//! here and nowhere else, so an edit must leave every other byte of the file
//! alone — a user's OAuth remote, comments and an encrypted config all have
//! to survive a wizard re-run.

use std::collections::BTreeMap;

use anyhow::{Result, bail};

/// Marker rclone writes on the first non-comment line of an encrypted
/// config (`RCLONE_ENCRYPT_V0:` today; later versions bump the digit).
pub const ENCRYPTED_MARKER: &str = "RCLONE_ENCRYPT_V";

/// Remote name the setup wizard writes.
pub const WIZARD_REMOTE: &str = "sentryusb-s3";

/// Keys the wizard writes; every other key in an existing section is kept.
const WIZARD_KEYS: &[&str] = &[
    "type",
    "provider",
    "env_auth",
    "access_key_id",
    "secret_access_key",
    "endpoint",
    "region",
    "force_path_style",
    "no_check_bucket",
];

/// Field names whose values are credentials, never shown by `Debug`.
const SECRET_FIELDS: &[&str] = &[
    "secret_access_key",
    "session_token",
    "token",
    "pass",
    "password",
    "password2",
    "client_secret",
    "key",
];

/// Placeholder `Debug` prints instead of a secret.
pub(crate) const REDACTED: &str = "<redacted>";

/// One `[remote]` section of an rclone config.
#[derive(Clone, PartialEq, Eq)]
pub struct RcloneRemote {
    pub name: String,
    /// The section's `type` value (`s3`, `drive`, `crypt`, ...).
    pub kind: String,
    pub fields: BTreeMap<String, String>,
}

impl std::fmt::Debug for RcloneRemote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let fields: BTreeMap<&str, &str> = self
            .fields
            .iter()
            .map(|(key, value)| {
                let shown = if SECRET_FIELDS.contains(&key.as_str()) {
                    REDACTED
                } else {
                    value.as_str()
                };
                (key.as_str(), shown)
            })
            .collect();
        f.debug_struct("RcloneRemote")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("fields", &fields)
            .finish()
    }
}

/// What the wizard writes into [`WIZARD_REMOTE`].
#[derive(Clone, PartialEq, Eq)]
pub struct S3RemoteSpec {
    pub endpoint: String,
    pub region: String,
    pub access_key_id: String,
    /// `None` keeps whatever secret the section already holds, so a re-run
    /// with a blank password box doesn't erase the stored key.
    pub secret_access_key: Option<String>,
    pub path_style: bool,
}

impl std::fmt::Debug for S3RemoteSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3RemoteSpec")
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("access_key_id", &self.access_key_id)
            .field(
                "secret_access_key",
                &self.secret_access_key.as_ref().map(|_| REDACTED),
            )
            .field("path_style", &self.path_style)
            .finish()
    }
}

/// True for an rclone config that was encrypted with `rclone config
/// encryption set`. It cannot be read or edited without the password.
///
/// Like rclone's own `Decrypt`, this looks at the first line that isn't
/// blank or a `#`/`;` comment: rclone writes a comment header first.
pub fn is_encrypted(text: &str) -> bool {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#') && !line.starts_with(';'))
        .is_some_and(|line| line.starts_with(ENCRYPTED_MARKER))
}

/// Parses every `[remote]` section, in file order.
pub fn parse_rclone_conf(text: &str) -> Result<Vec<RcloneRemote>> {
    if is_encrypted(text) {
        bail!("rclone.conf is encrypted");
    }

    let mut remotes: Vec<RcloneRemote> = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = section_name(line) {
            remotes.push(RcloneRemote {
                name: name.to_string(),
                kind: String::new(),
                fields: BTreeMap::new(),
            });
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            bail!("rclone.conf line {} is not `key = value`", idx + 1);
        };
        let Some(remote) = remotes.last_mut() else {
            bail!("rclone.conf line {} is outside a [section]", idx + 1);
        };
        let key = key.trim();
        if key.is_empty() {
            bail!("rclone.conf line {} has an empty key", idx + 1);
        }
        remote
            .fields
            .insert(key.to_string(), value.trim().to_string());
    }

    for remote in &mut remotes {
        remote.kind = remote.fields.get("type").cloned().unwrap_or_default();
    }
    Ok(remotes)
}

/// Returns the section name for a line like `[name]`.
fn section_name(line: &str) -> Option<&str> {
    line.strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

/// Replaces or appends the `[name]` section, preserving every other byte.
///
/// Errors rather than touching an encrypted config, a spec without a usable
/// secret, or an endpoint that isn't an absolute http(s) URL.
pub fn upsert_s3_remote(text: &str, name: &str, spec: &S3RemoteSpec) -> Result<String> {
    if is_encrypted(text) {
        bail!("rclone.conf is encrypted; edit it with rclone config");
    }
    validate_name(name)?;
    validate_endpoint(&spec.endpoint)?;
    validate_value("access_key_id", &spec.access_key_id)?;
    validate_value("endpoint", &spec.endpoint)?;
    validate_value("region", &spec.region)?;

    let existing = parse_rclone_conf(text)?
        .into_iter()
        .find(|remote| remote.name == name);
    let secret = match spec.secret_access_key.as_deref().map(str::trim) {
        Some(secret) if !secret.is_empty() => secret.to_string(),
        _ => match existing
            .as_ref()
            .and_then(|remote| remote.fields.get("secret_access_key"))
        {
            Some(secret) if !secret.is_empty() => secret.clone(),
            _ => bail!("secret_access_key is required for a new remote"),
        },
    };
    validate_value("secret_access_key", &secret)?;

    let mut block: Vec<String> = vec![format!("[{}]", name)];
    let mut push = |key: &str, value: &str| block.push(format!("{} = {}", key, value));
    push("type", "s3");
    push("provider", "Other");
    push("env_auth", "false");
    push("access_key_id", spec.access_key_id.trim());
    push("secret_access_key", &secret);
    push("endpoint", spec.endpoint.trim());
    if !spec.region.trim().is_empty() {
        push("region", spec.region.trim());
    }
    push(
        "force_path_style",
        if spec.path_style { "true" } else { "false" },
    );
    push("no_check_bucket", "true");
    // Keep settings the wizard doesn't own (chunk_size, --s3-* tunables).
    if let Some(existing) = &existing {
        for (key, value) in &existing.fields {
            if !WIZARD_KEYS.contains(&key.as_str()) {
                push(key, value);
            }
        }
    }

    let mut lines: Vec<String> = text.split_inclusive('\n').map(str::to_string).collect();
    let header = format!("[{}]", name);
    let start = lines.iter().position(|line| line.trim() == header);

    match start {
        Some(start) => {
            // The section ends at the next header.
            let end = lines
                .iter()
                .enumerate()
                .skip(start + 1)
                .find(|(_, line)| section_name(line.trim()).is_some())
                .map_or(lines.len(), |(idx, _)| idx);
            // Replace through the section's last `key = value` line. Blank
            // lines and comments after it (often a note about the next
            // section) belong to what follows and are kept.
            let keep_from = lines[start..end]
                .iter()
                .rposition(|line| {
                    let line = line.trim();
                    !line.is_empty() && !line.starts_with('#') && !line.starts_with(';')
                })
                .map_or(start + 1, |idx| start + idx + 1);
            let replacement: Vec<String> = block.iter().map(|line| format!("{line}\n")).collect();
            lines.splice(start..keep_from, replacement);
            Ok(lines.concat())
        }
        None => {
            let mut out = text.to_string();
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            if !out.is_empty() {
                out.push('\n');
            }
            for line in &block {
                out.push_str(line);
                out.push('\n');
            }
            Ok(out)
        }
    }
}

fn validate_name(name: &str) -> Result<()> {
    if name.trim().is_empty() || name.contains(['[', ']', '\n', '\r']) || name.trim() != name {
        bail!("invalid rclone remote name {:?}", name);
    }
    Ok(())
}

/// Requires an absolute http(s) URL with a host and no whitespace.
fn validate_endpoint(endpoint: &str) -> Result<()> {
    let endpoint = endpoint.trim();
    let rest = endpoint
        .strip_prefix("http://")
        .or_else(|| endpoint.strip_prefix("https://"));
    let Some(rest) = rest else {
        bail!("endpoint must be an http:// or https:// URL");
    };
    if rest.is_empty() || rest.starts_with('/') {
        bail!("endpoint must be an http:// or https:// URL");
    }
    if endpoint
        .chars()
        .any(|c| c.is_whitespace() || c.is_control())
    {
        bail!("endpoint must not contain whitespace");
    }
    Ok(())
}

/// rclone's INI has no quoting syntax; a newline would forge a new key.
fn validate_value(key: &str, value: &str) -> Result<()> {
    if value.contains(['\n', '\r']) {
        bail!("{} must not contain a newline", key);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GDRIVE_CONF: &str = "# rclone config file\n\
# Generated by rclone 1.60.1\n\
\n\
[gdrive]\n\
type = drive\n\
scope = drive\n\
token = {\"access_token\":\"ya29.x\",\"expiry\":\"2025-01-01T00:00:00Z\"}\n";

    fn spec() -> S3RemoteSpec {
        S3RemoteSpec {
            endpoint: "http://10.0.1.25:3900".into(),
            region: "garage".into(),
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: Some("wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into()),
            path_style: true,
        }
    }

    #[test]
    fn upsert_appends_to_empty_and_to_conf_with_gdrive_remote() {
        let out = upsert_s3_remote("", WIZARD_REMOTE, &spec()).unwrap();
        assert!(out.starts_with("[sentryusb-s3]\n"), "{out}");
        assert!(out.contains("type = s3\n"), "{out}");

        let out = upsert_s3_remote(GDRIVE_CONF, WIZARD_REMOTE, &spec()).unwrap();
        assert!(
            out.starts_with(GDRIVE_CONF),
            "gdrive section changed: {out}"
        );
        assert!(out.contains("\n[sentryusb-s3]\n"), "{out}");

        let parsed = parse_rclone_conf(&out).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "gdrive");
        assert_eq!(parsed[0].kind, "drive");
        assert_eq!(parsed[1].name, WIZARD_REMOTE);
    }

    #[test]
    fn upsert_replaces_only_named_section() {
        let before = "[a]\ntype = drive\n\n\
[sentryusb-s3]\n\
type = s3\n\
endpoint = http://old.example:9000\n\
secret_access_key = oldsecret\n\
chunk_size = 5M\n\
\n\
[b]\n\
type = local\n";
        let out = upsert_s3_remote(before, WIZARD_REMOTE, &spec()).unwrap();
        assert!(out.starts_with("[a]\ntype = drive\n\n"), "{out}");
        assert!(out.ends_with("\n\n[b]\ntype = local\n"), "{out}");
        assert!(!out.contains("old.example"), "{out}");
        assert!(!out.contains("oldsecret"), "{out}");
        assert!(out.contains("endpoint = http://10.0.1.25:3900\n"), "{out}");
        assert!(out.contains("chunk_size = 5M\n"), "unknown key lost: {out}");
        assert_eq!(out.matches("[sentryusb-s3]").count(), 1, "{out}");
    }

    #[test]
    fn blank_secret_keeps_existing() {
        let before = upsert_s3_remote("", WIZARD_REMOTE, &spec()).unwrap();
        let mut next = spec();
        next.endpoint = "http://10.0.1.26:3900".into();
        next.secret_access_key = None;
        let out = upsert_s3_remote(&before, WIZARD_REMOTE, &next).unwrap();
        assert!(
            out.contains("secret_access_key = wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY\n"),
            "{out}"
        );
        assert!(out.contains("endpoint = http://10.0.1.26:3900\n"), "{out}");
    }

    #[test]
    fn blank_secret_without_existing_is_error() {
        let mut next = spec();
        next.secret_access_key = None;
        let err = upsert_s3_remote("", WIZARD_REMOTE, &next).unwrap_err();
        assert!(err.to_string().contains("secret"), "{err}");
    }

    /// What `rclone config encryption set` (v1.60.1) actually writes.
    pub(crate) const ENCRYPTED_CONF: &str = "# Encrypted rclone configuration File\n\n\
RCLONE_ENCRYPT_V0:\n\
Ae3jvR9mH4y0k8m3l1gC1bVp4sTl0yB0ZcQ2u8b8Ym7GmXhR5Yw+JmQp1Q==\n";

    #[test]
    fn encrypted_conf_is_refused() {
        for encrypted in [
            ENCRYPTED_CONF,
            "RCLONE_ENCRYPT_V0:\nU2FsdGVkX1+abc\n",
            "; note\n  \n\tRCLONE_ENCRYPT_V0:\nabc\n",
            "# newer rclone\nRCLONE_ENCRYPT_V1:\nabc\n",
        ] {
            assert!(is_encrypted(encrypted), "{encrypted:?}");
            let err = upsert_s3_remote(encrypted, WIZARD_REMOTE, &spec()).unwrap_err();
            assert!(err.to_string().contains("encrypted"), "{err}");
            let err = parse_rclone_conf(encrypted).unwrap_err();
            assert!(err.to_string().contains("encrypted"), "{err}");
        }
        assert!(!is_encrypted(""));
        assert!(!is_encrypted(GDRIVE_CONF));
        assert!(!is_encrypted(
            "# RCLONE_ENCRYPT_V0: in a comment\n[a]\ntype = local\n"
        ));
    }

    #[test]
    fn upsert_keeps_comment_above_following_section() {
        let before = "[sentryusb-s3]\n\
type = s3\n\
endpoint = http://old.example:9000\n\
secret_access_key = oldsecret\n\
\n\
# Personal Google Drive, set up by hand\n\
[gdrive]\n\
type = drive\n";
        let out = upsert_s3_remote(before, WIZARD_REMOTE, &spec()).unwrap();
        assert!(
            out.ends_with("no_check_bucket = true\n\n# Personal Google Drive, set up by hand\n[gdrive]\ntype = drive\n"),
            "{out}"
        );

        // A trailing comment on the last section survives too.
        let before = "[sentryusb-s3]\ntype = s3\nsecret_access_key = x\n# keep me\n";
        let out = upsert_s3_remote(before, WIZARD_REMOTE, &spec()).unwrap();
        assert!(
            out.ends_with("no_check_bucket = true\n# keep me\n"),
            "{out}"
        );
    }

    #[test]
    fn debug_output_redacts_secrets() {
        let secret = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
        let shown = format!("{:?}", spec());
        assert!(!shown.contains(secret), "{shown}");
        assert!(shown.contains("<redacted>"), "{shown}");
        assert!(shown.contains("AKIAIOSFODNN7EXAMPLE"), "{shown}");

        let text = upsert_s3_remote(GDRIVE_CONF, WIZARD_REMOTE, &spec()).unwrap();
        let remotes = parse_rclone_conf(&text).unwrap();
        let shown = format!("{remotes:?}");
        assert!(!shown.contains(secret), "{shown}");
        assert!(!shown.contains("ya29.x"), "OAuth token shown: {shown}");
        assert!(shown.contains("http://10.0.1.25:3900"), "{shown}");
    }

    #[test]
    fn endpoint_must_be_http_or_https_url() {
        for bad in ["10.0.1.25:3900", "ftp://10.0.1.25", "http://", "https:///x"] {
            let mut next = spec();
            next.endpoint = bad.into();
            assert!(
                upsert_s3_remote("", WIZARD_REMOTE, &next).is_err(),
                "{bad} was accepted"
            );
        }
    }

    #[test]
    fn writes_no_check_bucket_and_path_style() {
        let out = upsert_s3_remote("", WIZARD_REMOTE, &spec()).unwrap();
        assert!(out.contains("force_path_style = true\n"), "{out}");
        assert!(out.contains("no_check_bucket = true\n"), "{out}");

        let mut virtual_host = spec();
        virtual_host.path_style = false;
        let out = upsert_s3_remote("", WIZARD_REMOTE, &virtual_host).unwrap();
        assert!(out.contains("force_path_style = false\n"), "{out}");
    }

    #[test]
    fn roundtrips_through_parse_rclone_conf() {
        let out = upsert_s3_remote("", WIZARD_REMOTE, &spec()).unwrap();
        let parsed = parse_rclone_conf(&out).unwrap();
        assert_eq!(parsed.len(), 1);
        let remote = &parsed[0];
        assert_eq!(remote.name, WIZARD_REMOTE);
        assert_eq!(remote.kind, "s3");
        assert_eq!(remote.fields["endpoint"], "http://10.0.1.25:3900");
        assert_eq!(remote.fields["region"], "garage");
        assert_eq!(remote.fields["access_key_id"], "AKIAIOSFODNN7EXAMPLE");
        assert_eq!(remote.fields["force_path_style"], "true");
        assert!(!remote.fields["provider"].is_empty());
    }

    #[test]
    fn upgrade_from_previous_release_conf_untouched_until_upsert() {
        // An install from before this feature: other remotes, no S3 remote.
        let parsed = parse_rclone_conf(GDRIVE_CONF).unwrap();
        assert_eq!(parsed.len(), 1);
        assert!(parsed.iter().all(|remote| remote.name != WIZARD_REMOTE));

        let out = upsert_s3_remote(GDRIVE_CONF, WIZARD_REMOTE, &spec()).unwrap();
        assert_eq!(
            out.strip_prefix(GDRIVE_CONF).unwrap().trim_start(),
            upsert_s3_remote("", WIZARD_REMOTE, &spec())
                .unwrap()
                .trim_start()
        );
    }
}
