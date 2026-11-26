//! Disk-space guard used immediately before batch enqueue.
//!
//! coda downloads to `/media/slsk` (the kura ZFS pool), which also holds the
//! library. Filling it corrupts in-progress downloads and may damage beets.
//! The guard is called with the estimated batch size; it checks that the volume
//! has at least `floor + batch_bytes` of free space, where `floor` comes from
//! the `setting` table (default 50 GiB). Below that threshold it returns an
//! error whose message becomes the `grab.auto_paused` reason.

use std::io;
use std::path::Path;

/// Default path of the slskd download volume (kura ZFS pool).
pub const DOWNLOAD_VOLUME: &str = "/media/slsk";

/// slskd's downloads directory on this host; slskd itself calls it
/// `/downloads`.  The Imports page reads folder sizes here directly: slskd's
/// recursive listing leaves out the files of subfolders, and listing 1,168
/// folders one call at a time takes about a minute.
pub const DOWNLOAD_DIR: &str = "/media/slsk/downloads";

/// Setting key: minimum free bytes to keep on the download volume.
/// Value is a decimal u64 string; absent means `DISK_FLOOR_DEFAULT`.
pub const DISK_FLOOR_KEY: &str = "grab.disk_floor_bytes";

/// Setting key: when present, auto-grab is paused. Value is the human-readable
/// reason (the disk-space error message), so the UI can show why.
pub const AUTO_PAUSED_KEY: &str = "grab.auto_paused";

/// 50 GiB — the default floor below which coda refuses to enqueue.
pub const DISK_FLOOR_DEFAULT: u64 = 50 * 1024 * 1024 * 1024;

/// Errors returned by [`check_space`].
#[derive(Debug, thiserror::Error)]
pub enum DiskSpaceError {
    /// Free space is below `floor_bytes + batch_bytes`.
    #[error(
        "insufficient disk space on {path}: {available_bytes} B free, \
         need {floor_bytes} B floor + {batch_bytes} B batch \
         ({} B required)",
        floor_bytes.saturating_add(*batch_bytes)
    )]
    Insufficient {
        path: String,
        available_bytes: u64,
        floor_bytes: u64,
        batch_bytes: u64,
    },

    /// `statvfs(2)` failed on the path.
    #[error("cannot stat disk space on {path}: {source}")]
    Stat {
        path: String,
        #[source]
        source: io::Error,
    },
}

/// Bytes available to unprivileged processes on the filesystem containing `path`.
///
/// Uses `statvfs(2)` (`f_bavail * f_frsize`). Call this before deciding whether
/// to enqueue — the result is instantaneous and does not change the filesystem.
pub fn available_bytes(path: &Path) -> io::Result<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let cpath = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a null byte"))?;

    // SAFETY: `cpath` is a valid NUL-terminated path; `stat` is fully
    // initialised before reading because statvfs writes every field on success.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let ret = unsafe { libc::statvfs(cpath.as_ptr(), &mut stat) };
    if ret != 0 {
        return Err(io::Error::last_os_error());
    }

    // f_bavail: blocks available to non-privileged users (vs f_bfree which
    // includes reserved blocks only root can use).
    // f_frsize: fundamental block size (the actual block unit, not f_bsize which
    // may be a preferred I/O size on some filesystems).
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}

/// Check that `path`'s filesystem has enough free space to enqueue a batch.
///
/// Succeeds when `available >= floor_bytes + batch_bytes`.
/// Returns [`DiskSpaceError::Insufficient`] otherwise.
pub fn check_space(path: &Path, floor_bytes: u64, batch_bytes: u64) -> Result<(), DiskSpaceError> {
    let available = available_bytes(path).map_err(|source| DiskSpaceError::Stat {
        path: path.display().to_string(),
        source,
    })?;

    let required = floor_bytes.saturating_add(batch_bytes);
    if available < required {
        return Err(DiskSpaceError::Insufficient {
            path: path.display().to_string(),
            available_bytes: available,
            floor_bytes,
            batch_bytes,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir() -> std::path::PathBuf {
        std::env::temp_dir()
    }

    #[test]
    fn available_bytes_returns_positive_for_tmpdir() {
        let n = available_bytes(&tmpdir()).expect("statvfs on tmpdir");
        assert!(n > 0, "tmpdir reports zero free bytes: {n}");
    }

    #[test]
    fn check_space_passes_with_zero_floor_and_zero_batch() {
        check_space(&tmpdir(), 0, 0).expect("zero floor+batch must always pass");
    }

    #[test]
    fn check_space_fails_when_floor_exceeds_available() {
        let err = check_space(&tmpdir(), u64::MAX, 0)
            .expect_err("u64::MAX floor must exceed any real disk");
        match err {
            DiskSpaceError::Insufficient {
                floor_bytes,
                batch_bytes,
                ..
            } => {
                assert_eq!(floor_bytes, u64::MAX);
                assert_eq!(batch_bytes, 0);
            }
            other => panic!("expected Insufficient, got: {other}"),
        }
    }

    #[test]
    fn check_space_fails_when_batch_alone_exceeds_available() {
        let err = check_space(&tmpdir(), 0, u64::MAX)
            .expect_err("u64::MAX batch must exceed any real disk");
        match err {
            DiskSpaceError::Insufficient {
                floor_bytes,
                batch_bytes,
                ..
            } => {
                assert_eq!(floor_bytes, 0);
                assert_eq!(batch_bytes, u64::MAX);
            }
            other => panic!("expected Insufficient, got: {other}"),
        }
    }

    #[test]
    fn insufficient_error_names_the_path_and_all_fields() {
        let dir = tmpdir();
        let err = check_space(&dir, u64::MAX, 1234).expect_err("must fail");
        let msg = err.to_string();
        // Path appears in the message.
        assert!(
            msg.contains(dir.to_str().unwrap()),
            "error should name path: {msg}"
        );
        // The batch size appears in the message.
        assert!(
            msg.contains("1234"),
            "error should mention batch_bytes: {msg}"
        );
    }
}
