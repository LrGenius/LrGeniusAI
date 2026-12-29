//! When a cloud API is asked again after a temporary failure, and how long to
//! wait first. Shared by the providers that generate from photos.

use std::time::Duration;

/// Retries for a rate limit, an overloaded API or a dropped connection. Only
/// for generation: listing has to answer within the plug-in's own timeout.
pub(crate) const MAX_RETRIES: u32 = 2;
pub(crate) const MAX_RETRY_WAIT: Duration = Duration::from_secs(30);

/// 408/409 and 429 are "try again"; 5xx is a busy or failing server (529 is
/// Anthropic's "overloaded", 503 Gemini's "high demand").
pub(crate) fn is_retryable(status: u16) -> bool {
    matches!(status, 408 | 409 | 429) || status >= 500
}

/// How long to wait before retry `attempt` (1-based): the seconds the API
/// asked for, capped, or 2 s then 4 s.
pub(crate) fn retry_wait(attempt: u32, retry_after: Option<u64>) -> Duration {
    match retry_after {
        Some(secs) => Duration::from_secs(secs).min(MAX_RETRY_WAIT),
        None => Duration::from_secs(1u64 << attempt.min(4)),
    }
}

/// The `retry-after` header in seconds. The HTTP-date form is not read: no
/// API used here sends it.
pub(crate) fn retry_after(response: &reqwest::Response) -> Option<u64> {
    response
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_follow_retry_after_within_a_cap() {
        assert!(is_retryable(429) && is_retryable(529) && is_retryable(500));
        assert!(is_retryable(503));
        assert!(!is_retryable(400) && !is_retryable(401) && !is_retryable(404));
        assert_eq!(retry_wait(1, None), Duration::from_secs(2));
        assert_eq!(retry_wait(2, None), Duration::from_secs(4));
        assert_eq!(retry_wait(1, Some(3)), Duration::from_secs(3));
        assert_eq!(retry_wait(1, Some(600)), MAX_RETRY_WAIT);
    }
}
