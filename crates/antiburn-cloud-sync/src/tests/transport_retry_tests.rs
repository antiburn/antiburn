use super::*;
use reqwest::header::{DATE, RETRY_AFTER};

fn with_hint(value: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(RETRY_AFTER, value.parse().unwrap());
    headers
}

#[test]
fn storage_failures_hold_only_the_delivery_and_never_reject_a_bearer() {
    for status in [
        StatusCode::UNAUTHORIZED,
        StatusCode::FORBIDDEN,
        StatusCode::REQUEST_TIMEOUT,
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::SERVICE_UNAVAILABLE,
    ] {
        let mut wait = None;
        assert_eq!(
            check_put(status, &with_hint("3600"), &mut wait),
            Err(TransportError::Offline)
        );
        assert!(
            matches!(wait, Some(RetryWait::Delivery(delay)) if delay == Duration::from_secs(3600))
        );
    }
}

#[test]
fn http_dates_use_the_response_clock_even_when_local_time_differs() {
    let mut headers = with_hint("Sun, 06 Nov 1994 09:49:37 GMT");
    headers.insert(DATE, "Sun, 06 Nov 1994 08:49:37 GMT".parse().unwrap());
    assert_eq!(retry_after(&headers), Some(Duration::from_secs(3600)));
    headers.insert(DATE, "Sun, 06 Nov 1994 10:49:37 GMT".parse().unwrap());
    assert_eq!(retry_after(&headers), Some(Duration::from_secs(1)));
}

#[test]
fn ambiguous_or_unrepresentable_hints_leave_local_backoff_in_control() {
    for value in [
        "",
        "+60",
        "-1",
        "3.5",
        "60, 120",
        "18446744073709551616",
        "9223372036854775807",
        "9223372036854775",
        "Sun, 31 Nov 1994 08:49:37 GMT",
        "Mon, 06 Nov 1994 08:49:37 GMT",
        "Sun, 06 Nov 1994 08:49:37 EST",
    ] {
        assert_eq!(retry_after(&with_hint(value)), None, "{value}");
    }
    let mut duplicate = with_hint("600");
    duplicate.append(RETRY_AFTER, "700".parse().unwrap());
    assert_eq!(retry_after(&duplicate), None);
}
