// hotsw/composer.rs — Switch model di UI, deteksi banner kuota & auto-continue turn
use super::*;

// ---------- pindah model di UI (GLM-5.3-Flash <-> GLM-5.4) ----------
//
// Temuan REA (app.asar 3.16.2 + 3.19.0, terverifikasi live lewat kanal debugging):
// - selector model chat = button[data-testid="chat-model-select-trigger"],
//   aria-label-nya "GLM-5.3-Flash Max" (model + level pikir terakhir) dan
//   data-model-current-value-nya "custom:account%3Azai-start-plan:GLM-5.3-Flash".
// - Di ZCode <=3.16.2: dropdownnya [role="menu"] (Radix DropdownMenu) berisi
//   [role="menuitemradio"] dengan data-testid "chat-model-select-item-...:<Model>".
// - Di ZCode >=3.19.0: dropdown diganti Radix Popover gabungan
//   [data-testid="composer-model-panel"] (role="dialog") berisi [role="listbox"]
//   dengan button[role="option"] ber-data-testid "chat-model-select-item-...:<Model>"
//   (klik item TIDAK otomatis menutup popover agar slider Effort bisa diatur).
// - Klik sintetis (pointerdown/mousedown/pointerup/mouseup/click) diterima
//   UI di kedua versi: model benar-benar berganti lewat jalur resmi aplikasi
//   (store + RPC session/setModel dijalankan aplikasinya sendiri), lalu panel
//   ditutup kembali lewat klik-luar / Escape.

/// Urutan klik sintetis pada tengah elemen yang cocok dengan selector JS.
fn js_click_element(selector_js: &str) -> String {
    format!(
        r#"(() => {{
      const el = ({sel});
      if (!el) return 'no-el';
      if (el.disabled || el.getAttribute('aria-disabled') === 'true' || el.getAttribute('data-model-option-locked') === 'true') {{
        return 'disabled';
      }}
      try {{ el.scrollIntoView({{ block: 'nearest', inline: 'nearest' }}); }} catch (_) {{}}
      const r = el.getBoundingClientRect();
      if (r.width === 0 && r.height === 0) return 'hidden';
      const o = {{ bubbles: true, cancelable: true, view: window, clientX: r.x + r.width / 2, clientY: r.y + r.height / 2 }};
      el.dispatchEvent(new PointerEvent('pointermove', {{ ...o, pointerId: 1, isPrimary: true, pointerType: 'mouse' }}));
      el.dispatchEvent(new PointerEvent('pointerdown', {{ ...o, pointerId: 1, isPrimary: true, pointerType: 'mouse', buttons: 1 }}));
      el.dispatchEvent(new MouseEvent('mousedown', o));
      el.dispatchEvent(new PointerEvent('pointerup', {{ ...o, pointerId: 1, isPrimary: true, pointerType: 'mouse' }}));
      el.dispatchEvent(new MouseEvent('mouseup', o));
      el.dispatchEvent(new MouseEvent('click', o));
      return 'clicked';
    }})()"#,
        sel = selector_js
    )
}

/// Ekspresi JS untuk mencari tombol trigger selector model yang tampak di layar.
fn js_visible_model_trigger() -> &'static str {
    r#"(() => {
      const all = [...document.querySelectorAll('[data-testid="chat-model-select-trigger"]')];
      return all.find((el) => { const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0; }) || all[0] || null;
    })()"#
}

/// Ekspresi JS untuk mencari item model `target` di dropdown/popover ZCode
/// (mendukung button[role="option"] di 3.19.0+ maupun [role="menuitemradio"] di 3.16.2).
pub(super) fn js_find_model_item(target: &str) -> String {
    let target_json = serde_json::to_string(target).unwrap_or_else(|_| String::from("\"\""));
    format!(
        r#"(() => {{
      const want = ({t}).trim().toLowerCase();
      if (!want) return null;
      const sufColon = ':' + want;
      const sufSlash = '/' + want;
      const exactTid = 'chat-model-select-item-' + want;
      const els = [...document.querySelectorAll(
        '[data-testid^="chat-model-select-item-"], [role="option"][data-testid], [role="menuitemradio"][data-testid]'
      )];
      return els.find((el) => {{
        const r = el.getBoundingClientRect();
        if (r.width === 0 && r.height === 0) return false;
        const tid = (el.getAttribute('data-testid') || '').toLowerCase();
        if (tid.endsWith(sufColon) || tid.endsWith(sufSlash) || tid === exactTid) return true;
        const titleSpan = el.querySelector('span[title]');
        if (titleSpan && (titleSpan.getAttribute('title') || '').trim().toLowerCase() === want) return true;
        return false;
      }}) || null;
    }})()"#,
        t = target_json
    )
}

