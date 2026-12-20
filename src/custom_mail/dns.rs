// custom_mail/dns.rs — Pengecekan DNS MX via DNS-over-HTTPS (Cloudflare -> fallback Google)
use super::normalize_domain;
use crate::net::{self, ReqSpec};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Debug)]
pub struct MxCheckResult {
    pub ok: bool,
    pub summary: String,
    pub hosts: Vec<String>,
}

fn mx_cache() -> &'static Mutex<HashMap<String, MxCheckResult>> {
    static C: OnceLock<Mutex<HashMap<String, MxCheckResult>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn cached_mx_result(domain: &str) -> Option<MxCheckResult> {
    mx_cache()
        .lock()
        .unwrap()
        .get(&domain.trim().to_lowercase())
        .cloned()
}

pub(super) fn remove_cached_mx(domain_lower: &str) {
    mx_cache().lock().unwrap().remove(domain_lower);
}

pub(crate) fn parse_mx_answer_json(j: &Value) -> Vec<(u32, String)> {
    let mut hosts = Vec::new();
    if let Some(arr) = j.get("Answer").and_then(|v| v.as_array()) {
        for ans in arr {
            let rtype = ans.get("type").and_then(|v| v.as_u64()).unwrap_or(0);
            if rtype != 15 {
                continue;
            }
            if let Some(data) = ans.get("data").and_then(|v| v.as_str()) {
                let mut parts = data.split_whitespace();
                let prio = parts
                    .next()
                    .and_then(|p| p.parse::<u32>().ok())
                    .unwrap_or(10);
                let exchange = parts
                    .next()
                    .unwrap_or(data)
                    .trim_end_matches('.')
                    .to_lowercase();
                if !exchange.is_empty() && exchange != "." {
                    hosts.push((prio, exchange));
                }
            }
        }
    }
    hosts
}

/// Cek MX record domain lewat DNS-over-HTTPS (Cloudflare -> fallback Google bila negatif/kosong)
/// agar tidak terjebak negative DNS cache 24 jam saat domain baru pindah Nameserver.
pub async fn check_domain_mx(domain: &str) -> MxCheckResult {
    let Some(dom) = normalize_domain(domain) else {
        return MxCheckResult {
            ok: false,
            summary: String::from("Domain tidak valid"),
            hosts: Vec::new(),
        };
    };
    let urls = [
        format!("https://cloudflare-dns.com/dns-query?name={}&type=MX", dom),
        format!("https://dns.google/resolve?name={}&type=MX", dom),
    ];
    let mut hosts: Vec<(u32, String)> = Vec::new();
    let mut queried = false;
    for url in &urls {
        let spec = ReqSpec::get(url.clone())
            .header("Accept", "application/dns-json")
            .timeout(7000);
        if let Ok(r) = net::smart_fetch_direct_first(spec).await {
            if r.status == 200 {
                if let Ok(j) = serde_json::from_str::<Value>(&r.text) {
                    queried = true;
                    let found = parse_mx_answer_json(&j);
                    if !found.is_empty() {
                        hosts = found;
                        break;
                    }
                }
            }
        }
    }
    hosts.sort_by_key(|(p, _)| *p);
    let clean_hosts: Vec<String> = hosts.into_iter().map(|(_, h)| h).collect();
    let res = if !queried {
        MxCheckResult {
            ok: false,
            summary: String::from("Gagal dicek"),
            hosts: Vec::new(),
        }
    } else if clean_hosts.is_empty() {
        MxCheckResult {
            ok: false,
            summary: String::from("Belum terhubung"),
            hosts: Vec::new(),
        }
    } else {
        MxCheckResult {
            ok: true,
            summary: String::from("Terhubung"),
            hosts: clean_hosts,
        }
    };
    mx_cache().lock().unwrap().insert(dom, res.clone());
    res
}

pub(crate) fn parse_ns_answer_json(j: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = j.get("Answer").and_then(|v| v.as_array()) {
        for ans in arr {
            let rtype = ans.get("type").and_then(|v| v.as_u64()).unwrap_or(0);
            if rtype != 2 {
                continue;
            }
            if let Some(data) = ans.get("data").and_then(|v| v.as_str()) {
                let ns = data.trim().trim_end_matches('.').to_lowercase();
                if !ns.is_empty() && !out.contains(&ns) {
                    out.push(ns);
                }
            }
        }
    }
    out.sort();
    out
}

pub(crate) fn is_cloudflare_ns(hosts: &[String]) -> bool {
    hosts.iter().any(|h| h.ends_with(".ns.cloudflare.com"))
}

