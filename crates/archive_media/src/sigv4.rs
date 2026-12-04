//! SigV4 query-string presigning for S3 GETs.
//!
//! Follows AWS "Authenticating Requests: Using Query Parameters (AWS
//! Signature Version 4)". Signing is offline: it needs only the key and a
//! clock, so it works even when the archive is unreachable from the Pi.
//!
//! Known limitation: the path style comes from rclone.conf and rclone's
//! provider quirks. Any `--s3-*` overrides in `RCLONE_FLAGS`
//! (`run/rclone_archive/archive-clips.sh`) are ignored.

use chrono::{DateTime, Datelike, Utc};
use ring::{digest, hmac};

use crate::backend::S3Target;

/// Longest validity S3 accepts for a presigned URL (seven days).
pub const MAX_EXPIRES_S: u32 = 604_800;

/// A Pi without an RTC boots in 1970 until NTP syncs; a URL signed then is
/// rejected by S3, so refuse rather than hand out a dead link.
const MIN_PLAUSIBLE_YEAR: i32 = 2024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignError {
    /// The system clock is clearly unset.
    Clock,
}

/// Presigns a GET for `key`, valid `expires_s` seconds from `now`.
///
/// Signs exactly the `now` it's given. Allowing for a Pi clock that runs
/// fast (backdating, extending the expiry) is the caller's job.
pub fn presign_get(
    target: &S3Target,
    key: &str,
    now: DateTime<Utc>,
    expires_s: u32,
) -> Result<String, SignError> {
    if now.year() < MIN_PLAUSIBLE_YEAR {
        return Err(SignError::Clock);
    }
    Ok(sign_at(target, key, now, expires_s))
}

/// Presigns without the clock check, so the AWS documentation example
/// (dated 2013) can be used as a test vector.
pub(crate) fn sign_at(
    target: &S3Target,
    key: &str,
    amz_date: DateTime<Utc>,
    expires_s: u32,
) -> String {
    let expires_s = expires_s.clamp(1, MAX_EXPIRES_S);
    let date = amz_date.format("%Y%m%d").to_string();
    let stamp = amz_date.format("%Y%m%dT%H%M%SZ").to_string();

    let endpoint = Endpoint::parse(&target.endpoint);
    let key_path = uri_encode(key.trim_start_matches('/'), false);
    let (host, uri) = if target.path_style {
        (
            endpoint.authority.clone(),
            format!(
                "{}/{}/{}",
                endpoint.base_path,
                uri_encode(&target.bucket, true),
                key_path
            ),
        )
    } else {
        (
            format!("{}.{}", target.bucket, endpoint.authority),
            format!("{}/{}", endpoint.base_path, key_path),
        )
    };

    let query = canonical_query(
        &target.access_key_id,
        &date,
        &stamp,
        &target.region,
        expires_s,
    );
    let creq = canonical_request(&uri, &host, &query);
    let sig = signature(target, &date, &stamp, &creq);
    format!(
        "{}://{}{}?{}&X-Amz-Signature={}",
        endpoint.scheme, host, uri, query, sig
    )
}

/// The parts of an endpoint URL the signature depends on.
struct Endpoint {
    scheme: String,
    /// `host[:port]`, without a port the browser would leave out of `Host`.
    authority: String,
    /// Any path after the authority, without a trailing `/`.
    base_path: String,
}

impl Endpoint {
    fn parse(endpoint: &str) -> Self {
        let endpoint = endpoint.trim();
        let (scheme, rest) = endpoint.split_once("://").unwrap_or(("https", endpoint));
        let scheme = scheme.to_ascii_lowercase();
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };
        let default_port = if scheme == "http" { ":80" } else { ":443" };
        let authority = authority
            .strip_suffix(default_port)
            .unwrap_or(authority)
            .to_ascii_lowercase();
        Endpoint {
            scheme,
            authority,
            base_path: path.trim_end_matches('/').to_string(),
        }
    }
}

/// The query string, already in canonical (sorted) order.
fn canonical_query(
    access_key_id: &str,
    date: &str,
    amz_date: &str,
    region: &str,
    expires_s: u32,
) -> String {
    let credential = format!("{access_key_id}/{date}/{region}/s3/aws4_request");
    format!(
        "X-Amz-Algorithm=AWS4-HMAC-SHA256\
         &X-Amz-Credential={}\
         &X-Amz-Date={}\
         &X-Amz-Expires={}\
         &X-Amz-SignedHeaders=host",
        uri_encode(&credential, true),
        uri_encode(amz_date, true),
        expires_s
    )
}

fn canonical_request(uri: &str, host: &str, query: &str) -> String {
    format!("GET\n{uri}\n{query}\nhost:{host}\n\nhost\nUNSIGNED-PAYLOAD")
}

fn signature(target: &S3Target, date: &str, amz_date: &str, creq: &str) -> String {
    let scope = format!("{date}/{}/s3/aws4_request", target.region);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex::encode(digest::digest(&digest::SHA256, creq.as_bytes()))
    );
    let mac = |key: &[u8], data: &str| {
        hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data.as_bytes())
    };
    let k_date = mac(format!("AWS4{}", target.secret_access_key).as_bytes(), date);
    let k_region = mac(k_date.as_ref(), &target.region);
    let k_service = mac(k_region.as_ref(), "s3");
    let k_signing = mac(k_service.as_ref(), "aws4_request");
    hex::encode(mac(k_signing.as_ref(), &string_to_sign))
}

