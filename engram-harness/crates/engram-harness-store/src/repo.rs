//! Repository operations. Every state change is one conditional SQL
//! statement — never a read followed by a write.

use std::path::Path;

use chrono::Utc;
use engram_harness_domain::{container_name, ExternalId, InstanceRow, InstanceSpec, InstanceState};

use crate::convert::{decode_instance, integer};
use crate::error::StoreError;
use crate::open::HarnessStore;
use crate::schema::INSTANCE_COLUMNS;

/// Wall-clock RFC3339 stamp for `created_at` / `updated_at`.
fn now_text() -> String {
    Utc::now().to_rfc3339()
}

/// Text form of a host path stored in the registry.
fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// States a transition into `target` may legally come from.
///
/// `Creating` has no source: it is written by [`HarnessStore::insert_creating`],
/// never by a state update. Inlining these compile-time constants into the SQL
/// below is safe — no caller-controlled text reaches the statement.
fn allowed_sources(target: InstanceState) -> &'static [&'static str] {
    match target {
        InstanceState::Creating => &[],
        InstanceState::Running => &["creating", "starting"],
        InstanceState::Stopping => &["running"],
        InstanceState::Starting => &["stopping", "failed"],
        InstanceState::Failed => &["creating", "running", "stopping", "starting"],
    }
}

impl HarnessStore {
    /// Insert a new instance in `Creating`.
    ///
    /// `ON CONFLICT(external_id) DO NOTHING` turns a duplicate id into zero
    /// changed rows, which maps to [`StoreError::Exists`] without ever touching
    /// the live row. `docker_name` is derived from the id by the one domain
    /// naming function, so a UNIQUE conflict on it cannot arise independently.
    /// The socket paths, image and token are stored now because the later
    /// [`HarnessStore::commit_running`] takes only the id.
    pub async fn insert_creating(&self, spec: &InstanceSpec, token: &str) -> Result<(), StoreError> {
        let guard = self.connection().lock().await;
        let changed = guard
            .execute(
                "INSERT INTO instances \
                 (external_id, state, docker_name, data_dir, control_socket, \
                  provider_socket, image, token, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
                 ON CONFLICT(external_id) DO NOTHING",
                turso::params![
                    spec.id.as_str(),
                    InstanceState::Creating.as_str(),
                    container_name(&spec.id),
                    path_text(&spec.data_dir),
                    path_text(&spec.control_socket),
                    path_text(&spec.provider_socket),
                    spec.image.as_str(),
                    token,
                    now_text(),
                    now_text(),
                ],
            )
            .await?;
        if changed == 0 {
            return Err(StoreError::Exists(spec.id.as_str().to_owned()));
        }
        Ok(())
    }

    /// Complete a create: `Creating → Running` (portal step 6).
    pub async fn commit_running(&self, id: &ExternalId) -> Result<(), StoreError> {
        let guard = self.connection().lock().await;
        let changed = guard
            .execute(
                "UPDATE instances SET state = 'running', updated_at = ?2 \
                 WHERE external_id = ?1 AND state = 'creating'",
                turso::params![id.as_str(), now_text()],
            )
            .await?;
        if changed != 1 {
            return Err(StoreError::InvalidTransition);
        }
        Ok(())
    }

    /// Move an instance to `state`, recording an optional error and exit code.
    ///
    /// The allowed source states are fixed by [`allowed_sources`], so an
    /// identical transition (`Running → Running`) matches no row and is an
    /// [`StoreError::InvalidTransition`].
    pub async fn mark_state(
        &self,
        id: &ExternalId,
        state: InstanceState,
        error: Option<&str>,
        exit: Option<i64>,
    ) -> Result<(), StoreError> {
        let sources = allowed_sources(state);
        if sources.is_empty() {
            return Err(StoreError::InvalidTransition);
        }
        let in_list = sources
            .iter()
            .map(|word| format!("'{word}'"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "UPDATE instances SET state = ?1, updated_at = ?2, last_error = ?3, exit_code = ?4 \
             WHERE external_id = ?5 AND state IN ({in_list})"
        );
        let error_value = match error {
            Some(value) => turso::Value::Text(value.to_owned()),
            None => turso::Value::Null,
        };
        let exit_value = match exit {
            Some(code) => turso::Value::Integer(code),
            None => turso::Value::Null,
        };

        let guard = self.connection().lock().await;
        let changed = guard
            .execute(
                &sql,
                turso::params![
                    state.as_str(),
                    now_text(),
                    error_value,
                    exit_value,
                    id.as_str()
                ],
            )
            .await?;
        if changed != 1 {
            return Err(StoreError::InvalidTransition);
        }
        Ok(())
    }

    /// One registry row, or `None` if the id is unknown.
    pub async fn get(&self, id: &ExternalId) -> Result<Option<InstanceRow>, StoreError> {
        let guard = self.connection().lock().await;
        let mut rows = guard
            .query(
                &format!("SELECT {INSTANCE_COLUMNS} FROM instances WHERE external_id = ?1"),
                turso::params![id.as_str()],
            )
            .await?;
        match rows.next().await? {
            Some(row) => decode_instance(&row).map(Some),
            None => Ok(None),
        }
    }

    /// Every row, ordered by id for a stable portal listing.
    pub async fn list(&self) -> Result<Vec<InstanceRow>, StoreError> {
        let guard = self.connection().lock().await;
        let mut rows = guard
            .query(
                &format!("SELECT {INSTANCE_COLUMNS} FROM instances ORDER BY external_id"),
                (),
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(decode_instance(&row)?);
        }
        Ok(out)
    }

    /// Remove the registry row. Returns whether a row was removed.
    ///
    /// This does not purge the data root: that destructive step belongs to the
    /// portal's `DELETE` handler with its explicit confirmation field.
    pub async fn delete(&self, id: &ExternalId) -> Result<bool, StoreError> {
        let guard = self.connection().lock().await;
        let changed = guard
            .execute(
                "DELETE FROM instances WHERE external_id = ?1",
                turso::params![id.as_str()],
            )
            .await?;
        Ok(changed == 1)
    }

    /// Atomically increment the restart counter and return the new value.
    ///
    /// Both statements run under the one connection guard, so no other task
    /// can interleave an increment between them.
    pub async fn bump_restarts(&self, id: &ExternalId) -> Result<u32, StoreError> {
        let guard = self.connection().lock().await;
        let changed = guard
            .execute(
                "UPDATE instances SET restarts = restarts + 1, updated_at = ?2 \
                 WHERE external_id = ?1",
                turso::params![id.as_str(), now_text()],
            )
            .await?;
        if changed == 0 {
            return Err(StoreError::NotFound(id.as_str().to_owned()));
        }
        let mut rows = guard
            .query(
                "SELECT restarts FROM instances WHERE external_id = ?1",
                turso::params![id.as_str()],
            )
            .await?;
        match rows.next().await? {
            Some(row) => u32::try_from(integer(&row, 0)?)
                .map_err(|_| StoreError::Decode("restarts is out of range for u32".to_owned())),
            None => Err(StoreError::NotFound(id.as_str().to_owned())),
        }
    }
}
