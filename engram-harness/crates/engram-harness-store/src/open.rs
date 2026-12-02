//! Opening the registry file, applying pragmas, and the shared connection.
//!
//! Turso forbids a second connection to the same file. There is exactly one
//! `DbConnection` per [`HarnessStore`]; cloned handles share both it and its
//! lock, so no code path can open a second connection.

use std::path::Path;
use std::sync::Arc;

use crate::convert;
use crate::error::StoreError;
use crate::migrate::migrate;

/// One connection to one database file. Cloned handles all share the lock.
pub(crate) type DbConnection = Arc<tokio::sync::Mutex<turso::Connection>>;

/// The registry. `Send + Sync` because `turso::Connection` is `Send` and
/// tokio's `Mutex<T>` is `Sync` for `T: Send`; all use of the connection is
/// serialised through that mutex.
#[derive(Debug, Clone)]
pub struct HarnessStore {
    conn: DbConnection,
}

impl HarnessStore {
    /// Open (or create) the registry file, apply pragmas before the first
    /// table, then run all pending migrations.
    pub async fn open(path: &Path) -> Result<Self, StoreError> {
        let conn = open_connection(path).await?;
        {
            let guard = conn.lock().await;
            apply_pragmas(&guard).await?;
        }
        migrate(&conn).await?;
        Ok(Self { conn })
    }

    /// Handle to the one connection, for repository modules in this crate.
    pub(crate) fn connection(&self) -> &DbConnection {
        &self.conn
    }

    /// Execute a literal SQL statement. Test/migration-tool support only.
    #[doc(hidden)]
    pub async fn debug_execute(&self, sql: &str) -> Result<u64, StoreError> {
        let guard = self.conn.lock().await;
        Ok(guard.execute(sql, ()).await?)
    }

    /// First column of the first row of a literal query, as text.
    #[doc(hidden)]
    pub async fn debug_scalar(&self, sql: &str) -> Result<Option<String>, StoreError> {
        let guard = self.conn.lock().await;
        scalar_text(&guard, sql, ()).await
    }

    /// First column of the first row of a literal query, as an integer.
    #[doc(hidden)]
    pub async fn debug_scalar_i64(&self, sql: &str) -> Result<Option<i64>, StoreError> {
        let guard = self.conn.lock().await;
        scalar_integer(&guard, sql, ()).await
    }
}

/// Create parent directories, build one `Database`, take exactly one
/// connection to it, and wrap it in the shared mutex.
pub(crate) async fn open_connection(path: &Path) -> Result<DbConnection, StoreError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            tokio::fs::create_dir_all(parent).await?;
        }
    }
    let path_text = path.to_string_lossy();
    let database = turso::Builder::new_local(path_text.as_ref()).build().await?;
    let connection = database.connect()?;
    Ok(Arc::new(tokio::sync::Mutex::new(connection)))
}

/// Mandatory settings, applied **before** the first `CREATE TABLE`.
///
/// Each pragma runs through `query`, not `execute`: some pragmas return a row,
/// and `execute` rejects those as "unexpected row during execution".
pub(crate) async fn apply_pragmas(conn: &turso::Connection) -> Result<(), StoreError> {
    run_pragma(conn, "PRAGMA journal_mode=WAL").await?;
    run_pragma(conn, "PRAGMA synchronous=FULL").await?;
    run_pragma(conn, "PRAGMA page_size=8192").await?;
    Ok(())
}

/// Run a pragma and consume any result rows so the statement completes.
pub(crate) async fn run_pragma(conn: &turso::Connection, sql: &str) -> Result<(), StoreError> {
    let mut rows = conn.query(sql, ()).await?;
    while rows.next().await?.is_some() {}
    Ok(())
}

/// First column of the first row as text.
pub(crate) async fn scalar_text(
    conn: &turso::Connection,
    sql: &str,
    params: impl turso::IntoParams,
) -> Result<Option<String>, StoreError> {
    let mut rows = conn.query(sql, params).await?;
    match rows.next().await? {
        Some(row) => convert::text(&row, 0).map(Some),
        None => Ok(None),
    }
}

/// First column of the first row as an integer.
pub(crate) async fn scalar_integer(
    conn: &turso::Connection,
    sql: &str,
    params: impl turso::IntoParams,
) -> Result<Option<i64>, StoreError> {
    let mut rows = conn.query(sql, params).await?;
    match rows.next().await? {
        Some(row) => convert::integer(&row, 0).map(Some),
        None => Ok(None),
    }
}
