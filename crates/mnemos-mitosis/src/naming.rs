//! LLM cluster naming — the only prose left in mitosis.
//!
//! Called only for clusters the `concept_split` decision accepted as children.

use mnemos_llm_trait::LlmProvider;
use serde::Deserialize;

/// Minimum confidence to accept an LLM-generated child name. Used only as a
/// fallback guard: the decision decides *whether* to split, the LLM decides
/// *what to call* the accepted children.
pub(crate) const MIN_CHILD_CONFIDENCE: f64 = 0.5;

/// Maximum LLM retry attempts per cluster name.
const NAMING_MAX_ATTEMPTS: usize = 3;

/// LLM naming response shape.
#[derive(Debug, Deserialize)]
struct NamingResponse {
    name: String,
    confidence: f64,
}

/// Name a cluster via LLM with a repair-retry loop.
///
/// Prompt per reference doc: "Given these {n} memory snippets about
/// '{parent}', generate a concise, specific concept name (2-6 words)...
/// Return JSON {name, confidence}".
///
/// Falls back to `"{parent} #{index}"` if all attempts fail or confidence is
/// below [`MIN_CHILD_CONFIDENCE`].
pub(crate) async fn name_cluster(
    llm: &dyn LlmProvider,
    parent_name: &str,
    snippets: &[String],
    index: usize,
) -> String {
    let fallback = format!("{parent_name} #{index}");
    let snippets_text = snippets.join("\n");
    let prompt = format!(
        "Given these {} memory snippets about '{}', generate a concise, specific \
         concept name (2-6 words):\n\n{}\n\nReturn JSON: {{\"name\": \"...\", \"confidence\": 0.0-1.0}}",
        snippets.len(),
        parent_name,
        snippets_text,
    );
    let repair_hint = "Return ONLY a JSON object with \"name\" (string) and \"confidence\" (number 0-1) fields.";
    let mut current = prompt.clone();

    for _ in 0..NAMING_MAX_ATTEMPTS {
        match llm.chat(&current).await {
            Ok(raw) => {
                if let Some(json_str) = extract_json(&raw) {
                    if let Ok(resp) = serde_json::from_str::<NamingResponse>(json_str) {
                        if resp.confidence >= MIN_CHILD_CONFIDENCE {
                            return resp.name;
                        }
                    }
                }
                current = format!(
                    "{prompt}\n\nYour previous response was not valid JSON or had low confidence. \
                     {repair_hint}\nPrevious response:\n{raw}"
                );
            }
            Err(_) => {
                current = format!("{prompt}\n\nPrevious attempt failed. {repair_hint}");
            }
        }
    }
    fallback
}

/// Slice the first `{…}` span so prose-wrapped JSON still parses.
fn extract_json(raw: &str) -> Option<&str> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    if end > start {
        Some(&raw[start..=end])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use mnemos_core::Result;

    struct GarbageLlm;
    #[async_trait]
    impl LlmProvider for GarbageLlm {
        async fn chat(&self, _prompt: &str) -> Result<String> {
            Ok("not json at all".to_string())
        }
        async fn chat_with_system(&self, _system: &str, _user: &str) -> Result<String> {
            Ok("not json at all".to_string())
        }
    }

    #[tokio::test]
    async fn naming_fallback_on_garbage_llm() {
        let llm = GarbageLlm;
        let name = name_cluster(&llm, "databases", &["postgres".to_string()], 1).await;
        assert_eq!(name, "databases #1", "garbage LLM → fallback name");
    }

    struct LowConfidenceLlm;
    #[async_trait]
    impl LlmProvider for LowConfidenceLlm {
        async fn chat(&self, _prompt: &str) -> Result<String> {
            Ok(r#"{"name":"some name","confidence":0.1}"#.to_string())
        }
        async fn chat_with_system(&self, _system: &str, _user: &str) -> Result<String> {
            Ok(r#"{"name":"some name","confidence":0.1}"#.to_string())
        }
    }

    #[tokio::test]
    async fn naming_fallback_on_low_confidence() {
        let llm = LowConfidenceLlm;
        let name = name_cluster(&llm, "databases", &["postgres".to_string()], 2).await;
        assert_eq!(name, "databases #2", "low confidence → fallback name");
    }

    struct GoodLlm {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }
    #[async_trait]
    impl LlmProvider for GoodLlm {
        async fn chat(&self, _prompt: &str) -> Result<String> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(r#"{"name":"PostgreSQL internals","confidence":0.9}"#.to_string())
        }
        async fn chat_with_system(&self, _system: &str, _user: &str) -> Result<String> {
            self.chat("").await
        }
    }

    /// Names are requested once per accepted child — this is the only LLM
    /// call left in mitosis after the split decision.
    #[tokio::test]
    async fn naming_calls_llm_once_per_accepted_child() {
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let llm = GoodLlm {
            calls: std::sync::Arc::clone(&calls),
        };
        for index in 1..=2 {
            let name = name_cluster(&llm, "databases", &["postgres WAL".to_string()], index).await;
            assert_eq!(name, "PostgreSQL internals");
        }
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }
}
