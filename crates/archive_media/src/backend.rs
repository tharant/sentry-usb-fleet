//! Picks the archive backend the media endpoint can stream from.
//!
//! Only S3 remotes written as plain rclone `type = s3` sections can be
//! presigned; everything else is reported as unstreamable with a reason the
//! UI can show.

use std::collections::HashMap;

use crate::rclone::{is_encrypted, parse_rclone_conf};

/// Where archived objects live and how to sign for them.
#[derive(Clone, PartialEq, Eq)]
pub struct S3Target {
    /// `scheme://host[:port]`, without a trailing `/`.
    pub endpoint: String,
    pub region: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    /// `true`: `endpoint/bucket/key`; `false`: `bucket.endpoint/key`.
    pub path_style: bool,
    pub bucket: String,
    /// Key prefix inside the bucket, without leading or trailing `/`.
    pub prefix: String,
}

impl std::fmt::Debug for S3Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Target")
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &crate::rclone::REDACTED)
            .field("path_style", &self.path_style)
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .finish()
    }
}

/// Why archived clips can't be streamed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unstreamable {
    /// The archive isn't an S3 bucket (CIFS, NFS, rsync, a non-S3 rclone remote).
    Backend,
    /// The rclone remote is missing, encrypted, or incomplete.
    Config,
    /// No archive is configured.
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Backend {
    S3(S3Target),
    Unstreamable { kind: String, reason: Unstreamable },
}

/// conf = the active map from `sentryusb_config::parse_file(..)?.0`;
/// archive_media doesn't depend on sentryusb-config. `rclone_conf` is the
/// text of `/root/.config/rclone/rclone.conf`, or `None` if unreadable.
pub fn load_backend(conf: &HashMap<String, String>, rclone_conf: Option<&str>) -> Backend {
    let system = conf
        .get("ARCHIVE_SYSTEM")
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_default();
    match system.as_str() {
        // Same spelling rules as the setup runner's ArchiveSystem::from_config.
        "" | "none" => unstreamable("none", Unstreamable::None),
        "rclone" => match load_rclone_s3(conf, rclone_conf) {
            Ok(target) => Backend::S3(target),
            Err(reason) => unstreamable("rclone", reason),
        },
        other => unstreamable(other, Unstreamable::Backend),
    }
}

fn unstreamable(kind: &str, reason: Unstreamable) -> Backend {
    Backend::Unstreamable {
        kind: kind.to_string(),
        reason,
    }
}

/// Providers rclone always addresses virtual-host style, whatever
/// `force_path_style` says. Matches `setQuirks` in rclone 1.60.1
/// `backend/s3/s3.go`, the version Debian 13 packages and setup installs.
const VIRTUAL_HOST_PROVIDERS: &[&str] = &[
    "AWS",
    "Alibaba",
    "DigitalOcean",
    "Dreamhost",
    "HuaweiOBS",
    "LyveCloud",
    "Netease",
    "Qiniu",
    "RackCorp",
    "Scaleway",
    "Storj",
    "TencentCOS",
    "Wasabi",
];