/// AWS's UriEncode: every byte but `A-Z a-z 0-9 - . _ ~` becomes `%XX`
/// (uppercase hex); `/` is kept unless `encode_slash`.
fn uri_encode(s: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            b'/' if !encode_slash => out.push('/'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn aws_example() -> S3Target {
        S3Target {
            endpoint: "https://s3.amazonaws.com".into(),
            region: "us-east-1".into(),
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            path_style: false,
            bucket: "examplebucket".into(),
            prefix: String::new(),
        }
    }

    fn garage() -> S3Target {
        S3Target {
            endpoint: "http://10.0.1.25:3900".into(),
            region: "garage".into(),
            path_style: true,
            bucket: "sentry".into(),
            ..aws_example()
        }
    }

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, mi, s).unwrap()
    }

    #[test]
    fn matches_aws_documented_presign_example() {
        // docs.aws.amazon.com/AmazonS3/latest/developerguide/sigv4-query-string-auth.html,
        // "An Example": verified 2026-12-03.
        let url = sign_at(&aws_example(), "test.txt", at(2013, 5, 24, 0, 0, 0), 86400);
        assert_eq!(
            url,
            "https://examplebucket.s3.amazonaws.com/test.txt\
             ?X-Amz-Algorithm=AWS4-HMAC-SHA256\
             &X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request\
             &X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-SignedHeaders=host\
             &X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
        );
    }

    #[test]
    fn canonical_request_matches_aws_example_hash() {
        let creq = canonical_request(
            "/test.txt",
            "examplebucket.s3.amazonaws.com",
            &canonical_query(
                "AKIAIOSFODNN7EXAMPLE",
                "20130524",
                "20130524T000000Z",
                "us-east-1",
                86400,
            ),
        );
        assert_eq!(
            hex::encode(digest::digest(&digest::SHA256, creq.as_bytes())),
            "3bfa292879f6447bbcda7001decf97f4a54dc650c8942174ae0a9121cf58ad04"
        );
    }

    #[test]
    fn path_style_puts_bucket_in_path() {
        let when = at(2026, 12, 3, 12, 0, 0);
        let url = sign_at(&garage(), "RecentClips/a-front.mp4", when, 3600);
        assert!(
            url.starts_with("http://10.0.1.25:3900/sentry/RecentClips/a-front.mp4?"),
            "{url}"
        );
        assert!(url.contains("%2Fgarage%2Fs3%2Faws4_request"), "{url}");
        // The signed Host is the endpoint's, port included.
        let creq = canonical_request(
            "/sentry/RecentClips/a-front.mp4",
            "10.0.1.25:3900",
            &canonical_query(
                "AKIAIOSFODNN7EXAMPLE",
                "20261203",
                "20261203T120000Z",
                "garage",
                3600,
            ),
        );
        let expected = signature(&garage(), "20261203", "20261203T120000Z", &creq);
        assert!(
            url.ends_with(&format!("&X-Amz-Signature={expected}")),
            "{url}"
        );
    }

    #[test]
    fn default_port_is_not_signed() {
        // Browsers omit :80/:443 from Host, so signing it would never match.
        let mut target = garage();
        target.endpoint = "http://garage.lan:80".into();
        let url = sign_at(&target, "k.mp4", at(2026, 12, 3, 12, 0, 0), 60);
        assert!(url.starts_with("http://garage.lan/sentry/k.mp4?"), "{url}");
    }

    #[test]
    fn encodes_key_segments_rfc3986() {
        let url = sign_at(
            &garage(),
            "cam/Saved Clips/a+b.mp4",
            at(2026, 12, 3, 12, 0, 0),
            60,
        );
        assert!(
            url.starts_with("http://10.0.1.25:3900/sentry/cam/Saved%20Clips/a%2Bb.mp4?"),
            "{url}"
        );
        assert_eq!(uri_encode("a~b-c_d.e/f é", false), "a~b-c_d.e/f%20%C3%A9");
        assert_eq!(uri_encode("a/b", true), "a%2Fb");
    }

    #[test]
    fn encodes_percent_emoji_and_prefix_characters() {
        assert_eq!(uri_encode("a%b", false), "a%25b");
        assert_eq!(uri_encode("clip-😀.mp4", false), "clip-%F0%9F%98%80.mp4");
        let url = sign_at(
            &garage(),
            "my cam+x/SavedClips/a%b.mp4",
            at(2026, 12, 3, 12, 0, 0),
            60,
        );
        assert!(
            url.starts_with("http://10.0.1.25:3900/sentry/my%20cam%2Bx/SavedClips/a%25b.mp4?"),
            "{url}"
        );
    }

    #[test]
    fn refuses_to_sign_with_unset_clock() {
        assert_eq!(
            presign_get(&garage(), "k.mp4", at(2001, 1, 1, 0, 0, 0), 60),
            Err(SignError::Clock)
        );
        assert_eq!(
            presign_get(&garage(), "k.mp4", at(2023, 12, 31, 23, 59, 59), 60),
            Err(SignError::Clock)
        );
        let ok = presign_get(&garage(), "k.mp4", at(2024, 1, 1, 0, 0, 0), 60).unwrap();
        assert_eq!(ok, sign_at(&garage(), "k.mp4", at(2024, 1, 1, 0, 0, 0), 60));
    }

    #[test]
    fn expires_is_clamped_to_7_days() {
        let url = sign_at(&garage(), "k.mp4", at(2026, 12, 3, 12, 0, 0), 999_999);
        assert!(url.contains("&X-Amz-Expires=604800&"), "{url}");
        let url = sign_at(&garage(), "k.mp4", at(2026, 12, 3, 12, 0, 0), 0);
        assert!(url.contains("&X-Amz-Expires=1&"), "{url}");
    }
}
