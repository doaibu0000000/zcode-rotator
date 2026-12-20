// hotsw/ui_patch.rs — Suntik profil React, patch chip akun & kuota tanpa Page.reload
use super::*;

/// Label identitas yang TAMPIL di layar: aria-label tombol chip akun
/// (button[data-testid=login-trigger]). Inilah yang dilihat pengguna — bukan
/// state React internal yang bisa saja sudah dimutasi tanpa merender ulang.
/// None = chip tidak ditemukan / label kosong.
pub async fn ui_login_trigger_label(port: u16) -> Option<String> {
    let expr = r#"(() => {
      const b = document.querySelector('[data-testid="login-trigger"]');
      if (!b) return JSON.stringify('');
      const aria = (b.getAttribute('aria-label') || '').trim();
      if (aria) return JSON.stringify(aria);
      const span = b.querySelector('span');
      return JSON.stringify(span ? (span.textContent || '').trim() : '');
    })()"#;
    let v = cdp_eval(port, expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    let s = parsed.as_str()?.trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

/// Tambal TAMPILAN bagian akun saja (chip login-trigger) tanpa memuat ulang
/// layar: ganti nama tampil, aria-label, alt avatar, dan huruf fallback.
/// Sebuah MutationObserver menjaga patch tetap terpasang bila React menulis
/// ulang teks lama, dan menambal menu akun (portal radix) saat dibuka —
/// percakapan dan bagian layar lain tidak tersentuh sama sekali.
/// `old_label` = nama yang tampak sekarang; `display` = nama baru pendek.
/// Mengembalikan jumlah node yang ditambal.
pub async fn patch_account_chip(port: u16, old_label: &str, display: &str) -> Option<u32> {
    const PATCH_JS: &str = r#"(() => {
  const OLD = __OLD__, NEW = __NEW__;
  const letter = (s) => (s.trim()[0] || '').toUpperCase();
  // penjaga mengikuti permintaan TERAKHIR: tiap panggilan memperbarui
  // window.__zrChipWant/__zrChipPrev, observer yang sama terus dipakai.
  window.__zrChipWant = NEW;
  window.__zrChipPrev = OLD;
  let n = 0;
  const patchChip = () => {
    const c = document.querySelector('[data-testid="login-trigger"]');
    if (!c) return;
    const want = window.__zrChipWant || NEW;
    if ((c.getAttribute('aria-label') || '') !== want) { c.setAttribute('aria-label', want); n++; }
    for (const el of c.querySelectorAll('*')) {
      if (el.childElementCount) continue;
      const t = (el.textContent || '').trim();
      if (!t) continue;
      // huruf fallback avatar = 1 karakter; nama = bentuk username biasa
      // (tanpa spasi/% — agar teks lain di chip seperti label kuota tak tersentuh)
      if (t.length === 1) {
        const L = letter(want);
        if (L && t !== L) { el.textContent = L; n++; }
      } else if (/^[A-Za-z0-9._-]{2,}$/.test(t) && t !== want) {
        el.textContent = want; n++;
      }
    }
    for (const img of c.querySelectorAll('img[alt]')) {
      if (img.alt !== want) { img.alt = want; n++; }
    }
  };
  const patchMenus = () => {
    const prev = window.__zrChipPrev || OLD;
    const want = window.__zrChipWant || NEW;
    for (const m of document.querySelectorAll('[role="menu"], [data-radix-popper-content-wrapper]')) {
      for (const el of m.querySelectorAll('*')) {
        if (el.childElementCount) continue;
        if ((el.textContent || '').trim() === prev) { el.textContent = want; n++; }
      }
    }
  };
  patchChip();
  patchMenus();
  if (!window.__zrChipGuard && window.__zrChipWant !== window.__zrChipPrev) {
    window.__zrChipGuard = new MutationObserver(() => { patchChip(); patchMenus(); });
    window.__zrChipGuard.observe(document.body, { childList: true, subtree: true, characterData: true });
  }
  return JSON.stringify({ n: n });
})()"#;
    let mut expr = PATCH_JS.replace("__OLD__", &serde_json::json!(old_label).to_string());
    expr = expr.replace("__NEW__", &serde_json::json!(display).to_string());
    let v = cdp_eval(port, &expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    parsed.get("n").and_then(|x| x.as_u64()).map(|h| h as u32)
}

