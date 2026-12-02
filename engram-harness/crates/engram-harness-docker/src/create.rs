//! Build the exact container-create request from an `InstanceSpec`, then
//! create and start it. Spec rendering is pure so it is testable without a
//! daemon; only [`Docker::create`] touches the engine.

use std::path::{Component, Path};

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType};
use bollard::query_parameters::CreateContainerOptionsBuilder;
use engram_harness_domain::{
    container_name, labels, InstanceSpec, CONTAINER_DATA_ROOT, CONTAINER_PROVIDER_SOCKET,
    CONTAINER_SOCKET_DIR,
};

use crate::data_root::{absolute_path, prepare_dir, prepare_data_root};
use crate::error::{is_status, DockerError};
use crate::Docker;

/// The result of a successful create + start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Created {
    /// Name assigned by the one domain naming function.
    pub name: String,
    /// Docker container id.
    pub id: String,
}

/// Reject a non-empty provider key. A key never enters argv or env; the image
/// gets its provider access through the keyless proxy sockets instead.
fn credential_free(env: &[String]) -> Result<(), DockerError> {
    const MARKERS: [&str; 4] = ["API_KEY", "SECRET", "PASSWORD", "PRIVATE_KEY"];
    for entry in env {
        let (key, value) = entry.split_once('=').unwrap_or((entry.as_str(), ""));
        let upper = key.to_ascii_uppercase();
        if MARKERS.iter().any(|marker| upper.contains(*marker)) && !value.is_empty() {
            return Err(DockerError::invalid(
                "env",
                format!("non-empty provider key {key} must never enter a container"),
            ));
        }
    }
    Ok(())
}

/// Validate a bind source: absolute, UTF-8 and free of `..` components.
fn mount_source(path: &Path) -> Result<String, DockerError> {
    if !path.is_absolute() {
        return Err(DockerError::invalid(
            "mount source",
            format!("{} is not absolute", path.display()),
        ));
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(DockerError::invalid(
            "mount source",
            format!("{} contains '..'", path.display()),
        ));
    }
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| DockerError::invalid("mount source", "path is not valid UTF-8"))
}

/// Bind mount from an absolute host source to an absolute container target.
fn bind(source: &Path, target: &str) -> Result<Mount, DockerError> {
    Ok(Mount {
        target: Some(target.to_owned()),
        source: Some(mount_source(source)?),
        typ: Some(MountType::BIND),
        read_only: Some(false),
        ..Default::default()
    })
}

/// Render the create body. No daemon I/O, no port publishing, no cmd injection.
///
/// # Errors
/// [`DockerError::Invalid`] for an empty image, a non-empty provider key or an
/// unsafe mount source.
pub fn create_body(spec: &InstanceSpec, env: &[String]) -> Result<ContainerCreateBody, DockerError> {
    if spec.image.trim().is_empty() {
        return Err(DockerError::invalid("image", "empty image reference"));
    }
    credential_free(env)?;

    let control_parent = spec.control_socket.parent().filter(|path| !path.as_os_str().is_empty());
    let control_parent = control_parent.ok_or_else(|| {
        DockerError::invalid("control socket", "no host parent directory")
    })?;

    // The proxy socket is a *file*, mounted at a fixed path in every container.
    // `spec.provider_socket` is the host-side path the harness binds; the
    // container always sees `CONTAINER_PROVIDER_SOCKET`. Docker requires a bind
    // source to exist, so a missing file is a create-time refusal naming it
    // rather than a container that boots and cannot reach a provider.
    if !spec.provider_socket.exists() {
        return Err(DockerError::invalid(
            "provider socket",
            format!(
                "{} does not exist yet; start the proxy before creating instances",
                spec.provider_socket.display()
            ),
        ));
    }

    let mounts = vec![
        bind(&spec.data_dir, CONTAINER_DATA_ROOT)?,
        bind(control_parent, CONTAINER_SOCKET_DIR)?,
        bind(&spec.provider_socket, CONTAINER_PROVIDER_SOCKET)?,
    ];

    Ok(ContainerCreateBody {
        image: Some(spec.image.clone()),
        env: Some(env.to_vec()),
        labels: Some(labels(&spec.id)),
        host_config: Some(HostConfig {
            mounts: Some(mounts),
            ..Default::default()
        }),
        ..Default::default()
    })
}

