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
    #[allow(dead_code)]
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

/// Cek MX record domain lewat DNS-over-HTTPS (Cloudflare -> fallback Google) agar tidak
/// terpengaruh DNS ISP. Hasil juga disimpan di cache RAM sesi ini.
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
                    break;
                }
            }
        }
    }
    hosts.sort_by_key(|(p, _)| *p);
    let clean_hosts: Vec<String> = hosts.into_iter().map(|(_, h)| h).collect();
    let res = if !queried {
        MxCheckResult {
            ok: false,
            summary: String::from("Gagal cek DNS"),
            hosts: Vec::new(),
        }
    } else if clean_hosts.is_empty() {
        MxCheckResult {
            ok: false,
            summary: String::from("Belum ada MX"),
            hosts: Vec::new(),
        }
    } else {
        let first = &clean_hosts[0];
        let provider = if first.contains("mx.cloudflare.net") || first.contains("cloudflare.net") {
            String::from("MX Siap (Cloudflare)")
        } else if first.contains("forwardemail.net") {
            String::from("MX Siap (ForwardEmail)")
        } else if first.contains("improvmx.com") {
            String::from("MX Siap (ImprovMX)")
        } else if first.contains("google.com") || first.contains("googlemail.com") {
            String::from("MX Siap (Google)")
        } else if first.contains("zoho.") {
            String::from("MX Siap (Zoho)")
        } else if first.contains("rumahweb.") {
            String::from("MX Siap (Rumahweb)")
        } else {
            format!("MX Siap ({})", first)
        };
        MxCheckResult {
            ok: true,
            summary: provider,
            hosts: clean_hosts,
        }
    };
    mx_cache().lock().unwrap().insert(dom, res.clone());
    res
}