/// Daftar id sesi yang pane-nya terbuka di layar (kosong = beranda).
pub async fn ui_open_session_ids(port: u16) -> Option<Vec<String>> {
    let expr = r#"JSON.stringify([...document.querySelectorAll('[data-session-id]')].map((e) => e.getAttribute('data-session-id')))"#;
    let v = cdp_eval(port, expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    Some(
        parsed
            .as_array()?
            .iter()
            .filter_map(|x| x.as_str().map(|s| s.to_string()))
            .collect(),
    )
}

/// Jelajahi pohon fiber React dari akar; kirim setiap pasangan
/// (memoizedState, adaDispatch) yang berbentuk profil akun ke `kunjugi`.
/// Bentuk profil khas: {id: string>=8, username: string, avatarUrl: http}.
#[allow(dead_code)]
fn profile_probe_js(collect: &str) -> String {
    format!(
        r#"(() => {{
  const profil = (o) => o && typeof o === 'object' && !Array.isArray(o)
    && typeof o.id === 'string' && o.id.length >= 8
    && typeof o.username === 'string'
    && typeof o.avatarUrl === 'string' && o.avatarUrl.startsWith('http');
  let rootFiber = null;
  for (const el of [document.body.firstElementChild, document.body]) {{
    if (!el) continue;
    for (const k of Object.keys(el)) {{
      if (k.startsWith('__reactContainer$') || k.startsWith('__reactFiber$')) {{ rootFiber = el[k]; break; }}
    }}
    if (rootFiber) break;
  }}
  if (!rootFiber) return JSON.stringify([]);
  if (rootFiber.stateNode && rootFiber.stateNode.current) rootFiber = rootFiber.stateNode.current;
  let g = 0;
  while (rootFiber.return && g++ < 500) rootFiber = rootFiber.return;
  const seen = new Set();
  const stack = [rootFiber];
  const out = [];
  let jaga = 0;
  while (stack.length && jaga < 300000) {{
    const f = stack.pop();
    if (!f || seen.has(f)) continue;
    seen.add(f); jaga++;
    let h = f.memoizedState;
    let g2 = 0;
    while (h && g2++ < 300) {{
      const s = h.memoizedState;
      if (profil(s)) {collect}
      h = h.next;
    }}
    if (f.child) stack.push(f.child);
    if (f.sibling) stack.push(f.sibling);
  }}
  return JSON.stringify(out);
}})()"#,
        collect = collect
    )
}

/// Profil akun yang terlihat di state React (objek lengkap, unik per username).
#[allow(dead_code)]
pub async fn ui_read_profiles(port: u16) -> Option<Vec<Value>> {
    let expr = profile_probe_js(
        r#"{ out.push(JSON.stringify(s)); }"#,
    );
    let v = cdp_eval(port, &expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    let mut out: Vec<Value> = Vec::new();
    for item in parsed.as_array()? {
        if let Ok(o) = serde_json::from_str::<Value>(item.as_str()?) {
            let u = o.get("username").and_then(|x| x.as_str()).unwrap_or("");
            if !u.is_empty() && !out.iter().any(|x| x.get("username").and_then(|y| y.as_str()) == Some(u)) {
                out.push(o);
            }
        }
    }
    Some(out)
}

/// Semua username profil yang terlihat di state React (untuk verifikasi).
#[allow(dead_code)]
pub async fn ui_profile_usernames(port: u16) -> Option<Vec<String>> {
    let expr = profile_probe_js(
        r#"{ out.push(s.username); }"#,
    );
    let v = cdp_eval(port, &expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    let mut out = Vec::new();
    for u in parsed.as_array()? {
        if let Some(s) = u.as_str() {
            if !s.is_empty() && !out.iter().any(|x| x == s) {
                out.push(s.to_string());
            }
        }
    }
    Some(out)
}

#[allow(dead_code)]
const MUTATE_JS: &str = r#"(() => {
  const NEW = __NEW__;
  const profil = (o) => o && typeof o === 'object' && !Array.isArray(o)
    && typeof o.id === 'string' && o.id.length >= 8
    && typeof o.username === 'string'
    && typeof o.avatarUrl === 'string' && o.avatarUrl.startsWith('http');
  let rootFiber = null;
  for (const el of [document.body.firstElementChild, document.body]) {
    if (!el) continue;
    for (const k of Object.keys(el)) {
      if (k.startsWith('__reactContainer$') || k.startsWith('__reactFiber$')) { rootFiber = el[k]; break; }
    }
    if (rootFiber) break;
  }
  if (!rootFiber) return JSON.stringify({ hit: 0, why: 'root' });
  if (rootFiber.stateNode && rootFiber.stateNode.current) rootFiber = rootFiber.stateNode.current;
  let g = 0;
  while (rootFiber.return && g++ < 500) rootFiber = rootFiber.return;
  const seen = new Set();
  const stack = [rootFiber];
  const disentuh = new Set();
  let hit = 0;
  let jaga = 0;
  while (stack.length && jaga < 300000) {
    const f = stack.pop();
    if (!f || seen.has(f)) continue;
    seen.add(f); jaga++;
    let h = f.memoizedState;
    let g2 = 0;
    while (h && g2++ < 300) {
      const s = h.memoizedState;
      if (profil(s) && !disentuh.has(s)) {
        disentuh.add(s);
        Object.assign(s, NEW);
        hit++;
      }
      h = h.next;
    }
    if (f.child) stack.push(f.child);
    if (f.sibling) stack.push(f.sibling);
  }
  // nudge: paksa React mengevaluasi ulang (fokus + visibility) agar chip
  // merender dengan profil yang sudah dimutasi
  try {
    window.dispatchEvent(new Event('focus'));
    document.dispatchEvent(new Event('visibilitychange'));
  } catch (e) {}
  return JSON.stringify({ hit: hit });
})()"#;