/// Model dari label selector ("GLM-5.3-Flash Max" -> "GLM-5.3-Flash"): kata
/// terakhir yang merupakan level pikir dibuang bila ada.
pub fn model_of_label(label: &str) -> String {
    let mut parts: Vec<&str> = label.trim().split_whitespace().collect();
    if let Some(last) = parts.last() {
        let l = last.to_lowercase();
        if matches!(l.as_str(), "max" | "high" | "medium" | "low" | "off" | "minimal" | "none" | "xhigh") && parts.len() > 1 {
            parts.pop();
        }
    }
    parts.join(" ")
}

/// Label model yang TAMPIL di selector chat ("GLM-5.3-Flash Max"). None =
/// selector tidak ada (tidak ada chat terbuka) atau kosong.
pub async fn ui_selected_model(port: u16) -> Option<String> {
    let expr = r#"(() => {
      const all = [...document.querySelectorAll('[data-testid="chat-model-select-trigger"]')];
      const b = all.find((el) => { const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0; }) || all[0];
      if (!b) return '';
      const aria = (b.getAttribute('aria-label') || '').trim();
      if (aria) return aria;
      const cur = (b.getAttribute('data-model-current-value') || '').trim();
      if (cur) {
        const last = cur.split(':').pop() || cur;
        if (last) return last;
      }
      return (b.textContent || '').trim();
    })()"#;
    let v = cdp_eval(port, expr).await?;
    let v = v.trim().to_string();
    if v.is_empty() {
        None
    } else {
        Some(v)
    }
}

/// Cek apakah dropdown / popover pemilihan model di ZCode sedang terbuka
/// (misalnya karena pengguna sedang mengklik atau memilih provider/model).
pub async fn ui_is_model_menu_open(port: u16) -> bool {
    let expr = r#"(() => {
      const m = document.querySelector('[data-testid="composer-model-panel"], [role="menu"]');
      if (!m) return 'closed';
      const r = m.getBoundingClientRect();
      return (r.width > 10 && r.height > 10) ? 'open' : 'closed';
    })()"#;
    cdp_eval(port, expr).await.as_deref() == Some("open")
}

/// Tutup dropdown / popover model bila masih terbuka: klik-luar di titik aman
/// (mengenai backdrop / area chat di luar panel) dan fallback Escape.
/// Mengembalikan true bila panel memang sempat terbuka.
async fn ui_close_model_menu(port: u16) -> bool {
    let expr = r#"(() => {
      const sel = '[data-testid="composer-model-panel"], [role="menu"]';
      const m = document.querySelector(sel);
      if (!m) return 'already-closed';
      const r = m.getBoundingClientRect();
      const px = r.x >= 56
        ? Math.round(r.x - 48)
        : (r.right + 48 < window.innerWidth ? Math.round(r.right + 48) : 8);
      const py = Math.max(8, Math.round(r.y + 16));
      const tgt = document.elementFromPoint(px, py) || document.body;
      const o = { bubbles: true, cancelable: true, view: window, clientX: px, clientY: py };
      tgt.dispatchEvent(new PointerEvent('pointerdown', { ...o, pointerId: 1, isPrimary: true, pointerType: 'mouse', buttons: 1 }));
      tgt.dispatchEvent(new MouseEvent('mousedown', o));
      tgt.dispatchEvent(new PointerEvent('pointerup', { ...o, pointerId: 1, isPrimary: true, pointerType: 'mouse' }));
      tgt.dispatchEvent(new MouseEvent('mouseup', o));
      tgt.dispatchEvent(new MouseEvent('click', o));
      if (document.querySelector(sel)) {
        m.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', code: 'Escape', bubbles: true, cancelable: true }));
      }
      return document.querySelector(sel) ? 'still-open' : 'closed';
    })()"#;
    let res = cdp_eval(port, expr).await;
    res.as_deref() != Some("already-closed")
}

