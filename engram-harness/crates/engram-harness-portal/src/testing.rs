//! Test support: a fake supervisor and a fake container control socket.
//!
//! The fake socket is a real `UnixListener` speaking HTTP/1.1, so the relay is
//! exercised against the wire rather than against a mock. The fake supervisor
//! records every lifecycle call, which is how `I-1` proves Docker is never
//! reached for a refused create.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use engram_harness_docker::{Created, DockerError, Inspected, Ready};
use engram_harness_domain::{container_name, ExternalId, InstanceSpec};
use engram_harness_store::HarnessStore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

use crate::state::{PortalConfig, PortalState};
use crate::supervisor::{BoxFuture, Supervisor};

/// A unique directory removed on drop.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Create a uniquely named directory under `temp_dir()`.
    ///
    /// The name is kept short: a Unix socket path is capped at 108 bytes.
    pub fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("ehp-{tag}-{}-{seq}", std::process::id()));
        if let Err(error) = std::fs::create_dir_all(&path) {
            panic!("cannot create {}: {error}", path.display());
        }
        Self { path }
    }

    /// The directory.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `registry.db` inside it.
    pub fn db(&self) -> PathBuf {
        self.path.join("registry.db")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A recorded lifecycle call, in arrival order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    /// `create(spec, env)`, reported by id.
    Create(String),
    /// `wait_ready_for(name, socket)`.
    WaitReady(String),
    /// `restart(name)`.
    Restart(String),
    /// `stop(name)`.
    Stop(String),
    /// `remove(name)`.
    Remove(String),
}

/// A supervisor that records calls and never touches a daemon.
pub struct FakeDocker {
    calls: Mutex<Vec<Call>>,
    failing_image: Option<String>,
    ready: bool,
}

impl FakeDocker {
    /// A fake whose create always succeeds and whose gate is always ready.
    pub fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            failing_image: None,
            ready: true,
        }
    }

    /// A fake whose create fails the way a missing image does.
    pub fn failing_create(image: &str) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            failing_image: Some(image.to_owned()),
            ready: true,
        }
    }

    /// A fake whose readiness gate never answers.
    pub fn never_ready() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            failing_image: None,
            ready: false,
        }
    }

    /// Every recorded call.
    pub fn calls(&self) -> Vec<Call> {
        self.calls
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// How many `create` calls were recorded.
    pub fn create_count(&self) -> usize {
        self.calls()
            .iter()
            .filter(|call| matches!(call, Call::Create(_)))
            .count()
    }

    fn record(&self, call: Call) {
        if let Ok(mut guard) = self.calls.lock() {
            guard.push(call);
        }
    }
}

impl Default for FakeDocker {
    fn default() -> Self {
        Self::new()
    }
}

impl Supervisor for FakeDocker {
    fn create<'a>(
        &'a self,
        spec: &'a InstanceSpec,
        _env: &'a [String],
    ) -> BoxFuture<'a, Result<Created, DockerError>> {
        Box::pin(async move {
            self.record(Call::Create(spec.id.as_str().to_owned()));
            if let Some(image) = &self.failing_image {
                return Err(DockerError::ImageMissing {
                    image: image.clone(),
                });
            }
            Ok(Created {
                name: container_name(&spec.id),
                id: format!("fake-{}", spec.id.as_str()),
            })
        })
    }

    fn wait_ready_for<'a>(
        &'a self,
        name: &'a str,
        _socket: &'a Path,
        _budget: Duration,
    ) -> BoxFuture<'a, Result<Ready, DockerError>> {
        Box::pin(async move {
            self.record(Call::WaitReady(name.to_owned()));
            if self.ready {
                Ok(Ready::Ready)
            } else {
                Ok(Ready::Died { exit_code: Some(1) })
            }
        })
    }

    fn restart<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), DockerError>> {
        Box::pin(async move {
            self.record(Call::Restart(name.to_owned()));
            Ok(())
        })
    }

    fn stop<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), DockerError>> {
        Box::pin(async move {
            self.record(Call::Stop(name.to_owned()));
            Ok(())
        })
    }

    fn remove<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), DockerError>> {
        Box::pin(async move {
            self.record(Call::Remove(name.to_owned()));
            Ok(())
        })
    }

    fn inspect<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Inspected, DockerError>> {
        Box::pin(async move {
            Err(DockerError::NotFound {
                name: name.to_owned(),
            })
        })
    }
}

