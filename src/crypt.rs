// crypt.rs — replika persis skema credential ZCode (AES-256-GCM + enc:v1)
// dan kripto bundle portabel (scrypt + pwe:v1) dari zcode-rotator.js
use crate::cfg;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use rand::RngCore;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

pub const CRED_PREFIX: &str = "enc:v1:";
pub const CRED_V2_PREFIX: &str = "enc:v2:";
pub const PWE_PREFIX: &str = "pwe:v1:";

pub fn is_encrypted_cred(s: &str) -> bool {
    s.starts_with(CRED_PREFIX) || s.starts_with(CRED_V2_PREFIX)
}

pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b
}

pub fn b64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn b64url_decode(s: &str) -> Result<Vec<u8>, base64::DecodeError> {
    URL_SAFE_NO_PAD.decode(s)
}

// dekoder base64 toleran seperti Buffer.from(x, 'base64'): menerima padding,
// +/ dan -_ campuran (dipakai untuk payload JWT)
pub fn b64_flex_decode(s: &str) -> Option<Vec<u8>> {
    let t: String = s
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    let padded = match t.len() % 4 {
        2 => format!("{}==", t),
        3 => format!("{}=", t),
        _ => t,
    };
    STANDARD.decode(padded.as_bytes()).ok()
}

pub fn random_hex(n_bytes: usize) -> String {
    let b = random_bytes(n_bytes);
    b.iter().map(|x| format!("{:02x}", x)).collect()
}

fn credential_secret() -> String {
    if let Ok(env_secret) = std::env::var("ZCODE_CREDENTIAL_SECRET") {
        if !env_secret.is_empty() {
            return env_secret;
        }
    }
    let username = cfg::username();
    format!(
        "zcode-credential-fallback:{}:{}:{}",
        if cfg!(windows) { "win32" } else { std::env::consts::OS },
        cfg::home(),
        username
    )
}

fn cipher_key() -> &'static [u8; 32] {
    static KEY: OnceLock<[u8; 32]> = OnceLock::new();
    KEY.get_or_init(|| {
        let mut k = [0u8; 32];
        let d = Sha256::digest(credential_secret().as_bytes());
        k.copy_from_slice(&d);
        k
    })
}

fn gcm() -> Aes256Gcm {
    Aes256Gcm::new_from_slice(cipher_key()).expect("kunci 32 byte")
}

fn key_fingerprint(key: &[u8; 32]) -> String {
    let d = Sha256::digest(key);
    let hex: String = d.iter().map(|b| format!("{:02x}", b)).collect();
    hex[..24].to_string()
}

#[cfg(windows)]
fn read_win_generic_credential(target: &str) -> Option<String> {
    #[repr(C)]
    struct CredentialW {
        flags: u32,
        cred_type: u32,
        target_name: *mut u16,
        comment: *mut u16,
        last_written: u64,
        credential_blob_size: u32,
        credential_blob: *mut u8,
        persist: u32,
        attribute_count: u32,
        attributes: *mut core::ffi::c_void,
        target_alias: *mut u16,
        user_name: *mut u16,
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn CredReadW(
            target_name: *const u16,
            cred_type: u32,
            flags: u32,
            credential: *mut *mut CredentialW,
        ) -> i32;
        fn CredFree(buffer: *mut core::ffi::c_void);
    }
    let wide: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut ptr: *mut CredentialW = std::ptr::null_mut();
        // CRED_TYPE_GENERIC = 1
        if CredReadW(wide.as_ptr(), 1, 0, &mut ptr) == 0 || ptr.is_null() {
            return None;
        }
        let cred = &*ptr;
        let len = cred.credential_blob_size as usize;
        let out = if len > 0 && !cred.credential_blob.is_null() {
            let bytes = std::slice::from_raw_parts(cred.credential_blob, len);
            let s16 = if len % 2 == 0 {
                let u16s: Vec<u16> = bytes
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                String::from_utf16(&u16s).ok()
            } else {
                None
            };
            s16.filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
                .or_else(|| String::from_utf8(bytes.to_vec()).ok())
        } else {
            None
        };
        CredFree(ptr as *mut core::ffi::c_void);
        out.map(|s| s.trim_matches('\0').trim().to_string())
    }
}

#[cfg(target_os = "linux")]
fn read_os_keyring_secret(path_hash: &str) -> Option<String> {
    // Paritas @napi-rs/keyring { linux: { store: "secret-service" } }:
    // service = "ZCode Credential Encryption", username = sha256_hex(path.resolve(credPath)).
    let out = std::process::Command::new("secret-tool")
        .args([
            "lookup",
            "service",
            "ZCode Credential Encryption",
            "username",
            path_hash,
        ])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(target_os = "macos")]