/// Perbarui profil akun di state React TANPA memuat ulang: mutasi langsung
/// objek profil (semua salinan) + nudge re-render. React 19 aplikasi ini
/// tidak menyimpan dispatch pada queue, sehingga mutasi langsung adalah
/// satu-satunya jalan. `new_profile_json` = objek profil lengkap.
#[allow(dead_code)]
pub async fn inject_account_profile(port: u16, new_profile_json: &str) -> Option<u32> {
    let expr = MUTATE_JS.replace("__NEW__", new_profile_json);
    let v = cdp_eval(port, &expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    parsed.get("hit").and_then(|x| x.as_u64()).map(|h| h as u32)
}

pub struct FastAccountUiResult {
    pub already_active: bool,
    pub hits: u32,
    pub patched: u32,
    pub label_lama: Option<String>,
    pub label_kini: Option<String>,
}

/// Jalur cepat ganti akun di UI dalam SATU evaluasi CDP (tanpa jeda 1500ms dan
/// tanpa berulang kali menjelajahi 300.000 node fiber):
/// 1) Baca label chip saat ini; bila sudah sama dengan `display`, langsung selesai.
/// 2) Jelajahi fiber React SEKALI untuk memutasi semua objek profil yang ada.
/// 3) Tambal langsung chip `[data-testid="login-trigger"]` + menu portal Radix
///    dan pasang MutationObserver penjaga (`window.__zrChipGuard`).
pub async fn fast_apply_account_ui(
    port: u16,
    new_info_json: &str,
    baru_username: &str,
    display: &str,
) -> Option<FastAccountUiResult> {
    const FAST_JS: &str = r#"(() => {
  const INFO = __INFO__;
  const USERNAME = __USERNAME__;
  const DISPLAY = __DISPLAY__;
  const readChipLabel = () => {
    const b = document.querySelector('[data-testid="login-trigger"]');
    if (!b) return '';
    const aria = (b.getAttribute('aria-label') || '').trim();
    if (aria) return aria;
    const span = b.querySelector('span');
    return span ? (span.textContent || '').trim() : '';
  };
  const labelLama = readChipLabel();
  if (DISPLAY && labelLama && labelLama.toLowerCase() === DISPLAY.toLowerCase()) {
    return JSON.stringify({ already: true, hits: 0, patched: 0, lama: labelLama, kini: labelLama });
  }
  const profil = (o) => o && typeof o === 'object' && !Array.isArray(o)
    && typeof o.id === 'string' && o.id.length >= 8
    && typeof o.username === 'string'
    && typeof o.avatarUrl === 'string' && o.avatarUrl.startsWith('http');
  let rootFiber = null;
  for (const el of [document.body.firstElementChild, document.body]) {
    if (!el) continue;
    for (const k of Object.keys(el)) {
      if (k.startsWith('__reactContainer$') || k.startsWith('__reactFiber$')) { rootFiber = el[k]; break; }
    }
    if (rootFiber) break;
  }
  let hits = 0;
  if (rootFiber) {
    if (rootFiber.stateNode && rootFiber.stateNode.current) rootFiber = rootFiber.stateNode.current;
    let g = 0;
    while (rootFiber.return && g++ < 500) rootFiber = rootFiber.return;
    const seen = new Set();
    const stack = [rootFiber];
    const disentuh = new Set();
    let jaga = 0;
    while (stack.length && jaga < 300000) {
      const f = stack.pop();
      if (!f || seen.has(f)) continue;
      seen.add(f); jaga++;
      let h = f.memoizedState;
      let g2 = 0;
      while (h && g2++ < 300) {
        const s = h.memoizedState;
        if (profil(s) && !disentuh.has(s)) {
          disentuh.add(s);
          if (INFO && typeof INFO === 'object') {
            for (const k of ['id', 'user_id']) {
              if (typeof INFO[k] === 'string' && INFO[k].length >= 8) s[k] = INFO[k];
            }
            if (typeof INFO.email === 'string' && INFO.email.includes('@')) s.email = INFO.email;
          }
          if (USERNAME) {
            s.username = USERNAME;
            if ('displayName' in s) s.displayName = USERNAME;
            if ('name' in s) s.name = USERNAME;
          }
          hits++;
        }
        h = h.next;
      }
      if (f.child) stack.push(f.child);
      if (f.sibling) stack.push(f.sibling);
    }
    try {
      window.dispatchEvent(new Event('focus'));
      document.dispatchEvent(new Event('visibilitychange'));
    } catch (e) {}
  }
  let patched = 0;
  if (DISPLAY) {
    const OLD = labelLama || DISPLAY;
    const NEW = DISPLAY;
    const letter = (s) => (s.trim()[0] || '').toUpperCase();
    window.__zrChipWant = NEW;
    window.__zrChipPrev = OLD;
    const patchChip = () => {
      const c = document.querySelector('[data-testid="login-trigger"]');
      if (!c) return;
      const want = window.__zrChipWant || NEW;
      if ((c.getAttribute('aria-label') || '') !== want) { c.setAttribute('aria-label', want); patched++; }
      for (const el of c.querySelectorAll('*')) {
        if (el.childElementCount) continue;
        const t = (el.textContent || '').trim();
        if (!t) continue;
        if (t.length === 1) {
          const L = letter(want);
          if (L && t !== L) { el.textContent = L; patched++; }
        } else if (/^[A-Za-z0-9._-]{2,}$/.test(t) && t !== want) {
          el.textContent = want; patched++;
        }
      }
      for (const img of c.querySelectorAll('img[alt]')) {
        if (img.alt !== want) { img.alt = want; patched++; }
      }
    };
    const patchMenus = () => {
      const prev = window.__zrChipPrev || OLD;
      const want = window.__zrChipWant || NEW;
      for (const m of document.querySelectorAll('[role="menu"], [data-radix-popper-content-wrapper]')) {
        for (const el of m.querySelectorAll('*')) {
          if (el.childElementCount) continue;
          if ((el.textContent || '').trim() === prev) { el.textContent = want; patched++; }
        }
      }
    };
    patchChip();
    patchMenus();
    if (!window.__zrChipGuard && window.__zrChipWant !== window.__zrChipPrev) {
      window.__zrChipGuard = new MutationObserver(() => { patchChip(); patchMenus(); });
      window.__zrChipGuard.observe(document.body, { childList: true, subtree: true, characterData: true });
    }
  }
  const labelKini = readChipLabel();
  return JSON.stringify({ already: false, hits, patched, lama: labelLama, kini: labelKini });
})()"#;
    let info_val = serde_json::from_str::<Value>(new_info_json).unwrap_or(Value::Null);
    let expr = FAST_JS
        .replace("__INFO__", &info_val.to_string())
        .replace("__USERNAME__", &serde_json::json!(baru_username).to_string())
        .replace("__DISPLAY__", &serde_json::json!(display).to_string());
    let v = cdp_eval(port, &expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    let non_empty = |k: &str| {
        parsed
            .get(k)
            .and_then(|x| x.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    Some(FastAccountUiResult {
        already_active: parsed.get("already").and_then(|x| x.as_bool()).unwrap_or(false),
        hits: parsed.get("hits").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
        patched: parsed.get("patched").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
        label_lama: non_empty("lama"),
        label_kini: non_empty("kini"),
    })
}

/// Tunggu pane sesi terbuka kembali di dokumen BARU setelah reload.
/// Marker usia dokumen (performance.now kecil) menjamin ini bukan dokumen lama.
pub async fn wait_session_pane_restored(port: u16, before: &[String], timeout_ms: u64) -> bool {
    if before.is_empty() {
        return false;
    }
    let expr = r#"JSON.stringify({t: Math.round(performance.now()), ids: [...document.querySelectorAll('[data-session-id]')].map((e) => e.getAttribute('data-session-id'))})"#;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let Some(v) = cdp_eval(port, expr).await else { continue };
        let Ok(parsed) = serde_json::from_str::<Value>(&v) else { continue };
        let t = parsed.get("t").and_then(|x| x.as_f64()).unwrap_or(f64::MAX);
        if t > 5000.0 {
            continue; // masih dokumen lama
        }
        if let Some(ids) = parsed.get("ids").and_then(|x| x.as_array()) {
            let buka: Vec<&str> = ids.iter().filter_map(|x| x.as_str()).collect();
            if !buka.is_empty() {
                return true;
            }
        }
    }
    false
}

/// Suruh renderer UI me-mount ulang (Page.reload via CDP). Host & semua proses
/// sesi tidak disentuh; setelah mount ulang, Root menjalankan
/// oauthService.restoreCachedSessionState yang membaca credentials.json baru.
pub async fn reload_app_ui(port: u16) -> bool {
    use futures_util::{SinkExt, StreamExt};
    let Some(ws_url) = find_ui_ws_url(port).await else {
        return false;
    };
    let Ok(req) = ws_url.into_client_request() else {
        return false;
    };
    let Ok(Ok((mut ws, _))) =
        tokio::time::timeout(Duration::from_millis(4000), tokio_tungstenite::connect_async(req)).await
    else {
        return false;
    };
    let sent = ws
        .send(Message::Text(
            json!({"id": 1, "method": "Page.reload", "params": {"ignoreCache": false}}).to_string(),
        ))
        .await
        .is_ok();
    if !sent {
        let _ = ws.close(None).await;
        return false;
    }
    // tunggu ack; koneksi yang diputus target justru tanda reload terjadi
    let acked = tokio::time::timeout(Duration::from_millis(5000), async {
        while let Some(ev) = ws.next().await {
            match ev {
                Ok(Message::Text(t)) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&t) {
                        if v.get("id").and_then(|x| x.as_u64()) == Some(1) {
                            return true;
                        }
                    }
                }
                Ok(Message::Close(_)) | Err(_) => return true,
                _ => {}
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    let _ = ws.close(None).await;
    acked
}

/// Hapus cache kuota renderer: semua kunci localStorage berawalan
/// "zcode:usage-entitlement" (snapshot entitlement "Today's balance" / bar
/// kuota GLM, TTL 10 menit). Temuan app.asar: widget kuota membaca snapshot
/// dari cache ini dan sebagian mematikan auto-refresh — setelah ganti akun,
/// tanpa pembersihan ini bar masih menampilkan kuota akun LAMA sampai user
/// mengirim pesan pertama. Return = jumlah kunci yang dihapus.
pub async fn clear_usage_entitlement_cache(port: u16) -> Option<u32> {
    let expr = r#"(() => {
      try {
        const ks = Object.keys(window.localStorage || {})
          .filter((k) => k.indexOf('zcode:usage-entitlement') === 0);
        for (const k of ks) { window.localStorage.removeItem(k); }
        return JSON.stringify({ n: ks.length });
      } catch (e) { return JSON.stringify({ n: 0 }); }
    })()"#;
    let v = cdp_eval(port, expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    parsed.get("n").and_then(|x| x.as_u64()).map(|h| h as u32)
}

/// Baca stempel `cachedAt` TERBARU dari kunci cache entitlement renderer (ms
/// epoch versi Date.now() renderer). 0 bila belum ada cache sama sekali.
/// Hook entitlement aplikasi (temuan app.asar 3.16.2: useUsageEntitlement)
/// menulis ulang localStorage HANYA setelah fetch baru berhasil — jadi nilai
/// yang bertambah setelah perintah refresh adalah bukti kuota akun baru
/// benar-benar sudah ditarik dan panel "Today's balance" sudah diperbarui.
pub async fn usage_cache_newest_at(port: u16) -> Option<i64> {
    let expr = r#"(() => {
      let m = 0;
      try {
        for (const k of Object.keys(window.localStorage || {})) {
          if (k.indexOf('zcode:usage-entitlement') !== 0) continue;
          try {
            const j = JSON.parse(window.localStorage.getItem(k));
            if (typeof j.cachedAt === 'number' && j.cachedAt > m) m = j.cachedAt;
          } catch (e) {}
        }
      } catch (e) {}
      return JSON.stringify({ m });
    })()"#;
    let v = cdp_eval(port, expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    parsed.get("m").and_then(|x| x.as_i64())
}

/// Normalisasi nama model untuk pencocokan seed: persis aturan aplikasi
/// (`ect` di app.asar — buang prefiks "model:", "_" menjadi "-", kecilkan).
fn norm_model(s: &str) -> String {
    s.trim()
        .trim_start_matches("model:")
        .replace('_', "-")
        .to_lowercase()
}

/// Susun peta seed panel kuota dari respons mentah billing:
/// nama model ternormalisasi -> {remaining, number, reset(ms)}.
pub fn seeds_from_balance(raw: &Value) -> serde_json::Map<String, Value> {
    let arr = raw
        .get("balances")
        .and_then(|v| v.as_array())
        .or_else(|| raw.get("data").and_then(|d| d.get("balances")).and_then(|v| v.as_array()));
    let mut out = serde_json::Map::new();
    for b in arr.into_iter().flatten() {
        let total = b.get("total_units").and_then(|v| v.as_f64()).unwrap_or(0.0);
        if total <= 0.0 {
            continue;
        }
        let remaining = b.get("remaining_units").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let reset = b
            .get("period_end")
            .and_then(|v| v.as_f64())
            .map(|f| (f as i64).saturating_mul(1000))
            .filter(|t| *t > 0);
        let seed = json!({"remaining": remaining, "number": total, "reset": reset});
        for k in ["show_name", "entitlement_id"] {
            if let Some(name) = b.get(k).and_then(|v| v.as_str()) {
                let n = norm_model(name);
                if !n.is_empty() {
                    out.insert(n, seed.clone());
                }
            }
        }
    }
    out
}

/// SEMAI + TULIS LANGSUNG state panel kuota di renderer — tanpa memuat ulang
/// layar, tanpa fetch lewat aplikasi:
///
/// 1. Cache localStorage entitlement disinkronkan dengan `seeds` (data kuota
///    akun aktif dari API) — dipakai hook saat panel di-mount berikutnya.
/// 2. State hook React `{snapshot, loading, error}` milik widget kuota yang
///    SEDANG ter-mount ditimpa lewat `hook.queue.dispatch(...)` — panel
///    ter-render ulang seketika. Inilah satu-satunya jalur yang pasti kena:
///    fungsi `refresh` hook tidak terjangkau traversal fiber (tersimpan
///    sebagai [fn, deps] useCallback), dan snapshot memo layanan renderer
///    (Vst) mengalahkan cache localStorage saat mount — terbukti panel
///    tetap menampilkan akun lama walau cache sudah benar.
///
/// Slot state dijaga ketat: hanya yang memuat snapshot kuota sungguhan
/// (snapshot.quota.limits = array) yang disentuh. Return (cache, state).
pub async fn seed_and_patch_quota(port: u16, seeds: &str) -> Option<(u32, u32)> {
    if seeds.trim().is_empty() {
        return Some((0, 0));
    }
    let mut expr = String::from("(() => { const seeds = ");
    expr.push_str(seeds);
    expr.push_str(
        r#";
      const norm = (s) => String(s ?? '').replace(/^model:/i, '').replace(/_/g, '-').toLowerCase();
      const patchLimits = (limits) => {
        let ubah = false;
        for (const lim of limits) {
          const models = (lim.usageDetails ?? []).map((d) => norm(d.modelCode));
          for (const m of models) {
            const seed = seeds[m];
            if (seed && typeof seed.remaining === 'number' && typeof seed.number === 'number' && seed.number > 0) {
              lim.remaining = seed.remaining;
              lim.number = seed.number;
              if (typeof lim.percentage === 'number') lim.percentage = seed.remaining / seed.number;
              if (seed.reset) {
                lim.nextResetTime = seed.reset;
                if (lim.periodEnd) lim.periodEnd = seed.reset;
                if (lim.expiresAt) lim.expiresAt = seed.reset;
              }
              ubah = true;
              break;
            }
          }
        }
        return ubah;
      };
      const templateTerbaru = () => {
        let best = null;
        for (const k of Object.keys(window.localStorage || {})) {
          if (k.indexOf('zcode:usage-entitlement') !== 0) continue;
          try {
            const j = JSON.parse(window.localStorage.getItem(k));
            const lims = j && j.snapshot && j.snapshot.quota && j.snapshot.quota.limits;
            if (Array.isArray(lims) && (!best || (j.cachedAt ?? 0) > best.cachedAt)) {
              best = { cachedAt: j.cachedAt ?? 0, snapshot: j.snapshot };
            }
          } catch (e) {}
        }
        return best ? best.snapshot : null;
      };
      const buatSnapshot = (lama) => {
        const base = (lama && lama.quota && Array.isArray(lama.quota.limits) && lama.quota.limits.length)
          ? lama : templateTerbaru();
        if (!base) return null;
        let snap;
        try { snap = JSON.parse(JSON.stringify(base)); } catch (e) { return null; }
        if (!snap.quota || !Array.isArray(snap.quota.limits)) return null;
        if (!patchLimits(snap.quota.limits)) return null;
        snap.generatedAt = Date.now();
        if (typeof snap.serverTime === 'number') snap.serverTime = Math.floor(Date.now() / 1000);
        return snap;
      };
      // 1) sinkronkan cache localStorage (untuk mount panel berikutnya)
      let nCache = 0;
      try {
        const ls = window.localStorage || {};
        for (const k of Object.keys(ls)) {
          if (k.indexOf('zcode:usage-entitlement') !== 0) continue;
          try {
            const j = JSON.parse(ls.getItem(k));
            const snap = buatSnapshot(j && j.snapshot);
            if (snap) { j.cachedAt = Date.now(); j.snapshot = snap; ls.setItem(k, JSON.stringify(j)); nCache++; }
          } catch (e) {}
        }
      } catch (e) {}
      // 2) timpa state hook {snapshot, loading, error} yang ter-mount
      let rootFiber = null;
      for (const el of [document.body.firstElementChild, document.body]) {
        if (!el) continue;
        for (const k of Object.keys(el)) {
          if (k.startsWith('__reactContainer$') || k.startsWith('__reactFiber$')) { rootFiber = el[k]; break; }
        }
        if (rootFiber) break;
      }
      if (!rootFiber) return JSON.stringify({ cache: nCache, state: 0, why: 'root' });
      if (rootFiber.stateNode && rootFiber.stateNode.current) rootFiber = rootFiber.stateNode.current;
      let g = 0;
      while (rootFiber.return && g++ < 500) rootFiber = rootFiber.return;
      const seen = new Set();
      const stack = [rootFiber];
      let nState = 0;
      let jaga = 0;
      while (stack.length && jaga++ < 300000) {
        const f = stack.pop();
        if (!f || seen.has(f)) continue;
        seen.add(f);
        let h = f.memoizedState;
        let g2 = 0;
        while (h && g2++ < 400) {
          const s = h.memoizedState;
          const quotaSnapshot = s && typeof s === 'object' && !Array.isArray(s)
            && s.snapshot && typeof s.snapshot === 'object'
            && s.snapshot.quota && Array.isArray(s.snapshot.quota.limits);
          if (quotaSnapshot && ('loading' in s) && ('error' in s)
              && h.queue && typeof h.queue.dispatch === 'function') {
            const snap = buatSnapshot(s.snapshot);
            if (snap) {
              try { h.queue.dispatch({ snapshot: snap, loading: false, error: null }); nState++; } catch (e) {}
            }
          }
          h = h.next;
        }
        if (f.child) stack.push(f.child);
        if (f.sibling) stack.push(f.sibling);
      }
      // 3) pasang pengamat pembuka panel (idempoten) dalam satu evaluasi yang sama
      //    supaya tidak perlu evaluasi CDP & penjelajahan 300k fiber kedua kalinya
      try {
        const patchDariCache = () => {
          const latest = templateTerbaru();
          if (!latest) return 0;
          let rf = null;
          for (const el of [document.body.firstElementChild, document.body]) {
            if (!el) continue;
            for (const k of Object.keys(el)) {
              if (k.startsWith('__reactContainer$') || k.startsWith('__reactFiber$')) { rf = el[k]; break; }
            }
            if (rf) break;
          }
          if (!rf) return 0;
          if (rf.stateNode && rf.stateNode.current) rf = rf.stateNode.current;
          let gg = 0;
          while (rf.return && gg++ < 500) rf = rf.return;
          const sn = new Set();
          const st = [rf];
          let nn = 0, jg = 0;
          while (st.length && jg++ < 300000) {
            const ff = st.pop();
            if (!ff || sn.has(ff)) continue;
            sn.add(ff);
            let hh = ff.memoizedState, gg2 = 0;
            while (hh && gg2++ < 400) {
              const ss = hh.memoizedState;
              const qs = ss && typeof ss === 'object' && !Array.isArray(ss)
                && ss.snapshot && typeof ss.snapshot === 'object'
                && ss.snapshot.quota && Array.isArray(ss.snapshot.quota.limits);
              if (qs && ('loading' in ss) && ('error' in ss)
                  && hh.queue && typeof hh.queue.dispatch === 'function') {
                try {
                  const cp = JSON.parse(JSON.stringify(latest));
                  cp.generatedAt = Date.now();
                  hh.queue.dispatch({ snapshot: cp, loading: false, error: null });
                  nn++;
                } catch (e) {}
              }
              hh = hh.next;
            }
            if (ff.child) st.push(ff.child);
            if (ff.sibling) st.push(ff.sibling);
          }
          return nn;
        };
        if (window.__zrQuotaARM && window.__zrQuotaARM.disarm) window.__zrQuotaARM.disarm();
        let terakhir = 0, jumlah = 0, tunda = null;
        const kick = () => {
          const now = Date.now();
          if (now - terakhir < 1200 || jumlah >= 4) return;
          terakhir = now; jumlah++;
          try { patchDariCache(); } catch (e) {}
        };
        const mo = new MutationObserver((muts) => {
          for (const mu of muts) {
            for (const nd of mu.addedNodes) {
              if (!nd || nd.nodeType !== 1) continue;
              const cocok = (nd.matches && nd.matches('[role="dialog"],[role="menu"],[role="listbox"],[data-state="open"]'))
                || (nd.querySelector && nd.querySelector('[role="dialog"],[role="menu"],[role="listbox"],[data-state="open"]'));
              if (cocok) {
                if (tunda) clearTimeout(tunda);
                tunda = setTimeout(kick, 250);
                return;
              }
            }
          }
        });
        mo.observe(document.body, { childList: true, subtree: true });
        const stop = setTimeout(() => { try { mo.disconnect(); } catch (e) {} window.__zrQuotaARM = null; }, 300000);
        window.__zrQuotaARM = { armedAt: Date.now(), disarm: () => { clearTimeout(stop); try { if (tunda) clearTimeout(tunda); mo.disconnect(); } catch (e) {} window.__zrQuotaARM = null; } };
      } catch (e) {}
      return JSON.stringify({ cache: nCache, state: nState });
    })()"#,
    );
    let v = cdp_eval(port, &expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    Some((
        parsed.get("cache").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
        parsed.get("state").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
    ))
}