/// Ganti model di ZCode yang sedang berjalan lewat dropdown/popover model — jalur UI
/// resmi aplikasi (store + RPC session/setModel dijalankan ZCode sendiri,
/// pilihan juga tersimpan sebagai model terakhir workspace). target: nama
/// model persis, mis. "GLM-5.4" / "GLM-5.3-Flash". true = label selector
/// benar-benar berubah ke target.
pub async fn ui_switch_model(port: u16, target: &str) -> bool {
    let target_lc = target.to_lowercase();
    for _ in 0..2u32 {
        if let Some(label) = ui_selected_model(port).await {
            if model_of_label(&label).to_lowercase() == target_lc {
                let _ = ui_close_model_menu(port).await;
                return true;
            }
        }
        if ui_close_model_menu(port).await {
            tokio::time::sleep(Duration::from_millis(45)).await;
        }
        let buka = js_click_element(js_visible_model_trigger());
        if cdp_eval(port, &buka).await.as_deref() != Some("clicked") {
            tokio::time::sleep(Duration::from_millis(120)).await;
            continue;
        }
        let klik = js_click_element(&js_find_model_item(target));
        let mut item_clicked = false;
        let open_deadline = tokio::time::Instant::now() + Duration::from_millis(600);
        while tokio::time::Instant::now() < open_deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
            if cdp_eval(port, &klik).await.as_deref() == Some("clicked") {
                item_clicked = true;
                break;
            }
        }
        if !item_clicked {
            let _ = cdp_eval(port, &klik).await;
        }
        let switch_deadline = tokio::time::Instant::now() + Duration::from_millis(1200);
        while tokio::time::Instant::now() < switch_deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
            if let Some(label) = ui_selected_model(port).await {
                if model_of_label(&label).to_lowercase() == target_lc {
                    let _ = ui_close_model_menu(port).await;
                    return true;
                }
            }
        }
    }
    // menu/popover bisa tertinggal terbuka — pastikan tertutup apa pun hasilnya
    let _ = ui_close_model_menu(port).await;
    false
}

/// Input TERPERCAYA lewat satu sesi CDP: klik composer, sisipkan teks via
/// Input.insertText (setara ketikan fisik - diterima editor kaya yang
/// menolak execCommand), kirim dengan Enter terpercaya, lalu verifikasi.
/// Return keterangan hasil untuk log.
#[allow(dead_code)]
pub async fn cdp_composer_send(port: u16, text: &str) -> Option<String> {
    cdp_composer_send_ex(port, text, false).await
}

