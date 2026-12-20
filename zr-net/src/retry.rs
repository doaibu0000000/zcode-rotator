//! Logika retry: klasifikasi kesalahan, backoff eksponensial + full jitter,
//! dan parsing header `Retry-After`.

use std::error::Error as StdError;
use std::time::{Duration, SystemTime};

use http::{HeaderValue, StatusCode};
use hyper_util::client::legacy::Error as LegacyError;

/// Status yang layak dicoba ulang (429/503 dengan Retry-After; 5xx lain dengan backoff).
pub(crate) fn is_retryable_status(status: StatusCode) -> bool {
    matches!(status.as_u16(), 429 | 500 | 502 | 503 | 504)
}

/// Error transport dari hyper-util layak retry bila connect gagal atau timeout.
/// `legacy::Error` hanya menyediakan `is_connect`, jadi timeout dideteksi lewat
/// rantai `source()` hingga `hyper::Error::is_timeout`.
pub(crate) fn legacy_is_retryable(e: &LegacyError) -> bool {
    if e.is_connect() {
        return true;
    }
    let mut source = StdError::source(e);
    while let Some(s) = source {
        if let Some(hyper_err) = s.downcast_ref::<hyper::Error>() {
            if hyper_err.is_timeout() {
                return true;
            }
        }
        source = s.source();
    }
    false
}

/// Backoff eksponensial dengan full jitter:
/// `delay = random(0 ..= min(base * 2^(attempt-1), max))`.
pub(crate) fn backoff(attempt: u32, base: Duration, max: Duration) -> Duration {
    let exp = 2u32.saturating_pow(attempt.saturating_sub(1));
    let cap = base.saturating_mul(exp).min(max);
    let ms = cap.as_millis() as u64;
    Duration::from_millis(fastrand::u64(..) % (ms + 1))
}

/// Batas aman agar Retry-After server yang jahat/iseng tidak membekukan client.
pub(crate) const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

/// Parse `Retry-After`: detik integer atau HTTP-date.
pub(crate) fn parse_retry_after(value: Option<&HeaderValue>) -> Option<Duration> {
    let value = value?;
    let text = value.to_str().ok()?.trim();
    if let Ok(secs) = text.parse::<u64>() {
        return Some(Duration::from_secs(secs).min(MAX_RETRY_AFTER));
    }
    if let Ok(at) = httpdate::parse_http_date(text) {
        let now = SystemTime::now();
        return match at.duration_since(now) {
            Ok(d) => Some(d.min(MAX_RETRY_AFTER)),
            // Tanggal di masa lalu: boleh langsung coba lagi.
            Err(_) => Some(Duration::ZERO),
        };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_respects_cap_and_jitter() {
        fastrand::seed(42);
        let base = Duration::from_millis(100);
        let max = Duration::from_millis(1_000);
        for attempt in 1..=12u32 {
            let d = backoff(attempt, base, max);
            assert!(d <= max, "backoff melebihi max: {d:?}");
        }
        // attempt pertama: cap = base (jitter di bawahnya)
        let d = backoff(1, base, max);
        assert!(d <= base);
    }

    #[test]
    fn parse_retry_after_seconds_and_date() {
        let v = HeaderValue::from_static("3");
        assert_eq!(parse_retry_after(Some(&v)), Some(Duration::from_secs(3)));

        // Tanggal jauh di masa depan dibatasi MAX_RETRY_AFTER.
        let v = HeaderValue::from_static("Wed, 21 Oct 2099 07:28:00 GMT");
        let d = parse_retry_after(Some(&v)).unwrap();
        assert_eq!(d, MAX_RETRY_AFTER);

        // Nilai sampah → None.
        let v = HeaderValue::from_static("nanti");
        assert_eq!(parse_retry_after(Some(&v)), None);
        assert_eq!(parse_retry_after(None), None);
    }

    #[test]
    fn retryable_status() {
        assert!(is_retryable_status(StatusCode::TOO_MANY_REQUESTS));
        assert!(is_retryable_status(StatusCode::SERVICE_UNAVAILABLE));
        assert!(is_retryable_status(StatusCode::BAD_GATEWAY));
        assert!(!is_retryable_status(StatusCode::NOT_FOUND));
        assert!(!is_retryable_status(StatusCode::OK));
    }
}
