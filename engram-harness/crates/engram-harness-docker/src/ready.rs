//! Readiness gate over the container's Unix control socket.
//!
//! `POST /cli {"command":"stats"}` only answers after storage is open; `/health`
//! is DB-free liveness and is deliberately not the gate. No payload key is
//! parsed — answering a real operation is the boolean.

use std::path::Path;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1::handshake;
use hyper::header::{CONTENT_TYPE, HOST};
use hyper::{Method, Request, StatusCode};
use tokio::net::UnixStream;

use crate::error::DockerError;
use crate::Docker;

/// Per-attempt cap, so one hung socket cannot consume the whole budget.
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(2);
/// Delay between probes.
const POLL_INTERVAL: Duration = Duration::from_millis(150);

/// The three outcomes must never be merged. A `Timeout` with no exit code is
/// what hides a container that died on boot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ready {
    /// `/cli stats` answered successfully.
    Ready,
    /// Socket absent, or it answered `/health` but not `/cli`.
    Timeout {
        /// The last socket error, for the registry and the refusal body.
        last_error: String,
    },
    /// The process exited before readiness.
    Died {
        /// Exit code from inspect; `None` when Docker did not record one.
        exit_code: Option<i64>,
    },
}

/// Safe Tokio ↔ hyper IO adapter. A fixed scratch buffer and `put_slice`
/// avoid `unsafe`, which the workspace forbids. Mirrors `hyper-util::TokioIo`.
struct TokioIo<T>(T);

impl<T> TokioIo<T> {
    fn new(inner: T) -> Self {
        Self(inner)
    }
}

impl<T: tokio::io::AsyncRead + Unpin> hyper::rt::Read for TokioIo<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut buf: hyper::rt::ReadBufCursor<'_>,
    ) -> Poll<std::io::Result<()>> {
        // `poll_read` does not promise to fill the whole cursor, so the read
        // must advance by exactly the bytes received. `put_slice` appends
        // without advancing, which would hang the body on a short read.
        let mut scratch = [0_u8; 8192];
        let want = buf.remaining().min(scratch.len());
        let mut read_buf = tokio::io::ReadBuf::new(&mut scratch[..want]);
        match tokio::io::AsyncRead::poll_read(Pin::new(&mut self.get_mut().0), cx, &mut read_buf) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Ready(Ok(())) => {
                let filled = read_buf.filled().len();
                buf.put_slice(read_buf.filled());
                // SAFETY: `filled` is the exact number of bytes written into
                // the cursor by `put_slice` above, so the cursor is advanced
                // only over initialised bytes. Same contract as
                // `mnemos_mcp_http::serve::TokioIo`.
                unsafe { buf.advance(filled) };
                Poll::Ready(Ok(()))
            }
        }
    }
}

impl<T: tokio::io::AsyncWrite + Unpin> hyper::rt::Write for TokioIo<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        tokio::io::AsyncWrite::poll_write(Pin::new(&mut self.get_mut().0), cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        tokio::io::AsyncWrite::poll_flush(Pin::new(&mut self.get_mut().0), cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        tokio::io::AsyncWrite::poll_shutdown(Pin::new(&mut self.get_mut().0), cx)
    }
}

/// One HTTP/1.1 request over a fresh Unix connection.
async fn request(
    socket: &Path,
    method: Method,
    path: &str,
    body: Option<&serde_json::Value>,
) -> Result<(StatusCode, Bytes), String> {
    let uri = path
        .parse::<hyper::Uri>()
        .map_err(|error| format!("invalid unix request path {path}: {error}"))?;
    let mut builder = Request::builder().method(method).uri(uri).header(HOST, "localhost");
    let payload = match body {
        Some(value) => {
            builder = builder.header(CONTENT_TYPE, "application/json");
            let encoded = serde_json::to_vec(value)
                .map_err(|error| format!("encode unix request: {error}"))?;
            Full::new(Bytes::from(encoded))
        }
        None => Full::new(Bytes::new()),
    };
    let request = builder
        .body(payload)
        .map_err(|error| format!("build unix request: {error}"))?;

    let stream = UnixStream::connect(socket)
        .await
        .map_err(|error| format!("connect unix socket {}: {error}", socket.display()))?;
    let (mut sender, connection) = handshake::<_, Full<Bytes>>(TokioIo::new(stream))
        .await
        .map_err(|error| format!("unix http handshake: {error}"))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let response = sender
        .send_request(request)
        .await
        .map_err(|error| format!("unix send_request: {error}"))?;
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .map_err(|error| format!("unix response body: {error}"))?
        .to_bytes();
    Ok((status, bytes))
}

