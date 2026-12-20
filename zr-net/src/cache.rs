//! Cache respons berbasis ETag/If-None-Match + Cache-Control.
//!
//! Perilaku:
//! - Segar selama `max-age` → dikembalikan langsung dari cache (HIT).
//! - Kedaluwarsa tetapi punya ETag → dikirim ulang dengan `If-None-Match`;
//!   respons 304 menyegarkan entri.
//! - `no-store` / `Vary: *` / Vary selain `accept-encoding` → tidak di-cache.
//! - ETag tanpa `Cache-Control` → boleh di-cache dengan `max_age = 0`
//!   (selalu revalidasi — semantik yang aman).
//!
//! Hanya respons GET 200 yang body-nya utuh (bounded) yang masuk cache.
//! Vary: accept-encoding aman diabaikan karena semua request kita mengirim
//! Accept-Encoding yang sama dan body disimpan ter-dekompresi.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{CACHE_CONTROL, CONTENT_LANGUAGE, CONTENT_TYPE, DATE, VARY};
use http::{HeaderMap, StatusCode};
#[derive(Debug, Clone)]
pub struct CachedResponse {
    pub status: StatusCode,
    /// Header aman yang dikembalikan bersama body cache (tanpa content-length /
    /// content-encoding milik respons asli).
    pub headers: HeaderMap,
    /// Body sudah ter-dekompresi.
    pub body: Bytes,
    pub etag: Option<String>,
    stored_at: Instant,
    max_age: Duration,
}

#[derive(Debug)]
pub struct ResponseCache {
    inner: Mutex<HashMap<String, std::sync::Arc<CachedResponse>>>,
    max_entries: usize,
    max_body: usize,
}

/// Keputusan cacheability untuk satu respons.
pub(crate) struct CachePolicy {
    pub cacheable: bool,
    pub max_age: Duration,
}

impl ResponseCache {
    pub fn new(max_entries: usize, max_body: usize) -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            max_entries: max_entries.max(1),
            max_body,
        }
    }

    /// Entri yang masih segar (boleh dipakai tanpa jaringan).
    pub(crate) fn lookup_fresh(&self, key: &str) -> Option<std::sync::Arc<CachedResponse>> {
        let map = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        map.get(key)
            .filter(|e| e.max_age > Duration::ZERO && e.stored_at.elapsed() < e.max_age)
            .cloned()
    }

    /// Entri yang boleh direvalidasi (punya ETag), segar maupun tidak.
    pub(crate) fn lookup_revalidatable(
        &self,
        key: &str,
    ) -> Option<std::sync::Arc<CachedResponse>> {
        let map = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        map.get(key).filter(|e| e.etag.is_some()).cloned()
    }

    pub(crate) fn insert(
        &self,
        key: &str,
        status: StatusCode,
        headers: &HeaderMap,
        body: Bytes,
        etag: Option<String>,
        max_age: Duration,
    ) {
        if body.len() > self.max_body {
            return;
        }
        let mut map = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        // Eviksi sederhana: buang satu entri arbitrer saat penuh.
        if map.len() >= self.max_entries {
            if let Some(k) = map.keys().next().cloned() {
                map.remove(&k);
            }
        }
        map.insert(
            key.to_string(),
            std::sync::Arc::new(CachedResponse {
                status,
                headers: keep_headers(headers),
                body,
                etag,
                stored_at: Instant::now(),
                max_age,
            }),
        );
    }

    /// Respons 304 diterima → segarkan waktu simpan. Mengembalikan false bila
    /// entri sudah tidak ada.
    pub(crate) fn mark_revalidated(&self, key: &str) -> bool {
        let mut map = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        match map.get_mut(key) {
            Some(e) => {
                let stored_at = Instant::now();
                // Rekonstruksi terkendali: hanya field waktu yang berubah.
                let entry = std::sync::Arc::make_mut(e);
                entry.stored_at = stored_at;
                true
            }
            None => false,
        }
    }

    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn purge(&self) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

fn keep_headers(headers: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for name in [CONTENT_TYPE, CONTENT_LANGUAGE, DATE] {
        if let Some(v) = headers.get(&name) {
            out.insert(name, v.clone());
        }
    }
    out
}

