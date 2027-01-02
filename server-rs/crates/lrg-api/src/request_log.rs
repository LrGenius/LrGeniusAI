//! One line per request, written where every answer passes: a failed one as a
//! warning or an error with its route and the reason the client was given, a
//! successful one only in the debug log.
//!
//! Because of this a route does not log "request received", nor a failure it
//! answers with the same words. It logs what the answer leaves out.

use std::borrow::Cow;
use std::time::Instant;

use axum::body::{Body, HttpBody};
use axum::extract::Request;
use axum::http::{header, Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use axum::Router;
use serde_json::Value;

use crate::routes::route_util::log_safe;

/// An error body is read for its reason up to this size; ours are far smaller.
const MAX_ERROR_BODY: u64 = 64 * 1024;

const MAX_REASON_CHARS: usize = 600;

/// Set on a request that is being logged already: the layer is around the
/// whole app and around the router the MCP tools and the chat call in-process.
#[derive(Clone)]
struct Logged;

pub fn log_requests(app: Router) -> Router {
    app.layer(axum::middleware::from_fn(log_request))
}

/// Asked every few seconds by the plug-in or an open page. Their successes
/// would bury everything else in the debug log.
fn is_poll(method: &Method, path: &str) -> bool {
    method == Method::GET
        && (matches!(
            path,
            "/ping" | "/v1/agent/commands" | "/v1/ui/actions" | "/v1/ui/status"
        ) || path.starts_with("/v1/jobs/"))
}

async fn log_request(mut request: Request, next: Next) -> Response {
    if request.extensions_mut().insert(Logged).is_some() {
        return next.run(request).await;
    }
    let method = request.method().clone();
    // Never the query: it can carry what a log must not.
    let path = request.uri().path().to_string();
    let started = Instant::now();
    let response = next.run(request).await;
    let status = response.status();
    let ms = started.elapsed().as_millis();

    if !status.is_client_error() && !status.is_server_error() {
        if !is_poll(&method, &path) {
            log::debug!("{method} {path} -> {} in {ms} ms", status.as_u16());
        }
        return response;
    }

    let (response, reason) = take_reason(response).await;
    let level = if status.is_server_error() {
        log::Level::Error
    } else {
        log::Level::Warn
    };
    log::log!(
        level,
        "{method} {} -> {} in {ms} ms: {reason}",
        log_safe(&path),
        status.as_u16()
    );
    response
}

/// The reason an error answer gives, and the answer unchanged.
async fn take_reason(response: Response) -> (Response, String) {
    let status = response.status();
    let is_text = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("application/json") || ct.starts_with("text/plain"));
    // Only a body that is all there already, so this never waits for a stream.
    let small = response
        .body()
        .size_hint()
        .exact()
        .is_some_and(|size| size <= MAX_ERROR_BODY);
    if !is_text || !small {
        return (response, reason_in(status, &[]));
    }
    let (parts, body) = response.into_parts();
    match axum::body::to_bytes(body, MAX_ERROR_BODY as usize).await {
        Ok(bytes) => {
            let reason = reason_in(status, &bytes);
            (Response::from_parts(parts, Body::from(bytes)), reason)
        }
        Err(e) => (
            Response::from_parts(parts, Body::empty()),
            format!("its answer could not be read: {e}"),
        ),
    }
}

fn reason_in(status: StatusCode, body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let reason = match serde_json::from_slice::<Value>(body) {
        Ok(json) => match json.get("error").or_else(|| json.get("message")) {
            Some(Value::String(reason)) => Cow::Owned(reason.clone()),
            Some(other) => Cow::Owned(other.to_string()),
            None => text,
        },
        Err(_) => text,
    };
    let reason = reason.trim();
    if reason.is_empty() {
        // What axum itself answers for a route or method it does not have.
        return match status {
            StatusCode::NOT_FOUND => {
                "no reason given; there may be no such route in this version".to_string()
            }
            _ => status
                .canonical_reason()
                .unwrap_or("no reason given")
                .to_string(),
        };
    }
    let mut short: String = reason.chars().take(MAX_REASON_CHARS).collect();
    if short.len() < reason.len() {
        short.push('…');
    }
    log_safe(&short).into_owned()
}

#[cfg(test)]
mod tests {
    use axum::routing::get;
    use axum::Json;
    use serde_json::json;
    use tower::ServiceExt;

    use super::*;

    #[test]
    fn the_reason_is_what_the_client_was_told() {
        let bad = StatusCode::BAD_REQUEST;
        assert_eq!(
            reason_in(bad, br#"{"error": "photo_id is required"}"#),
            "photo_id is required"
        );
        assert_eq!(reason_in(bad, b"Failed to parse"), "Failed to parse");
        assert_eq!(reason_in(bad, b""), "Bad Request");
        assert!(reason_in(StatusCode::NOT_FOUND, b"").contains("no such route"));
    }

    #[test]
    fn a_reason_stays_one_short_line() {
        let long = "x".repeat(MAX_REASON_CHARS * 2);
        let reason = reason_in(StatusCode::BAD_REQUEST, long.as_bytes());
        assert_eq!(reason.chars().count(), MAX_REASON_CHARS + 1);
        let forged = reason_in(StatusCode::BAD_REQUEST, b"a\nERROR forged");
        assert!(!forged.contains('\n'));
    }

    #[test]
    fn only_successful_polls_are_left_out() {
        assert!(is_poll(&Method::GET, "/ping"));
        assert!(is_poll(&Method::GET, "/v1/jobs/abc"));
        assert!(!is_poll(&Method::POST, "/v1/ui/actions"));
        assert!(!is_poll(&Method::GET, "/v1/server/health"));
    }

    #[tokio::test]
    async fn an_error_answer_reaches_the_client_unchanged() {
        let app = log_requests(log_requests(Router::new().route(
            "/broken",
            get(|| async {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": "it broke", "warnings": ["w"]})),
                )
            }),
        )));
        let response = app
            .oneshot(Request::get("/broken").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"error": "it broke", "warnings": ["w"]})
        );
    }
}