/// `paksa` = lewati guard banner (dipakai saat log CLI SUDAH membuktikan
/// turn mati, mis. `turn.failed` reason=auth_failed).
#[allow(dead_code)]
pub async fn cdp_composer_send_ex(port: u16, text: &str, paksa: bool) -> Option<String> {
    use futures_util::{SinkExt, StreamExt};
    let Some(ws_url) = find_ui_ws_url(port).await else { return None };
    let Ok(req) = ws_url.into_client_request() else { return None };
    let Ok(Ok((mut ws, _))) =
        tokio::time::timeout(Duration::from_millis(4000), tokio_tungstenite::connect_async(req)).await
    else {
        return None;
    };
    async fn rpc(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        id: u64,
        method: &str,
        params: Value,
    ) -> Option<Value> {
        ws.send(Message::Text(
            json!({"id": id, "method": method, "params": params}).to_string(),
        ))
        .await
        .ok()?;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(5000);
        while tokio::time::Instant::now() < deadline {
            match ws.next().await {
                Some(Ok(Message::Text(t))) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&t) {
                        if v.get("id").and_then(|x| x.as_u64()) == Some(id) {
                            return Some(v);
                        }
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return None,
                _ => {}
            }
        }
        None
    }
    // 1) guard + ekstrak teks user terakhir + posisi composer (satu eval)
    let expr1 = with_banner_fn(r#"(() => {
      const adaError = __zrBanner() !== '';
      const allRows = [...document.querySelectorAll('[data-testid^="v4-row-"]')];
      const rows = allRows.filter((r) => (r.className || '').includes('group/user-row'));
      const last = rows[rows.length - 1];
      if (!last && allRows.length === 0) return JSON.stringify({ ok: false, why: 'tidak ada pesan user di pane' });
      let teks = '';
      if (last) {
        const klon = last.cloneNode(true);
        for (const b of klon.querySelectorAll('button')) b.remove();
        teks = (klon.textContent || '').trim();
      }
      const ed = document.querySelector('[data-testid="v4-composer-input"]');
      if (!ed) return JSON.stringify({ ok: false, why: 'composer tidak ada' });
      const draftLen = (ed.textContent || '').trim().length;
      if (draftLen > 0) return JSON.stringify({ ok: false, why: 'composer sedang berisi draf user' });
      const r = ed.getBoundingClientRect();
      return JSON.stringify({ ok: true, adaError, jmlUserRow: rows.length, teks: teks.slice(0, 4000),
        cx: Math.round(r.x + r.width / 2), cy: Math.round(r.y + r.height / 2) });
    })()"#);
    let Some(v) = rpc(&mut ws, 1, "Runtime.evaluate", json!({"expression": expr1, "returnByValue": true})).await else {
        let _ = ws.close(None).await; return None;
    };
    let Some(g) = v
        .pointer("/result/result/value")
        .and_then(|x| x.as_str())
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
    else {
        let _ = ws.close(None).await; return None;
    };
    if g.get("ok").and_then(|x| x.as_bool()) != Some(true) {
        let kenapa = g.get("why").and_then(|x| x.as_str()).unwrap_or("?").to_string();
        let _ = ws.close(None).await;
        return Some(format!("gagal: {}", kenapa));
    }
    if !paksa && g.get("adaError").and_then(|x| x.as_bool()) != Some(true) {
        let _ = ws.close(None).await;
        return Some(String::from("lewati: tidak ada bubble error kuota di pane terbuka"));
    }
    let jml_sebelum = g.get("jmlUserRow").and_then(|x| x.as_u64()).unwrap_or(0);
    let cx = g.get("cx").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let cy = g.get("cy").and_then(|x| x.as_f64()).unwrap_or(0.0);
    // 2) klik terpercaya ke composer (menaruh caret)
    for tipe in ["mouseMoved", "mousePressed", "mouseReleased"] {
        let _ = rpc(&mut ws, 10, "Input.dispatchMouseEvent", json!({
            "type": tipe, "x": cx, "y": cy, "button": "left",
            "clickCount": if tipe == "mouseMoved" { 0 } else { 1 }
        })).await;
    }
    tokio::time::sleep(Duration::from_millis(180)).await;
    // 3) Input.insertText (terpercaya - setara ketikan)
    let _ = rpc(&mut ws, 20, "Input.insertText", json!({ "text": text })).await;
    tokio::time::sleep(Duration::from_millis(180)).await;
    // 4) verifikasi teks masuk composer
    let _ = rpc(&mut ws, 30, "Runtime.evaluate", json!({
        "expression": r#"(() => { const ed = document.querySelector('[data-testid="v4-composer-input"]'); return JSON.stringify({ panjang: (ed && ed.textContent || '').trim().length }); })()"#,
        "returnByValue": true })).await;
    // 5) Enter terpercaya
    for (id, tipe, txt) in [(40u64, "rawKeyDown", "\r"), (41, "keyUp", "")] {
        let _ = rpc(&mut ws, id, "Input.dispatchKeyEvent", json!({
            "type": tipe, "modifiers": 0, "windowsVirtualKeyCode": 13,
            "code": "Enter", "key": "Enter", "text": txt
        })).await;
    }
    tokio::time::sleep(Duration::from_millis(900)).await;
    // 6) verifikasi akhir: composer kosong (pesan berhasil disubmit)
    let Some(v2) = rpc(&mut ws, 50, "Runtime.evaluate", json!({
        "expression": r#"(() => { const ed = document.querySelector('[data-testid="v4-composer-input"]'); const kosong = !ed || (ed.textContent || '').trim().length === 0; const rows = [...document.querySelectorAll('[data-testid^="v4-row-"]')].filter((r) => (r.className || '').includes('group/user-row')).length; const masihBanner = /Start Plan quota has been used up|exceed quota limit|Provider authentication failed/i.test((document.body && document.body.innerText) || ''); return JSON.stringify({ kosong, rows, masihBanner }); })()"#,
        "returnByValue": true })).await else {
        let _ = ws.close(None).await; return None;
    };
    let _ = ws.close(None).await;
    let ok_akhir = v2
        .pointer("/result/result/value")
        .and_then(|x| x.as_str())
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .map(|v| {
            let kosong = v.get("kosong").and_then(|x| x.as_bool()).unwrap_or(false);
            let rows_naik = v.get("rows").and_then(|x| x.as_u64()).unwrap_or(0) > jml_sebelum;
            let banner_hilang = !v.get("masihBanner").and_then(|x| x.as_bool()).unwrap_or(true);
            kosong && (rows_naik || banner_hilang || jml_sebelum > 0)
        })
        .unwrap_or(false);
    Some(if ok_akhir {
        String::from("ok (percakapan dilanjutkan otomatis via composer)")
    } else {
        String::from("gagal: composer tidak terkirim (insertText/Enter ditolak)")
    })
}

