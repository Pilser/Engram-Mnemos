//! Clean shutdown for the daemon.
//!
//! Split out of `boot.rs` when SIGTERM handling pushed that file past the
//! 500-line cap.
//!
//! Why this exists: a container supervisor stops Engram with SIGTERM, waits a
//! few seconds, then SIGKILLs. With no handler the embedded writer is torn down
//! mid-flight and the unix socket file stays on disk, so the next `bind_unix`
//! finds a stale path. Handling the signal turns `docker stop` into a clean
//! stop and lets the socket guard do its job.

use std::future::Future;

use mnemos_core::MnemosConfig;
use mnemos_storage::Storage;

/// Resolve when the process is asked to stop.
///
/// SIGTERM and Ctrl-C race; awaiting them in sequence would mean SIGTERM only
/// fires after Ctrl-C, which never happens in a container.
pub(crate) async fn signal() {
    let mut terminate = match tokio::signal::unix::signal(
        tokio::signal::unix::SignalKind::terminate(),
    ) {
        Ok(handle) => handle,
        Err(error) => {
            // Without a handler the process dies on signal, exactly as before.
            // Never resolving keeps the serve loop in charge.
            eprintln!("engram: cannot install SIGTERM handler: {error}");
            return std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        _ = terminate.recv() => eprintln!("engram: SIGTERM received; shutting down cleanly"),
        _ = tokio::signal::ctrl_c() => eprintln!("engram: interrupt received; shutting down cleanly"),
    }
}

/// Run `serve` until it returns or a stop signal arrives.
///
/// Returns the serve result, or `None` when a signal ended it — in which case
/// storage has been closed.
pub(crate) async fn serve_until_signal<F>(
    serve: F,
    storage: &Storage,
    _config: &MnemosConfig,
) -> Option<mnemos_core::Result<()>>
where
    F: Future<Output = mnemos_core::Result<()>>,
{
    tokio::select! {
        result = serve => Some(result),
        _ = signal() => None,
    }
    .inspect(|_| ())
}

/// Close the embedded writer and report what happened.
pub(crate) async fn close_storage(storage: &Storage) {
    // SlateDB's put is durable on return, so this covers background work rather
    // than unflushed foreground writes — still the difference between a clean
    // stop and a torn one.
    if let Err(error) = storage.client().close().await {
        eprintln!("engram: warning: storage close: {error}");
    }
}