/// A fake container control socket answering from a fixed path table.
///
/// One request per connection, exactly as a real Unix-socket HTTP server would.
/// Bodies are byte strings, never JSON values, so a test can prove byte
/// identity on the opaque routes.
pub struct FakeContainer {
    socket: PathBuf,
    _dir: Option<TempDir>,
}

impl FakeContainer {
    /// Bind a listener under a private temp dir.
    pub fn spawn(tag: &str, routes: Vec<(String, u16, String)>) -> Self {
        let dir = TempDir::new(tag);
        let socket = dir.path().join("ctl.sock");
        serve_paths(&socket, routes);
        Self {
            socket,
            _dir: Some(dir),
        }
    }

    /// Bind at an exact path, which is how a test puts a container behind the
    /// socket the portal computes from its own config.
    pub fn spawn_at(socket: PathBuf, routes: Vec<(String, u16, String)>) -> Self {
        serve_paths(&socket, routes);
        Self {
            socket,
            _dir: None,
        }
    }

    /// The control socket path.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// A temp dir plus a socket path with no listener behind it.
    pub fn absent(tag: &str) -> (TempDir, PathBuf) {
        let dir = TempDir::new(tag);
        let socket = dir.path().join("absent.sock");
        (dir, socket)
    }
}

/// Bind and serve a fixed path table in the background.
fn serve_paths(socket: &Path, routes: Vec<(String, u16, String)>) {
    if let Some(parent) = socket.parent() {
        std::fs::create_dir_all(parent).expect("socket parent");
    }
    let listener = UnixListener::bind(socket).expect("bind fake container");
    let table: Arc<HashMap<String, (u16, String)>> = Arc::new(
        routes
            .into_iter()
            .map(|(path, status, body)| (path, (status, body)))
            .collect(),
    );
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let table = Arc::clone(&table);
            tokio::spawn(async move {
                reply(stream, &table).await;
            });
        }
    });
}

async fn reply(mut stream: UnixStream, table: &HashMap<String, (u16, String)>) {
    let head = read_head(&mut stream).await;
    let path = request_path(&head);
    let (status, body) = match table.get(&path) {
        Some((status, body)) => (*status, body.clone()),
        None => (404_u16, "{\"error\":\"no such route\"}".to_owned()),
    };
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "Error",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// Read until the end of the request headers. Bodies are not needed: every fake
/// route answers from the path alone.
async fn read_head(stream: &mut UnixStream) -> Vec<u8> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 1024];
    loop {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
        }
    }
    buffer
}

/// The path (without query) from the request line.
fn request_path(head: &[u8]) -> String {
    let text = String::from_utf8_lossy(head);
    let mut parts = text.split_whitespace();
    let _method = parts.next();
    parts
        .next()
        .map(|target| target.split('?').next().unwrap_or(target).to_owned())
        .unwrap_or_default()
}

/// A state with a real registry in a temp dir and the given supervisor.
pub async fn state_with(
    dir: &TempDir,
    docker: Arc<dyn Supervisor>,
    config: PortalConfig,
) -> PortalState {
    let store = HarnessStore::open(&dir.db()).await.expect("open registry");
    PortalState::new(store, docker, config)
}

/// A config rooted in the temp dir with short timeouts, so a test never waits
/// on a real budget.
pub fn fast_config(dir: &TempDir) -> PortalConfig {
    let mut config = PortalConfig::new(dir.path().to_path_buf(), "engram:test", "engram");
    config.create_budget = Duration::from_millis(200);
    config.status_timeout = Duration::from_millis(200);
    config.refresh_interval = Duration::from_millis(50);
    config
}

/// A valid test id.
pub fn test_id(raw: &str) -> ExternalId {
    engram_harness_domain::validate_external_id(raw).expect("valid test id")
}