fn read_os_keyring_secret(path_hash: &str) -> Option<String> {
    let out = std::process::Command::new("security")
        .args([
            "find-generic-password",
            "-s",
            "ZCode Credential Encryption",
            "-a",
            path_hash,
            "-w",
        ])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(all(not(windows), not(target_os = "linux"), not(target_os = "macos")))]
fn read_os_keyring_secret(_path_hash: &str) -> Option<String> {
    None
}

fn v2_os_key_for_cred_path(cred_path: &str) -> Option<[u8; 32]> {
    let path_hash: String = Sha256::digest(cred_path.as_bytes())
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect();
    #[cfg(windows)]
    let b64 = {
        let target = format!("{}.ZCode Credential Encryption", path_hash);
        read_win_generic_credential(&target)?
    };
    #[cfg(not(windows))]
    let b64 = read_os_keyring_secret(&path_hash)?;
    let decoded = b64url_decode(&b64).ok()?;
    if decoded.len() != 32 {
        return None;
    }
    let mut k = [0u8; 32];
    k.copy_from_slice(&decoded);
    Some(k)
}

fn v2_env_key_for_cred_path(cred_path: &str) -> Option<[u8; 32]> {
    if let Ok(sec) = std::env::var("ZCODE_CREDENTIAL_SECRET") {
        if !sec.is_empty() {
            let mut k = [0u8; 32];
            k.copy_from_slice(&Sha256::digest(sec.as_bytes()));
            return Some(k);
        }
    }
    let file_path = std::env::var("ZCODE_CREDENTIAL_SECRET_FILE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(cred_path)
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."))
                .join("credential-secret")
        });
    let secret = std::fs::read_to_string(file_path).ok()?;
    if !(32..=4096).contains(&secret.len()) {
        return None;
    }
    let mut k = [0u8; 32];
    k.copy_from_slice(&Sha256::digest(secret.as_bytes()));
    Some(k)
}

fn v2_key_cache() -> &'static Mutex<HashMap<String, [u8; 32]>> {
    static V2: OnceLock<Mutex<HashMap<String, [u8; 32]>>> = OnceLock::new();
    V2.get_or_init(|| Mutex::new(HashMap::new()))
}

fn resolve_v2_key(source: &str, fp: &str) -> Option<[u8; 32]> {
    let cache_id = format!("{}:{}", source, fp);
    if let Some(k) = v2_key_cache().lock().unwrap().get(&cache_id).copied() {
        return Some(k);
    }
    let mut path_candidates = vec![cfg::credentials_path()];
    let default_v2 = std::path::Path::new(&cfg::zcode_data_home())
        .join(".zcode")
        .join("v2")
        .join("credentials.json")
        .to_string_lossy()
        .to_string();
    if !path_candidates.contains(&default_v2) {
        path_candidates.push(default_v2);
    }
    let home_v2 = std::path::Path::new(&cfg::home())
        .join(".zcode")
        .join("v2")
        .join("credentials.json")
        .to_string_lossy()
        .to_string();
    if !path_candidates.contains(&home_v2) {
        path_candidates.push(home_v2);
    }
    // Sertakan path hasil canonicalize (bila ada symlink pada $HOME di Linux)
    let canon: Vec<String> = path_candidates
        .iter()
        .filter_map(|p| std::fs::canonicalize(p).ok())
        .map(|p| p.to_string_lossy().to_string())
        .collect();
    for c in canon {
        if !path_candidates.contains(&c) {
            path_candidates.push(c);
        }
    }
    for p in &path_candidates {
        let key_opt = match source {
            "os" => v2_os_key_for_cred_path(p),
            "env" => v2_env_key_for_cred_path(p),
            _ => None,
        };
        if let Some(k) = key_opt {
            if key_fingerprint(&k) == fp {
                v2_key_cache().lock().unwrap().insert(cache_id, k);
                return Some(k);
            }
        }
    }
    None
}

fn decrypt_gcm_parts(sealed: &str, cipher: &Aes256Gcm) -> Result<String, String> {
    let parts: Vec<&str> = sealed.split('.').collect();
    if parts.len() != 3 {
        return Err(String::from("format kripto tidak valid"));
    }
    let iv = b64url_decode(parts[0]).map_err(|_| String::from("format kripto tidak valid"))?;
    let tag = b64url_decode(parts[1]).map_err(|_| String::from("format kripto tidak valid"))?;
    let data = b64url_decode(parts[2]).map_err(|_| String::from("format kripto tidak valid"))?;
    if iv.len() != 12 || tag.len() != 16 {
        return Err(String::from("format kripto tidak valid"));
    }
    let mut msg = data;
    msg.extend_from_slice(&tag);
    let plain = cipher
        .decrypt(Nonce::from_slice(&iv), Payload { msg: msg.as_slice(), aad: b"" })
        .map_err(|_| String::from("dekripsi gagal"))?;
    String::from_utf8(plain).map_err(|_| String::from("utf-8 tidak valid"))
}

