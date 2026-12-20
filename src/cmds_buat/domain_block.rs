// cmds_buat/domain_block.rs — Pelacakan domain email diblokir z.ai (jeda 1 minggu)
use super::*;

/// Domain email yang pernah DITOLAK z.ai ("EMAIL_DOMAIN_BLOCKED" / "This email
/// domain is not supported") — disimpan di state agar putaran berikutnya TIDAK
/// mengulanginya selama 1 minggu penuh (7 hari).
/// Setelah lewat 7 hari penuh, domain otomatis dilepas dari daftar blokir agar
/// bisa dicoba kembali; bila saat dicoba lagi masih ditolak z.ai, otomatis
/// dijeda 1 minggu lagi.
pub(crate) const BLOCKED_DOMAIN_TTL_MS: i64 = 7 * 24 * 3600 * 1000;

pub(super) fn domain_block_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

/// Format sisa masa jeda blokir domain menjadi teks singkat berbahasa Indonesia.
pub(crate) fn fmt_cooldown_remaining(ms: i64) -> String {
    let rem_sec = (ms.max(0) / 1000) as u64;
    let days = rem_sec / 86_400;
    let hours = (rem_sec % 86_400) / 3_600;
    let mins = (rem_sec % 3_600) / 60;
    if days > 0 {
        if hours > 0 {
            format!("{} hari {} jam", days, hours)
        } else {
            format!("{} hari", days)
        }
    } else if hours > 0 {
        if mins > 0 {
            format!("{} jam {} mnt", hours, mins)
        } else {
            format!("{} jam", hours)
        }
    } else {
        format!("{} mnt", mins.max(1))
    }
}

/// Fungsi murni (dapat diuji unit-test): bersihkan entri yang sudah lewat 1 minggu
/// dan kembalikan daftar `(domain, unlock_at_ms, remaining_ms)` + flag `dirty`.
pub(super) fn blocked_entries_from_state(st: &mut Value, now: i64) -> (Vec<(String, i64, i64)>, bool) {
    let mut dirty = false;
    let obj = store::state_obj_mut(st);
    let mut all_domains: Vec<String> = Vec::new();
    if let Some(arr) = obj.get("zaiBlockedMailDomains").and_then(|v| v.as_array()) {
        for x in arr {
            if let Some(s) = x.as_str() {
                let d = s.trim().to_lowercase();
                if !d.is_empty() && !all_domains.contains(&d) {
                    all_domains.push(d);
                }
            }
        }
    }
    let at_map = obj
        .get("zaiBlockedMailDomainsAt")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    for k in at_map.keys() {
        let d = k.trim().to_lowercase();
        if !d.is_empty() && !all_domains.contains(&d) {
            all_domains.push(d);
            dirty = true;
        }
    }

    let mut active_names: Vec<String> = Vec::new();
    let mut active_info: Vec<(String, i64, i64)> = Vec::new();
    let mut clean_at = serde_json::Map::new();

    for d in all_domains {
        let ts = at_map
            .get(&d)
            .or_else(|| {
                at_map
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(&d))
                    .map(|(_, v)| v)
            })
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        if ts <= 0 {
            clean_at.insert(d.clone(), serde_json::json!(now));
            active_names.push(d.clone());
            active_info.push((d, now + BLOCKED_DOMAIN_TTL_MS, BLOCKED_DOMAIN_TTL_MS));
            dirty = true;
        } else {
            let elapsed = now.saturating_sub(ts);
            if elapsed < BLOCKED_DOMAIN_TTL_MS {
                let rem = BLOCKED_DOMAIN_TTL_MS - elapsed;
                clean_at.insert(d.clone(), serde_json::json!(ts));
                active_names.push(d.clone());
                active_info.push((d, ts + BLOCKED_DOMAIN_TTL_MS, rem));
            } else {
                // Sudah lewat 1 minggu penuh -> otomatis lepas agar bisa dipakai lagi!
                dirty = true;
            }
        }
    }

    if clean_at.len() != at_map.len() {
        dirty = true;
    }
    if dirty {
        obj.insert(
            String::from("zaiBlockedMailDomains"),
            serde_json::json!(active_names),
        );
        obj.insert(
            String::from("zaiBlockedMailDomainsAt"),
            Value::Object(clean_at),
        );
    }
    active_info.sort_by_key(|(_, _, rem)| *rem);
    (active_info, dirty)
}

pub(super) fn remember_blocked_in_state(st: &mut Value, domain: &str, now: i64) -> bool {
    let d = domain.trim().to_lowercase();
    if d.is_empty() {
        return false;
    }
    let obj = store::state_obj_mut(st);
    {
        let arr = obj
            .entry(String::from("zaiBlockedMailDomains"))
            .or_insert_with(|| serde_json::json!([]));
        if let Some(a) = arr.as_array_mut() {
            if !a
                .iter()
                .any(|x| x.as_str().map(|s| s.eq_ignore_ascii_case(&d)).unwrap_or(false))
            {
                a.push(serde_json::json!(d));
            }
        }
    }
    {
        let at_entry = obj
            .entry(String::from("zaiBlockedMailDomainsAt"))
            .or_insert_with(|| serde_json::json!({}));
        if let Some(m) = at_entry.as_object_mut() {
            m.insert(d, serde_json::json!(now));
        }
    }
    true
}

