use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{Answer, AnswerValue, DecisionRequest, GatewayError, Result};

/// Lower-case hex without adding a dependency.
#[must_use]
pub fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Deterministic encoding: sorted object keys and stable number/string forms.
fn canonical_value(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => serde_json::to_string(text).unwrap_or_else(|_| format!("{text:?}")),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_value).collect();
            format!("[{}]", parts.join(","))
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|key| {
                    let encoded =
                        serde_json::to_string(key).unwrap_or_else(|_| format!("{key:?}"));
                    format!("{}:{}", encoded, canonical_value(&map[key.as_str()]))
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

/// `sha256(kind ‖ provider_id ‖ model ‖ canonical(state) ‖ canonical(questions))`.
/// Length-prefixed parts with a separator avoid ambiguous concatenations.
#[must_use]
pub fn cache_key(kind: &str, provider_id: &str, model: &str, req: &DecisionRequest) -> String {
    let state = canonical_value(&req.state);
    let questions = serde_json::to_value(&req.questions)
        .map(|value| canonical_value(&value))
        .unwrap_or_default();
    let mut hasher = Sha256::new();
    let parts: [&str; 5] = [kind, provider_id, model, state.as_str(), questions.as_str()];
    for part in parts {
        let _ = hasher.update(part.len().to_string().as_bytes());
        let _ = hasher.update(b":");
        let _ = hasher.update(part.as_bytes());
        let _ = hasher.update(b"\x1e");
    }
    to_hex(hasher.finalize().as_slice())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct CacheRecord {
    k: String,
    kind: String,
    model: String,
    a: BTreeMap<String, AnswerValue>,
    ts: String,
    cost: f64,
}

/// Append-only JSONL cache with TTL and an entry cap enforced by rewriting the
/// file (drop expired, then drop oldest). Cache errors are best-effort: they
/// never produce an answer.
pub(crate) struct DecisionCache {
    path: PathBuf,
    ttl_secs: u64,
    max_entries: u64,
}

impl DecisionCache {
    pub(crate) fn new(path: PathBuf, ttl_secs: u64, max_entries: u64) -> Self {
        Self {
            path,
            ttl_secs,
            max_entries,
        }
    }

    fn read_records(&self) -> Vec<CacheRecord> {
        let Ok(file) = std::fs::File::open(&self.path) else {
            return Vec::new();
        };
        BufReader::new(file)
            .lines()
            .filter_map(std::result::Result::ok)
            .filter_map(|line| serde_json::from_str::<CacheRecord>(&line).ok())
            .collect()
    }

    fn fresh(&self, record: &CacheRecord) -> bool {
        let Ok(when) = chrono::DateTime::parse_from_rfc3339(&record.ts) else {
            return false;
        };
        let age = chrono::Utc::now()
            .signed_duration_since(when.with_timezone(&chrono::Utc))
            .num_seconds();
        let ttl = i64::try_from(self.ttl_secs).unwrap_or(i64::MAX);
        age >= 0 && age < ttl
    }

    pub(crate) fn get(&self, key: &str, req: &DecisionRequest) -> Option<Vec<Answer>> {
        let record = self
            .read_records()
            .into_iter()
            .rev()
            .find(|record| record.k == key && self.fresh(record))?;
        let mut answers = Vec::with_capacity(req.questions.len());
        for question in &req.questions {
            let value = record.a.get(question.name())?;
            answers.push(Answer {
                name: question.name().to_string(),
                value: value.clone(),
                model_version: record.model.clone(),
            });
        }
        Some(answers)
    }

    pub(crate) fn put(&self, key: &str, kind: &str, model: &str, answers: &[Answer]) -> Result<()> {
        use std::io::Write as _;

        let mut by_name = BTreeMap::new();
        for answer in answers {
            by_name.insert(answer.name.clone(), answer.value.clone());
        }
        let record = CacheRecord {
            k: key.to_string(),
            kind: kind.to_string(),
            model: model.to_string(),
            a: by_name,
            ts: chrono::Utc::now().to_rfc3339(),
            cost: 0.0,
        };
        let line = serde_json::to_string(&record).map_err(|err| GatewayError::Cache(err.to_string()))?;
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(GatewayError::from)?;
        writeln!(file, "{line}").map_err(GatewayError::from)?;
        drop(file);

        let records = self.read_records();
        if u64::try_from(records.len()).unwrap_or(u64::MAX) > self.max_entries {
            self.compact(records)?;
        }
        Ok(())
    }

    fn compact(&self, records: Vec<CacheRecord>) -> Result<()> {
        use std::io::Write as _;

        let mut records: Vec<CacheRecord> = records
            .into_iter()
            .filter(|record| self.fresh(record))
            .collect();
        records.sort_by(|left, right| left.ts.cmp(&right.ts));
        let cap = usize::try_from(self.max_entries).unwrap_or(usize::MAX);
        if records.len() > cap {
            records.drain(0..records.len() - cap);
        }
        let temporary = self.path.with_extension("jsonl.tmp");
        let mut file = std::fs::File::create(&temporary).map_err(GatewayError::from)?;
        for record in records {
            let line =
                serde_json::to_string(&record).map_err(|err| GatewayError::Cache(err.to_string()))?;
            writeln!(file, "{line}").map_err(GatewayError::from)?;
        }
        drop(file);
        std::fs::rename(&temporary, &self.path).map_err(GatewayError::from)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DecisionKind, Question};
    use serde_json::json;
    use sha2::Digest;

    fn predicate(name: &str) -> Question {
        Question::Predicate {
            name: name.to_string(),
            instructions: "Is this statement true?".to_string(),
            criteria: None,
        }
    }

    fn request(questions: Vec<Question>) -> DecisionRequest {
        DecisionRequest {
            kind: DecisionKind::DomainRoute,
            state: json!({"text": "the sky is blue"}),
            questions,
            provider_override: None,
        }
    }

    #[test]
    fn cache_key_is_stable_under_object_key_reordering() {
        let first = DecisionRequest {
            state: json!({"a": 1, "b": {"x": true, "y": [1, 2]}}),
            ..request(vec![predicate("p")])
        };
        let reordered = DecisionRequest {
            state: json!({"b": {"y": [1, 2], "x": true}, "a": 1}),
            ..first.clone()
        };
        assert_eq!(
            cache_key("domain_route", "mock", "model", &first),
            cache_key("domain_route", "mock", "model", &reordered)
        );
        let changed = DecisionRequest {
            state: json!({"a": 2, "b": {"x": true, "y": [1, 2]}}),
            ..first.clone()
        };
        assert_ne!(
            cache_key("domain_route", "mock", "model", &first),
            cache_key("domain_route", "mock", "model", &changed)
        );
    }

    #[test]
    fn hex_round_trip() {
        fn from_hex(text: &str) -> Vec<u8> {
            text.as_bytes()
                .chunks(2)
                .map(|pair| {
                    let hex = std::str::from_utf8(pair).expect("ascii hex");
                    u8::from_str_radix(hex, 16).expect("valid byte")
                })
                .collect()
        }
        let bytes = [0x00_u8, 0x0f, 0x10, 0xa5, 0xff];
        let encoded = to_hex(&bytes);
        assert_eq!(encoded, "000f10a5ff");
        assert_eq!(from_hex(&encoded), bytes);
        let digest = Sha256::digest(b"abc");
        assert_eq!(
            to_hex(digest.as_slice()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
