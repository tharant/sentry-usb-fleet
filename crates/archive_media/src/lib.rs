//! Pure helpers for S3-compatible archives: editing the rclone remote the
//! setup wizard writes.
//!
//! Everything here is I/O-free and clock-free: callers own the filesystem,
//! the process list and the wall clock, which keeps the logic testable
//! off-Pi.

pub mod rclone;

pub use rclone::{
    RcloneRemote, S3RemoteSpec, WIZARD_REMOTE, is_encrypted, parse_rclone_conf, upsert_s3_remote,
};
