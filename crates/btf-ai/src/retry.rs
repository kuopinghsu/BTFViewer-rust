//! Fixed-delay retry policy used by live AI benchmarks.

use std::time::Duration;

use crate::chat::TransportError;

pub const LIVE_RETRY_ATTEMPTS: usize = 10;
pub const LIVE_RETRY_DELAY: Duration = Duration::from_secs(10);

const RETRYABLE_HTTP: &[u16] = &[408, 409, 425, 429, 500, 502, 503, 504];
const RETRYABLE_TEXT: &[&str] = &[
    "try again",
    "high demand",
    "unavailable",
    "overloaded",
    "temporarily",
    "resource_exhausted",
    "rate limit",
    "timed out",
    "timeout",
    "cannot reach",
    "connection",
    "reset by peer",
    "empty reply",
    "empty (no text",
];

pub fn is_retryable(error: &TransportError) -> bool {
    let lower = error.message.to_ascii_lowercase();
    if matches!(error.http_status, Some(401 | 403 | 404))
        || ["http 401", "http 403", "http 404"]
            .iter()
            .any(|needle| lower.contains(needle))
    {
        return false;
    }
    if error
        .http_status
        .is_some_and(|status| RETRYABLE_HTTP.contains(&status))
        || RETRYABLE_TEXT.iter().any(|needle| lower.contains(needle))
    {
        return true;
    }
    if error.http_status == Some(400) || lower.contains("api key required") {
        return false;
    }
    true
}

/// Return the value and one-based attempt count. `wait` is injected so unit
/// tests and GUI cancellation never need to sleep.
pub fn with_retries<T>(
    attempts: usize,
    delay: Duration,
    mut wait: impl FnMut(Duration),
    mut operation: impl FnMut() -> Result<T, TransportError>,
) -> Result<(T, usize), TransportError> {
    let attempts = attempts.max(1);
    for attempt in 1..=attempts {
        match operation() {
            Ok(value) => return Ok((value, attempt)),
            Err(error) if attempt < attempts && is_retryable(&error) => wait(delay),
            Err(error) => return Err(error),
        }
    }
    unreachable!("the retry loop always returns")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_classification_matches_v1() {
        assert!(is_retryable(&TransportError::http(503, "high demand")));
        assert!(is_retryable(&TransportError::new(
            "connection reset by peer"
        )));
        assert!(!is_retryable(&TransportError::http(401, "unauthorized")));
        assert!(!is_retryable(&TransportError::http(400, "bad request")));
        assert!(!is_retryable(&TransportError::new("API key required")));
    }

    #[test]
    fn retries_ten_times_with_a_fixed_delay() {
        let mut calls = 0;
        let mut waits = Vec::new();
        let error = with_retries(
            LIVE_RETRY_ATTEMPTS,
            LIVE_RETRY_DELAY,
            |delay| waits.push(delay),
            || {
                calls += 1;
                Err::<(), _>(TransportError::http(503, "unavailable"))
            },
        )
        .unwrap_err();
        assert_eq!(error.http_status, Some(503));
        assert_eq!(calls, 10);
        assert_eq!(waits, vec![LIVE_RETRY_DELAY; 9]);
    }

    #[test]
    fn reports_recovery_attempt_and_does_not_retry_auth() {
        let mut calls = 0;
        let (value, attempt) = with_retries(
            10,
            Duration::ZERO,
            |_| {},
            || {
                calls += 1;
                if calls < 3 {
                    Err(TransportError::http(429, "rate limit"))
                } else {
                    Ok("ok")
                }
            },
        )
        .unwrap();
        assert_eq!((value, attempt), ("ok", 3));

        let mut auth_calls = 0;
        let _ = with_retries(
            10,
            Duration::ZERO,
            |_| {},
            || {
                auth_calls += 1;
                Err::<(), _>(TransportError::http(403, "forbidden"))
            },
        );
        assert_eq!(auth_calls, 1);
    }
}
