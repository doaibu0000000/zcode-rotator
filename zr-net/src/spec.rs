//! `RequestSpec` — builder request ringan. Semua request (tunggal, massal,
//! unduhan) melewati `HttpClient::send()` dengan spec ini.

use bytes::Bytes;
use http::Method;
use std::time::Duration;

use crate::error::{Error, Result};

/// Body request. Request dikirim sebagai satu buffer (`Full<Bytes>`) —
/// Content-Length disetel otomatis oleh hyper.
#[derive(Debug, Clone)]
pub enum Body {
    Empty,
    Bytes(Bytes),
    Text(String),
    Raw(Vec<u8>),
}

impl Body {
    pub fn is_empty(&self) -> bool {
        match self {
            Body::Empty => true,
            Body::Bytes(b) => b.is_empty(),
            Body::Text(s) => s.is_empty(),
            Body::Raw(v) => v.is_empty(),
        }
    }

    pub fn as_bytes(&self) -> Bytes {
        match self {
            Body::Empty => Bytes::new(),
            Body::Bytes(b) => b.clone(),
            Body::Text(s) => Bytes::from(s.clone()),
            Body::Raw(v) => Bytes::from(v.clone()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RequestSpec {
    pub(crate) method: Method,
    pub(crate) url: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Body,
    pub(crate) total_timeout: Option<Duration>,
    pub(crate) attempt_timeout: Option<Duration>,
    pub(crate) max_retries: Option<u32>,
    pub(crate) follow_redirects: Option<bool>,
    /// Aktifkan cache ETag untuk request ini (default mati; juga butuh host
    /// mengizinkan cache).
    pub(crate) use_cache: bool,
    /// Untuk `send_many`: sertakan body dalam hasil (memori! gunakan seperlunya).
    pub(crate) include_body: bool,
    /// Override kompresi brotli per request (None = ikut konfigurasi host).
    pub(crate) brotli_request: Option<bool>,
    /// ID korelasi untuk hasil massal; diisi otomatis oleh `send_many`.
    pub(crate) id: u64,
}

impl RequestSpec {
    fn blank(method: Method, url: impl Into<String>) -> Self {
        Self {
            method,
            url: url.into(),
            headers: Vec::new(),
            body: Body::Empty,
            total_timeout: None,
            attempt_timeout: None,
            max_retries: None,
            follow_redirects: None,
            use_cache: false,
            include_body: false,
            brotli_request: None,
            id: 0,
        }
    }

    pub fn get(url: impl Into<String>) -> Self {
        Self::blank(Method::GET, url)
    }

    pub fn post(url: impl Into<String>) -> Self {
        Self::blank(Method::POST, url)
    }

    pub fn put(url: impl Into<String>) -> Self {
        Self::blank(Method::PUT, url)
    }

    pub fn delete(url: impl Into<String>) -> Self {
        Self::blank(Method::DELETE, url)
    }

    pub fn head(url: impl Into<String>) -> Self {
        Self::blank(Method::HEAD, url)
    }

    pub fn patch(url: impl Into<String>) -> Self {
        Self::blank(Method::PATCH, url)
    }

    pub fn method(method: Method, url: impl Into<String>) -> Self {
        Self::blank(method, url)
    }

    /// Tambah/replace header (nama dan nilai divalidasi saat request dibangun).
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Body JSON: diserialisasi sekarang; Content-Type disetel otomatis.
    pub fn json_body<T: serde::Serialize>(mut self, value: &T) -> Result<Self> {
        let bytes = serde_json::to_vec(value).map_err(|e| Error::Json(e.to_string()))?;
        self.headers.push((
            String::from("content-type"),
            String::from("application/json"),
        ));
        self.body = Body::Raw(bytes);
        Ok(self)
    }

    pub fn bytes_body(mut self, body: impl Into<Bytes>) -> Self {
        self.body = Body::Bytes(body.into());
        self
    }

    pub fn text_body(mut self, body: impl Into<String>) -> Self {
        self.body = Body::Text(body.into());
        self
    }

    /// Timeout seluruh siklus request (retry termasuk).
    pub fn total_timeout(mut self, d: Duration) -> Self {
        self.total_timeout = Some(d);
        self
    }

    /// Timeout per percobaan (sampai header respons).
    pub fn attempt_timeout(mut self, d: Duration) -> Self {
        self.attempt_timeout = Some(d);
        self
    }

    pub fn max_retries(mut self, n: u32) -> Self {
        self.max_retries = Some(n);
        self
    }

    pub fn redirects(mut self, follow: bool) -> Self {
        self.follow_redirects = Some(follow);
        self
    }

    pub fn cache(mut self, enabled: bool) -> Self {
        self.use_cache = enabled;
        self
    }

    pub fn include_body(mut self, enabled: bool) -> Self {
        self.include_body = enabled;
        self
    }

    pub fn brotli(mut self, enabled: bool) -> Self {
        self.brotli_request = Some(enabled);
        self
    }

    pub fn id(mut self, id: u64) -> Self {
        self.id = id;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Serialize)]
    struct Login<'a> {
        user: &'a str,
        pass: &'a str,
    }

    #[test]
    fn json_body_sets_content_type_and_raw() {
        let spec = RequestSpec::post("https://x.test/login")
            .json_body(&Login {
                user: "u",
                pass: "p",
            })
            .unwrap();
        assert_eq!(spec.headers[0].0, "content-type");
        assert_eq!(spec.headers[0].1, "application/json");
        assert!(!spec.body.is_empty());
        assert!(matches!(spec.body, Body::Raw(_)));
    }
}
