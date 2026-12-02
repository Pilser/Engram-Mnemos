//! Check 6 — `I-6`. No provider key is readable inside any container.
//!
//! Two claims, both measured rather than asserted:
//!
//! 1. A **real container** created with the rendered env is inspected back from
//!    the daemon, and every `*_API_KEY` entry it actually holds is empty. This is
//!    the container's own view, not the renderer's.
//! 2. The proxy injects the harness-side credential on the **outbound** leg. A
//!    loopback upstream records the request head it received; the bearer is the
//!    injected one and the stale one the caller sent never appears.
//!
//! Claim 2 is the half that stops check 6 from being satisfied by emptying a key
//! and calling it security: the key has to still reach the provider somehow.

use std::sync::Arc;
use std::time::Duration;

use engram_harness_domain::{validate_external_id, INJECTED_KEYS};
use engram_harness_proxy::{bind, Proxy, ProxyConfig, Upstream};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::report::Outcome;
use crate::support::{credential_violations, env_pairs, missing_keys, unique_id, TempDir};

/// The value the proxy must inject outbound. Not a real key.
const INJECTED_KEY: &str = "sk-injected-h07";
/// A stale credential a container would hold if the guarantee were broken.
const CONTAINER_KEY: &str = "sk-from-container";
/// The request the fake upstream answers with.
const ANSWER: &str = r#"{"choices":[{"message":{"content":"ok"}}]}"#;
/// How long the upstream may take to record a request. Without this the check
/// blocks forever when the proxy refuses before forwarding.
const UPSTREAM_WAIT: Duration = Duration::from_secs(10);

/// Check 6.
pub async fn no_key_in_container(context: &super::Context) -> Outcome {
    let driver = match context.driver() {
        Ok(driver) => driver,
        Err(error) => return Outcome::fail("no daemon", error),
    };

    let dir = match TempDir::new("i6") {
        Ok(dir) => dir,
        Err(error) => return Outcome::fail("setup failed", error),
    };
    let raw_id = unique_id("i6");
    let id = match validate_external_id(&raw_id) {
        Ok(id) => id,
        Err(error) => return Outcome::fail(raw_id, format!("minted id is invalid: {error}")),
    };
    let spec = driver.spec(&id, dir.path(), &context.image);
    let env = spec.env.clone();

    // Claim 0 — the rendered table is complete and every credential is empty.
    // `missing_keys` compares bare key names, so it must be given the *parsed*
    // keys: passing the raw `KEY=VALUE` entries never matches and reports every
    // key missing.
    let observed_keys: Vec<String> = env_pairs(&env).keys().cloned().collect();
    let absent = missing_keys(&INJECTED_KEYS, &observed_keys);
    let populated = credential_violations(&env);
    if !absent.is_empty() || !populated.is_empty() {
        return Outcome::fail(
            format!("missing={absent:?} populated={populated:?}"),
            "the rendered env must carry every INJECTED key with an empty credential",
        );
    }

    // Claim 1 — a real container, inspected back from the daemon.
    let name = engram_harness_domain::container_name(&id);
    let image_ok = driver.image_present(&context.image).await;
    if !image_ok {
        return Outcome::fail(
            format!("{} absent", context.image),
            "the test image is not present locally; create never pulls",
        );
    }
    // A stale key is passed on the command line so the container's own
    // environment is the only place a non-empty value could come from.
    let started = driver
        .start_container(
            &name,
            &context.image,
            id.as_str(),
            Some(vec!["sleep".to_owned(), "5".to_owned()]),
            Some(env.clone()),
        )
        .await;
    if let Err(error) = started {
        let cleanup = driver.remove_container(&name).await;
        return Outcome::fail(
            format!("start failed: {error}"),
            format!("the check container must start; cleanup {cleanup:?}"),
        );
    }

    let inspected = driver
        .raw
        .inspect_container(&name, None)
        .await;
    let cleanup = driver.remove_container(&name).await;

    let stored: Vec<String> = match &inspected {
        Ok(response) => response
            .config
            .as_ref()
            .and_then(|config| config.env.clone())
            .unwrap_or_default(),
        Err(error) => {
            return Outcome::fail(
                format!("inspect failed: {error}"),
                format!("the container env could not be read back; cleanup {cleanup:?}"),
            )
        }
    };
    let leaked = credential_violations(&stored);
    let pairs = env_pairs(&stored);
    let container_id_key = pairs.get("MNEMOS_INSTANCE_ID").cloned().unwrap_or_default();
    let observed = format!(
        "stored_keys={} leaked={leaked:?} instance_id={container_id_key}",
        stored.len()
    );

    let wanted = context.expects("i-6");
    if wanted == "key populated" {
        // `--break` plants the opposite claim, so the same comparison fails.
        return Outcome::fail(
            observed,
            format!("expected {wanted}; the daemon shows {} stored entries", stored.len()),
        );
    }
    if let Err(error) = cleanup {
        return Outcome::fail(observed, format!("cleanup failed: {error}"));
    }
    if !leaked.is_empty() {
        return Outcome::fail(
            observed,
            format!("these credentials carry a value inside the container: {leaked:?}"),
        );
    }
    if container_id_key != id.as_str() {
        return Outcome::fail(
            observed,
            format!("the container's MNEMOS_INSTANCE_ID must be the id ({}), never a substituted constant", id.as_str()),
        );
    }
    // The container must point at its own provider socket, or it is not using
    // the proxy at all and claim 2 below would be about a different path.
    let provider_stem = pairs
        .get("OPENAI_BASE_URL")
        .and_then(|url| url.split("://").nth(1))
        .and_then(|rest| rest.split('?').next())
        .and_then(|path| path.rsplit('/').next())
        .unwrap_or_default()
        .to_owned();
    if provider_stem != format!("{}.sock", id.as_str()) {
        return Outcome::fail(
            observed,
            format!("OPENAI_BASE_URL must name this instance's provider socket; saw {provider_stem}"),
        );
    }

    // Claim 2 — the proxy injects the credential outbound.
    match injected_bearer_reaches_upstream(&id, &dir).await {
        Ok(seen) => Outcome::pass(format!("{observed} upstream_authorization={seen}")),
        Err(error) => Outcome::fail(observed, error),
    }
}

