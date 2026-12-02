//! Container lifecycle over the Docker Engine API.
//!
//! Restart is deliberately three steps: stop, confirm the process exited, then
//! start. Starting into a live data root invalidates HelixDB's older handle and
//! loses in-flight writes, so an unconfirmed stop is a named refusal.

use std::collections::HashMap;
use std::time::Instant;

use bollard::query_parameters::{
    ListContainersOptionsBuilder, RemoveContainerOptionsBuilder, StopContainerOptionsBuilder,
};
use engram_harness_domain::LABEL_ID;
use serde_json::Value;

use crate::error::{is_status, DockerError};
use crate::inspect::{from_bollard, is_owned, Inspected};
use crate::Docker;

impl Docker {
    /// Start an existing container. An already-started container is a no-op.
    ///
    /// # Errors
    /// [`DockerError::NotFound`] for a 404; otherwise the wrapped engine error.
    pub async fn start(&self, name: &str) -> Result<(), DockerError> {
        match self.client.start_container(name, None).await {
            Ok(()) => Ok(()),
            Err(error) if is_status(&error, 304) => Ok(()),
            Err(error) if is_status(&error, 404) => Err(DockerError::NotFound {
                name: name.to_owned(),
            }),
            Err(error) => Err(DockerError::docker("start container", error)),
        }
    }

    /// SIGTERM with a bounded grace period. Already-stopped is a no-op.
    ///
    /// # Errors
    /// [`DockerError::Docker`] on any real engine failure.
    pub async fn stop(&self, name: &str) -> Result<(), DockerError> {
        let options = StopContainerOptionsBuilder::new()
            .signal("SIGTERM")
            .t(30)
            .build();
        match self.client.stop_container(name, Some(options)).await {
            Ok(()) => Ok(()),
            Err(error) if is_status(&error, 304) || is_status(&error, 404) => Ok(()),
            Err(error) => Err(DockerError::docker("stop container", error)),
        }
    }

    /// Remove a container. The bind-mounted data root survives.
    ///
    /// # Errors
    /// [`DockerError::Docker`] on any real engine failure.
    pub async fn remove(&self, name: &str) -> Result<(), DockerError> {
        let options = RemoveContainerOptionsBuilder::new().force(false).build();
        match self.client.remove_container(name, Some(options)).await {
            Ok(()) => Ok(()),
            Err(error) if is_status(&error, 404) => Ok(()), // idempotent
            Err(error) => Err(DockerError::docker("remove container", error)),
        }
    }

    /// Read one container through the typed parser.
    ///
    /// # Errors
    /// [`DockerError::NotFound`] for a 404, [`DockerError::Decode`] if the
    /// engine document cannot be normalised.
    pub async fn inspect(&self, name: &str) -> Result<Inspected, DockerError> {
        let response = match self.client.inspect_container(name, None).await {
            Ok(response) => response,
            Err(error) if is_status(&error, 404) => {
                return Err(DockerError::NotFound {
                    name: name.to_owned(),
                })
            }
            Err(error) => return Err(DockerError::docker("inspect container", error)),
        };
        from_bollard(&response)
    }

    /// Every container carrying the harness id label, running or not.
    ///
    /// # Errors
    /// [`DockerError::Docker`] if listing or inspection fails.
    pub async fn list_owned(&self) -> Result<Vec<Inspected>, DockerError> {
        let mut filters: HashMap<String, Vec<String>> = HashMap::with_capacity(1);
        filters.insert("label".to_owned(), vec![LABEL_ID.to_owned()]);
        let options = ListContainersOptionsBuilder::new()
            .all(true)
            .filters(&filters)
            .build();
        let summaries = self
            .client
            .list_containers(Some(options))
            .await
            .map_err(|error| DockerError::docker("list containers", error))?;

        let mut out = Vec::with_capacity(summaries.len());
        for summary in summaries {
            let Some(id) = summary.id.as_deref() else {
                continue;
            };
            let response = self
                .client
                .inspect_container(id, None)
                .await
                .map_err(|error| DockerError::docker("inspect container", error))?;
            let value: Value = serde_json::to_value(&response)
                .map_err(|error| DockerError::Decode(error.to_string()))?;
            if !is_owned(&value) {
                continue; // never guess ownership from a container name
            }
            out.push(Inspected::from(&value));
        }
        Ok(out)
    }

    /// Stop → confirm exit → start. Never start a second process on a live
    /// data root, even if Docker's stop call returned successfully.
    ///
    /// # Errors
    /// [`DockerError::WillNotStop`] when the process is still running at the
    /// end of the bounded wait; otherwise the underlying lifecycle error.
    pub async fn restart(&self, name: &str) -> Result<(), DockerError> {
        self.stop(name).await?;
        let deadline = Instant::now() + self.cfg.stop_confirm_budget;
        loop {
            let observed = self.inspect(name).await?;
            if !observed.running {
                break;
            }
            if Instant::now() >= deadline {
                return Err(DockerError::WillNotStop {
                    name: name.to_owned(),
                });
            }
            tokio::time::sleep(self.cfg.stop_confirm_poll).await;
        }
        self.start(name).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bollard::models::ContainerCreateBody;
    use bollard::query_parameters::CreateContainerOptionsBuilder;

    #[tokio::test]
    #[ignore]
    async fn restart_stops_confirms_then_starts() {
        let docker = Docker::connect(&crate::DockerConfig::default()).expect("connect");
        let name = "eng-restart-test";
        let options = CreateContainerOptionsBuilder::new().name(name).build();
        let body = ContainerCreateBody {
            image: Some("alpine:latest".to_owned()),
            cmd: Some(vec!["sleep".to_owned(), "3600".to_owned()]),
            ..Default::default()
        };
        docker.client.create_container(Some(options), body).await.expect("create");
        docker.start(name).await.expect("start");
        assert!(docker.inspect(name).await.expect("inspect").running);

        docker.restart(name).await.expect("restart");
        assert!(docker.inspect(name).await.expect("inspect after").running);

        let options = RemoveContainerOptionsBuilder::new().force(true).build();
        docker.client.remove_container(name, Some(options)).await.expect("cleanup");
    }
}
