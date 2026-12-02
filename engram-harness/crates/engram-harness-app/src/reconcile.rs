//! Boot reconciliation: what the daemon has versus what the registry says.
//!
//! This is **not** a no-op, and that is the whole point. The prior-art harness
//! printed nothing here and left the gap, so an owned container with no registry
//! row (a crash between `docker create` and the row commit) or a row with no
//! container (an operator removed one by hand) went unnoticed until something
//! later failed for an unrelated reason.
//!
//! Reconcile only *reports*. It never deletes a row and never removes a
//! container: a row is the only evidence that an instance ever existed, and a
//! container may be holding a data root whose owner is not obvious from here.
//! Deciding what to do belongs to an operator or to the portal's `DELETE`.
//!
//! The comparison is by container name, which is derived from the id by the one
//! domain naming function on both sides. Nothing here formats a name.

use engram_harness_docker::Inspected;
use engram_harness_domain::InstanceRow;

/// What survives a boot when the daemon and the registry disagree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    /// Container names the daemon has and the registry does not: a create that
    /// died before it could commit its row.
    pub orphan_containers: Vec<String>,
    /// Registry ids with no container on the daemon: a hand-removed container,
    /// or a daemon whose storage was reset underneath the registry.
    pub orphan_rows: Vec<String>,
    /// Containers matching a row whose process has exited. Not orphaned — the
    /// row is still authoritative — but the operator needs to know before a
    /// restart is blamed on the harness.
    pub exited: Vec<String>,
}

impl ReconcileReport {
    /// Whether the daemon and the registry agree about every instance.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.orphan_containers.is_empty() && self.orphan_rows.is_empty()
    }

    /// Whether anything at all is worth reporting at boot.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.is_clean() && self.exited.is_empty()
    }
}

/// Compare the rows the registry holds with the containers the daemon owns.
///
/// Both directions are reported separately, because the two call for different
/// operator actions: an orphan container may be holding live data, an orphan
/// row may be pointing at a data root that is still on disk.
#[must_use]
pub fn reconcile(rows: &[InstanceRow], containers: &[Inspected]) -> ReconcileReport {
    let mut report = ReconcileReport::default();

    for container in containers {
        let known = rows.iter().any(|row| row.docker_name == container.name);
        if !known {
            report.orphan_containers.push(container.name.clone());
            continue;
        }
        if !container.running {
            report.exited.push(container.name.clone());
        }
    }

    for row in rows {
        let present = containers
            .iter()
            .any(|container| container.name == row.docker_name);
        if !present {
            report.orphan_rows.push(row.id.as_str().to_owned());
        }
    }

    report.orphan_containers.sort();
    report.orphan_rows.sort();
    report.exited.sort();
    report
}

/// Log a report as three explicit, separately-labelled lines.
///
/// Separate labels matter: "3 orphans" would hide which direction, and the
/// direction is what tells an operator whether data is at risk.
pub fn report(report: &ReconcileReport) {
    for name in &report.orphan_containers {
        eprintln!(
            "engram-harness: reconcile: container {name} is owned by the harness \
             label but has no registry row"
        );
    }
    for id in &report.orphan_rows {
        eprintln!("engram-harness: reconcile: registry row {id} has no container on the daemon");
    }
    for name in &report.exited {
        eprintln!("engram-harness: reconcile: container {name} is present and not running");
    }
    if report.is_clean() {
        eprintln!("engram-harness: reconcile: daemon and registry agree");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engram_harness_domain::{container_name, validate_external_id, InstanceState};

    fn row(raw: &str) -> InstanceRow {
        let id = validate_external_id(raw).expect("valid id");
        InstanceRow {
            docker_name: container_name(&id),
            id,
            state: InstanceState::Running,
            created_at: chrono::Utc::now(),
            restarts: 0,
            last_error: None,
            exit_code: None,
        }
    }

    fn container(name: &str, running: bool) -> Inspected {
        Inspected {
            name: name.to_owned(),
            running,
            exit_code: if running { None } else { Some(137) },
            status: if running { "running" } else { "exited" }.to_owned(),
            started_at: None,
        }
    }

    #[test]
    // invariant: I-9 — the gap this WP closes: both orphan directions reported.
    fn reports_an_orphaned_container_and_an_orphaned_row_separately() {
        // `acme0001` is a container with **no** row; `beta0002` is a row with
        // **no** container. Both directions must appear, separately. Putting a
        // row's own container in the daemon list would make it not an orphan,
        // which is what the first version of this test got wrong.
        let report = reconcile(
            &[row("beta0002")],
            &[container("eng-acme0001", true)],
        );
        assert_eq!(report.orphan_containers, vec!["eng-acme0001".to_owned()]);
        assert_eq!(report.orphan_rows, vec!["beta0002".to_owned()]);
        assert!(!report.is_clean());
    }

    #[test]
    fn a_matching_pair_is_clean() {
        let report = reconcile(&[row("acme0001")], &[container("eng-acme0001", true)]);
        assert!(report.is_clean());
        assert!(report.exited.is_empty());
        assert!(report.is_empty());
    }

    #[test]
    fn an_exited_container_is_not_an_orphan() {
        let report = reconcile(&[row("acme0001")], &[container("eng-acme0001", false)]);
        assert!(report.is_clean());
        assert_eq!(report.exited, vec!["eng-acme0001".to_owned()]);
        assert!(!report.is_empty());
    }

    #[test]
    fn an_empty_daemon_and_registry_agree() {
        let report = reconcile(&[], &[]);
        assert!(report.is_clean());
        assert!(report.is_empty());
    }
}
