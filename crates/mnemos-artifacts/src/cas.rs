use crate::storage_error;
use mnemos_core::{MnemosError, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Read/write chunk for hashing and staging a file.
const CHUNK_BYTES: usize = 64 * 1024;

/// Unique staged-file counter, paired with the pid to avoid collisions.
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Minimal lowercase hex encoder (the workspace lockfile has no `hex` crate).
fn to_hex(bytes: impl AsRef<[u8]>) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        out.push(DIGITS[usize::from(*byte >> 4)] as char);
        out.push(DIGITS[usize::from(*byte & 0x0f)] as char);
    }
    out
}

// ---------------------------------------------------------------------------
// CAS
// ---------------------------------------------------------------------------

/// One staged file returned by a CAS write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredFile {
    pub sha256: String,
    pub size_bytes: i64,
    /// `true` when the digest was already present; the staged copy was removed.
    pub existed: bool,
}

/// Content-addressed store rooted at a directory.
#[derive(Debug, Clone)]
pub struct Cas {
    root: PathBuf,
}

impl Cas {
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// `root/ab/cd/<sha256>` — built only from a hex-validated hash, never
    /// from caller text. Uppercase hashes are accepted and normalised.
    #[must_use]
    pub fn path_for(&self, sha256: &str) -> Option<PathBuf> {
        if sha256.len() != 64 || !sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let lower = sha256.to_ascii_lowercase();
        Some(self.root.join(&lower[0..2]).join(&lower[2..4]).join(&lower))
    }

    /// Stage an existing file into the CAS, hashing as it is read.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on filesystem I/O failure.
    pub async fn store_from_path(&self, src: &Path) -> Result<StoredFile> {
        // Unbounded by default: callers that own a policy pass a finite cap
        // through `store_from_path_limited` instead.
        self.store_from_path_limited(src, i64::MAX).await
    }

