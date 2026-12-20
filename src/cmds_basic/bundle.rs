// cmds_basic/bundle.rs — Export & import bundel akun terenkripsi antar perangkat
use super::*;

// ---------------------------------------------------------------------------
// Export / Import — pindah akun ke PC atau laptop baru
// ---------------------------------------------------------------------------

pub(super) const BUNDLE_FORMAT: &str = "zcode-rotator-portable";
pub const AKUN_CRED_MARKER: &str = "--- ZCODE-ROTATOR-CREDENTIALS-V1 ---";

/// Tentukan nama file berikutnya di `dir`: `akun.txt`, lalu `akun1.txt`,
/// `akun2.txt`, dst. bila file dengan nama yang sama sudah ada.
pub fn next_akun_txt_path(dir: &std::path::Path) -> PathBuf {
    let first = dir.join("akun.txt");
    if !first.exists() {
        return first;
    }
    let mut n = 1usize;
    loop {
        let cand = dir.join(format!("akun{}.txt", n));
        if !cand.exists() {
            return cand;
        }
        n += 1;
    }
}

/// Format isi `akun.txt`: tabel `Username` & `Password` rapi rata kolom di bagian
/// atas, diikuti blok kredensial portabel lengkap agar bisa langsung di-import
/// tanpa membuka browser lagi.
pub fn format_akun_txt(rows: &[(String, String)], bundle_json: &str) -> String {
    let col_w = rows
        .iter()
        .map(|(u, _)| u.chars().count())
        .max()
        .unwrap_or(28)
        .max(28)
        + 8;
    let mut out = String::new();
    out.push_str(&format!("{:<width$}{}\r\n", "Username", "Password", width = col_w));
    for (u, p) in rows {
        out.push_str(&format!("{:<width$}{}\r\n", u, p, width = col_w));
    }
    out.push_str("\r\n");
    out.push_str(AKUN_CRED_MARKER);
    out.push_str("\r\n");
    out.push_str(bundle_json);
    out.push_str("\r\n");
    out
}

/// Ambil potongan JSON bundle dari file `akun.txt` (setelah marker) atau file `.json` biasa.
pub fn extract_bundle_json_from_text(raw: &str) -> Option<&str> {
    if let Some(pos) = raw.find(AKUN_CRED_MARKER) {
        let after = raw[pos + AKUN_CRED_MARKER.len()..].trim();
        if !after.is_empty() {
            return Some(after);
        }
    }
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        Some(trimmed)
    } else {
        None
    }
}