/// Upaya terbaik MELANJUTKAN turn yang mati karena kuota: cari tombol
/// retry/regenerate yang terlihat di percakapan dan klik yang terakhir
/// (klik sintetis sama dengan yang diterima dropdown model). true = tombol
/// ditemukan & diklik; false = tidak ada affordance yang dikenal (UI ZCode
/// 3.16.2 tidak menampilkan tombol retry setelah kegagalan kuota — pemanggil
/// harus memberi panduan "kirim ulang pesan terakhir").
pub async fn klik_lanjutkan_turn(port: u16) -> Option<bool> {
    let expr = r#"(() => {
      const cocok = (s) => /^(retry|regenerate|regenerate response|try again|coba lagi|ulangi)$/i.test((s || '').trim());
      let target = null;
      for (const el of document.querySelectorAll('button, [role="button"]')) {
        const aria = (el.getAttribute('aria-label') || '').trim();
        const tid = el.getAttribute('data-testid') || '';
        if (cocok(aria) || /retry|regenerate/i.test(tid)) { target = el; } // ambil yang TERAKHIR
      }
      if (!target) return JSON.stringify({ klik: 0 });
      const r = target.getBoundingClientRect();
      if (r.width === 0 && r.height === 0) return JSON.stringify({ klik: 0 });
      const o = { bubbles: true, cancelable: true, view: window, clientX: r.x + r.width / 2, clientY: r.y + r.height / 2 };
      target.dispatchEvent(new PointerEvent('pointermove', { ...o, pointerId: 1, isPrimary: true, pointerType: 'mouse' }));
      target.dispatchEvent(new PointerEvent('pointerdown', { ...o, pointerId: 1, isPrimary: true, pointerType: 'mouse', buttons: 1 }));
      target.dispatchEvent(new MouseEvent('mousedown', o));
      target.dispatchEvent(new PointerEvent('pointerup', { ...o, pointerId: 1, isPrimary: true, pointerType: 'mouse' }));
      target.dispatchEvent(new MouseEvent('mouseup', o));
      target.dispatchEvent(new MouseEvent('click', o));
      return JSON.stringify({ klik: 1, aria: target.getAttribute('aria-label'), tid: target.getAttribute('data-testid') });
    })()"#;
    let v = cdp_eval(port, expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    parsed.get("klik").and_then(|x| x.as_u64()).map(|k| k > 0)
}

/// Kirim tombol keyboard TERPERCAYA lewat CDP Input domain (setara keyboard
#[allow(dead_code)]
async fn cdp_input_key(port: u16, key: &str) -> bool {
    use futures_util::{SinkExt, StreamExt};
    let Some(ws_url) = find_ui_ws_url(port).await else { return false };
    let Ok(req) = ws_url.into_client_request() else { return false };
    let Ok(Ok((mut ws, _))) =
        tokio::time::timeout(Duration::from_millis(4000), tokio_tungstenite::connect_async(req)).await
    else {
        return false;
    };
    let (vk, code, text): (i64, &str, &str) = match key {
        "Enter" => (13, "Enter", "\r"),
        "Escape" => (27, "Escape", ""),
        _ => return false,
    };
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_millis() as u64 + 7)
        .unwrap_or(7);
    let kirim = |tipe: &str, tambahan: serde_json::Value| -> String {
        let mut p = json!({
            "type": tipe,
            "modifiers": 0,
            "windowsVirtualKeyCode": vk,
            "code": code,
            "key": key,
        });
        if let Value::Object(map) = &mut p {
            for (k, v) in tambahan.as_object().unwrap_or(&serde_json::Map::new()) {
                map.insert(k.clone(), v.clone());
            }
        }
        json!({"id": id, "method": "Input.dispatchKeyEvent", "params": p}).to_string()
    };
    let _ = ws.send(Message::Text(kirim(
        "keyDown",
        json!({ "text": text, "unmodifiedText": text, "autoRepeat": false, "location": 0 }),
    )))
    .await;
    let _ = ws.send(Message::Text(kirim("keyUp", json!({})))).await;
    // baca dua ack (abaikan isinya; cukup pastikan koneksi hidup)
    let _ = tokio::time::timeout(Duration::from_millis(2500), async {
        while let Some(ev) = ws.next().await {
            match ev {
                Ok(Message::Text(_)) => {}
                Ok(Message::Close(_)) | Err(_) => break,
                _ => {}
            }
        }
    })
    .await;
    let _ = ws.close(None).await;
    true
}

