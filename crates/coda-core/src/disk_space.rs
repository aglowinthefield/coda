//! Disk-space guard used before a grab is recorded.
//!
//! slskd's download volume can also hold the library. Filling it corrupts
//! in-progress downloads and may damage beets.
//! The guard is called with the batch size and the size of the downloads already
//! started; it checks that the volume has room for both above `floor`, which
//! comes from the `setting` table (default 50 GiB). If not, it returns an error
//! whose message is the reason the user sees.

use std::io;
use std::path::Path;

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
    /// Free space is below `floor_bytes + batch_bytes + reserved_bytes`.
    #[error(
        "not enough disk space for {}. {path} has {} free, coda keeps {} of it free, \
         and downloads already started may need {}",
        gib(*batch_bytes), gib(*available_bytes), gib(*floor_bytes), gib(*reserved_bytes)
    )]
    Insufficient {
        path: String,
        available_bytes: u64,
        floor_bytes: u64,
        batch_bytes: u64,
        reserved_bytes: u64,
    },

    #[error(
        "coda cannot read CODA_DOWNLOAD_DIR ({path}): {source}. Check that the \
         directory exists, is mounted, and is readable by coda."
    )]
    Unreadable {
        path: String,
        #[source]
        source: io::Error,
    },
}

fn gib(bytes: u64) -> String {
    format!("{:.2} GiB", bytes as f64 / f64::from(1 << 30))
}

/// Fail unless the downloads directory can be read now.  `statvfs` alone does
/// not tell: it also answers for a regular file and for a closed directory.
pub fn check_readable(downloads: &Path) -> Result<(), DiskSpaceError> {
    // The trailing `.` also needs search permission: a directory that can be
    // listed but not entered hides its folders just the same.
    std::fs::read_dir(downloads.join("."))
        .map(drop)
        .map_err(|e| unreadable(downloads, e))
}

fn unreadable(path: &Path, source: io::Error) -> DiskSpaceError {
    DiskSpaceError::Unreadable {
        path: path.display().to_string(),
        source,
    }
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
/// `reserved_bytes` is what downloads already started may still write.
/// Succeeds when `available >= floor_bytes + batch_bytes + reserved_bytes`.
/// Returns [`DiskSpaceError::Insufficient`] otherwise.
pub fn check_space(
    path: &Path,
    floor_bytes: u64,
    batch_bytes: u64,
    reserved_bytes: u64,
) -> Result<(), DiskSpaceError> {
    check_readable(path)?;
    let available = available_bytes(path).map_err(|e| unreadable(path, e))?;

    let required = floor_bytes
        .saturating_add(batch_bytes)
        .saturating_add(reserved_bytes);
    if available < required {
        return Err(DiskSpaceError::Insufficient {
            path: path.display().to_string(),
            available_bytes: available,
            floor_bytes,
            batch_bytes,
            reserved_bytes,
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
        check_space(&tmpdir(), 0, 0, 0).expect("zero floor+batch must always pass");
    }

    #[test]
    fn check_space_fails_when_floor_exceeds_available() {
        let err = check_space(&tmpdir(), u64::MAX, 0, 0)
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
        let err = check_space(&tmpdir(), 0, u64::MAX, 0)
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
        let err = DiskSpaceError::Insufficient {
            path: "/dl".into(),
            available_bytes: 51 << 30,
            floor_bytes: 50 << 30,
            batch_bytes: 3 << 29,
            reserved_bytes: 1 << 28,
        };
        assert_eq!(
            err.to_string(),
            "not enough disk space for 1.50 GiB. /dl has 51.00 GiB free, coda keeps 50.00 GiB \
             of it free, and downloads already started may need 0.25 GiB"
        );
    }
}
