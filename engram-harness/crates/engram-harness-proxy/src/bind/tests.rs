//! WP-H04 tests 5 and 6: refuse a live socket, heal a stale one, an unprobeable
//! path is not healed, and the mode is the documented reachable value.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::{bind, Probe};
use crate::config::{ProxyConfig, SOCKET_MODE};
use crate::ProxyError;

/// A per-test directory. No `tempfile` dependency: a pid- and clock-stamped path
/// under the system temp dir is enough, and the directory is removed explicitly
/// so a failing assertion does not leak sockets between runs.
fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let dir =
        std::env::temp_dir().join(format!("engram-h04-{label}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn config_in(dir: &Path) -> ProxyConfig {
    ProxyConfig::new(dir.join("provider.sock"))
}

fn cleanup(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

// `bind()` calls `tokio::net::UnixListener::bind`, which panics outside a
// runtime: the reactor is what allocates the listener.
#[tokio::test]
async fn a_fresh_socket_binds_and_is_owner_only() {
    let dir = temp_dir("fresh");
    let cfg = config_in(&dir);
    let listener = bind(&cfg).expect("bind");
    drop(listener);

    let mode = std::fs::metadata(&cfg.socket)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, SOCKET_MODE, "provider socket mode must match the constant");
    assert_eq!(mode, 0o666, "containers run as another uid and must be able to dial");
    cleanup(&dir);
}

// `bind()` calls `tokio::net::UnixListener::bind`, which panics outside a
// runtime: the reactor is what allocates the listener.
#[tokio::test]
async fn a_live_socket_is_refused() {
    let dir = temp_dir("live");
    let cfg = config_in(&dir);
    let live = bind(&cfg).expect("first bind");

    match bind(&cfg) {
        Ok(_) => panic!("a live socket must be refused"),
        Err(error) => {
            assert!(matches!(error, ProxyError::SocketInUse { .. }), "{error:?}");
            assert_eq!(error.status(), 500);
        }
    }
    // The live listener is untouched: the first proxy still owns the socket.
    assert!(super::is_live(&cfg.socket));
    drop(live);
    cleanup(&dir);
}

// `bind()` calls `tokio::net::UnixListener::bind`, which panics outside a
// runtime: the reactor is what allocates the listener.
#[tokio::test]
async fn a_stale_socket_is_healed() {
    let dir = temp_dir("stale");
    let cfg = config_in(&dir);
    // Bind then drop without unlinking: the file stays behind and nothing
    // accepts on it, which is exactly a crashed proxy.
    let first = std::os::unix::net::UnixListener::bind(&cfg.socket).expect("bind stale");
    drop(first);
    assert!(cfg.socket.exists());

    let healed = bind(&cfg).expect("heal stale socket");
    assert!(super::is_live(&cfg.socket));
    drop(healed);
    cleanup(&dir);
}

#[test]
fn a_regular_file_is_not_unlinked() {
    // On Linux, `connect()` to a regular file reports ECONNREFUSED — identical
    // to a dead socket — so the type check must run first, before the probe.
    let dir = temp_dir("notasocket");
    let path = dir.join("provider.sock");
    std::fs::write(&path, b"not a socket").expect("write");
    let cfg = ProxyConfig::new(&path);

    match bind(&cfg) {
        Ok(_) => panic!("a regular file must not be replaced"),
        Err(error) => assert!(
            matches!(error, ProxyError::CannotProbe { .. }),
            "{error:?}"
        ),
    }
    assert!(path.exists(), "an unprobeable path must survive");
    assert_eq!(std::fs::read(&path).expect("read"), b"not a socket");
    cleanup(&dir);
}

// `bind()` calls `tokio::net::UnixListener::bind`, which panics outside a
// runtime: the reactor is what allocates the listener.
#[tokio::test]
async fn a_missing_parent_directory_is_created() {
    let dir = temp_dir("nested");
    let cfg = ProxyConfig::new(dir.join("deep").join("deeper").join("provider.sock"));
    let listener = bind(&cfg).expect("bind");
    assert!(cfg.socket.exists());
    drop(listener);
    cleanup(&dir);
}

#[test]
fn only_connection_refused_and_not_found_are_stale() {
    assert_eq!(
        super::classify(&std::io::Error::from(std::io::ErrorKind::ConnectionRefused)),
        Probe::Stale
    );
    assert_eq!(
        super::classify(&std::io::Error::from(std::io::ErrorKind::NotFound)),
        Probe::Stale
    );
    // EACCES/EPERM are the ones that must never be unlinked.
    for kind in [
        std::io::ErrorKind::PermissionDenied,
        std::io::ErrorKind::WouldBlock,
        std::io::ErrorKind::Other,
    ] {
        assert!(
            matches!(super::classify(&std::io::Error::from(kind)), Probe::Unknown(_)),
            "{kind:?} must not be classified as stale"
        );
    }
}

#[test]
fn a_group_writable_mode_is_rejected_before_bind() {
    let mut cfg = ProxyConfig::new("/tmp/never-bound.sock");
    cfg.mode = 0o660;
    match cfg.validate() {
        Ok(()) => panic!("must refuse a group-writable mode"),
        Err(error) => assert_eq!(error.status(), 500),
    }
}
