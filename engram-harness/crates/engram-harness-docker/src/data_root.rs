//! Host-side data root preparation.
//!
//! The harness creates the directory and hands it to the uid the container
//! runs as. A bind mount keeps host ownership, so skipping this step produces
//! a container whose `/health` is green and whose first persist silently
//! fails. The writability check turns that into one named refusal at create.

use std::fs::Permissions;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use crate::error::DockerError;

/// POSIX `EPERM`. Avoids a `libc` dependency for one constant.
const EPERM: i32 = 1;

/// Resolve a lexical absolute path without requiring the leaf to exist.
///
/// `canonicalize` fails for a directory that has not been created yet, so the
/// leading `.`/`..` components are normalised here instead. The base data dir
/// is canonicalised once at boot by the portal; this only makes the join safe.
///
/// # Errors
/// [`DockerError::Io`] if the current directory cannot be read.
pub fn absolute_path(path: &Path) -> Result<PathBuf, DockerError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        let cwd = std::env::current_dir().map_err(|source| DockerError::Io {
            operation: "current_dir",
            path: PathBuf::from("."),
            source,
        })?;
        cwd.join(path)
    };
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    Ok(out)
}

/// Create, chown, and verify a directory. Returns the resolved absolute path.
///
/// Order: resolve absolute → `mkdir -p` → `chown -R` → verify writable → return.
/// `chown` `EPERM` falls back to mode `0777` with a warning, for unprivileged
/// hosts where the image uid cannot be assigned.
///
/// # Errors
/// [`DockerError::DataRootUnwritable`] when the harness cannot make the path
/// writable by `uid`, or [`DockerError::Io`] on a filesystem failure.
pub fn prepare_data_root(dir: &Path, uid: u32, gid: u32) -> Result<PathBuf, DockerError> {
    prepare_dir(dir, uid, gid)
}

/// Shared by the data root and the two socket parent directories.
pub(crate) fn prepare_dir(dir: &Path, uid: u32, gid: u32) -> Result<PathBuf, DockerError> {
    let absolute = absolute_path(dir)?;
    // A path we cannot even create is the same refusal as a path the
    // container uid cannot write: name the directory and the uid at create.
    std::fs::create_dir_all(&absolute).map_err(|_| DockerError::DataRootUnwritable {
        path: absolute.clone(),
        uid,
    })?;
    chown_tree(&absolute, uid, gid).map_err(|source| DockerError::Io {
        operation: "chown",
        path: absolute.clone(),
        source,
    })?;
    verify_writable(&absolute, uid)?;
    Ok(absolute)
}

/// Recursive chown of a directory, skipping entries this process cannot own.
///
/// The socket directory is shared across instances and holds socket files that
/// a **container** created as its own uid. An unprivileged harness cannot chown
/// those, and treating that as fatal made the second create fail with
/// `chown ... Operation not permitted` after the first had claimed the
/// directory — five concurrent creates produced one runner and four 500s.
///
/// A file owned by another user is left alone: it belongs to that container,
/// and the directory's mode is what decides whether a new socket can be made.
fn chown_tree(path: &Path, uid: u32, gid: u32) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    // Best effort per entry: a failed chown is only fatal if the path itself is
    // still unusable afterwards, which `verify_writable` decides.
    let _ = chown_or_wide(path, uid, gid);
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path)? {
            let child = entry?.path();
            let child_meta = match std::fs::symlink_metadata(&child) {
                Ok(meta) => meta,
                Err(_) => continue,
            };
            // Never follow a symlink out of the tree, and never try to take a
            // file another uid already owns.
            if child_meta.is_dir() {
                chown_tree(&child, uid, gid)?;
            } else {
                let _ = chown_or_wide(&child, uid, gid);
            }
        }
    }
    Ok(())
}

/// Give one path to the container uid, or open it to everyone on `EPERM`.
fn chown_or_wide(path: &Path, uid: u32, gid: u32) -> io::Result<()> {
    match std::os::unix::fs::lchown(path, Some(uid), Some(gid)) {
        Ok(()) => {
            let mode = std::fs::symlink_metadata(path)?.permissions().mode();
            if mode & 0o200 == 0 {
                std::fs::set_permissions(path, Permissions::from_mode(mode | 0o200))?;
            }
            Ok(())
        }
        Err(error) if error.raw_os_error() == Some(EPERM) => {
            eprintln!(
                "engram-harness: cannot chown {} to {uid}:{gid} (EPERM); falling back to mode 0777",
                path.display()
            );
            std::fs::set_permissions(path, Permissions::from_mode(0o777))
        }
        Err(error) => Err(error),
    }
}

/// Verify that `uid` actually has write access, then prove the path is on a
/// writable filesystem with a probe file. The bit check catches a directory
/// that is owned by someone else with no world-write bit; the probe catches a
/// read-only mount.
fn verify_writable(dir: &Path, uid: u32) -> Result<(), DockerError> {
    let metadata = std::fs::metadata(dir).map_err(|source| DockerError::Io {
        operation: "metadata",
        path: dir.to_path_buf(),
        source,
    })?;
    let mode = metadata.permissions().mode();
    let by_owner = metadata.uid() == uid && mode & 0o200 != 0;
    let by_other = mode & 0o002 != 0;
    if !by_owner && !by_other {
        return Err(DockerError::DataRootUnwritable {
            path: dir.to_path_buf(),
            uid,
        });
    }

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let probe = dir.join(format!(".harness-probe-{}-{nanos}", std::process::id()));
    match std::fs::write(&probe, b"") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            Ok(())
        }
        Err(_) => Err(DockerError::DataRootUnwritable {
            path: dir.to_path_buf(),
            uid,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_relative_paths_lexically() {
        let resolved = absolute_path(Path::new("a/b/../c")).expect("resolve");
        assert!(resolved.is_absolute());
        assert!(resolved.ends_with("a/c"));
    }

    #[test]
    fn prepares_and_reuses_a_data_root() {
        let base = std::env::temp_dir().join(format!(
            "engram-h03-data-root-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let target = base.join("nested");
        let current = std::fs::metadata(".").expect("cwd");
        let first = prepare_data_root(&target, current.uid(), current.gid()).expect("first prepare");
        assert!(first.is_absolute());
        let second =
            prepare_data_root(&target, current.uid(), current.gid()).expect("second prepare");
        assert_eq!(first, second);
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    /// The ignored daemon/permission test in the WP asks for a refusal naming
    /// the path. A parent that is a regular file is the deterministic refusal
    /// on both root and unprivileged hosts: `chown EPERM` intentionally falls
    /// back to 0777, so "another uid" alone is recoverable by design.
    #[tokio::test]
    #[ignore]
    async fn data_root_refusal_names_path() {
        let base = std::env::temp_dir().join(format!("engram-h03-refusal-{}", std::process::id()));
        std::fs::create_dir_all(&base).expect("base");
        let blocker = base.join("blocker");
        std::fs::write(&blocker, b"not a directory").expect("blocker");
        let child = blocker.join("instance");
        match prepare_data_root(&child, 42_001, 42_001) {
            Ok(_) => panic!("expected a refusal"),
            Err(DockerError::DataRootUnwritable { path, uid }) => {
                assert!(path.ends_with("instance"));
                assert_eq!(uid, 42_001);
            }
            Err(other) => panic!("unexpected error: {other}"),
        }
        std::fs::remove_dir_all(&base).expect("cleanup");
    }
}
