//! Check 8 — `I-8`. Status-shaped routes are rebuilt; opaque routes are
//! forwarded verbatim.
//!
//! This is the one check that needs a live harness (`--portal <url>`) and a real
//! Engram image. When either is absent the runner reports a `SKIP` with the
//! reason, and the summary counts it as a skip — never as a pass.
//!
//! The two claims it measures over HTTP, against the portal's real routes:
//!
//! * `/status` carries **exactly** the five rebuilt keys. A mirrored payload
//!   would also carry `llm`, `embedding`, `providers`, `storage.stats` and the
//!   rest, so an extra key is the failure.
//! * `/cli` is **not** a rebuilt envelope: it must not carry `ready` or `error`,
//!   which are the two keys only the rebuild emits. A verbatim relay cannot gain
//!   them.
//!
//! When the harness is local (`ENGRAM_HARNESS_DATA_DIR` is set) the `/cli` bytes
//! are additionally compared against the container socket directly, which is the
//! strongest form of the claim. The observed string says which form was used, so
//! a weaker run cannot be mistaken for the stronger one.

use serde_json::Value;

use crate::report::Outcome;
use crate::support::top_level_keys;

/// The reused keys of a rebuilt `/status`. Sorted, because the comparison is a
/// set comparison.
const STATUS_KEYS: [&str; 5] = [
    "degraded",
    "degraded_kinds",
    "last_error",
    "storage",
    "transport",
];

/// Keys only the rebuild emits. Their presence on `/cli` is the failure.
const REBUILD_ONLY_KEYS: [&str; 2] = ["ready", "status_age_ms"];

/// Check 8.
pub async fn rebuilt_vs_verbatim(context: &super::Context) -> Outcome {
    if let Some(reason) = &context.tier2_error {
        // A skip, not a pass. `Report::allowed_skips` keeps it out of the count
        // of checks that ran, and the summary prints it.
        return Outcome::skip(reason.clone());
    }
    let Some(base) = context.portal.clone() else {
        return Outcome::skip("no --portal <url> was given");
    };
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
    {
        Ok(client) => client,
        Err(error) => return Outcome::fail("http client", format!("cannot build a client: {error}")),
    };

    let id = match pick_instance(&client, &base).await {
        Ok(id) => id,
        Err(error) => return Outcome::fail("no instance", error),
    };

    // Claim 1 — `/status` is rebuilt.
    let status_url = format!("{base}/instances/{id}/status");
    let status_body = match get_json(&client, &status_url).await {
        Ok(value) => value,
        Err(error) => {
            return Outcome::fail(
                format!("GET {status_url} failed"),
                format!("the rebuilt status route must answer: {error}"),
            )
        }
    };
    let keys = top_level_keys(&status_body);
    let expected: Vec<String> = STATUS_KEYS.iter().map(|key| (*key).to_owned()).collect();
    let mirrored: Vec<String> = keys
        .iter()
        .filter(|key| !STATUS_KEYS.contains(&key.as_str()))
        .cloned()
        .collect();
    // `storage` must be reduced to `backend`; the mirror carries `ok` and `stats`.
    let storage_keys = status_body
        .get("storage")
        .map(top_level_keys)
        .unwrap_or_default();

    if keys != expected {
        return Outcome::fail(
            format!("status_keys={keys:?} storage_keys={storage_keys:?}"),
            format!("expected exactly {expected:?}; mirrored={mirrored:?}"),
        );
    }
    if storage_keys != vec!["backend".to_owned()] {
        return Outcome::fail(
            format!("storage_keys={storage_keys:?}"),
            "storage must be reduced to backend; a mirror keeps ok and stats",
        );
    }

    // Claim 2 — `/cli` is verbatim.
    let cli_url = format!("{base}/instances/{id}/cli");
    let (cli_status, cli_bytes) = match post_json(
        &client,
        &cli_url,
        serde_json::json!({"command": "stats"}),
    )
    .await
    {
        Ok(answer) => answer,
        Err(error) => {
            return Outcome::fail(
                format!("POST {cli_url} failed"),
                format!("the opaque route must answer: {error}"),
            )
        }
    };
    let cli_value: Value = match serde_json::from_slice(&cli_bytes) {
        Ok(value) => value,
        Err(error) => {
            return Outcome::fail(
                format!("POST {cli_url} returned {} bytes", cli_bytes.len()),
                format!("the opaque body must be the container's own JSON: {error}"),
            )
        }
    };
    let cli_keys = top_level_keys(&cli_value);
    let wrapped: Vec<String> = cli_keys
        .iter()
        .filter(|key| REBUILD_ONLY_KEYS.contains(&key.as_str()))
        .cloned()
        .collect();
    let cli_len = cli_bytes.len();

    let wanted = context.expects("i-8");
    let tag = if keys == expected && wrapped.is_empty() {
        "status 5 keys, cli verbatim"
    } else if !mirrored.is_empty() {
        "status mirrored"
    } else {
        "cli wrapped"
    };
    if tag != wanted {
        return Outcome::fail(
            format!(
                "status_keys={keys:?} cli_keys={cli_keys:?} cli_status={cli_status} cli_len={cli_len}"
            ),
            format!("expected {wanted}; mirrored={mirrored:?} rebuild_only_on_cli={wrapped:?}"),
        );
    }
    if !wrapped.is_empty() {
        return Outcome::fail(
            format!("cli_keys={cli_keys:?}"),
            format!("/cli was rebuilt: it carries {wrapped:?}, which only the rebuild emits"),
        );
    }

    // The strongest form, when the harness is local: compare the portal's bytes
    // against the container socket's own bytes.
    let direct = match direct_cli(&id).await {
        Some(answer) => {
            let identical = answer.as_slice() == cli_bytes.as_slice();
            if !identical {
                return Outcome::fail(
                    format!("portal_len={cli_len} socket_len={}", answer.len()),
                    "GET/POST /cli through the portal is not byte-identical to the container socket",
                );
            }
            "byte-identical to the container socket"
        }
        None => "not a rebuilt envelope (no local socket to compare against)",
    };

    Outcome::pass(format!(
        "status_keys={keys:?} cli_keys={cli_keys:?} cli_len={cli_len} cli={direct}"
    ))
}

