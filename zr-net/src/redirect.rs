//! Redirect manual: klasifikasi status dan resolusi header `Location`.

use http::{StatusCode, Uri};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RedirectKind {
    /// 301/302/303: metode diganti GET dan body dibuang (konvensi browser).
    SwitchToGet,
    /// 307/308: metode dan body dipertahankan.
    PreserveMethod,
}

pub(crate) fn classify(status: StatusCode) -> Option<RedirectKind> {
    match status.as_u16() {
        301..=303 => Some(RedirectKind::SwitchToGet),
        307 | 308 => Some(RedirectKind::PreserveMethod),
        _ => None,
    }
}

/// Resolusi `Location` terhadap URL dasar. Menangani: URI absolut,
/// `//host/path`, `/path`, `?query`, dan path relatif (termasuk `./` `../`).
/// Mengembalikan `None` untuk bentuk yang tidak bisa diselesaikan dengan aman.
pub(crate) fn resolve_location(base: &Uri, location: &str) -> Option<Uri> {
    let loc = location.trim();
    if loc.is_empty() {
        return None;
    }

    // URI absolut
    if let Some((scheme, rest)) = loc.split_once("://") {
        if scheme != "http" && scheme != "https" {
            return None;
        }
        return build(scheme, rest);
    }

    // //host/path — warisi skema
    if let Some(rest) = loc.strip_prefix("//") {
        let scheme = base.scheme_str().unwrap_or("https");
        return build(scheme, rest);
    }

    let scheme = base.scheme_str()?;
    let authority = base.authority()?.as_str();

    if let Some(q) = loc.strip_prefix('?') {
        // Hanya query: pertahankan path dasar.
        return build(scheme, &format!("{authority}{}?{q}", base.path()));
    }

    let path_q = if let Some(p) = loc.strip_prefix('/') {
        format!("/{p}")
    } else {
        // Path relatif: resolusi terhadap direktori path dasar.
        let base_path = base.path();
        let joined = match base_path.rsplit_once('/') {
            Some((dir, _)) if !dir.is_empty() => format!("{dir}/{loc}"),
            _ => format!("/{loc}"),
        };
        normalize(&joined)
    };

    build(scheme, &format!("{authority}{path_q}"))
}

fn build(scheme: &str, authority_and_rest: &str) -> Option<Uri> {
    let cut = authority_and_rest.find(['/', '?']).unwrap_or(authority_and_rest.len());
    let authority = &authority_and_rest[..cut];
    let rest = &authority_and_rest[cut..];
    let pq = if rest.is_empty() {
        String::from("/")
    } else {
        rest.to_string()
    };
    Uri::builder()
        .scheme(scheme)
        .authority(authority)
        .path_and_query(pq)
        .build()
        .ok()
}

/// Hapus segmen `.` dan `..` (naive, cukup untuk Location).
fn normalize(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    out.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Uri {
        Uri::from_static("https://api.example.com/v1/things?x=1")
    }

    #[test]
    fn absolute_and_scheme_relative() {
        let b = base();
        let u = resolve_location(&b, "http://other.test/a").unwrap();
        assert_eq!(u.to_string(), "http://other.test/a");

        let u = resolve_location(&b, "//cdn.example.com/x").unwrap();
        assert_eq!(u.to_string(), "https://cdn.example.com/x");
    }

    #[test]
    fn root_relative_and_query() {
        let b = base();
        let u = resolve_location(&b, "/login?next=1").unwrap();
        assert_eq!(u.to_string(), "https://api.example.com/login?next=1");

        let u = resolve_location(&b, "?y=2").unwrap();
        assert_eq!(u.to_string(), "https://api.example.com/v1/things?y=2");
    }

    #[test]
    fn relative_paths_and_dot_segments() {
        let b = base();
        let u = resolve_location(&b, "detail/3").unwrap();
        assert_eq!(u.to_string(), "https://api.example.com/v1/detail/3");

        let u = resolve_location(&b, "../auth").unwrap();
        assert_eq!(u.to_string(), "https://api.example.com/auth");
    }

    #[test]
    fn rejects_unsupported() {
        let b = base();
        assert!(resolve_location(&b, "").is_none());
        assert!(resolve_location(&b, "ftp://files.test/x").is_none());
    }

    #[test]
    fn redirect_kinds() {
        assert_eq!(classify(StatusCode::MOVED_PERMANENTLY), Some(RedirectKind::SwitchToGet));
        assert_eq!(classify(StatusCode::SEE_OTHER), Some(RedirectKind::SwitchToGet));
        assert_eq!(classify(StatusCode::TEMPORARY_REDIRECT), Some(RedirectKind::PreserveMethod));
        assert_eq!(classify(StatusCode::PERMANENT_REDIRECT), Some(RedirectKind::PreserveMethod));
        assert_eq!(classify(StatusCode::OK), None);
    }
}