fn decrypt_cache() -> &'static Mutex<HashMap<String, String>> {
    static C: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

// dekripsi satu nilai "enc:v1:..." atau "enc:v2:..."; nilai tanpa prefix dikembalikan apa adanya
pub fn decrypt_with_key(encoded: &str) -> Result<String, String> {
    if !is_encrypted_cred(encoded) {
        return Ok(encoded.to_string());
    }
    if let Some(cached) = decrypt_cache().lock().unwrap().get(encoded).cloned() {
        return Ok(cached);
    }
    let s = if encoded.starts_with(CRED_V2_PREFIX) {
        let rest = &encoded[CRED_V2_PREFIX.len()..];
        let segs: Vec<&str> = rest.splitn(3, ':').collect();
        if segs.len() != 3 || segs[0].is_empty() || segs[1].len() != 24 || segs[2].is_empty() {
            return Err(String::from("format kripto v2 tidak valid"));
        }
        let key = resolve_v2_key(segs[0], segs[1]).ok_or_else(|| {
            if cfg!(target_os = "linux") {
                String::from("kunci kripto v2 tidak ditemukan di Secret Service/keyring (pasang paket libsecret-tools / secret-tool atau cek ~/.zcode/v2/credential-secret)")
            } else {
                String::from("kunci kripto v2 tidak ditemukan di OS Credential Manager")
            }
        })?;
        let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| String::from("kunci v2 tidak valid"))?;
        decrypt_gcm_parts(segs[2], &cipher)?
    } else {
        let rest = &encoded[CRED_PREFIX.len()..];
        decrypt_gcm_parts(rest, &gcm())?
    };
    {
        let mut cache = decrypt_cache().lock().unwrap();
        if cache.len() > 8192 {
            cache.clear();
        }
        cache.insert(encoded.to_string(), s.clone());
    }
    Ok(s)
}

pub fn encrypt_with_key(plain: &str) -> String {
    let iv = random_bytes(12);
    let out = gcm()
        .encrypt(Nonce::from_slice(&iv), Payload { msg: plain.as_bytes(), aad: b"" })
        .expect("enkripsi tidak mungkin gagal");
    let (data, tag) = out.split_at(out.len() - 16);
    format!("{}{}.{}.{}", CRED_PREFIX, b64url(&iv), b64url(tag), b64url(data))
}

pub fn decrypt_value(encoded: &str) -> Result<String, String> {
    decrypt_with_key(encoded)
}
pub fn encrypt_value(plain: &str) -> String {
    encrypt_with_key(plain)
}

// Uji: bisakah SEMUA nilai terenkripsi snapshot ini dibaca dengan kunci PC ini?
pub fn verify_snapshot_local(cred_obj: &Map<String, Value>) -> (bool, Vec<String>) {
    let mut bad = Vec::new();
    for (k, v) in cred_obj {
        if let Value::String(s) = v {
            if !is_encrypted_cred(s) {
                continue;
            }
            if decrypt_with_key(s).is_err() {
                bad.push(k.clone());
            }
        }
    }
    (bad.is_empty(), bad)
}

// ---------- kripto bundle portabel (password opsional, kunci dari passphrase) ----------