/// Fungsi JS bersama: deteksi banner error yang MEMATIKAN turn di pane ZCode.
/// Return '' | 'quota' | 'auth'. Banner auth ("Provider authentication
/// failed", HTTP 401) dicek ketat: teks di dalam bubble chat / blok kode /
/// composer TIDAK dihitung, supaya isi percakapan tidak memicu auto-continue.
pub const ZR_BANNER_FN: &str = r#"const __zrBanner = () => {
  const body = document.body; if (!body) return '';
  const t = body.innerText || '';
  const reQ = /Start Plan quota has been used up|exceed quota limit|insufficient_quota|blocked due to unusual activity|quota.*exhausted/i;
  const reA = /Provider authentication failed|reason=auth_failed/i;
  if (reQ.test(t)) return 'quota';
  if (!reA.test(t)) return '';
  const w = document.createTreeWalker(body, NodeFilter.SHOW_TEXT);
  let n;
  while ((n = w.nextNode())) {
    if (!reA.test(n.nodeValue || '')) continue;
    const el = n.parentElement;
    if (!el || el.closest('[data-testid^="v4-row-"], [data-testid="v4-composer-input"], pre, code')) continue;
    return 'auth';
  }
  return '';
};"#;

/// Jenis banner error yang sedang tampil: "" | "quota" | "auth".
pub async fn jenis_banner_ui(port: u16) -> String {
    cdp_eval(port, &with_banner_fn("(() => __zrBanner())()"))
        .await
        .map(|s| s.trim().trim_matches('"').to_string())
        .unwrap_or_default()
}

/// Bungkus ekspresi CDP agar `__zrBanner()` tersedia — dalam BLOK supaya
/// eval berulang tidak bentrok deklarasi `const` di scope global.
fn with_banner_fn(expr: &str) -> String {
    format!("{{ {}\n{} }}", ZR_BANNER_FN, expr)
}

/// Deteksi cepat apakah banner habis kuota ("Your Start Plan quota has been used up")
/// ATAU banner "Provider authentication failed" sedang tampil di pane ZCode Desktop.
#[allow(dead_code)]
pub async fn ada_banner_kuota_ui(port: u16) -> bool {
    !jenis_banner_ui(port).await.is_empty()
}

/// LANJUTKAN turn yang mati karena kuota — satu-satunya jalur: klik tombol
/// retry/regenerate bila UI menyediakan. TIDAK pernah mengetik apa pun ke
/// composer: dulu bila tombol tidak ada fungsi ini mengirim "Lanjutkan" (atau
/// pesan user terakhir) + Enter via input terpercaya, dan itu mengirim pesan
/// hantu ke panel yang sedang terbuka — ditiadakan atas permintaan pengguna.
/// Guard: hanya jalan bila bubble error kuota memang ada di pane terbuka.
/// Return keterangan hasil untuk log.
pub async fn lanjutkan_turn(port: u16) -> String {
    lanjutkan_turn_ex(port, false).await
}

