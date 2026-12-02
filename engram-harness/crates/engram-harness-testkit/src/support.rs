//! Pure helpers: a temp directory, id minting, and the two comparisons the
//! checks assert on.
//!
//! Nothing here touches a daemon or a socket, so every function is unit-tested
//! below. The `.env` differ is the same comparison that guards the keyless
//! guarantee: a key is only acceptable if it is present and empty.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// A unique directory, removed on drop.
///
/// The name is kept short on purpose: a Unix socket path is capped at 108 bytes
/// and the harness puts sockets under its data directory.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Create a uniquely named directory under the system temp dir.
    ///
    /// # Errors
    /// The `std::io::Error` text when the directory cannot be created.
    pub fn new(tag: &str) -> Result<Self, String> {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("eht-{tag}-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&path)
            .map_err(|error| format!("cannot create {}: {error}", path.display()))?;
        Ok(Self { path })
    }

    /// The directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A file inside it.
    #[must_use]
    pub fn join(&self, leaf: &str) -> PathBuf {
        self.path.join(leaf)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Monotonic sequence, so two checks in one process never share a name.
static NEXT: AtomicU64 = AtomicU64::new(0);

/// An id valid under `[a-z0-9-]{1,32}` with no leading or trailing dash.
///
/// `tag` must already be lowercase ASCII alphanumeric with no dash at either
/// end; every caller passes a literal.
#[must_use]
pub fn unique_id(tag: &str) -> String {
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    // A container name and an id both have to fit; process id plus a counter
    // keeps this well under 32 bytes.
    format!("{tag}-{}-{seq}", std::process::id())
}

/// A free TCP port on loopback. Racy by nature, but the window is two calls in
/// one process and the harness needs a number, not a listener.
///
/// # Errors
/// The bind error text when no ephemeral port is available.
pub fn free_port() -> Result<u16, String> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .map_err(|error| format!("cannot reserve a port: {error}"))?;
    listener
        .local_addr()
        .map(|addr| addr.port())
        .map_err(|error| format!("cannot read the reserved port: {error}"))
}

/// Split `KEY=VALUE` entries into a map. A key contains no `=`, so the first
/// one is the separator — exactly how `engram_harness_domain::instance_env`
/// documents its output.
#[must_use]
pub fn env_pairs(env: &[String]) -> BTreeMap<String, String> {
    env.iter()
        .map(|entry| match entry.split_once('=') {
            Some((key, value)) => (key.to_owned(), value.to_owned()),
            None => (entry.clone(), String::new()),
        })
        .collect()
}

/// Whether a key is credential-shaped: the markers `engram-harness-docker`'s
/// own create guard refuses to see populated.
fn is_credential_key(key: &str) -> bool {
    const MARKERS: [&str; 4] = ["API_KEY", "SECRET", "PASSWORD", "PRIVATE_KEY"];
    let upper = key.to_ascii_uppercase();
    MARKERS.iter().any(|marker| upper.contains(marker))
}

/// Every credential-shaped entry that carries a non-empty value.
///
/// An empty list is the keyless guarantee for the table that was checked. A
/// missing key is reported by [`missing_keys`] instead, because "absent" and
/// "present and empty" are different claims.
#[must_use]
pub fn credential_violations(env: &[String]) -> Vec<String> {
    env_pairs(env)
        .into_iter()
        .filter(|(key, value)| is_credential_key(key) && !value.is_empty())
        .map(|(key, _)| key)
        .collect()
}

/// Keys in `expected` that `observed` does not carry.
#[must_use]
pub fn missing_keys(expected: &[&str], observed: &[String]) -> Vec<String> {
    expected
        .iter()
        .copied()
        .filter(|key| !observed.iter().any(|seen| seen.as_str() == *key))
        .map(str::to_owned)
        .collect()
}

/// The sorted top-level keys of a JSON object.
///
/// A non-object yields an empty list rather than an error: an empty key set is
/// plainly wrong, and the check's expected set then reports every missing key.
#[must_use]
pub fn top_level_keys(value: &serde_json::Value) -> Vec<String> {
    let mut keys: Vec<String> = value
        .as_object()
        .map(|object| object.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort_unstable();
    keys
}

/// Whether two byte strings are identical, with a length-bearing description for
/// the report. Byte equality is the claim, so nothing is decoded.
#[must_use]
pub fn same_bytes(left: &[u8], right: &[u8]) -> bool {
    left == right
}

#[cfg(test)]
mod tests {
    use super::*;

    // The `.env` key differ: present-and-empty passes, present-and-populated
    // fails, absent is reported separately.
    #[test]
    fn the_env_differ_separates_empty_present_and_absent() {
        let env = vec![
            "OPENAI_API_KEY=".to_owned(),
            "XAI_API_KEY=".to_owned(),
            "MNEMOS_INSTANCE_ID=abc123".to_owned(),
        ];
        assert!(credential_violations(&env).is_empty());
        let observed: Vec<String> = env_pairs(&env).keys().cloned().collect();
        assert_eq!(
            missing_keys(&["OPENAI_API_KEY", "DEEPSEEK_API_KEY"], &observed),
            vec!["DEEPSEEK_API_KEY".to_owned()]
        );

        let leaked = vec!["OPENAI_API_KEY=sk-live".to_owned()];
        assert_eq!(credential_violations(&leaked), vec!["OPENAI_API_KEY".to_owned()]);
    }

    #[test]
    fn a_key_without_an_equals_sign_is_treated_as_empty() {
        let pairs = env_pairs(&["BARE".to_owned(), "K=".to_owned()]);
        assert_eq!(pairs.get("BARE").map(String::as_str), Some(""));
        assert_eq!(pairs.get("K").map(String::as_str), Some(""));
    }

    // The body-shape comparison: a rebuilt payload has exactly the published
    // keys, so an extra mirrored key is visible as a difference.
    #[test]
    fn the_body_shape_diff_names_extra_and_missing_keys() {
        let rebuilt = serde_json::json!({
            "degraded": false,
            "transport": {"instance_id": "abc"},
            "storage": {"backend": "disk"},
        });
        let keys = top_level_keys(&rebuilt);
        assert_eq!(keys, vec!["degraded", "storage", "transport"]);
        let missing = missing_keys(&["degraded", "llm", "transport"], &keys);
        assert_eq!(missing, vec!["llm".to_owned()]);
        assert!(top_level_keys(&serde_json::json!(["not", "an", "object"])).is_empty());
    }

    #[test]
    fn a_temp_dir_is_unique_and_removed() {
        let first = TempDir::new("t").expect("first");
        let second = TempDir::new("t").expect("second");
        assert_ne!(first.path(), second.path());
        let path = first.path().to_path_buf();
        drop(first);
        assert!(!path.exists());
        drop(second);
    }

    #[test]
    fn a_minted_id_is_a_valid_external_id() {
        let id = unique_id("t1");
        let validated = engram_harness_domain::validate_external_id(&id);
        assert!(validated.is_ok(), "{id} must be a valid id: {validated:?}");
    }
}