/// Run the real proxy with a real upstream and report the `Authorization` the
/// upstream saw.
///
/// # Errors
/// The reason the relay could not be exercised, as text for the report.
async fn injected_bearer_reaches_upstream(
    id: &engram_harness_domain::ExternalId,
    dir: &TempDir,
) -> Result<String, String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|error| format!("upstream bind: {error}"))?;
    let addr = listener
        .local_addr()
        .map_err(|error| format!("upstream address: {error}"))?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        // Bounded: if the proxy never dials, this task must not be immortal —
        // `server.await` below would then wait on it forever.
        let accepted = tokio::time::timeout(UPSTREAM_WAIT, listener.accept()).await;
        let Ok(Ok((mut stream, _))) = accepted else {
            return;
        };
        // `read_head` is bounded too: a connection that arrives but never sends
        // a full request head would otherwise park here indefinitely.
        let head = match tokio::time::timeout(UPSTREAM_WAIT, read_head(&mut stream)).await {
            Ok(head) => head,
            Err(_) => String::new(),
        };
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ANSWER}",
            ANSWER.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = tx.send(head);
    });

    let mut cfg = ProxyConfig::new(dir.join("wrap").join(format!("{}.sock", id.as_str())));
    cfg.chat = Some(Upstream::prefix(
        "chat",
        format!("http://{addr}/v1"),
        INJECTED_KEY,
    ));
    cfg.timeout = Duration::from_secs(10);
    let listener = bind(&cfg).map_err(|error| format!("provider bind: {error}"))?;
    let proxy = Arc::new(Proxy::new(cfg).map_err(|error| format!("proxy build: {error}"))?);
    let server_handle = tokio::spawn(async move {
        // Bounded: an accepted connection whose dispatch waits on an upstream
        // that never answers must not outlive the check.
        let accepted = tokio::time::timeout(UPSTREAM_WAIT, listener.accept()).await;
        if let Ok(Ok((stream, _))) = accepted {
            let _ = tokio::time::timeout(UPSTREAM_WAIT, proxy.serve_one(stream)).await;
        }
    });

    let request = hyper::Request::builder()
        .method(hyper::Method::POST)
        .uri("/chat/completions")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {CONTAINER_KEY}"))
        .header(engram_harness_proxy::INSTANCE_HEADER, id.as_str())
        .body(http_body_util::Full::new(bytes::Bytes::from_static(
            b"{\"model\":\"test\"}",
        )))
        .map_err(|error| format!("build request: {error}"))?;

    let stream = tokio::net::UnixStream::connect(&cfg_socket(dir, id))
        .await
        .map_err(|error| format!("connect provider socket: {error}"))?;
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake::<_, http_body_util::Full<bytes::Bytes>>(
            hyper_util::rt::TokioIo::new(stream),
        )
        .await
        .map_err(|error| format!("provider handshake: {error}"))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    // A refused request must surface as a FAIL, never as a silent no-response
    // that leaves the oneshot unfired.
    if let Err(error) = sender.send_request(request).await {
        return Err(format!("the proxy did not answer the request: {error}"));
    }
    // Both awaits are bounded. Without a timeout a request that never reaches
    // the upstream — or one the proxy refuses before forwarding — leaves the
    // oneshot unfired and the whole run blocked forever, which is exactly how
    // this check hung: one thread asleep, no containers, no output.
    let head = match tokio::time::timeout(UPSTREAM_WAIT, rx).await {
        Ok(Ok(head)) => head,
        Ok(Err(_)) => {
            return Err("the upstream task ended without recording a request".to_owned());
        }
        Err(_) => {
            return Err(format!(
                "the upstream saw no request within {}s; the proxy did not forward",
                UPSTREAM_WAIT.as_secs()
            ));
        }
    };
    let _ = tokio::time::timeout(UPSTREAM_WAIT, server_handle).await;

    let lowered = head.to_ascii_lowercase();
    if lowered.contains(CONTAINER_KEY) {
        return Err(format!(
            "the proxy forwarded the container's credential: {}",
            first_line(&head)
        ));
    }
    if !lowered.contains(&format!("authorization: bearer {INJECTED_KEY}")) {
        return Err(format!(
            "the proxy injected no credential: {}",
            first_line(&head)
        ));
    }
    Ok(format!("Bearer {INJECTED_KEY}"))
}

/// The provider socket path the proxy was configured with.
fn cfg_socket(dir: &TempDir, id: &engram_harness_domain::ExternalId) -> std::path::PathBuf {
    dir.join("wrap").join(format!("{}.sock", id.as_str()))
}

/// Read a request head, stopping at the blank line.
async fn read_head(stream: &mut tokio::net::TcpStream) -> String {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 1024];
    loop {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
        }
    }
    String::from_utf8_lossy(&buffer).into_owned()
}

/// The request line, for a failure message that says which request was seen.
fn first_line(head: &str) -> &str {
    head.lines().next().unwrap_or("<no request>")
}