/// Seperti [`lanjutkan_turn`]; `paksa` = turn terbukti mati dari log (guard
/// banner dilewati, guard draf composer tetap berlaku).
pub async fn lanjutkan_turn_ex(port: u16, paksa: bool) -> String {
    // ---- 1) guard: bubble error kuota harus ada di pane terbuka + teks user
    let expr_guard = with_banner_fn(r#"(() => {
      const adaError = __zrBanner() !== '';
      const rows = [...document.querySelectorAll('[data-testid^="v4-row-"]')];
      let lastUserIdx = -1;
      for (let i = rows.length - 1; i >= 0; i--) {
        if ((rows[i].className || '').includes('group/user-row')) {
          lastUserIdx = i;
          break;
        }
      }
      if (lastUserIdx < 0 && rows.length === 0) return JSON.stringify({ ok: false, why: 'tidak ada pesan user di pane' });
      const last = lastUserIdx >= 0 ? rows[lastUserIdx] : null;
      const adaAsistenSetelah = lastUserIdx < 0 ? true : (lastUserIdx < rows.length - 1);
      let teks = '';
      if (last) {
        const klon = last.cloneNode(true);
        for (const b of klon.querySelectorAll('button')) b.remove();
        teks = (klon.textContent || '').trim();
      }
      let adaRetry = false;
      for (const el of document.querySelectorAll('button, [role="button"]')) {
        const aria = (el.getAttribute('aria-label') || '').trim();
        const tid = el.getAttribute('data-testid') || '';
        if (/^(retry|regenerate|try again|coba lagi|ulangi)$/i.test(aria) || /retry|regenerate/i.test(tid)) { adaRetry = true; break; }
      }
      return JSON.stringify({ ok: true, adaError, adaRetry, adaAsistenSetelah, teks: teks.slice(0, 4000) });
    })()"#);
    let Some(v) = cdp_eval(port, &expr_guard).await else {
        return String::from("gagal: eval guard");
    };
    let Ok(g) = serde_json::from_str::<Value>(&v) else {
        return String::from("gagal: parse guard");
    };
    if g.get("ok").and_then(|x| x.as_bool()) != Some(true) {
        let why = g.get("why").and_then(|x| x.as_str()).unwrap_or("?");
        return format!("gagal: {}", why);
    }
    if !paksa && g.get("adaError").and_then(|x| x.as_bool()) != Some(true) {
        return String::from("lewati: tidak ada bubble error kuota di pane terbuka");
    }
    // ---- 2) tombol retry resmi bila UI menyediakan ----
    if g.get("adaRetry").and_then(|x| x.as_bool()) == Some(true) {
        if let Some(true) = klik_lanjutkan_turn(port).await {
            return String::from("ok (tombol retry UI diklik)");
        }
    }
    // ---- 3) tanpa tombol retry -> berhenti. Jalur lama mengetik "Lanjutkan"
    // (atau pesan user terakhir) ke composer + Enter; itu mengirim pesan hantu
    // ke panel terbuka dan ditiadakan.
    String::from("lewati: tidak ada tombol retry di panel terbuka")
}
/// Mode uji resurrection: laporkan APA yang akan dilakukan tanpa mengirim.
pub async fn lanjutkan_turn_uji(port: u16) -> String {
    let expr = r#"(() => {
      const adaError = /Start Plan quota has been used up/i.test(document.body.innerText || '');
      const rows = [...document.querySelectorAll('[data-testid^="v4-row-"]')];
      const userRows = rows.filter((r) => (r.className || '').includes('group/user-row'));
      const last = userRows[userRows.length - 1];
      let adaRetry = false;
      for (const el of document.querySelectorAll('button, [role="button"]')) {
        const aria = (el.getAttribute('aria-label') || '').trim();
        const tid = el.getAttribute('data-testid') || '';
        if (/^(retry|regenerate|try again|coba lagi|ulangi)$/i.test(aria) || /retry|regenerate/i.test(tid)) { adaRetry = true; break; }
      }
      let teks = '';
      if (last) {
        const klon = last.cloneNode(true);
        for (const b of klon.querySelectorAll('button')) b.remove();
        teks = (klon.textContent || '').trim();
      }
      const ed = document.querySelector('[data-testid="v4-composer-input"]');
      return JSON.stringify({
        paneSesi: [...document.querySelectorAll('[data-session-id]')].map((e) => e.getAttribute('data-session-id')).slice(0, 3),
        adaError, adaRetry,
        jmlUserRow: userRows.length,
        teksPanjang: teks.length,
        teksDepan: teks.slice(0, 60),
        composerKosong: !ed || (ed.textContent || '').trim().length === 0,
      });
    })()"#;
    let Some(v) = cdp_eval(port, expr).await else {
        return String::from("gagal: eval");
    };
    format!("hasil uji: {}", v)
}