/// Diagnostik penyegaran widget kuota terhadap renderer ZCode yang SEDANG
/// jalan (perintah tersembunyi `zr __kuota-diag`): dump kunci cache
/// entitlement + isinya, petakan fiber React (root terlihat? berapa fiber
/// dijelajahi? bentuk hook apa yang ada?), picu refresh di tempat, lalu
/// pantau apakah cache ditulis ulang (tanda fetch baru benar-benar terjadi).
/// Mengembalikan rangkuman teks; None bila kanal debugging tidak ditemukan.
pub async fn diag_quota_refresh() -> Option<String> {
    const SCAN_JS: &str = r#"(() => {
      const stat = { root: false, visited: 0, hookStates: 0, withRefresh: 0,
        cl: 0, em: 0, sample: [] };
      let rootFiber = null;
      for (const el of [document.body.firstElementChild, document.body]) {
        if (!el) continue;
        for (const k of Object.keys(el)) {
          if (k.startsWith('__reactContainer$') || k.startsWith('__reactFiber$')) { rootFiber = el[k]; break; }
        }
        if (rootFiber) break;
      }
      if (!rootFiber) return JSON.stringify({ ...stat, why: 'root' });
      stat.root = true;
      if (rootFiber.stateNode && rootFiber.stateNode.current) rootFiber = rootFiber.stateNode.current;
      let g = 0;
      while (rootFiber.return && g++ < 500) rootFiber = rootFiber.return;
      const seen = new Set();
      const stack = [rootFiber];
      let jaga = 0;
      while (stack.length && jaga++ < 300000) {
        const f = stack.pop();
        if (!f || seen.has(f)) continue;
        seen.add(f);
        stat.visited++;
        let h = f.memoizedState;
        let g2 = 0;
        while (h && g2++ < 300) {
          const s = h.memoizedState;
          if (s && typeof s === 'object') {
            stat.hookStates++;
            if (typeof s.refresh === 'function') {
              stat.withRefresh++;
              if (s.entitlements && ('enabledStartPlanProviderIds' in s)) stat.cl++;
              if (('snapshot' in s) && ('loading' in s) && ('error' in s)) stat.em++;
              if (stat.sample.length < 8) {
                stat.sample.push(Object.keys(s).filter((k) => k !== 'refresh').slice(0, 8));
              }
            }
          }
          h = h.next;
        }
        if (f.child) stack.push(f.child);
        if (f.sibling) stack.push(f.sibling);
      }
      return JSON.stringify(stat);
    })()"#;
    const DUMP_JS: &str = r#"(() => {
      const rows = [];
      try {
        for (const k of Object.keys(window.localStorage || {})) {
          if (k.indexOf('zcode:usage-entitlement') !== 0) continue;
          try {
            const j = JSON.parse(window.localStorage.getItem(k));
            const s = j.snapshot ?? {};
            rows.push({
              k,
              cachedAt: j.cachedAt ?? null,
              provider: s.provider?.id ?? null,
              generatedAt: s.generatedAt ?? null,
              limits: (s.quota?.limits ?? []).slice(0, 6).map((l) => ({
                type: l.type ?? null,
                remaining: l.remaining ?? null,
                number: l.number ?? null,
                reset: l.nextResetTime ?? null,
              })),
            });
          } catch (e) { rows.push({ k, err: String(e) }); }
        }
      } catch (e) {}
      return JSON.stringify(rows);
    })()"#;
    let port = discover_debug_port().await?;
    let mut out = format!("[diag] port CDP = {}\n", port);
    out.push_str(&format!(
        "[diag] fiber React: {}\n",
        cdp_eval(port, SCAN_JS).await.unwrap_or_else(|| String::from("(eval gagal)"))
    ));
    out.push_str(&format!(
        "[diag] cache sebelum:\n{}\n",
        cdp_eval(port, DUMP_JS).await.unwrap_or_else(|| String::from("(eval gagal)"))
    ));
    let t0 = usage_cache_newest_at(port).await.unwrap_or(0);
    let n = refresh_usage_widgets(port).await.unwrap_or(0);
    out.push_str(&format!("[diag] pemicu refresh ditemukan = {} · cachedAt t0 = {}\n", n, t0));
    for i in 0..12u32 {
        tokio::time::sleep(Duration::from_millis(700)).await;
        let t = usage_cache_newest_at(port).await.unwrap_or(0);
        if t > t0 {
            out.push_str(&format!(
                "[diag] cache DITULIS ULANG (+{} ms) pada pantauan #{}:\n{}\n",
                t - t0,
                i + 1,
                cdp_eval(port, DUMP_JS).await.unwrap_or_else(|| String::from("(eval gagal)"))
            ));
            return Some(out);
        }
    }
    out.push_str("[diag] cache TIDAK ditulis ulang dalam ~8 detik -- refresh di tempat gagal senyap (normal saat panel tertutup).\n");
    // uji penyemaian: baca nilai limit cache saat ini lalu tulis ulang NILAI
    // YANG SAMA lewat jalur seed_usage_cache (aman) — membuktikan jalur
    // penyemaian panel bekerja di renderer hidup
    const EXTRACT_JS: &str = r#"(() => {
      let best = null;
      for (const k of Object.keys(window.localStorage || {})) {
        if (k.indexOf('zcode:usage-entitlement') !== 0) continue;
        try {
          const j = JSON.parse(window.localStorage.getItem(k));
          const lims = j && j.snapshot && j.snapshot.quota && j.snapshot.quota.limits;
          if (!Array.isArray(lims)) continue;
          const m = {};
          for (const lim of lims) {
            for (const d of (lim.usageDetails ?? [])) {
              const key = String(d.modelCode ?? '').replace(/^model:/i, '').replace(/_/g, '-').toLowerCase();
              if (!key) continue;
              m[key] = { remaining: lim.remaining ?? 0, number: lim.number ?? 0, reset: lim.nextResetTime ?? null };
            }
          }
          if (Object.keys(m).length && (!best || (j.cachedAt ?? 0) > best.cachedAt)) {
            best = { cachedAt: j.cachedAt ?? 0, seeds: m };
          }
        } catch (e) {}
      }
      return JSON.stringify(best ? best.seeds : null);
    })()"#;
    let Some(seeds) = cdp_eval(port, EXTRACT_JS).await else {
        out.push_str("[diag] uji semaian: eval gagal.\n");
        return Some(out);
    };
    if seeds == "null" {
        out.push_str("[diag] uji semaian: tidak ada cache dengan limits untuk disemai.\n");
        return Some(out);
    }
    let t1 = usage_cache_newest_at(port).await.unwrap_or(0);
    match seed_and_patch_quota(port, &seeds).await {
        Some((cache, state)) if cache > 0 || state > 0 => {
            let t2 = usage_cache_newest_at(port).await.unwrap_or(0);
            out.push_str(&format!(
                "[diag] uji semaian: OK -- cache={} state(hook)={} (cachedAt {} -> {})\n",
                cache, state, t1, t2
            ));
        }
        lain => out.push_str(&format!("[diag] uji semaian: GAGAL ({:?})\n", lain)),
    }
    Some(out)
}

/// Memicu PEMBARUAN HANYA WIDGET KUOTA (tanpa memuat ulang layar): jelajahi
/// pohon fiber React dan panggil fungsi `refresh` internal hook entitlement —
/// bentuk hasil hook yang dikenal (temuan app.asar):
///   { entitlements, enabledStartPlanProviderIds, refresh }  (hook CL, bar GLM)
///   { snapshot, loading, error, refresh }                   (hook EM)
/// Panggilan `refresh({force,silent,reason:'auth'})` adalah pola yang DIPAKAI
/// aplikasi sendiri saat identitas berubah: widget men-fetch ulang snapshot
/// lewat usageStatsService (main process membaca credentials.json TERBARU dari
/// disk) lalu memutakhirkan state-nya — percakapan & bagian layar lain
/// tidak tersentuh. Return = jumlah fungsi refresh yang dipanggil.
pub async fn refresh_usage_widgets(port: u16) -> Option<u32> {
    let v = cdp_eval(port, WALK_REFRESH_JS).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    parsed.get("n").and_then(|x| x.as_u64()).map(|h| h as u32)
}
