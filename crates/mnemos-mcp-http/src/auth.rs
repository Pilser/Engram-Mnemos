//! Bearer-token gate shared by every route.

/// Whether `req` satisfies the bearer token requirement (`None` → always true).
#[must_use]
pub fn is_authorized(req: &hyper::Request<hyper::body::Incoming>, token: Option<&str>) -> bool {
    let Some(expected) = token.filter(|s| !s.is_empty()) else {
        return true;
    };
    let Some(header) = req
        .headers()
        .get(hyper::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    // Accept `Bearer <token>` (case-sensitive scheme per RFC 6750, but trim).
    let Some(suffix) = header.strip_prefix("Bearer ") else {
        return false;
    };
    suffix.trim() == expected
}