/// Ambil daftar Nameserver (NS record) aktif domain lewat DNS-over-HTTPS.
/// Bila resolver pertama masih menyimpan cache NS lama non-Cloudflare, cek juga resolver kedua.
pub async fn check_domain_ns(domain: &str) -> Vec<String> {
    let Some(dom) = normalize_domain(domain) else {
        return Vec::new();
    };
    let urls = [
        format!("https://cloudflare-dns.com/dns-query?name={}&type=NS", dom),
        format!("https://dns.google/resolve?name={}&type=NS", dom),
    ];
    let mut fallback: Vec<String> = Vec::new();
    for url in &urls {
        let spec = ReqSpec::get(url.clone())
            .header("Accept", "application/dns-json")
            .timeout(7000);
        if let Ok(r) = net::smart_fetch_direct_first(spec).await {
            if r.status == 200 {
                if let Ok(j) = serde_json::from_str::<Value>(&r.text) {
                    let ns = parse_ns_answer_json(&j);
                    if !ns.is_empty() {
                        if is_cloudflare_ns(&ns) {
                            return ns;
                        }
                        if fallback.is_empty() {
                            fallback = ns;
                        }
                    }
                }
            }
        }
    }
    fallback
}

#[derive(Clone, Debug)]
pub struct DomainConnectionInfo {
    pub domain: String,
    pub ready: bool,
    pub mx_hosts: Vec<String>,
    pub ns_hosts: Vec<String>,
    pub ref_ns_hosts: Vec<String>,
    pub ref_domain: String,
    pub worker_url: String,
}

/// Inspeksi lengkap koneksi satu domain (MX, NS aktif, URL Worker, serta contoh NS Cloudflare
/// dari cache atau domain lain yang sudah terhubung agar mudah ditiru untuk domain baru).
pub async fn inspect_domain_connection(domain: &str) -> DomainConnectionInfo {
    let dom = normalize_domain(domain).unwrap_or_else(|| domain.trim().to_lowercase());
    let (mx, ns_hosts) = tokio::join!(check_domain_mx(&dom), check_domain_ns(&dom));
    let cfg = super::load_config();

    let mut ref_ns_hosts: Vec<String> = cfg.cf_nameservers.clone();
    let mut ref_domain = String::new();

    if ref_ns_hosts.is_empty() && is_cloudflare_ns(&ns_hosts) {
        ref_ns_hosts = ns_hosts.clone();
        ref_domain = dom.clone();
        let _ = super::update_cf_cache(None, None, Some(&ref_ns_hosts));
    }

    if ref_ns_hosts.is_empty() {
        for other in &cfg.domains {
            if other.eq_ignore_ascii_case(&dom) {
                continue;
            }
            let other_ns = check_domain_ns(other).await;
            if is_cloudflare_ns(&other_ns) {
                ref_ns_hosts = other_ns;
                ref_domain = other.clone();
                let _ = super::update_cf_cache(None, None, Some(&ref_ns_hosts));
                break;
            }
        }
    } else if ref_domain.is_empty() {
        if let Some(d) = cfg
            .domains
            .iter()
            .find(|d| !d.eq_ignore_ascii_case(&dom) && cached_mx_result(d).map(|r| r.ok).unwrap_or(false))
        {
            ref_domain = d.clone();
        }
    }

    DomainConnectionInfo {
        domain: dom,
        ready: mx.ok,
        mx_hosts: mx.hosts,
        ns_hosts,
        ref_ns_hosts,
        ref_domain,
        worker_url: cfg.worker_url,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_and_detects_cloudflare_nameservers() {
        let j = json!({
            "Answer": [
                { "type": 2, "data": "neil.ns.cloudflare.com." },
                { "type": 2, "data": "carla.ns.cloudflare.com." },
                { "type": 15, "data": "10 route1.mx.cloudflare.net." }
            ]
        });
        let ns = parse_ns_answer_json(&j);
        assert_eq!(ns, vec!["carla.ns.cloudflare.com", "neil.ns.cloudflare.com"]);
        assert!(is_cloudflare_ns(&ns));
        assert!(!is_cloudflare_ns(&[String::from("nsid1.rumahweb.com")]));
    }

    #[test]
    fn parses_mx_and_returns_empty_for_negative_soa_cache() {
        let neg = json!({
            "Status": 0,
            "Authority": [{ "name": "alamsari.my.id", "type": 6, "TTL": 85707, "data": "nsid1.rumahweb.com." }]
        });
        assert!(parse_mx_answer_json(&neg).is_empty());

        let pos = json!({
            "Status": 0,
            "Answer": [
                { "type": 15, "data": "63 route2.mx.cloudflare.net." },
                { "type": 15, "data": "27 route1.mx.cloudflare.net." }
            ]
        });
        let mut mx = parse_mx_answer_json(&pos);
        mx.sort_by_key(|(p, _)| *p);
        assert_eq!(
            mx,
            vec![
                (27, String::from("route1.mx.cloudflare.net")),
                (63, String::from("route2.mx.cloudflare.net"))
            ]
        );
    }
}