    /// Stage an existing file, refusing it before any copy when it exceeds
    /// `max_bytes` (`MNEMOS_ARTIFACTS_MAX_BYTES` from the artifact policy).
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::ArtifactTooLarge`] when the source is oversized,
    /// and [`MnemosError::Storage`] on filesystem I/O failure.
    pub async fn store_from_path_limited(
        &self,
        src: &Path,
        max_bytes: i64,
    ) -> Result<StoredFile> {
        let source_size = std::fs::metadata(src).map_err(storage_error)?.len();
        let size_bytes = i64::try_from(source_size).unwrap_or(i64::MAX);
        if size_bytes > max_bytes {
            return Err(MnemosError::ArtifactTooLarge {
                size_bytes,
                max_bytes,
            });
        }
        let tmp_dir = self.root.join("tmp");
        tokio::fs::create_dir_all(&tmp_dir)
            .await
            .map_err(storage_error)?;
        let tmp = tmp_dir.join(self.tmp_name());

        let mut source = tokio::fs::File::open(src).await.map_err(storage_error)?;
        let mut staged = tokio::fs::File::create(&tmp).await.map_err(storage_error)?;
        let mut hasher = Sha256::new();
        let mut size_bytes = 0_i64;
        let mut buffer = vec![0_u8; CHUNK_BYTES];
        loop {
            let read = source.read(&mut buffer).await.map_err(storage_error)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            staged
                .write_all(&buffer[..read])
                .await
                .map_err(storage_error)?;
            size_bytes = size_bytes.saturating_add(i64::try_from(read).unwrap_or(0));
        }
        let sha256 = to_hex(hasher.finalize());
        // Durability before anything references these bytes.
        staged.sync_all().await.map_err(storage_error)?;
        drop(staged);

        self.commit(&sha256, size_bytes, &tmp).await
    }

    /// Stage an inline byte slice into the CAS.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on filesystem I/O failure, or
    /// [`MnemosError::Internal`] when the length does not fit in `i64`.
    pub async fn store_from_bytes(&self, bytes: &[u8]) -> Result<StoredFile> {
        let tmp_dir = self.root.join("tmp");
        tokio::fs::create_dir_all(&tmp_dir)
            .await
            .map_err(storage_error)?;
        let tmp = tmp_dir.join(self.tmp_name());

        let mut staged = tokio::fs::File::create(&tmp).await.map_err(storage_error)?;
        let mut hasher = Sha256::new();
        for chunk in bytes.chunks(CHUNK_BYTES) {
            hasher.update(chunk);
            staged.write_all(chunk).await.map_err(storage_error)?;
        }
        let sha256 = to_hex(hasher.finalize());
        staged.sync_all().await.map_err(storage_error)?;
        drop(staged);

        let size_bytes = i64::try_from(bytes.len())
            .map_err(|_| MnemosError::Internal(format!("artifact too large: {} bytes", bytes.len())))?;
        self.commit(&sha256, size_bytes, &tmp).await
    }

    /// Begin an incremental CAS write.
    ///
    /// The writer hashes and writes each chunk as it arrives (e.g. one HTTP
    /// body frame), so a caller streaming a large payload never holds more
    /// than one chunk in memory. [`StagedWrite::finish`] commits through the
    /// same [`Cas::commit`] as the buffered writers, producing identical bytes
    /// and an identical digest.
    pub async fn begin_write(&self) -> Result<StagedWrite> {
        let tmp_dir = self.root.join("tmp");
        tokio::fs::create_dir_all(&tmp_dir)
            .await
            .map_err(storage_error)?;
        let tmp = tmp_dir.join(self.tmp_name());
        let staged = tokio::fs::File::create(&tmp).await.map_err(storage_error)?;
        Ok(StagedWrite {
            root: self.root.clone(),
            staged,
            tmp,
            hasher: Sha256::new(),
            size_bytes: 0,
        })
    }

    /// Finish a staged file: create shard dirs, dedupe, then atomic rename.
    async fn commit(&self, sha256: &str, size_bytes: i64, tmp: &Path) -> Result<StoredFile> {
        let path = self.path_for(sha256).ok_or_else(|| {
            MnemosError::Internal("CAS digest failed hex validation".to_string())
        })?;
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(storage_error)?;
        }
        if path.exists() {
            let _ = tokio::fs::remove_file(tmp).await;
            return Ok(StoredFile {
                sha256: sha256.to_string(),
                size_bytes,
                existed: true,
            });
        }
        // `tmp` is under `root`, so this rename stays on one filesystem.
        tokio::fs::rename(tmp, &path).await.map_err(storage_error)?;
        Ok(StoredFile {
            sha256: sha256.to_string(),
            size_bytes,
            existed: false,
        })
    }

    /// Open a stored file by digest (no path derived from other caller text).
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::NotFound`] for an invalid digest or missing file.
    pub async fn open(&self, sha256: &str) -> Result<tokio::fs::File> {
        let path = self
            .path_for(sha256)
            .ok_or_else(|| MnemosError::NotFound("invalid artifact sha256".to_string()))?;
        tokio::fs::File::open(&path).await.map_err(|_| {
            MnemosError::NotFound(format!("artifact {sha256} is not in the CAS"))
        })
    }

    /// List every digest present in the shard directories (for `gc`),
    /// excluding the staging directory.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] when a directory cannot be read.
    pub fn scan(&self) -> Result<Vec<String>> {
        let mut found = Vec::new();
        for shard in std::fs::read_dir(&self.root).map_err(storage_error)? {
            let shard = shard.map_err(storage_error)?.path();
            let name = shard.file_name().and_then(|name| name.to_str());
            if name == Some("tmp")
                || name.map_or(true, |name| {
                    name.len() != 2 || !name.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
                || !shard.is_dir()
            {
                continue;
            }
            // Layout is root/ab/cd/<sha>: two shard levels, then the digest.
            // Walking only one level returns nothing, which silently made
            // gc/check report an empty store.
            for inner in std::fs::read_dir(&shard).map_err(storage_error)? {
                let inner = inner.map_err(storage_error)?.path();
                if !inner.is_dir() {
                    continue;
                }
                for entry in std::fs::read_dir(&inner).map_err(storage_error)? {
                    let path = entry.map_err(storage_error)?.path();
                    if !path.is_file() {
                        continue;
                    }
                    if let Some(digest) = path.file_name().and_then(|name| name.to_str()) {
                        if digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                            found.push(digest.to_ascii_lowercase());
                        }
                    }
                }
            }
        }
        found.sort();
        found.dedup();
        Ok(found)
    }

    /// `tmp/{pid}-{seq}`, unique without pulling in a UUID dependency.
    fn tmp_name(&self) -> String {
        format!("{}-{}", std::process::id(), TMP_SEQ.fetch_add(1, Ordering::Relaxed))
    }
}