/// Evaluasi Cache-Control / Vary / ETag untuk satu respons 200.
pub(crate) fn policy_from_headers(headers: &HeaderMap) -> CachePolicy {
    let cc = headers
        .get(CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    if cc.split(',').any(|t| {
        let t = t.trim().to_ascii_lowercase();
        t == "no-store"
    }) {
        return CachePolicy {
            cacheable: false,
            max_age: Duration::ZERO,
        };
    }

    // Vary: '*' atau header lain di luar accept-encoding → jangan cache
    // (kita tidak men-key cache berdasarkan header permintaan).
    if let Some(vary) = headers.get(VARY).and_then(|v| v.to_str().ok()) {
        let vary = vary.trim();
        if vary.eq_ignore_ascii_case("*") {
            return CachePolicy {
                cacheable: false,
                max_age: Duration::ZERO,
            };
        }
        let ok = vary.is_empty()
            || vary
                .split(',')
                .any(|t| t.trim().eq_ignore_ascii_case("accept-encoding"));
        if !ok {
            return CachePolicy {
                cacheable: false,
                max_age: Duration::ZERO,
            };
        }
    }

    let etag = headers
        .get(http::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .is_some();

    let mut max_age: Option<Duration> = None;
    let mut no_cache = false;
    for part in cc.split(',') {
        let part = part.trim();
        if part.eq_ignore_ascii_case("no-cache") {
            no_cache = true;
        } else if let Some(rest) = strip_prefix_ignore_case(part, "max-age=") {
            max_age = rest.trim().parse::<u64>().ok().map(Duration::from_secs);
        }
    }

    let max_age = if no_cache {
        Duration::ZERO
    } else {
        max_age.unwrap_or(Duration::ZERO)
    };

    // Tanpa Cache-Control sama sekali dan tanpa ETag → jangan menebak; tidak di-cache.
    let cacheable = if cc.is_empty() { etag } else { etag || max_age > Duration::ZERO || no_cache };

    CachePolicy { cacheable, max_age }
}

fn strip_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    fn hdr(name: &str, value: &'static str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(
            http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_static(value),
        );
        h
    }

    #[test]
    fn no_store_never_cached() {
        let h = hdr("cache-control", "no-store, max-age=999");
        let p = policy_from_headers(&h);
        assert!(!p.cacheable);
    }

    #[test]
    fn max_age_makes_cacheable() {
        let h = hdr("cache-control", "public, max-age=120");
        let p = policy_from_headers(&h);
        assert!(p.cacheable);
        assert_eq!(p.max_age, Duration::from_secs(120));
    }

    #[test]
    fn etag_without_cache_control_revalidates() {
        let h = hdr("etag", "\"v1\"");
        let p = policy_from_headers(&h);
        assert!(p.cacheable);
        assert_eq!(p.max_age, Duration::ZERO);
    }

    #[test]
    fn vary_wildcard_not_cached() {
        let mut h = hdr("cache-control", "max-age=60");
        h.insert(VARY, HeaderValue::from_static("*"));
        assert!(!policy_from_headers(&h).cacheable);

        let mut h2 = hdr("cache-control", "max-age=60");
        h2.insert(VARY, HeaderValue::from_static("cookie"));
        assert!(!policy_from_headers(&h2).cacheable);

        let mut h3 = hdr("cache-control", "max-age=60");
        h3.insert(VARY, HeaderValue::from_static("accept-encoding"));
        assert!(policy_from_headers(&h3).cacheable);
    }

    #[test]
    fn no_cache_with_etag_still_cacheable_for_revalidation() {
        let mut h = hdr("cache-control", "no-cache");
        h.insert(
            http::header::ETAG,
            HeaderValue::from_static("\"abc\""),
        );
        let p = policy_from_headers(&h);
        assert!(p.cacheable);
        assert_eq!(p.max_age, Duration::ZERO);
    }

    #[test]
    fn fresh_then_revalidate() {
        let cache = ResponseCache::new(8, 1024);
        let headers = hdr("cache-control", "max-age=60");
        cache.insert(
            "k",
            StatusCode::OK,
            &headers,
            Bytes::from_static(b"payload"),
            Some("\"v1\"".to_string()),
            Duration::from_secs(60),
        );
        assert!(cache.lookup_fresh("k").is_some());

        // max-age = 0 → selalu butuh revalidasi, tetap revalidatable via ETag.
        cache.insert(
            "k2",
            StatusCode::OK,
            &headers,
            Bytes::from_static(b"x"),
            Some("\"v2\"".to_string()),
            Duration::ZERO,
        );
        assert!(cache.lookup_fresh("k2").is_none());
        assert!(cache.lookup_revalidatable("k2").is_some());
        assert!(cache.mark_revalidated("k2"));
        assert!(cache.lookup_fresh("k2").is_none()); // max-age masih 0
    }

    #[test]
    fn body_over_limit_not_cached() {
        let cache = ResponseCache::new(8, 4);
        let headers = hdr("cache-control", "max-age=60");
        cache.insert(
            "big",
            StatusCode::OK,
            &headers,
            Bytes::from_static(b"terlalu panjang"),
            None,
            Duration::from_secs(60),
        );
        assert!(cache.is_empty());
    }
}