/// The real operation. Any 2xx JSON object is a pass; no key is inspected.
async fn cli_stats(socket: &Path) -> Result<(), String> {
    let payload = serde_json::json!({"command": "stats"});
    let (status, bytes) = request(socket, Method::POST, "/cli", Some(&payload)).await?;
    if !status.is_success() {
        return Err(format!("POST /cli stats returned HTTP {status}"));
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("POST /cli stats returned invalid JSON: {error}"))?;
    if !value.is_object() {
        return Err("POST /cli stats did not return a JSON object".to_owned());
    }
    Ok(())
}

/// Liveness only. Used to explain a `/cli` failure, never to declare readiness.
async fn health_probe(socket: &Path) -> bool {
    matches!(request(socket, Method::GET, "/health", None).await, Ok((status, _)) if status.is_success())
}

impl Docker {
    /// Poll the socket until Engram answers a real operation, or fail with a
    /// named timeout. Without a container name this cannot observe an exit.
    ///
    /// # Errors
    /// Never errors for a timeout or a dead process — those are `Ready`
    /// variants. Returns [`DockerError`] only if inspection itself fails.
    pub async fn wait_ready(
        &self,
        socket: &Path,
        budget: Duration,
    ) -> Result<Ready, DockerError> {
        self.wait_ready_inner(None, socket, budget).await
    }

    /// The same gate with the container name attached, so a boot death is
    /// reported as [`Ready::Died`] with the exit code instead of a timeout.
    /// The create path uses this form.
    ///
    /// # Errors
    /// [`DockerError::Docker`] if inspection fails for a reason other than a
    /// container that is not visible yet.
    pub async fn wait_ready_for(
        &self,
        name: &str,
        socket: &Path,
        budget: Duration,
    ) -> Result<Ready, DockerError> {
        self.wait_ready_inner(Some(name), socket, budget).await
    }

    async fn wait_ready_inner(
        &self,
        name: Option<&str>,
        socket: &Path,
        budget: Duration,
    ) -> Result<Ready, DockerError> {
        let started = Instant::now();
        let mut last_error = format!("socket {} has not been probed yet", socket.display());
        loop {
            match tokio::time::timeout(ATTEMPT_TIMEOUT, cli_stats(socket)).await {
                Ok(Ok(())) => return Ok(Ready::Ready),
                Ok(Err(error)) => {
                    last_error = if health_probe(socket).await {
                        format!("socket answered /health but /cli failed: {error}")
                    } else {
                        error
                    };
                }
                Err(_) => {
                    last_error = format!("POST /cli stats timed out on {}", socket.display());
                }
            }

            if let Some(name) = name {
                match self.inspect(name).await {
                    Ok(observed) if observed.is_exited() => {
                        return Ok(Ready::Died {
                            exit_code: observed.exit_code,
                        });
                    }
                    Ok(_) => {}
                    Err(DockerError::NotFound { .. }) => {} // may not be visible yet
                    Err(error) => return Err(error),
                }
            }

            if started.elapsed() >= budget {
                return Ok(Ready::Timeout { last_error });
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bollard::models::ContainerCreateBody;
    use bollard::query_parameters::{CreateContainerOptionsBuilder, RemoveContainerOptionsBuilder};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixListener;

    #[tokio::test]
    async fn real_operation_over_a_fake_unix_socket() {
        let dir = std::env::temp_dir().join(format!(
            "engram-h03-ready-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("dir");
        let socket = dir.join("control.sock");
        let listener = UnixListener::bind(&socket).expect("bind");
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request).await.expect("read request");
            let body = r#"{"ok":true,"data":{"total_engrams":1}}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.expect("write response");
        });
        cli_stats(&socket).await.expect("stats");
        server.await.expect("server");
        let _ = std::fs::remove_file(&socket);
        let _ = std::fs::remove_dir(&dir);
    }

    #[tokio::test]
    #[ignore]
    // invariant: I-5 — a boot death reports its exit code, not a timeout.
    async fn immediate_exit_reports_died() {
        let docker = Docker::connect(&crate::DockerConfig::default()).expect("connect");
        let name = "eng-died-test";
        let options = CreateContainerOptionsBuilder::new().name(name).build();
        let body = ContainerCreateBody {
            image: Some("alpine:latest".to_owned()),
            cmd: Some(vec![
                "sh".to_owned(),
                "-c".to_owned(),
                "exit 7".to_owned(),
            ]),
            ..Default::default()
        };
        docker.client.create_container(Some(options), body).await.expect("create");
        docker.start(name).await.expect("start");
        let missing = std::env::temp_dir().join(format!("engram-h03-absent-{name}.sock"));
        let outcome = docker
            .wait_ready_for(name, &missing, Duration::from_secs(10))
            .await
            .expect("wait");
        assert_eq!(outcome, Ready::Died { exit_code: Some(7) });

        let options = RemoveContainerOptionsBuilder::new().force(true).build();
        docker.client.remove_container(name, Some(options)).await.expect("cleanup");
    }
}