fn load_rclone_s3(
    conf: &HashMap<String, String>,
    rclone_conf: Option<&str>,
) -> Result<S3Target, Unstreamable> {
    let drive = conf.get("RCLONE_DRIVE").map(|s| s.trim()).unwrap_or("");
    // On-the-fly (`:s3,…`) and connection-string remotes aren't in the file.
    if drive.is_empty() || drive.starts_with(':') || drive.contains(',') {
        return Err(Unstreamable::Config);
    }

    let path = conf
        .get("RCLONE_PATH")
        .map(|s| s.trim().trim_matches('/'))
        .unwrap_or("");
    let (bucket, prefix) = match path.split_once('/') {
        Some((bucket, prefix)) => (bucket, prefix.trim_matches('/')),
        None => (path, ""),
    };
    if bucket.is_empty() {
        return Err(Unstreamable::Config);
    }

    let text = rclone_conf.ok_or(Unstreamable::Config)?;
    if is_encrypted(text) {
        return Err(Unstreamable::Config);
    }
    let remote = parse_rclone_conf(text)
        .map_err(|_| Unstreamable::Config)?
        .into_iter()
        .find(|remote| remote.name == drive)
        .ok_or(Unstreamable::Config)?;
    if remote.kind != "s3" {
        return Err(Unstreamable::Backend);
    }

    let field = |key: &str| {
        remote
            .fields
            .get(key)
            .map(|v| v.trim())
            .filter(|v| !v.is_empty())
    };
    let access_key_id = field("access_key_id").ok_or(Unstreamable::Config)?;
    let secret_access_key = field("secret_access_key").ok_or(Unstreamable::Config)?;
    let region = field("region").unwrap_or("us-east-1");
    let provider = field("provider");

    // rclone parses this as a Go bool; its false spellings are false/f/0.
    let force_path_style = !field("force_path_style")
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "false" | "f" | "0"));
    let mut path_style = match provider {
        Some(p) if VIRTUAL_HOST_PROVIDERS.contains(&p) => false,
        _ => force_path_style,
    };

    let endpoint = match field("endpoint") {
        Some(endpoint) if endpoint.contains("://") => endpoint.trim_end_matches('/').to_string(),
        Some(endpoint) => format!("https://{}", endpoint.trim_end_matches('/')),
        None => match provider {
            None | Some("AWS") => {
                path_style = false;
                format!("https://s3.{region}.amazonaws.com")
            }
            Some(_) => return Err(Unstreamable::Config),
        },
    };

    Ok(S3Target {
        endpoint,
        region: region.to_string(),
        access_key_id: access_key_id.to_string(),
        secret_access_key: secret_access_key.to_string(),
        path_style,
        bucket: bucket.to_string(),
        prefix: prefix.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rclone::{S3RemoteSpec, WIZARD_REMOTE, upsert_s3_remote};

    const KEY_ID: &str = "AKIAIOSFODNN7EXAMPLE";
    const SECRET: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";

    fn conf(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn rclone(drive: &str, path: &str) -> HashMap<String, String> {
        conf(&[
            ("ARCHIVE_SYSTEM", "rclone"),
            ("RCLONE_DRIVE", drive),
            ("RCLONE_PATH", path),
        ])
    }

    fn s3_section(extra: &str) -> String {
        format!(
            "[garage]\ntype = s3\nprovider = Other\naccess_key_id = {KEY_ID}\n\
             secret_access_key = {SECRET}\nendpoint = http://10.0.1.25:3900\n{extra}"
        )
    }

    fn target(backend: Backend) -> S3Target {
        match backend {
            Backend::S3(target) => target,
            other => panic!("expected S3, got {other:?}"),
        }
    }

    fn reason(backend: Backend) -> (String, Unstreamable) {
        match backend {
            Backend::Unstreamable { kind, reason } => (kind, reason),
            other => panic!("expected unstreamable, got {other:?}"),
        }
    }

    #[test]
    fn wizard_written_remote_loads_as_s3() {
        let spec = S3RemoteSpec {
            endpoint: "http://10.0.1.25:3900".into(),
            region: "garage".into(),
            access_key_id: KEY_ID.into(),
            secret_access_key: Some(SECRET.into()),
            path_style: true,
        };
        let text = upsert_s3_remote("", WIZARD_REMOTE, &spec).unwrap();
        let t = target(load_backend(&rclone(WIZARD_REMOTE, "sentry"), Some(&text)));
        assert_eq!(t.endpoint, "http://10.0.1.25:3900");
        assert_eq!(t.region, "garage");
        assert!(t.path_style);
        assert_eq!(t.access_key_id, KEY_ID);
        assert_eq!(t.secret_access_key, SECRET);

        let virtual_host = S3RemoteSpec {
            path_style: false,
            ..spec
        };
        let text = upsert_s3_remote("", WIZARD_REMOTE, &virtual_host).unwrap();
        let t = target(load_backend(&rclone(WIZARD_REMOTE, "sentry"), Some(&text)));
        assert!(!t.path_style);
    }

    #[test]
    fn load_backend_s3_splits_bucket_and_prefix() {
        let text = s3_section("");
        let t = target(load_backend(&rclone("garage", "sentry/cam"), Some(&text)));
        assert_eq!((t.bucket.as_str(), t.prefix.as_str()), ("sentry", "cam"));

        let t = target(load_backend(&rclone("garage", "sentry"), Some(&text)));
        assert_eq!((t.bucket.as_str(), t.prefix.as_str()), ("sentry", ""));

        let t = target(load_backend(
            &rclone("garage", "/sentry/cam/2025/"),
            Some(&text),
        ));
        assert_eq!(
            (t.bucket.as_str(), t.prefix.as_str()),
            ("sentry", "cam/2025")
        );
    }

    #[test]
    fn load_backend_reasons() {
        let text = s3_section("");
        assert_eq!(
            reason(load_backend(
                &conf(&[("ARCHIVE_SYSTEM", "cifs")]),
                Some(&text)
            )),
            ("cifs".into(), Unstreamable::Backend)
        );
        for none in [
            conf(&[("ARCHIVE_SYSTEM", "none")]),
            conf(&[("ARCHIVE_SYSTEM", "")]),
            conf(&[]),
        ] {
            assert_eq!(
                reason(load_backend(&none, Some(&text))),
                ("none".into(), Unstreamable::None)
            );
        }

        let config = |c: HashMap<String, String>, text: Option<&str>| {
            assert_eq!(reason(load_backend(&c, text)).1, Unstreamable::Config);
        };
        config(rclone("missing", "sentry"), Some(&text));
        config(rclone("garage", "sentry"), None);
        config(
            rclone("garage", "sentry"),
            Some("RCLONE_ENCRYPT_V0:\nU2FsdGVkX1+abc\n"),
        );
        // What rclone v1.60.1 really writes: a comment header first.
        config(
            rclone("garage", "sentry"),
            Some("# Encrypted rclone configuration File\n\nRCLONE_ENCRYPT_V0:\nAe3jvR9mH4y0==\n"),
        );
        config(rclone(":s3,provider=Other", "sentry"), Some(&text));
        config(rclone("garage,region=garage", "sentry"), Some(&text));
        config(rclone("garage", ""), Some(&text));
        config(rclone("garage", "///"), Some(&text));
        config(rclone("", "sentry"), Some(&text));

        // Credentials missing or empty, whatever env_auth says.
        config(
            rclone("aws", "sentry"),
            Some("[aws]\ntype = s3\nprovider = AWS\nenv_auth = true\n"),
        );
        config(
            rclone("aws", "sentry"),
            Some(&format!(
                "[aws]\ntype = s3\naccess_key_id = {KEY_ID}\nsecret_access_key =\n"
            )),
        );

        for kind in ["drive", "crypt", "alias", "union"] {
            let other = format!("[garage]\ntype = {kind}\n");
            assert_eq!(
                reason(load_backend(&rclone("garage", "sentry"), Some(&other))),
                ("rclone".into(), Unstreamable::Backend),
                "{kind}"
            );
        }
    }

    #[test]
    fn path_style_false_is_parsed_like_a_go_bool() {
        for (value, expected) in [
            ("false", false),
            ("False", false),
            ("FALSE", false),
            ("f", false),
            ("F", false),
            ("0", false),
            ("true", true),
            ("1", true),
        ] {
            let t = target(load_backend(
                &rclone("garage", "sentry"),
                Some(&s3_section(&format!("force_path_style = {value}\n"))),
            ));
            assert_eq!(t.path_style, expected, "{value:?}");
        }
    }

    #[test]
    fn debug_output_redacts_the_secret() {
        let t = target(load_backend(
            &rclone("garage", "sentry"),
            Some(&s3_section("")),
        ));
        for shown in [format!("{t:?}"), format!("{:?}", Backend::S3(t.clone()))] {
            assert!(!shown.contains(SECRET), "{shown}");
            assert!(shown.contains("<redacted>"), "{shown}");
            assert!(shown.contains(KEY_ID), "{shown}");
        }
    }

    #[test]
    fn path_style_defaults_true_and_respects_false() {
        let t = target(load_backend(
            &rclone("garage", "sentry"),
            Some(&s3_section("")),
        ));
        assert!(t.path_style);
        let t = target(load_backend(
            &rclone("garage", "sentry"),
            Some(&s3_section("force_path_style = false\n")),
        ));
        assert!(!t.path_style);
    }

    #[test]
    fn region_defaults_us_east_1_when_absent() {
        let t = target(load_backend(
            &rclone("garage", "sentry"),
            Some(&s3_section("")),
        ));
        assert_eq!(t.region, "us-east-1");
        let t = target(load_backend(
            &rclone("garage", "sentry"),
            Some(&s3_section("region = garage\n")),
        ));
        assert_eq!(t.region, "garage");
    }

    #[test]
    fn endpoint_without_scheme_gets_https() {
        let text = format!(
            "[minio]\ntype = s3\nprovider = Minio\naccess_key_id = {KEY_ID}\n\
             secret_access_key = {SECRET}\nendpoint = minio.lan:9000/\n"
        );
        let t = target(load_backend(&rclone("minio", "sentry"), Some(&text)));
        assert_eq!(t.endpoint, "https://minio.lan:9000");
    }

    #[test]
    fn aws_provider_without_endpoint_uses_regional_virtual_host() {
        let text = format!(
            "[aws]\ntype = s3\nprovider = AWS\naccess_key_id = {KEY_ID}\n\
             secret_access_key = {SECRET}\nregion = eu-west-2\nforce_path_style = true\n"
        );
        let t = target(load_backend(&rclone("aws", "sentry"), Some(&text)));
        assert_eq!(t.endpoint, "https://s3.eu-west-2.amazonaws.com");
        assert!(!t.path_style, "rclone forces virtual-host style for AWS");

        // An absent provider is treated as AWS too.
        let text =
            format!("[aws]\ntype = s3\naccess_key_id = {KEY_ID}\nsecret_access_key = {SECRET}\n");
        let t = target(load_backend(&rclone("aws", "sentry"), Some(&text)));
        assert_eq!(t.endpoint, "https://s3.us-east-1.amazonaws.com");
        assert!(!t.path_style);

        // Any other provider needs an endpoint.
        let text = format!(
            "[x]\ntype = s3\nprovider = Other\naccess_key_id = {KEY_ID}\nsecret_access_key = {SECRET}\n"
        );
        assert_eq!(
            reason(load_backend(&rclone("x", "sentry"), Some(&text))).1,
            Unstreamable::Config
        );
    }

    #[test]
    fn virtual_host_quirk_providers_ignore_force_path_style() {
        // rclone's setQuirks: these providers always use virtual-host style.
        for provider in ["AWS", "Wasabi", "DigitalOcean", "Scaleway"] {
            let text = format!(
                "[r]\ntype = s3\nprovider = {provider}\naccess_key_id = {KEY_ID}\n\
                 secret_access_key = {SECRET}\nendpoint = https://s3.example.com\n"
            );
            let t = target(load_backend(&rclone("r", "sentry"), Some(&text)));
            assert!(!t.path_style, "{provider}");
        }
        for provider in ["Other", "Minio", "Ceph", "Cloudflare"] {
            let text = format!(
                "[r]\ntype = s3\nprovider = {provider}\naccess_key_id = {KEY_ID}\n\
                 secret_access_key = {SECRET}\nendpoint = https://s3.example.com\n"
            );
            let t = target(load_backend(&rclone("r", "sentry"), Some(&text)));
            assert!(t.path_style, "{provider}");
        }
    }

    #[test]
    fn upgrade_from_previous_release_rsync_install_is_unstreamable_backend() {
        // An install from before this feature: rsync, no rclone.conf at all.
        let previous = conf(&[
            ("ARCHIVE_SYSTEM", "rsync"),
            ("RSYNC_SERVER", "proxmox0"),
            ("RSYNC_PATH", "/tank/sentry"),
        ]);
        assert_eq!(
            reason(load_backend(&previous, None)),
            ("rsync".into(), Unstreamable::Backend)
        );
    }
}