/// An incremental CAS write, fed by [`StagedWrite::write`] one chunk at a time.
///
/// End it with [`StagedWrite::finish`] to commit, or [`StagedWrite::abort`] to
/// discard and remove the staged file (e.g. after an oversized upload).
/// Dropping it without either leaves an orphaned file in `root/tmp`; the next
/// commit ignores it, exactly as with the other writers.
pub struct StagedWrite {
    root: PathBuf,
    staged: tokio::fs::File,
    tmp: PathBuf,
    hasher: Sha256,
    size_bytes: i64,
}

impl StagedWrite {
    /// Feed one chunk. Chunk boundaries are irrelevant to the digest: the
    /// hasher and the file see the same byte sequence in the same order.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on filesystem I/O failure.
    pub async fn write(&mut self, chunk: &[u8]) -> Result<()> {
        if chunk.is_empty() {
            return Ok(());
        }
        self.hasher.update(chunk);
        self.staged
            .write_all(chunk)
            .await
            .map_err(storage_error)?;
        self.size_bytes = self
            .size_bytes
            .saturating_add(i64::try_from(chunk.len()).unwrap_or(0));
        Ok(())
    }

    /// Feed one chunk, refusing the whole artifact as soon as the running
    /// total passes `max_bytes` (`MNEMOS_ARTIFACTS_MAX_BYTES`). The oversized
    /// chunk is not written; call [`StagedWrite::abort`] to remove the temp
    /// file before returning an error to the caller.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::ArtifactTooLarge`] on an oversized payload and
    /// [`MnemosError::Storage`] on filesystem I/O failure.
    pub async fn write_limited(&mut self, chunk: &[u8], max_bytes: i64) -> Result<()> {
        let projected = self
            .size_bytes
            .saturating_add(i64::try_from(chunk.len()).unwrap_or(i64::MAX));
        if projected > max_bytes {
            return Err(MnemosError::ArtifactTooLarge {
                size_bytes: projected,
                max_bytes,
            });
        }
        self.write(chunk).await
    }

    /// Discard an unfinished write, removing its temp file.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] when the temp file cannot be removed.
    pub async fn abort(self) -> Result<()> {
        // `staged` is dropped here; on Windows a open handle would block
        // removal, so close it explicitly before unlinking.
        let StagedWrite { staged, tmp, .. } = self;
        drop(staged);
        match tokio::fs::remove_file(&tmp).await {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(storage_error(error)),
        }
    }

    /// Sync the staged bytes and commit them to the CAS.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on filesystem I/O failure or
    /// [`MnemosError::Internal`] when the digest fails validation.
    pub async fn finish(self) -> Result<StoredFile> {
        let StagedWrite {
            root,
            mut staged,
            tmp,
            hasher,
            size_bytes,
        } = self;
        let sha256 = to_hex(hasher.finalize());
        // Durability before anything references these bytes.
        staged.sync_all().await.map_err(storage_error)?;
        drop(staged);
        Cas { root }.commit(&sha256, size_bytes, &tmp).await
    }
}

#[cfg(test)]
mod tests;
