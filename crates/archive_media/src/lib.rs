//! Pure helpers for S3-compatible archives: editing the rclone remote the
//! setup wizard writes, and picking the archive backend clips can be
//! streamed from.
//!
//! Everything here is I/O-free and clock-free: callers own the filesystem,
//! the process list and the wall clock, which keeps the logic testable
//! off-Pi.

pub mod backend;
pub mod keys;
pub mod rclone;
pub mod sigv4;

pub use backend::{Backend, S3Target, Unstreamable, load_backend};
pub use keys::{CAMERAS, camera_variant, object_key, route_file_to_rel};
pub use rclone::{
    RcloneRemote, S3RemoteSpec, WIZARD_REMOTE, is_encrypted, parse_rclone_conf, upsert_s3_remote,
};
pub use sigv4::{MAX_EXPIRES_S, SignError, presign_get};
