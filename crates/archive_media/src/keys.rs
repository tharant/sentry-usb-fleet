//! Maps drive-database clip paths to archive object keys.
//!
//! archiveloop hands rclone paths relative to the TeslaCam snapshot root
//! (`RecentClips/2025-01-15/…`, `SavedClips/<event>/…`) and rclone moves
//! them to `RCLONE_DRIVE:RCLONE_PATH/<that path>`.

use crate::backend::S3Target;

/// Camera suffixes Tesla writes (`…-<camera>.mp4`).
pub const CAMERAS: &[&str] = &[
    "front",
    "back",
    "left_repeater",
    "right_repeater",
    "left_pillar",
    "right_pillar",
];

/// Path relative to the TeslaCam root, as archiveloop hands it to rclone
/// (e.g. "SavedClips/2025-01-15_12-30-45/2025-01-15_12-29-50-front.mp4"),
/// to the object key.
pub fn object_key(target: &S3Target, rel: &str) -> String {
    let prefix = target.prefix.trim_matches('/');
    let rel = rel.trim_start_matches('/');
    if prefix.is_empty() {
        rel.to_string()
    } else {
        format!("{prefix}/{rel}")
    }
}

/// Inverse of sentryusb_drives::db::normalize_path: replace '\\' with '/';
/// first segment SavedClips/SentryClips/TeslaTrackMode → unchanged; otherwise
/// (a YYYY-MM-DD date dir, or a flat file with no '/') → "RecentClips/" + file.
pub fn route_file_to_rel(route_file: &str) -> String {
    let file = route_file.replace('\\', "/");
    let first = file.split('/').next().unwrap_or("");
    if matches!(first, "SavedClips" | "SentryClips" | "TeslaTrackMode") {
        file
    } else {
        format!("RecentClips/{file}")
    }
}

/// "…-front.mp4" → "…-<camera>.mp4"; None if `rel` isn't a camera file.
pub fn camera_variant(rel: &str, camera: &str) -> Option<String> {
    if !CAMERAS.contains(&camera) {
        return None;
    }
    CAMERAS.iter().find_map(|current| {
        rel.strip_suffix(&format!("-{current}.mp4"))
            .map(|stem| format!("{stem}-{camera}.mp4"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(prefix: &str) -> S3Target {
        S3Target {
            endpoint: "http://10.0.1.25:3900".into(),
            region: "garage".into(),
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            path_style: true,
            bucket: "sentry".into(),
            prefix: prefix.into(),
        }
    }

    #[test]
    fn route_file_to_rel_recent() {
        assert_eq!(
            route_file_to_rel("2025-01-15/2025-01-15_12-30-45-front.mp4"),
            "RecentClips/2025-01-15/2025-01-15_12-30-45-front.mp4"
        );
    }

    #[test]
    fn route_file_to_rel_event_passthrough() {
        for rel in [
            "SavedClips/2025-01-15_12-31-00/2025-01-15_12-30-45-front.mp4",
            "SentryClips/2025-01-15_12-31-00/2025-01-15_12-30-45-front.mp4",
            "TeslaTrackMode/2025-01-15_12-31-00/2025-01-15_12-30-45-front.mp4",
        ] {
            assert_eq!(route_file_to_rel(rel), rel);
        }
    }

    #[test]
    fn route_file_to_rel_matches_real_pi_samples() {
        // routes.file and sentry_files_archived shapes from research/01-pi-recon.md.
        assert_eq!(
            route_file_to_rel("2026-12-03/2026-12-03_13-59-11-front.mp4"),
            "RecentClips/2026-12-03/2026-12-03_13-59-11-front.mp4"
        );
        assert_eq!(
            route_file_to_rel("SentryClips/2026-12-03_14-14-19/2026-12-03_14-03-12-front.mp4"),
            "SentryClips/2026-12-03_14-14-19/2026-12-03_14-03-12-front.mp4"
        );
    }

    #[test]
    fn route_file_to_rel_flat_recent() {
        assert_eq!(
            route_file_to_rel("2025-01-15_12-30-45-front.mp4"),
            "RecentClips/2025-01-15_12-30-45-front.mp4"
        );
    }

    #[test]
    fn route_file_to_rel_backslashes() {
        assert_eq!(
            route_file_to_rel("SavedClips\\ev\\f-front.mp4"),
            "SavedClips/ev/f-front.mp4"
        );
    }

    #[test]
    fn camera_variant_swaps_suffix() {
        assert_eq!(
            camera_variant(
                "RecentClips/2025-01-15/2025-01-15_12-30-45-front.mp4",
                "left_repeater"
            )
            .as_deref(),
            Some("RecentClips/2025-01-15/2025-01-15_12-30-45-left_repeater.mp4")
        );
        assert_eq!(
            camera_variant("SavedClips/ev/2025-01-15_12-30-45-right_pillar.mp4", "back").as_deref(),
            Some("SavedClips/ev/2025-01-15_12-30-45-back.mp4")
        );
        assert_eq!(camera_variant("SavedClips/ev/event.json", "front"), None);
        assert_eq!(camera_variant("SavedClips/ev/thumb.png", "front"), None);
        assert_eq!(
            camera_variant("RecentClips/2025-01-15_12-30-45-front.mp4", "sideways"),
            None,
            "unknown camera"
        );
    }

    #[test]
    fn object_key_joins_prefix() {
        assert_eq!(
            object_key(&target("cam"), "SavedClips/ev/f-front.mp4"),
            "cam/SavedClips/ev/f-front.mp4"
        );
        assert_eq!(
            object_key(&target(""), "SavedClips/ev/f-front.mp4"),
            "SavedClips/ev/f-front.mp4"
        );
        assert_eq!(
            object_key(&target("/cam/"), "/SavedClips/ev/f-front.mp4"),
            "cam/SavedClips/ev/f-front.mp4"
        );
    }
}