/// Export daftar akun tertentu (`names`) lengkap dengan seluruh kredensial
/// terdekripsi portabel + tabel Username & Password ke `dir/akun.txt` (`akun1.txt`, ...).
/// Return `(path_terbentuk, jumlah_tersimpan, jumlah_dilewati)`.
pub fn export_accounts_to_txt_in_dir(
    names: &[String],
    dir: &std::path::Path,
) -> AResult<(PathBuf, usize, usize)> {
    if names.is_empty() {
        return Err(AppError::new("Tidak ada akun pada kategori ini untuk disimpan."));
    }
    let mut accounts: Vec<Value> = Vec::new();
    let mut table_rows: Vec<(String, String)> = Vec::new();
    let mut skipped = 0usize;

    for n in names {
        let Ok(acc) = store::load_account(n) else {
            skipped += 1;
            continue;
        };
        let (ok, _) = crypt::verify_snapshot_local(&acc.cred_obj);
        if !ok {
            skipped += 1;
            continue;
        }
        let mut enc_keys: Vec<Value> = Vec::new();
        let mut plain = Map::new();
        for (k, v) in &acc.cred_obj {
            if let Value::String(s) = v {
                if crypt::is_encrypted_cred(s) {
                    enc_keys.push(Value::String(k.clone()));
                    plain.insert(k.clone(), Value::String(crypt::decrypt_value(s).unwrap_or_default()));
                    continue;
                }
            }
            plain.insert(k.clone(), v.clone());
        }
        let id = store::account_identity(&acc.cred_obj);
        let email = id
            .as_ref()
            .and_then(|i| i.info.get("email"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| acc.meta.get("email").and_then(|v| v.as_str()).filter(|s| !s.is_empty()))
            .or_else(|| {
                acc.meta
                    .get("tmailMailbox")
                    .and_then(|t| t.get("email"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(&acc.name)
            .to_string();
        let zai_pw = acc
            .meta
            .get("zaiPassword")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let display_pw = zai_pw
            .clone()
            .or_else(|| {
                acc.meta
                    .get("tmailMailbox")
                    .and_then(|t| t.get("password"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| String::from("-"));

        table_rows.push((email.clone(), display_pw));

        let chat_sess_plain = store::load_chat_session_token(&acc.meta);
        let mut entry = Map::new();
        entry.insert(String::from("name"), Value::String(acc.name.clone()));
        entry.insert(
            String::from("displayName"),
            Value::String(
                acc.meta
                    .get("displayName")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| store::display_name(id.as_ref(), &acc.name)),
            ),
        );
        entry.insert(String::from("email"), Value::String(email));
        if let Some(ca) = acc.meta.get("capturedAt").and_then(|v| v.as_str()) {
            entry.insert(String::from("capturedAt"), Value::String(ca.to_string()));
        }
        if let Some(pw) = zai_pw {
            entry.insert(String::from("zaiPassword"), Value::String(pw));
        }
        if let Some(tm) = acc.meta.get("tmailMailbox") {
            entry.insert(String::from("tmailMailbox"), tm.clone());
        }
        if let Some(dp) = acc.meta.get("deviceProfile") {
            entry.insert(String::from("deviceProfile"), dp.clone());
        }
        if let Some(cb) = acc.meta.get("createdBy") {
            entry.insert(String::from("createdBy"), cb.clone());
        }
        if let Some(lb) = acc.meta.get("lastBalance") {
            entry.insert(String::from("lastBalance"), lb.clone());
        }
        if let Some(lba) = acc.meta.get("lastBalanceAt") {
            entry.insert(String::from("lastBalanceAt"), lba.clone());
        }
        if let Some(tok) = chat_sess_plain {
            entry.insert(String::from("chatSessionTokenPlain"), Value::String(tok));
        }
        entry.insert(String::from("encKeys"), Value::Array(enc_keys));
        entry.insert(String::from("credentials"), Value::Object(plain));
        accounts.push(Value::Object(entry));
    }

    if accounts.is_empty() {
        return Err(AppError::new(
            "Tidak ada akun yang bisa disimpan (snapshot bukan buatan PC ini).",
        ));
    }

    let bundle = json!({
        "format": BUNDLE_FORMAT,
        "version": 2,
        "protected": false,
        "createdAt": logging::ts(),
        "sourceMachine": {
            "username": cfg::username(),
            "homedir": cfg::home(),
            "platform": net::platform_str()
        },
        "accounts": accounts
    });
    let bundle_json = serde_json::to_string(&bundle)?;
    let content = format_akun_txt(&table_rows, &bundle_json);
    let _ = std::fs::create_dir_all(dir);
    let outfile = next_akun_txt_path(dir);
    store::atomic_write(&outfile, &content)?;
    Ok((outfile, accounts.len(), skipped))
}

pub struct ImportSummary {
    pub added: usize,
    pub overwritten: usize,
    pub dup: usize,
    pub imported_names: Vec<String>,
}

/// Import akun dari file `akun.txt` (hybrid Username/Password + kredensial)
/// maupun bundle `.json` portabel standar — langsung mengenkripsi ulang
/// kredensial untuk PC ini tanpa perlu membuka browser.
pub fn import_accounts_from_file(file: &std::path::Path) -> AResult<ImportSummary> {
    if !file.exists() {
        return Err(AppError::new(format!("File tidak ditemukan: {}", file.display())));
    }
    let raw = std::fs::read_to_string(file)?;
    let json_str = extract_bundle_json_from_text(&raw).ok_or_else(|| {
        AppError::new(
            "File tidak berisi data kredensial ZCode Rotator (pastikan memilih file hasil tombol Simpan).",
        )
    })?;
    let doc: Value = serde_json::from_str(json_str)
        .map_err(|_| AppError::new("Format kredensial di dalam file tidak valid atau rusak."))?;
    if doc.get("format").and_then(|v| v.as_str()) != Some(BUNDLE_FORMAT) {
        return Err(AppError::new(
            "Ini bukan file kredensial ZCode Rotator (format tidak dikenali).",
        ));
    }
    let mut inner = doc.clone();
    if doc.get("protected").and_then(|v| v.as_bool()) == Some(true) {
        let payload = doc.get("data").and_then(|v| v.as_str()).unwrap_or("");
        let kdf = doc.get("kdf");
        let p = logging::prompt("Password file export: ");
        let pass_in = (!p.is_empty()).then_some(p);
        let text = crypt::bundle_open(payload, kdf, pass_in.as_deref()).map_err(|e| {
            AppError::new(if pass_in.is_none() {
                String::from("Import dibatalkan — file terproteksi password.")
            } else {
                e
            })
        })?;
        inner = serde_json::from_str(&text).map_err(|e| AppError::new(e.to_string()))?;
    }
    let incoming = inner
        .get("accounts")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if incoming.is_empty() {
        return Err(AppError::new("File tidak berisi akun apa pun."));
    }

    let existing = store::list_account_names();
    let mut existing_fps: std::collections::HashSet<String> = std::collections::HashSet::new();
    for n in &existing {
        if let Ok(acc) = store::load_account(n) {
            if let Some(id) = store::account_identity(&acc.cred_obj) {
                existing_fps.insert(id.fingerprint);
            }
        }
    }

    let mut added = 0usize;
    let mut overwritten = 0usize;
    let mut dup = 0usize;
    let mut imported_names: Vec<String> = Vec::new();

    for a in &incoming {
        let Some(creds) = a.get("credentials").and_then(|v| v.as_object()) else { continue };
        let Some(name) = a.get("name").and_then(|v| v.as_str()) else { continue };
        let enc_keys: Vec<String> = a
            .get("encKeys")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_else(|| creds.keys().cloned().collect());
        let mut local_enc = Map::new();
        for (k, v) in creds {
            if enc_keys.contains(k) {
                if let Value::String(s) = v {
                    local_enc.insert(k.clone(), Value::String(crypt::encrypt_value(s)));
                    continue;
                }
            }
            local_enc.insert(k.clone(), v.clone());
        }
        let id = store::account_identity(&local_enc);
        if let Some(id) = &id {
            if existing_fps.contains(&id.fingerprint) {
                dup += 1;
                outln(&format!(
                    "[i] \"{}\" ({}) sudah ada di daftar — dilewati.",
                    name,
                    store::display_name(Some(id), "?")
                ));
                continue;
            }
        }
        let mut extra = Map::new();
        if let Some(ca) = a.get("capturedAt").and_then(|v| v.as_str()) {
            extra.insert(String::from("capturedAt"), Value::String(ca.to_string()));
        }
        if let Some(em) = a.get("email").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            extra.insert(String::from("email"), Value::String(em.to_string()));
        }
        if let Some(pw) = a.get("zaiPassword").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            extra.insert(String::from("zaiPassword"), Value::String(pw.to_string()));
        }
        if let Some(tm) = a.get("tmailMailbox") {
            extra.insert(String::from("tmailMailbox"), tm.clone());
        }
        if let Some(dp) = a.get("deviceProfile") {
            extra.insert(String::from("deviceProfile"), dp.clone());
        }
        if let Some(cb) = a.get("createdBy") {
            extra.insert(String::from("createdBy"), cb.clone());
        }
        if let Some(lb) = a.get("lastBalance") {
            extra.insert(String::from("lastBalance"), lb.clone());
        }
        if let Some(lba) = a.get("lastBalanceAt") {
            extra.insert(String::from("lastBalanceAt"), lba.clone());
        }
        if let Some(tok_plain) = a
            .get("chatSessionTokenPlain")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            if let Some(enc_tok) = store::encrypt_chat_session_token(tok_plain) {
                extra.insert(String::from(store::CHAT_TOKEN_META_KEY), enc_tok);
            }
        }
        extra.insert(String::from("importedAt"), Value::String(logging::ts()));
        extra.insert(String::from("source"), Value::String(String::from("import")));

        let meta = store::save_account(
            name,
            &serde_json::to_string_pretty(&Value::Object(local_enc))?,
            Some(extra),
        )?;
        let meta_name = meta.get("name").and_then(|v| v.as_str()).unwrap_or(name).to_string();
        if let Some(id) = &id {
            existing_fps.insert(id.fingerprint.clone());
        }
        imported_names.push(meta_name.clone());
        if existing.contains(&meta_name) {
            overwritten += 1;
        } else {
            added += 1;
        }
        let disp = a
            .get("email")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| meta.get("displayName").and_then(|v| v.as_str()))
            .unwrap_or(&meta_name);
        outln(&format!("[OK] Akun di-import & siap dipakai: {}", disp));
    }

    if imported_names.is_empty() && dup == 0 {
        return Err(AppError::new("Tidak ada akun yang bisa di-import dari file ini."));
    }
    Ok(ImportSummary {
        added,
        overwritten,
        dup,
        imported_names,
    })
}

pub(super) fn default_bundle_path() -> PathBuf {
    let stamp = &logging::ts().replace([':', '.'], "-")[..16];
    cfg::app_dir().join(format!("zcode-rotator-akun-{}.json", stamp))
}

pub fn cmd_export(rest: &[String]) -> AResult<()> {
    let mut outfile: Option<String> = None;
    let mut pass: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == "--password" {
            pass = rest.get(i + 1).cloned();
            i += 1;
        } else if !rest[i].starts_with("--") {
            outfile = Some(rest[i].clone());
        }
        i += 1;
    }
    let names = store::list_account_names();
    if names.is_empty() {
        return Err(AppError::new("Belum ada akun tersimpan — tidak ada yang bisa di-export."));
    }

    let mut accounts: Vec<Value> = Vec::new();
    let mut skipped = 0usize;
    for n in &names {
        let Ok(acc) = store::load_account(n) else {
            skipped += 1;
            continue;
        };
        let (ok, _) = crypt::verify_snapshot_local(&acc.cred_obj);
        if !ok {
            skipped += 1;
            outln(&format!(
                "[!] Lewati \"{}\" — snapshot ini dibuat di PC lain (tidak bisa didekrip di sini).",
                n
            ));
            continue;
        }
        let mut enc_keys: Vec<Value> = Vec::new();
        let mut plain = Map::new();
        for (k, v) in &acc.cred_obj {
            if let Value::String(s) = v {
                if crypt::is_encrypted_cred(s) {
                    enc_keys.push(Value::String(k.clone()));
                    plain.insert(k.clone(), Value::String(crypt::decrypt_value(s).unwrap_or_default()));
                    continue;
                }
            }
            plain.insert(k.clone(), v.clone());
        }
        let id = store::account_identity(&acc.cred_obj);
        accounts.push(json!({
            "name": acc.name,
            "displayName": acc.meta.get("displayName").and_then(|v| v.as_str()).map(|s| s.to_string())
                .unwrap_or_else(|| store::display_name(id.as_ref(), &acc.name)),
            "email": id.as_ref().and_then(|i| i.info.get("email")).and_then(|v| v.as_str()).map(|s| s.to_string()),
            "capturedAt": acc.meta.get("capturedAt").and_then(|v| v.as_str()).map(|s| s.to_string()),
            "encKeys": enc_keys,
            "credentials": Value::Object(plain)
        }));
    }
    if accounts.is_empty() {
        return Err(AppError::new("Tidak ada akun yang bisa di-export (semua snapshot bukan buatan PC ini)."));
    }

    let username = cfg::username();
    let bundle = json!({
        "format": BUNDLE_FORMAT,
        "version": 1,
        "createdAt": logging::ts(),
        "sourceMachine": {
            "username": username,
            "homedir": cfg::home(),
            "platform": net::platform_str()
        },
        "accounts": accounts
    });
    let sealed = crypt::bundle_seal(
        &serde_json::to_string_pretty(&bundle)?,
        pass.as_deref().filter(|p| !p.is_empty()),
    );
    let out_doc = if sealed.protected {
        json!({
            "format": BUNDLE_FORMAT,
            "version": 1,
            "protected": true,
            "kdf": sealed.kdf,
            "data": sealed.payload
        })
    } else {
        let mut o = bundle.as_object().cloned().unwrap_or_default();
        o.insert(String::from("protected"), Value::Bool(false));
        Value::Object(o)
    };
    let outfile = outfile.map(PathBuf::from).unwrap_or_else(default_bundle_path);
    store::atomic_write(&outfile, &serde_json::to_string_pretty(&out_doc)?)?;

    outln(&format!("[OK] {} akun di-export ke:", accounts.len()));
    outln(&format!("     {}", outfile.display()));
    if skipped > 0 {
        outln(&format!("     ({} akun dilewati — snapshot-nya bukan buatan PC ini)", skipped));
    }
    if sealed.protected {
        outln("[OK] File diproteksi password — import nanti wajib memasukkan password yang sama.");
    } else {
        outln("[!] PERHATIAN: file ini berisi token akun TANPA proteksi password. Siapa pun");
        outln("     yang memegang file ini bisa memakai akun Anda. Jangan disebar, dan hapus");
        outln("     setelah berhasil di-import. Untuk proteksi: zr export --password <password>");
    }
    outln("");
    outln("[i] Di PC/laptop baru: salin folder tool ini + file di atas ke PC baru");
    outln("    (ZCode harus sudah ter-install di sana), lalu jalankan: zr import <file>");
    outln("    ZCode langsung login dengan akun Anda — tanpa captcha, tanpa login ulang.");
    Ok(())
}

pub async fn cmd_import(rest: &[String]) -> AResult<()> {
    let mut file_arg: Option<String> = None;
    let mut pass: Option<String> = None;
    let mut switch_arg: Option<Value> = None; // string nama atau Bool(true)
    let mut no_restart = false;
    let mut i = 0;
    while i < rest.len() {
        let a = &rest[i];
        if a == "--password" {
            pass = rest.get(i + 1).cloned();
            i += 1;
        } else if a == "--switch" {
            match rest.get(i + 1) {
                Some(nxt) if !nxt.starts_with("--") => {
                    switch_arg = Some(Value::String(nxt.clone()));
                    i += 1;
                }
                _ => switch_arg = Some(Value::Bool(true)), // aktifkan akun pertama hasil import
            }
        } else if a == "--no-restart" {
            no_restart = true;
        } else if !a.starts_with("--") {
            file_arg = Some(a.clone());
        }
        i += 1;
    }

    // file tidak ditulis? cari bundle terbaru di folder tool ini
    let mut file: Option<PathBuf> = file_arg.clone().map(PathBuf::from);
    if file.is_none() {
        let mut cands: Vec<String> = std::fs::read_dir(cfg::app_dir())
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| {
                        let n = e.file_name().to_string_lossy().to_string();
                        if n.starts_with("zcode-rotator-akun-") && n.ends_with(".json") {
                            Some(n)
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        cands.sort();
        cands.reverse();
        if let Some(c) = cands.first() {
            file = Some(cfg::app_dir().join(c));
        }
    }
    let Some(file) = file else {
        return Err(AppError::new(
            "File bundle tidak ditemukan di folder ini. Jalankan Export dulu di PC lama, salin file-nya ke sini, lalu: zr import <file>",
        ));
    };
    if !file.exists() {
        return Err(AppError::new(format!("File tidak ditemukan: {}", file.display())));
    }

    let doc: Value = serde_json::from_str(&std::fs::read_to_string(&file)?).map_err(|e| AppError::new(e.to_string()))?;
    if doc.get("format").and_then(|v| v.as_str()) != Some(BUNDLE_FORMAT) {
        return Err(AppError::new("Ini bukan file export ZCode Rotator (format tidak dikenali)."));
    }
    let mut inner = doc.clone();
    if doc.get("protected").and_then(|v| v.as_bool()) == Some(true) {
        let payload = doc.get("data").and_then(|v| v.as_str()).unwrap_or("");
        let kdf = doc.get("kdf");
        let pass_in = pass.clone().or_else(|| {
            let p = logging::prompt("    Password file: ");
            (!p.is_empty()).then_some(p)
        });
        let text = crypt::bundle_open(payload, kdf, pass_in.as_deref()).map_err(|e| {
            AppError::new(if pass_in.is_none() {
                String::from("File terproteksi password — ulangi dengan --password <password>, atau lewat: zr import <file>.")
            } else {
                e
            })
        })?;
        inner = serde_json::from_str(&text).map_err(|e| AppError::new(e.to_string()))?;
    }
    let incoming = inner.get("accounts").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if incoming.is_empty() {
        return Err(AppError::new("Bundle tidak berisi akun."));
    }

    let existing = store::list_account_names();
    let mut existing_fps: std::collections::HashSet<String> = std::collections::HashSet::new();
    for n in &existing {
        if let Ok(acc) = store::load_account(n) {
            if let Some(id) = store::account_identity(&acc.cred_obj) {
                existing_fps.insert(id.fingerprint);
            }
        }
    }

    let mut added = 0usize;
    let mut overwritten = 0usize;
    let mut dup = 0usize;
    let mut imported_names: Vec<String> = Vec::new();
    for a in &incoming {
        let Some(creds) = a.get("credentials").and_then(|v| v.as_object()) else { continue };
        let Some(name) = a.get("name").and_then(|v| v.as_str()) else { continue };
        let enc_keys: Vec<String> = a
            .get("encKeys")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_else(|| creds.keys().cloned().collect());
        let mut local_enc = Map::new();
        for (k, v) in creds {
            if enc_keys.contains(k) {
                if let Value::String(s) = v {
                    local_enc.insert(k.clone(), Value::String(crypt::encrypt_value(s)));
                    continue;
                }
            }
            local_enc.insert(k.clone(), v.clone());
        }
        let id = store::account_identity(&local_enc);
        if let Some(id) = &id {
            if existing_fps.contains(&id.fingerprint) {
                dup += 1;
                outln(&format!(
                    "[i] \"{}\" ({}) sudah ada di PC ini — dilewati.",
                    name,
                    store::display_name(Some(id), "?")
                ));
                continue;
            }
        }
        let mut extra = Map::new();
        if let Some(ca) = a.get("capturedAt").and_then(|v| v.as_str()) {
            extra.insert(String::from("capturedAt"), Value::String(ca.to_string()));
        }
        extra.insert(String::from("importedAt"), Value::String(logging::ts()));
        extra.insert(String::from("source"), Value::String(String::from("import")));
        let meta = store::save_account(name, &serde_json::to_string_pretty(&Value::Object(local_enc))?, Some(extra))?;
        let meta_name = meta.get("name").and_then(|v| v.as_str()).unwrap_or(name).to_string();
        if let Some(id) = &id {
            existing_fps.insert(id.fingerprint.clone());
        }
        imported_names.push(meta_name.clone());
        if existing.contains(&meta_name) {
            overwritten += 1;
        } else {
            added += 1;
        }
        outln(&format!(
            "[OK] Akun di-import: \"{}\" ({})",
            meta_name,
            meta.get("displayName").and_then(|v| v.as_str()).unwrap_or("")
        ));
    }
    if imported_names.is_empty() && dup == 0 {
        return Err(AppError::new("Tidak ada akun yang bisa di-import dari bundle ini."));
    }

    let mut summary = format!("[OK] Import selesai: {} akun baru", added);
    if overwritten > 0 {
        summary.push_str(&format!(", {} diperbarui", overwritten));
    }
    if dup > 0 {
        summary.push_str(&format!(", {} sudah ada sebelumnya", dup));
    }
    summary.push('.');
    outln(&summary);

    // aktifkan: --switch <nama> / --switch (akun pertama); PC kosong -> otomatis aktifkan
    let mut target: Option<String> = None;
    match &switch_arg {
        Some(Value::String(s)) => target = Some(s.clone()),
        Some(Value::Bool(true)) => target = imported_names.first().cloned(),
        _ => {
            if existing.is_empty() && !imported_names.is_empty() {
                target = imported_names.first().cloned();
            }
        }
    }

    if let Some(target) = target {
        if !imported_names.contains(&target) {
            return Err(AppError::new(format!(
                "Akun \"{}\" tidak ada dalam bundle ini. Pilihan: {}",
                target,
                imported_names.join(", ")
            )));
        }
        outln(&format!(
            "[i] Mengaktifkan \"{}\"{} ...",
            target,
            if no_restart { "" } else { " + tutup-buka ZCode" }
        ));
        let mode = if no_restart { zproc::SwitchMode::Hot } else { zproc::SwitchMode::Restart };
        let aktif = zproc::perform_switch(&target, mode, true).await?;
        if aktif {
            outln(&format!("[OK] ZCode sekarang memakai akun \"{}\".", target));
        } else {
            outln(&format!(
                "[OK] Credentials akun \"{}\" sudah aktif di file -- ZCode akan memakainya saat dibuka.",
                target
            ));
        }
    } else if !imported_names.is_empty() {
        outln(&format!(
            "[i] Aktifkan lewat menu [1] atau: zr switch {}",
            imported_names[0]
        ));
    }
    Ok(())
}

