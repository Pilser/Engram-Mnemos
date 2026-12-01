//! `GET /telemetry*` dashboard polling plus telemetry file management.

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};

use crate::{
    request::parse_query,
    response::{json_response, not_found, HttpBody},
};

/// Handle `GET /telemetry*` paths (dashboard poll) plus file management
/// (`GET /telemetry/files`, `GET /telemetry/file?date=&limit=&offset=&ok=`,
/// `DELETE /telemetry/file?date=`). Returns `Some(response)` if handled.
pub(crate) fn handle_telemetry(
    uri: &hyper::Uri,
    method: &hyper::Method,
) -> Option<hyper::Response<HttpBody>> {
    let path = uri.path();
    let clean = path.split(['?', '#']).next().unwrap_or(path);
    if !clean.starts_with("/telemetry") {
        return None;
    }
    let query = parse_query(uri.query());
    let tele = mnemos_telemetry::global();
    // File deletion (dashboard file manager).
    if clean == "/telemetry/file" && *method == hyper::Method::DELETE {
        let date = query.get("date").map(String::as_str).unwrap_or("");
        let deleted = tele.delete_file(date);
        let status = if deleted {
            hyper::StatusCode::OK
        } else {
            hyper::StatusCode::NOT_FOUND
        };
        return Some(
            hyper::Response::builder()
                .status(status)
                .header(hyper::header::CONTENT_TYPE, "application/json")
                .body(
                    Full::new(
                        Bytes::from(
                            serde_json::to_vec(&serde_json::json!({
                                "deleted": deleted,
                                "date": date,
                            }))
                            .unwrap_or_default(),
                        ),
                    )
                    .boxed(),
                )
                .expect("delete response builds"),
        );
    }
    if *method != hyper::Method::GET {
        return Some(
            hyper::Response::builder()
                .status(hyper::StatusCode::METHOD_NOT_ALLOWED)
                .body(Full::new(Bytes::from_static(b"method not allowed")).boxed())
                .expect("405 builds"),
        );
    }
    match clean {
        "/telemetry" => Some(json_response(tele.full_snapshot())),
        "/telemetry/diagnose" => Some(json_response(serde_json::to_value(tele.diagnose(20)).unwrap_or_default())),
        "/telemetry/counters" => Some(json_response(serde_json::to_value(tele.counters_snapshot()).unwrap_or_default())),
        "/telemetry/events" => Some(json_response(serde_json::to_value(tele.snapshot()).unwrap_or_default())),
        // Provider call traces: what was asked and what came back, without the
        // memory text. This is the drift check — a decision whose probabilities
        // stopped matching its question is visible here.
        "/telemetry/providers" => {
            let traces: Vec<serde_json::Value> = tele
                .snapshot()
                .into_iter()
                .filter(|event| event.op.ends_with(".trace"))
                .map(|event| {
                    serde_json::json!({
                        "ts": event.ts,
                        "op": event.op,
                        "ok": event.ok,
                        "latency_ms": event.latency_ms,
                        "detail": event.detail,
                        "meta": event.meta,
                    })
                })
                .collect();
            Some(json_response(serde_json::json!({
                "traces": traces,
                "note": "model, questions and answers; state text and instructions are never recorded",
            })))
        }
        "/telemetry/weights" => Some(json_response(serde_json::to_value(tele.weights_history_snapshot()).unwrap_or_default())),
        "/telemetry/system" => Some(json_response(serde_json::to_value(tele.system_history_snapshot()).unwrap_or_default())),
        "/telemetry/files" => Some(json_response(serde_json::to_value(tele.telemetry_files()).unwrap_or_default())),
        "/telemetry/file" => {
            let date = query.get("date").map(String::as_str).unwrap_or("");
            let limit = query
                .get("limit")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(200);
            let offset = query
                .get("offset")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            let ok_only = query.get("ok").map(|s| s == "true" || s == "1");
            match tele.read_file(date, limit, offset, ok_only) {
                Some(events) => Some(json_response(
                    serde_json::to_value(&events).unwrap_or_default(),
                )),
                None => Some(not_found()),
            }
        }
        _ => Some(not_found()),
    }
}