fn bundle_key_from_pass(pass: &str, salt_b64: &str) -> Result<[u8; 32], String> {
    let salt = b64url_decode(salt_b64).map_err(|_| String::from("format bundle tidak valid (salt rusak)"))?;
    let params = scrypt::Params::new(15, 8, 1, 32).map_err(|e| e.to_string())?;
    let mut out = [0u8; 32];
    scrypt::scrypt(pass.as_bytes(), &salt, &params, &mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

pub struct Sealed {
    pub protected: bool,
    pub payload: String, // payload string (json mentah bila tak terproteksi)
    pub kdf: Option<Value>,
}

pub fn bundle_seal(json_text: &str, pass: Option<&str>) -> Sealed {
    let pass = match pass {
        Some(p) if !p.is_empty() => p,
        _ => return Sealed { protected: false, payload: json_text.to_string(), kdf: None },
    };
    let salt = b64url(&random_bytes(16));
    let iv = random_bytes(12);
    let key = bundle_key_from_pass(pass, &salt).expect("kdf");
    let c = Aes256Gcm::new_from_slice(&key).expect("kunci");
    let out = c
        .encrypt(Nonce::from_slice(&iv), Payload { msg: json_text.as_bytes(), aad: b"" })
        .expect("enkripsi");
    let (data, tag) = out.split_at(out.len() - 16);
    let payload = format!("{}{}.{}.{}", PWE_PREFIX, b64url(&iv), b64url(tag), b64url(data));
    let mut kdf = Map::new();
    kdf.insert(String::from("alg"), Value::String(String::from("scrypt")));
    kdf.insert(String::from("N"), Value::from(16384));
    kdf.insert(String::from("r"), Value::from(8));
    kdf.insert(String::from("p"), Value::from(1));
    kdf.insert(String::from("salt"), Value::String(salt));
    Sealed { protected: true, payload, kdf: Some(Value::Object(kdf)) }
}

pub fn bundle_open(payload: &str, kdf: Option<&Value>, pass: Option<&str>) -> Result<String, String> {
    if payload.starts_with(PWE_PREFIX) {
        let pass = pass.filter(|p| !p.is_empty()).ok_or_else(|| {
            String::from("file ini terproteksi password — ulangi dengan --password <password>")
        })?;
        let salt = kdf
            .and_then(|k| k.get("salt"))
            .and_then(|s| s.as_str())
            .ok_or_else(|| String::from("format bundle tidak valid (kdf hilang)"))?;
        let rest = &payload[PWE_PREFIX.len()..];
        let parts: Vec<&str> = rest.split('.').collect();
        if parts.len() != 3 {
            return Err(String::from("format bundle tidak valid"));
        }
        let iv = b64url_decode(parts[0]).map_err(|_| String::from("format bundle tidak valid"))?;
        let tag = b64url_decode(parts[1]).map_err(|_| String::from("format bundle tidak valid"))?;
        let data = b64url_decode(parts[2]).map_err(|_| String::from("format bundle tidak valid"))?;
        let key = bundle_key_from_pass(pass, salt)?;
        let c = Aes256Gcm::new_from_slice(&key).map_err(|e| e.to_string())?;
        let mut msg = data;
        msg.extend_from_slice(&tag);
        let plain = c
            .decrypt(Nonce::from_slice(&iv), Payload { msg: msg.as_slice(), aad: b"" })
            .map_err(|_| String::from("Password salah untuk file ini."))?;
        return String::from_utf8(plain).map_err(|_| String::from("utf-8 tidak valid"));
    }
    Ok(payload.to_string())
}

// ---------- JWT ----------

pub fn jwt_payload(token: &str) -> Option<Value> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() < 2 {
        return None;
    }
    let bytes = b64_flex_decode(parts[1])?;
    serde_json::from_slice(&bytes).ok()
}

// uji cepat kripto: pastikan skema round-trip identik dengan Node
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enc_roundtrip() {
        let enc = encrypt_value("halo dunia");
        assert!(enc.starts_with(CRED_PREFIX));
        assert_eq!(decrypt_with_key(&enc).unwrap(), "halo dunia");
        assert_eq!(decrypt_with_key("teks-polos").unwrap(), "teks-polos");
    }

    #[test]
    fn bundle_roundtrip() {
        let sealed = bundle_seal("{\"a\":1}", Some("rahasia"));
        assert!(sealed.protected);
        let opened = bundle_open(&sealed.payload, sealed.kdf.as_ref(), Some("rahasia")).unwrap();
        assert_eq!(opened, "{\"a\":1}");
        assert!(bundle_open(&sealed.payload, sealed.kdf.as_ref(), Some("salah")).is_err());
        let plain = bundle_seal("x", None);
        assert!(!plain.protected);
    }

    #[test]
    fn jwt_decode() {
        // header.payload.signature dari jwt.io contoh
        let p = jwt_payload("eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c");
        assert!(p.is_some());
        assert_eq!(p.unwrap().get("name").and_then(|v| v.as_str()), Some("John Doe"));
    }

    #[test]
    fn enc_v2_live_if_present() {
        let cred_path = cfg::credentials_path();
        if let Ok(raw) = std::fs::read_to_string(&cred_path) {
            if raw.contains("enc:v2:") {
                let obj: Map<String, Value> = serde_json::from_str(&raw).unwrap();
                let (ok, bad) = verify_snapshot_local(&obj);
                assert!(ok, "gagal dekrip enc:v2 live: {:?}", bad);
                let live_id = crate::store::account_identity(&obj);
                assert!(live_id.is_some(), "account_identity gagal membaca enc:v2 live");
            }
        }
    }
}