pub const WALK_REFRESH_JS: &str = r#"(() => {
  const cocok = (o) => o && typeof o === 'object' && typeof o.refresh === 'function' && (
    (o.entitlements && ('enabledStartPlanProviderIds' in o)) ||
    (('snapshot' in o) && ('loading' in o) && ('error' in o)));
  let rootFiber = null;
  for (const el of [document.body.firstElementChild, document.body]) {
    if (!el) continue;
    for (const k of Object.keys(el)) {
      if (k.startsWith('__reactContainer$') || k.startsWith('__reactFiber$')) { rootFiber = el[k]; break; }
    }
    if (rootFiber) break;
  }
  if (!rootFiber) return JSON.stringify({ n: 0, why: 'root' });
  if (rootFiber.stateNode && rootFiber.stateNode.current) rootFiber = rootFiber.stateNode.current;
  let g = 0;
  while (rootFiber.return && g++ < 500) rootFiber = rootFiber.return;
  const seen = new Set();
  const stack = [rootFiber];
  const dilakukan = new Set();
  let n = 0;
  let jaga = 0;
  while (stack.length && jaga++ < 300000) {
    const f = stack.pop();
    if (!f || seen.has(f)) continue;
    seen.add(f);
    let h = f.memoizedState;
    let g2 = 0;
    while (h && g2++ < 300) {
      const s = h.memoizedState;
      if (cocok(s) && !dilakukan.has(s.refresh)) {
        dilakukan.add(s.refresh);
        try { s.refresh({ force: true, silent: true, reason: 'auth' }); n++; } catch (e) {}
      }
      h = h.next;
    }
    if (f.child) stack.push(f.child);
    if (f.sibling) stack.push(f.sibling);
  }
  return JSON.stringify({ n: n });
})()"#;

/// PASANG pengamat panel kuota di renderer (idempoten): saat panel/popover
/// DIBUKA, state hook kuota yang baru termount ditimpa dengan snapshot dari
/// cache localStorage (yang disemai data akun baru saat switch) — panel
/// selalu menampilkan akun aktif tanpa reload layar. Pengamat berhenti
/// sendiri setelah 5 menit dan dibatasi 4 pemicu; dipasang ulang tiap switch.
#[allow(dead_code)]
pub async fn arm_quota_auto_refresh(port: u16) -> Option<bool> {
    let expr = r#"(() => {
      const patchDariCache = () => {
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
        if (!best) return 0;
        let rootFiber = null;
        for (const el of [document.body.firstElementChild, document.body]) {
          if (!el) continue;
          for (const k of Object.keys(el)) {
            if (k.startsWith('__reactContainer$') || k.startsWith('__reactFiber$')) { rootFiber = el[k]; break; }
          }
          if (rootFiber) break;
        }
        if (!rootFiber) return 0;
        if (rootFiber.stateNode && rootFiber.stateNode.current) rootFiber = rootFiber.stateNode.current;
        let g = 0;
        while (rootFiber.return && g++ < 500) rootFiber = rootFiber.return;
        const seen = new Set();
        const stack = [rootFiber];
        let n = 0, jaga = 0;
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
              try {
                const snap = JSON.parse(JSON.stringify(best.snapshot));
                snap.generatedAt = Date.now();
                h.queue.dispatch({ snapshot: snap, loading: false, error: null });
                n++;
              } catch (e) {}
            }
            h = h.next;
          }
          if (f.child) stack.push(f.child);
          if (f.sibling) stack.push(f.sibling);
        }
        return n;
      };
      try { if (window.__zrQuotaARM && window.__zrQuotaARM.disarm) window.__zrQuotaARM.disarm(); } catch (e) {}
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
      window.__zrQuotaARM = { disarm: () => { clearTimeout(stop); try { if (tunda) clearTimeout(tunda); mo.disconnect(); } catch (e) {} window.__zrQuotaARM = null; } };
      let langsung = 0;
      try { langsung = patchDariCache(); } catch (e) {}
      return JSON.stringify({ ok: true, langsung });
    })()"#;
    let v = cdp_eval(port, expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    parsed.get("ok").and_then(|x| x.as_bool())
}

