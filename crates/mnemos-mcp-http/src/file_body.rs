//! True streaming body for artifact downloads, with no new dependency.
//!
//! `tokio-util`'s `io` feature is not a direct dependency of this crate, and
//! `http_body_util::StreamBody` needs a `futures_core::Stream` we do not have.
//! Implementing `hyper::body::Body` directly over `tokio::fs::File` gives the
//! same result with what is already here: each `poll_frame` reads at most one
//! 64 KiB chunk, so memory stays flat for a multi-gigabyte file.
//!
//! A read failure mid-stream ends the body (and is recorded in telemetry).
//! The response's `Content-Length` comes from the opened file's metadata, so
//! a truncated body is a protocol error rather than a silent success.

use bytes::Bytes;
use hyper::body::{Frame, SizeHint};
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead as _, ReadBuf};

/// Read chunk size; matches the CAS staging chunk in `mnemos-artifacts`.
const CHUNK_BYTES: usize = 64 * 1024;

/// A `Body` that yields a `tokio::fs::File` in bounded data frames.
pub(crate) struct FileBody {
    file: tokio::fs::File,
    finished: bool,
    /// Scratch buffer kept across `Pending` polls so a blocked read does not
    /// allocate a new 64 KiB chunk each time.
    scratch: Vec<u8>,
}

impl FileBody {
    pub(crate) fn new(file: tokio::fs::File) -> Self {
        Self {
            file,
            finished: false,
            scratch: Vec::new(),
        }
    }
}

impl hyper::body::Body for FileBody {
    type Data = Bytes;
    // The shared response alias is `BoxBody<Bytes, Infallible>`; IO failures
    // cannot be represented there, so they end the stream after telemetry.
    type Error = std::convert::Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        if this.finished {
            return Poll::Ready(None);
        }
        let mut buffer = std::mem::take(&mut this.scratch);
        if buffer.capacity() < CHUNK_BYTES {
            buffer = vec![0_u8; CHUNK_BYTES];
        } else {
            buffer.resize(CHUNK_BYTES, 0);
        }
        let mut read = ReadBuf::new(&mut buffer);
        match Pin::new(&mut this.file).poll_read(cx, &mut read) {
            Poll::Pending => {
                drop(read);
                this.scratch = buffer;
                Poll::Pending
            }
            Poll::Ready(Ok(())) => {
                let read_len = read.filled().len();
                drop(read);
                if read_len == 0 {
                    this.finished = true;
                    return Poll::Ready(None);
                }
                buffer.truncate(read_len);
                // `Bytes::from(Vec<u8>)` takes ownership: no second copy.
                Poll::Ready(Some(Ok(Frame::data(Bytes::from(buffer)))))
            }
            Poll::Ready(Err(error)) => {
                this.finished = true;
                drop(read);
                this.scratch = buffer;
                mnemos_telemetry::global().record(
                    "mnemos-mcp-http",
                    "artifact_download.read",
                    false,
                    &error.to_string(),
                );
                Poll::Ready(None)
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.finished
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::body::Body as _;

    #[tokio::test]
    async fn yields_a_large_file_in_bounded_frames() {
        let path = std::env::temp_dir().join(format!(
            "mnemos-file-body-{}-42",
            std::process::id()
        ));
        let bytes = vec![0xAB_u8; CHUNK_BYTES * 2 + 17];
        std::fs::write(&path, &bytes).expect("write test file");
        let file = tokio::fs::File::open(&path).await.expect("open test file");
        let mut body = FileBody::new(file);
        let mut frames = 0;
        let mut collected = Vec::new();
        loop {
            let frame = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
            let Some(frame) = frame else { break };
            let data = frame.expect("infallible").into_data().expect("data frame");
            assert!(data.len() <= CHUNK_BYTES, "frame must stay bounded");
            collected.extend_from_slice(&data);
            frames += 1;
        }
        assert_eq!(frames, 3);
        assert_eq!(collected, bytes);
        let _ = std::fs::remove_file(&path);
    }
}