impl Docker {
    /// Create and start one container, refusing a second writer on the data
    /// root before any create call reaches the daemon.
    ///
    /// # Errors
    /// [`DockerError::AlreadyExists`] when an owned container for this id is
    /// already present; [`DockerError::DataRootUnwritable`] when the host
    /// directory cannot be handed to the container uid; otherwise the wrapped
    /// engine error.
    pub async fn create(&self, spec: &InstanceSpec, env: &[String]) -> Result<Created, DockerError> {
        let name = container_name(&spec.id);

        // Single writer (I-4). Discovery is by label only; the name is built
        // here from the same domain function so no second naming path exists.
        for existing in self.list_owned().await? {
            if existing.name == name {
                return Err(DockerError::AlreadyExists { name });
            }
        }

        let (uid, gid) = self.runtime_uid(&spec.image).await?;
        // Prepare the host side before the daemon sees the bind sources.
        let data_root = prepare_data_root(&spec.data_dir, uid, gid)?;
        let control_socket = absolute_path(&spec.control_socket)?;
        let provider_socket = absolute_path(&spec.provider_socket)?;
        let control_parent = control_socket.parent().ok_or_else(|| {
            DockerError::invalid("control socket", "no host parent directory")
        })?;
        // Only the control socket's *directory* is prepared. The provider socket
        // is a file the proxy already bound and the harness does not own: it is
        // mounted as-is, and `create_body` refuses if it is not there yet.
        prepare_dir(control_parent, uid, gid)?;

        let effective = InstanceSpec {
            data_dir: data_root,
            control_socket,
            provider_socket,
            ..(*spec).clone()
        };
        let body = create_body(&effective, env)?;
        let options = CreateContainerOptionsBuilder::new().name(&name).build();
        let response = match self.client.create_container(Some(options), body).await {
            Ok(response) => response,
            Err(error) if is_status(&error, 409) => {
                return Err(DockerError::AlreadyExists { name });
            }
            Err(error) => return Err(DockerError::docker("create container", error)),
        };
        self.start(&name).await?;
        Ok(Created {
            name,
            id: response.id,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engram_harness_domain::{instance_env, validate_external_id, GlobalEnv, LABEL_ID};

    fn fixture_spec() -> InstanceSpec {
        InstanceSpec {
            id: validate_external_id("abc123").expect("valid id"),
            image: "engram:test".to_owned(),
            data_dir: Path::new("/tmp/engram-h03/abc123").to_path_buf(),
            control_socket: Path::new("/tmp/engram-h03/sock/abc123.sock").to_path_buf(),
            provider_socket: Path::new("/tmp/engram-h03/wrap/abc123.sock").to_path_buf(),
            env: Vec::new(),
        }
    }

    #[test]
    // invariant: I-2 — the name and env a real create uses come from here.
    fn create_renders_the_name_and_env() {
        let spec = fixture_spec();
        let env = instance_env(&spec, &GlobalEnv::default());
        let body = create_body(&spec, &env).expect("body");

        assert_eq!(container_name(&spec.id), "eng-abc123");
        assert_eq!(body.image.as_deref(), Some("engram:test"));
        assert_eq!(body.env.as_ref(), Some(&env));
        let rendered = body.labels.expect("labels");
        assert_eq!(rendered.get(LABEL_ID).map(String::as_str), Some("abc123"));

        let mounts = body.host_config.expect("host config").mounts.expect("mounts");
        assert_eq!(mounts.len(), 3);
        assert_eq!(mounts[0].target.as_deref(), Some(CONTAINER_DATA_ROOT));
        assert_eq!(mounts[1].target.as_deref(), Some(CONTAINER_SOCKET_DIR));
        assert_eq!(mounts[2].target.as_deref(), Some(CONTAINER_PROVIDER_SOCKET));
        assert!(mounts.iter().all(|m| m.read_only == Some(false)));
        assert!(body.exposed_ports.is_none());
    }

    #[test]
    fn refuses_a_non_empty_provider_key() {
        let spec = fixture_spec();
        let env = vec!["OPENAI_API_KEY=sk-secret".to_owned()];
        assert!(create_body(&spec, &env).is_err());
        // Empty injected keys are fine — that is the keyless guarantee.
        let empty = vec!["OPENAI_API_KEY=".to_owned()];
        assert!(create_body(&spec, &empty).is_ok());
    }

    #[tokio::test]
    #[ignore]
    // invariant: I-4 — a second create on a live data root is refused.
    async fn second_container_is_refused_before_docker_create() {
        let spec = fixture_spec();
        let cfg = crate::DockerConfig::default();
        let docker = Docker::connect(&cfg).expect("connect");
        let env = instance_env(&spec, &GlobalEnv::default());
        docker.create(&spec, &env).await.expect("first create");
        let second = docker.create(&spec, &env).await;
        assert!(matches!(second, Err(DockerError::AlreadyExists { .. })));
        docker.stop("eng-abc123").await.expect("stop");
        docker.remove("eng-abc123").await.expect("remove");
    }
}