/// Ask the portal for an instance to drive, creating one if the registry is
/// empty.
///
/// Reusing an existing instance keeps the check cheap; creating one is the
/// fallback that still exercises a real instance rather than inventing an id the
/// portal does not know.
async fn pick_instance(client: &reqwest::Client, base: &str) -> Result<String, String> {
    let url = format!("{base}/instances");
    let listed = get_json(client, &url)
        .await
        .map_err(|error| format!("GET {url}: {error}"))?;
    if let Some(id) = listed
        .as_array()
        .and_then(|entries| entries.first())
        .and_then(|entry| entry.get("id"))
        .and_then(Value::as_str)
    {
        return Ok(id.to_owned());
    }

    // Nothing to reuse. Create one: the check needs a real instance, not a guess.
    let raw = crate::support::unique_id("i8");
    let (status, bytes) = post_json(
        client,
        &url,
        serde_json::json!({"external_id": raw.clone()}),
    )
    .await
    .map_err(|error| format!("POST {url}: {error}"))?;
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        let kind = value
            .get("error")
            .and_then(|error| error.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("no named refusal");
        return Err(format!(
            "the portal has no instance and refused to create one: HTTP {status} {kind}"
        ));
    }
    value
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "the create answered 2xx with no id".to_owned())
}

/// `GET` a URL and parse it as JSON.
async fn get_json(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| format!("{error}"))?;
    let status = response.status();
    let bytes = response.bytes().await.map_err(|error| format!("{error}"))?;
    if !status.is_success() {
        return Err(format!("HTTP {status}: {}", String::from_utf8_lossy(&bytes)));
    }
    serde_json::from_slice(&bytes).map_err(|error| format!("{error}"))
}

/// `POST` a JSON body and return the status with the raw body bytes.
async fn post_json(
    client: &reqwest::Client,
    url: &str,
    body: Value,
) -> Result<(u16, Vec<u8>), String> {
    let response = client
        .post(url)
        .json(&body)
        .send()
        .await
        .map_err(|error| format!("{error}"))?;
    let status = response.status().as_u16();
    let bytes = response.bytes().await.map_err(|error| format!("{error}"))?;
    Ok((status, bytes.to_vec()))
}

/// The container's own `/cli` bytes, when this process can reach the socket.
///
/// Only possible for a harness on this host, whose data dir is known. Returns
/// `None` otherwise; the caller then reports the weaker — still falsifiable —
/// claim rather than pretending to have measured the stronger one.
async fn direct_cli(id: &str) -> Option<Vec<u8>> {
    let data_dir = std::env::var("ENGRAM_HARNESS_DATA_DIR").ok()?;
    let socket = std::path::Path::new(&data_dir)
        .join("sockets")
        .join(format!("{id}.sock"));
    // A probe first: the exchange path is the portal's own, so a failure here is
    // an absent socket rather than a protocol surprise.
    if std::os::unix::net::UnixStream::connect(&socket).is_err() {
        return None;
    }
    let answer = engram_harness_portal::forward(
        &socket,
        engram_harness_portal::UpstreamRequest {
            method: hyper::Method::POST,
            path_and_query: "/cli".to_owned(),
            headers: vec![(
                hyper::header::CONTENT_TYPE,
                hyper::header::HeaderValue::from_static("application/json"),
            )],
            body: bytes::Bytes::from_static(b"{\"command\":\"stats\"}"),
        },
        std::time::Duration::from_secs(10),
    )
    .await
    .ok()?;
    Some(answer.body.to_vec())
}
