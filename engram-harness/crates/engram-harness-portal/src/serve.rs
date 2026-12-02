//! The listener.
//!
//! `hyper` 1 directly, as the parent Engram repo's `mnemos-mcp-http` does — no
//! framework in the graph. `hyper_util::rt::TokioIo` wraps the accepted stream;
//! a hand-rolled adapter is what previously failed to advance the read cursor.

use std::net::SocketAddr;
use std::sync::Arc;

use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

use crate::refusal::Refusal;
use crate::state::PortalState;

/// Serve the portal on an already-bound listener until accepting fails.
///
/// Binding is the caller's job (WP-H06 binds before opening the registry, so a
/// second harness fails at the bind rather than after opening the DB). Every
/// connection is a fresh `service_fn` over the shared state.
///
/// # Errors
/// [`Refusal::Internal`] when `accept` fails. Per-connection failures are
/// logged and do not stop the listener.
pub async fn serve(listener: TcpListener, state: Arc<PortalState>) -> Result<(), Refusal> {
    loop {
        let (stream, peer) = listener.accept().await.map_err(|error| {
            Refusal::Internal {
                message: format!("portal accept failed: {error}"),
            }
        })?;
        let state = Arc::clone(&state);
        tokio::spawn(async move {
            serve_connection(TokioIo::new(stream), state, peer).await;
        });
    }
}

/// Bind `addr` and serve. Convenience for a binary that has nothing to bind
/// first; WP-H06 calls [`serve`] with its own listener.
///
/// # Errors
/// [`Refusal::Internal`] on a bind or accept failure.
pub async fn bind_and_serve(addr: SocketAddr, state: Arc<PortalState>) -> Result<(), Refusal> {
    let listener = TcpListener::bind(addr).await.map_err(|error| {
        Refusal::Internal {
            message: format!("portal bind {addr} failed: {error}"),
        }
    })?;
    serve(listener, state).await
}

/// Serve one accepted connection. A failure is logged with the peer, never
/// propagated: one bad client must not end the listener.
async fn serve_connection<S>(io: TokioIo<S>, state: Arc<PortalState>, peer: SocketAddr)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let service = service_fn(move |req| {
        let state = Arc::clone(&state);
        async move { Ok::<_, std::convert::Infallible>(crate::routes::route(&state, req).await) }
    });
    if let Err(error) = hyper::server::conn::http1::Builder::new()
        .serve_connection(io, service)
        .await
    {
        eprintln!("engram-harness-portal: connection from {peer} failed: {error}");
    }
}
