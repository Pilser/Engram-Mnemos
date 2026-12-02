//! Ordered, forward-only, idempotent migrations.
//!
//! The version lives in `PRAGMA user_version` (no extra table). A step whose
//! version is `<= current` is never re-run, so reopening a registry is a no-op.

use crate::error::StoreError;
use crate::open::{run_pragma, scalar_integer, DbConnection};
use crate::schema::INSTANCES_DDL;

/// One immutable migration step. The list is append-only; never renumber.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Step {
    pub version: u32,
    pub ddl: &'static str,
}

/// v1 is the base schema. Later WPs append steps; they do not edit this one.
pub(crate) const STEPS: &[Step] = &[Step {
    version: 1,
    ddl: INSTANCES_DDL,
}];

/// Apply all pending migrations to an already-open connection.
pub(crate) async fn migrate(conn: &DbConnection) -> Result<(), StoreError> {
    // An old or partially-created registry gains the table on the next open.
    // `CREATE TABLE IF NOT EXISTS` is safe on every boot and does NOT advance
    // `user_version`: a file that already reports v1 keeps reporting v1.
    {
        let guard = conn.lock().await;
        guard.execute_batch(INSTANCES_DDL).await?;
    }

    let current = {
        let guard = conn.lock().await;
        read_version(&guard).await?
    };

    for step in STEPS {
        if step.version <= current {
            continue;
        }
        let guard = conn.lock().await;
        guard.execute_batch(step.ddl).await?;
        let statement = format!("PRAGMA user_version = {}", step.version);
        run_pragma(&guard, &statement).await?;
    }
    Ok(())
}

/// The registry version, or 0 for a brand-new file.
async fn read_version(conn: &turso::Connection) -> Result<u32, StoreError> {
    match scalar_integer(conn, "PRAGMA user_version", ()).await? {
        Some(value) => u32::try_from(value)
            .map_err(|_| StoreError::Decode(format!("negative user_version {value}"))),
        None => Ok(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_are_forward_only() {
        for pair in STEPS.windows(2) {
            assert!(pair[0].version < pair[1].version);
        }
    }
}
