//! `db_path` auto-bind middleware — port of the Flask `before_request`
//! hook in `geniusai_server.py`. If a request carries `db_path` (JSON body
//! or query string) and the backend isn't bound to it yet (e.g. after an
//! unexpected restart), bind transparently before the route runs.

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    body::{Body, Bytes},
    extract::{Request, State},
    http::{header::CONTENT_TYPE, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};

use crate::state::AppState;

/// Endpoints that don't need (and shouldn't pay the cost of) binding:
/// liveness checks and the explicit bind route, which handles db_path itself.
///
/// Matched against the full request path, so these carry the `/v1` prefix that
/// `build_router` nests them under. `/ping` is part of the unversioned
/// bootstrap contract and stays at the root.
const BYPASS_PATHS: &[&str] = &["/ping", "/v1/db/bind"];

/// The pages the backend serves to the browser, and their heartbeat.
const PAGE_PATHS: &[&str] = &[
    "/v1/ui/people",
    "/v1/ui/search",
    "/v1/ui/custom-fields",
    "/v1/ui/status",
];

/// What those pages send instead of `db_path`: the catalog they were opened
/// for, which may no longer be the one Lightroom has open.
const PAGE_DB_PATH: &str = "page_db_path";

/// JSON bodies are buffered up to this limit for the db_path peek. Larger
/// bodies (and all non-JSON bodies, e.g. multipart uploads) are passed
/// through untouched and rely on query-string db_path instead.
const MAX_PEEK_BODY_BYTES: usize = 64 * 1024 * 1024;

pub async fn auto_bind_db_path(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Response {
    if BYPASS_PATHS.contains(&request.uri().path()) {
        return next.run(request).await;
    }

    let mut db_path = None;
    let mut request = request;

    let is_json_body = matches!(
        request.method(),
        &Method::POST | &Method::PUT | &Method::PATCH
    ) && request
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("application/json"));

    if is_json_body {
        let (parts, body) = request.into_parts();
        match axum::body::to_bytes(body, MAX_PEEK_BODY_BYTES).await {
            Ok(bytes) => {
                db_path = extract_db_path_from_json(&bytes);
                request = Request::from_parts(parts, Body::from(bytes));
            }
            Err(_) => {
                // Body over the peek limit or unreadable: cannot restore it,
                // so this arm must not consume it in the first place. to_bytes
                // only fails after consuming, so surface a clear error.
                return Response::builder()
                    .status(413)
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"error": "request body too large"}"#))
                    .unwrap();
            }
        }
    }

    if db_path.is_none() {
        db_path = query_param(request.uri().query(), "db_path");
    }

    // The pages themselves and their heartbeat never touch the index, so a tab
    // left open from another catalog neither switches the backend nor fails.
    if PAGE_PATHS.contains(&request.uri().path()) {
        let page = db_path.or_else(|| query_param(request.uri().query(), PAGE_DB_PATH));
        if state.store().is_none() {
            if let Err(e) = state.ensure_page_db_path(&page.unwrap_or_default()).await {
                log::error!("Opening the database of a page failed: {e}");
            }
        }
        return next.run(request).await;
    }
    if let Some(path) = query_param(request.uri().query(), PAGE_DB_PATH) {
        return match state.ensure_page_db_path(&path).await {
            Ok(()) => next.run(request).await,
            Err(e) => refusal(StatusCode::CONFLICT, &e),
        };
    }

    match db_path {
        Some(path) => {
            if let Err(e) = state.ensure_db_path(&path).await {
                log::error!("Auto-bind to db_path {path} failed: {e}");
                // The previous catalog's database is still the open one, so
                // running the request would read from it, or write to it.
                if !works_without_database(request.uri().path()) {
                    return bind_failed(&e);
                }
            }
        }
        // A remote backend's plugin sends no db_path: the backend's own
        // `--db-path` is the database. Normally opened at startup; this
        // covers a request that arrives while that is still running (it waits
        // instead of failing) and retries after a start where it failed. No
        // other database can be open here, so the route reports the failure.
        None => {
            if let Err(e) = state.ensure_initial_db_path().await {
                log::error!("Opening the database given by --db-path failed: {e}");
            }
        }
    }

    next.run(request).await
}

/// Binds to the `db_path` form field of a multipart request, which the
/// middleware cannot see. `Some` is the answer to give instead of running on
/// whatever database was open before.
pub(crate) async fn bind_from_fields(
    state: &Arc<AppState>,
    fields: &HashMap<String, String>,
) -> Option<Response> {
    let db_path = fields.get("db_path")?;
    let error = state.ensure_db_path(db_path).await.err()?;
    log::error!("Auto-bind to db_path {db_path} failed: {error}");
    Some(bind_failed(&error))
}

/// Status, logs, updates and model management: they work on no catalog, and
/// they are what the user needs when a database does not open.
fn works_without_database(path: &str) -> bool {
    ["/v1/server/", "/v1/models", "/v1/llm/"]
        .iter()
        .any(|prefix| path.starts_with(prefix))
}

fn bind_failed(error: &str) -> Response {
    refusal(
        StatusCode::SERVICE_UNAVAILABLE,
        &format!("The database of this catalog could not be opened: {error}"),
    )
}

fn refusal(status: StatusCode, error: &str) -> Response {
    (status, Json(serde_json::json!({"error": error}))).into_response()
}

fn extract_db_path_from_json(bytes: &Bytes) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    value
        .as_object()?
        .get("db_path")?
        .as_str()
        .map(str::to_string)
}

fn query_param(query: Option<&str>, key: &str) -> Option<String> {
    let query = query?;
    for pair in query.split('&') {
        let mut it = pair.splitn(2, '=');
        if it.next() == Some(key) {
            let raw = it.next().unwrap_or("");
            return percent_decode(raw);
        }
    }
    None
}

fn percent_decode(raw: &str) -> Option<String> {
    let raw = raw.replace('+', " ");
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            let byte = u8::from_str_radix(hex, 16).ok()?;
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_param_extracts_and_decodes() {
        assert_eq!(
            query_param(
                Some("db_path=%2FUsers%2Fbm%2Fcat%20dir%2Flrgenius.db&x=1"),
                "db_path"
            ),
            Some("/Users/bm/cat dir/lrgenius.db".to_string())
        );
        assert_eq!(query_param(Some("a=1&b=2"), "db_path"), None);
        assert_eq!(query_param(None, "db_path"), None);
    }

    #[test]
    fn json_peek_reads_db_path_only_from_objects() {
        let bytes = Bytes::from(r#"{"db_path": "/x/lrgenius.db", "other": 1}"#);
        assert_eq!(
            extract_db_path_from_json(&bytes),
            Some("/x/lrgenius.db".to_string())
        );
        assert_eq!(extract_db_path_from_json(&Bytes::from("[1,2]")), None);
        assert_eq!(extract_db_path_from_json(&Bytes::from("not json")), None);
    }
}
