//! Query-string parsing and typed JSON field getters shared by the handlers.

/// Parse a `k=v&k2=v2` query string into a map (no decoding — dashboard
/// params are `[A-Za-z0-9_-]`).
pub(crate) fn parse_query(query: Option<&str>) -> std::collections::HashMap<String, String> {
    query
        .unwrap_or("")
        .split('&')
        .filter_map(|pair| {
            let mut parts = pair.splitn(2, '=');
            Some((parts.next()?.to_string(), parts.next().unwrap_or("").to_string()))
        })
        .collect()
}

/// Read a string field from a request object.
pub(crate) fn get_str<'a>(v: &'a serde_json::Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(serde_json::Value::as_str)
}

/// Read an unsigned integer field (number or numeric string).
pub(crate) fn get_u64(v: &serde_json::Value, k: &str) -> Option<u64> {
    v.get(k).and_then(|x| {
        x.as_u64()
            .or_else(|| x.as_i64().and_then(|i| u64::try_from(i).ok()))
            .or_else(|| x.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
    })
}

/// Read a float field (number or numeric string).
pub(crate) fn get_f64(v: &serde_json::Value, k: &str) -> Option<f64> {
    v.get(k).and_then(|x| {
        x.as_f64()
            .or_else(|| x.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
    })
}

/// Read a boolean field (bool or `1/true/yes/on`).
pub(crate) fn get_bool(v: &serde_json::Value, k: &str) -> Option<bool> {
    v.get(k).and_then(|x| {
        x.as_bool().or_else(|| {
            x.as_str().map(|s| {
                matches!(
                    s.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
        })
    })
}

/// Read a float array field (JSON array or comma-separated string).
pub(crate) fn get_f64_vec(v: &serde_json::Value, k: &str) -> Vec<f64> {
    match v.get(k) {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|x| {
                x.as_f64()
                    .or_else(|| x.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
            })
            .collect(),
        Some(serde_json::Value::String(s)) => s
            .split(',')
            .filter_map(|p| p.trim().parse::<f64>().ok())
            .collect(),
        _ => Vec::new(),
    }
}

/// Coerce a GET query string into a request object (all values as strings;
/// the typed getters above coerce them).
pub(crate) fn query_to_json(query: Option<&str>) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for (k, v) in parse_query(query) {
        map.insert(k, serde_json::json!(v));
    }
    serde_json::Value::Object(map)
}