/// Daftar detail domain yang sedang dalam masa jeda blokir 1 minggu:
/// `(domain, unlock_at_ms, remaining_ms)` terurut dari yang paling cepat terbuka kembali.
pub(crate) fn blocked_mail_domains_info() -> Vec<(String, i64, i64)> {
    let _g = domain_block_lock().lock().unwrap();
    let mut st = store::load_state();
    let (info, dirty) = blocked_entries_from_state(&mut st, logging::now_ms());
    if dirty {
        store::save_state(&st);
    }
    info
}

pub(crate) fn blocked_mail_domains() -> Vec<String> {
    blocked_mail_domains_info()
        .into_iter()
        .map(|(d, _, _)| d)
        .collect()
}

/// Cek apakah domain sedang dalam masa jeda blokir 1 minggu; return `Some(sisa_ms)` bila masih diblokir.
pub(crate) fn is_mail_domain_blocked(domain: &str) -> Option<i64> {
    let target = domain.trim().to_lowercase();
    if target.is_empty() {
        return None;
    }
    blocked_mail_domains_info()
        .into_iter()
        .find(|(d, _, _)| d.eq_ignore_ascii_case(&target))
        .map(|(_, _, rem)| rem)
}

/// Info domain paling cepat berakhir jeda 1 minggunya di antara daftar kandidat (untuk pesan status).
pub(crate) fn soonest_blocked_hint(candidates: &[String]) -> Option<String> {
    let info = blocked_mail_domains_info();
    let picked = if candidates.is_empty() {
        info.into_iter().next()
    } else {
        info.into_iter()
            .find(|(d, _, _)| candidates.iter().any(|c| c.eq_ignore_ascii_case(d)))
    };
    picked.map(|(d, _, rem)| format!("{} dalam {}", d, fmt_cooldown_remaining(rem)))
}

pub(crate) fn remember_blocked_mail_domain(domain: &str) {
    let d = domain.trim().to_lowercase();
    if d.is_empty() {
        return;
    }
    {
        let _g = domain_block_lock().lock().unwrap();
        let mut st = store::load_state();
        if remember_blocked_in_state(&mut st, &d, logging::now_ms()) {
            store::save_state(&st);
        }
    }
    notify_domain_changed();
}

#[allow(dead_code)]
pub(crate) fn clear_blocked_mail_domains() {
    {
        let _g = domain_block_lock().lock().unwrap();
        let mut st = store::load_state();
        let obj = store::state_obj_mut(&mut st);
        obj.insert(String::from("zaiBlockedMailDomains"), serde_json::json!([]));
        obj.insert(String::from("zaiBlockedMailDomainsAt"), serde_json::json!({}));
        store::save_state(&st);
    }
    notify_domain_changed();
}

// ---------------------------------------------------------------------------
// Deteksi otomatis domain "Tanpa Plan" (mis. ekstensi .my.id yang tidak diberi
// kuota Start Plan oleh server ZCode) agar putaran berikutnya otomatis
// memprioritaskan domain sehat (seperti .com) dan tidak membuang slot IP.
// ---------------------------------------------------------------------------

fn no_plan_tracker() -> &'static std::sync::Mutex<std::collections::HashMap<String, (u32, u32)>> {
    // domain -> (plan_ok_count, no_plan_streak)
    static MAP: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, (u32, u32)>>> =
        std::sync::OnceLock::new();
    MAP.get_or_init(|| {
        let mut init: std::collections::HashMap<String, (u32, u32)> = std::collections::HashMap::new();
        for name in store::list_account_names() {
            let meta = store::load_account_meta_only(&name);
            let email = meta
                .get("customDomainMailbox")
                .and_then(|v| v.get("email"))
                .and_then(|v| v.as_str())
                .or_else(|| meta.get("tmailMailbox").and_then(|v| v.get("email")).and_then(|v| v.as_str()))
                .or_else(|| meta.get("displayName").and_then(|v| v.as_str()))
                .unwrap_or("");
            let Some(dom) = email.split('@').nth(1).map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()) else {
                continue;
            };
            let has_buckets = meta
                .get("lastBuckets")
                .and_then(|v| v.as_array())
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            let entry = init.entry(dom).or_insert((0, 0));
            if has_buckets {
                entry.0 += 1;
            } else if meta.get("lastBalanceAt").is_some() {
                entry.1 += 1;
            }
        }
        std::sync::Mutex::new(init)
    })
}

pub(crate) fn record_domain_plan_outcome(domain: &str, got_plan: bool) -> u32 {
    let d = domain.trim().to_lowercase();
    if d.is_empty() {
        return 0;
    }
    let mut map = no_plan_tracker().lock().unwrap();
    let entry = map.entry(d).or_insert((0, 0));
    if got_plan {
        entry.0 += 1;
        entry.1 = 0;
        0
    } else {
        entry.1 += 1;
        entry.1
    }
}

/// True bila domain ini terbukti >= 2x tidak mendapat kuota Start Plan dari server ZCode
/// dan belum pernah 1x pun mendapat Start Plan (contoh: ekstensi `.my.id`).
pub(crate) fn is_domain_known_no_plan(domain: &str) -> bool {
    let d = domain.trim().to_lowercase();
    if d.is_empty() {
        return false;
    }
    let map = no_plan_tracker().lock().unwrap();
    map.get(&d)
        .map(|&(ok_cnt, no_plan_cnt)| ok_cnt == 0 && no_plan_cnt >= 2)
        .unwrap_or(false)
}
