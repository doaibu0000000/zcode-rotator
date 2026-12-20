# ZCode Rotator (`zr.exe`) — Panduan Arsitektur, API & Diagnosa untuk Agent

Aplikasi **Windows native (Rust)** tunggal (`zr.exe`) untuk mengelola akun ZCode/Z.ai, pembuatan akun otomatis, aktivasi Start Plan, hot-switch akun tanpa tutup-buka ZCode, dan rotasi kuota otomatis.

Dokumen ini dirancang sebagai **peta cepat untuk AI agent & developer** agar dapat langsung menemukan akar masalah, endpoint, header, skema token, dan cara build ulang tanpa harus membaca seluruh 23 file di `src/`.

---

## 1. Struktur Folder (Windows-Only, Ringan)

```text
ZCode Rotator/
├── zr.exe                # Binary utama Windows (GUI-subsystem, ikon tertanam)
├── zcode.ico             # Ikon jendela console & shortcut Desktop
├── config.json           # Konfigurasi runtime (autoRotate, model, ambang, dll.)
├── proxy.json            # Daftar proxy Webshare (khusus menu [4] zr buat)
├── data/                 # Store lokal milik folder ini (JANGAN hapus .migrated!)
│   ├── .migrated         # Penanda migrasi 1x dari %USERPROFILE%\.zcode-rotator
│   ├── accounts/<nama>/  # Snapshot per akun: credentials.json + meta.json
│   ├── backups/          # Cadangan credentials.json sebelum switch (maks 30)
│   ├── logs/             # rotator-YYYY-MM-DD.log + rotasi.jsonl
│   ├── state.json        # Akun aktif, riwayat rotasi, lastSignupIp, domain blokir
│   ├── zr-hook.cjs       # Hook failover & sanitasi v6 yang disuntik ke ZCode host
│   ├── active-token.json # Token aktif pasca-switch (dibaca zr-hook.cjs)
│   ├── spare-token.txt   # Token cadangan utama 0ms failover
│   ├── spare-pool.json   # Kolam token cadangan untuk zr-hook.cjs
│   └── proxy-usage.json  # Jejak cooldown 24 jam proxy Webshare
├── src/                  # Source code Rust (24 modul, termasuk src/gui.rs)
├── ui/                   # Antarmuka desktop modern Slint (.slint + assets/zcode.png)
├── zr-net/               # Crate HTTP client lokal (hyper 1.x + rustls + DoH/proxy)
├── Cargo.toml / Cargo.lock / build.rs / .cargo/config.toml
└── README.md             # Dokumen ini
```

> **Kritis:** Jangan hapus `data\.migrated`. Jika hilang, `cfg::migrate_store_once()` akan menyalin ulang seluruh isi lama dari `%USERPROFILE%\.zcode-rotator` (termasuk puluhan log lama) saat `zr.exe` dibuka.

### Lokasi File Aplikasi ZCode di Windows
- **Executable:** `%LOCALAPPDATA%\Programs\ZCode\ZCode.exe` (resolved oleh `zproc::resolve_zcode_exe()`)
- **Bundle UI/Host:** `%LOCALAPPDATA%\Programs\ZCode\resources\app.asar`
- **Host CLI (target hook):** `%LOCALAPPDATA%\Programs\ZCode\resources\glm\zcode.cjs`
- **Data Live ZCode:** `%USERPROFILE%\.zcode\v2\` (rantai env: `ZCODE_DESKTOP_HOME_DIR → HOME → USERPROFILE`):
  - `credentials.json` — kredensial aktif yang dibaca ZCode per-request (tanpa cache memori)
  - `logs\*.log` — log resmi ZCode (`restoreCachedSession`, balance, error model)
  - `provider_config.json` & `setting.json` — bootstrap provider `zai`
  - `telemetry-state.json` & `onboarding-record.json` — identitas device lokal (`deviceMid`)

---

## 2. Peta Modul `src/` (Langsung ke File Target)

| File | Fokus Utama | Simbol / Fungsi Penting |
|---|---|---|
| `src/main.rs` | Entry GUI Slint & CLI, dispatch subcommand, `#![windows_subsystem = "windows"]` | `main()`, `run()`, `finish()`, `HELP_TEMPLATE` |
| `src/gui.rs` | Controller aplikasi desktop Slint + Rust (6 tab, modal, toast, live log, prompt hook) | `run_desktop()`, `AppWindow` |
| `src/menu.rs` | Menu interaktif console klasik (`zr cli` / `zr menu-cli`), kontrol rotasi | `cmd_menu()`, `draw_menu()` |
| `src/cfg.rs` | Load `config.json` (tahan BOM), path `data/`, migrasi 1x | `cfg()`, `store_dir()`, `accounts_dir()`, `zcode_data_home()`, `migrate_store_once()` |
| `src/net.rs` | HTTP client (`zr-net`), **deteksi otomatis `app_version`**, header billing, DoH pinning, proxy relay, `netcek` | `zcode_app_version()`, `zcode_balance_url()`, `ZCODE_APP_VERSION_FALLBACK`, `balance_headers_spec_with_mid()`, `fetch_account_balance_*()`, `smart_fetch()` |
| `src/flows.rs` | OAuth CLI (`zcode.z.ai`), Auth API (`chat.z.ai`), tukar token bisnis (`api.z.ai`), API `tmail.pk` | `signup_with_captcha()`, `signin_with_captcha()`, `verify_signup_email()`, `finish_signup_with_token()`, `init_cli_flow()`, `build_credentials_from_oauth()`, `exchange_business_token()`, `refresh_account_session_ext()`, `tmail_*()` |
| `src/cmds_buat.rs` | Buat akun otomatis (menu [4], paralel hingga 5 slot IP manual / proxy), cek status Start Plan | `cmd_buat()`, `signup_phase()`, `finalize_phase()`, `baris_status_plan()`, `blocked_mail_domains()` |
| `src/cmds_klaim.rs` | Klaim Start Plan via API + Aliyun captcha window lokal + background watcher | `fetch_zcode_client_configs()`, `fetch_claim_preview_with_mid()`, `claim_plan_via_api_with_mid()`, `spawn_claim_watcher()`, `captcha_window` |
| `src/cmds_basic.rs` | `capture`, `hapus`, `list`, `switch`, `export`, `import`, `diag` | `cmd_list()`, `cmd_switch()`, `cmd_export()`, `cmd_import()` |
| `src/cmds_login.rs` | `login` terbantu (CDP), `add`, `addmail`, `refresh` | `cmd_login()`, `cmd_refresh()`, `cmd_add_mail()` |
| `src/cmds_referral.rs` | Referral bind-code, `--daftar`, `--status`, scene captcha auth | `CHAT_CAPTCHA_SCENE` (`36qgs6xb`), `cmd_referral()`, `post_claim_onboarding()` |
| `src/cmds_proxy.rs` | Pool proxy Webshare (`proxy.json`), cooldown 24 jam (`proxy-usage.json`) | `load_pool()`, `pick_ready_from()`, `mark_proxy_used()` |
| `src/device.rs` | Fingerprint per akun (UA, GPU, layar, font cloak, `deviceMid` UUID v4) | `DeviceProfile`, `ensure_for_account()`, `scope_device()`, `zcode_session_headers()` |
| `src/crypt.rs` | Enkripsi `enc:v1:` / `enc:v2:` (identik ZCode) & bundle portabel `pwe:v1:` | `encrypt_value()`, `decrypt_value()`, `b64_flex_decode()` |
| `src/store.rs` | CRUD snapshot akun, urutan kuota 3-grup, atomic write, `login.lock` | `list_account_names()`, `load_account()`, `save_account_meta()`, `sync_snapshot_with_live()` |
| `src/hosthook.rs` | Injeksi `zr-hook.cjs` v6 ke `resources/glm/zcode.cjs` (0ms in-flight failover + sanitasi `tool_result` image anti-`[1210]`) | `HOOK_CJS`, `HOOK_VERSION`, `pasang_ke_zcode_cjs()`, `pastikan_file()` |
| `src/hotsw.rs` | Hot-switch via CDP (tanpa restart ZCode): suntik profil React, patch kuota, kunci model, auto-continue | `discover_debug_port()`, `fast_apply_account_ui()`, `seed_and_patch_quota()`, `ui_switch_model()`, `pasang_failover_host()` |
| `src/rotasi.rs` | Watcher rotasi otomatis per model (`GLM-5.4` / `GLM-5.3-Flash`) & pemeliharaan `spare-pool.json` | `start()`, `matikan()`, `urutan_kandidat()`, `cmd_verif()` |
| `src/taillog.rs` | Parse JSON `billing/balance` → bucket kuota & baca log live ZCode | `balance_from_object()`, `meta_patch_balance()`, `read_log_appends()` |
| `src/zproc.rs` | Manajemen proses ZCode, switch (`WriteOnly`/`Hot`/`Restart`), `aktifasi` ala PC baru, daemon | `resolve_zcode_exe()`, `perform_switch()`, `activate_like_new_pc()`, `start_zcode()` |
| `src/browser.rs` | Peluncur Chrome/Edge CDP untuk login/captcha + watchdog cleanup | `LoginBrowser`, `clean_stale_login_profiles()` |
| `src/winutil.rs` | Win32 console VT, alokasi console GUI-subsystem, ikon `zcode.ico`, shortcut `.lnk`, non-elevated launch | `bootstrap_console()`, `install_desktop_shortcut()`, `enable_vt_stdout()` |
| `src/logging.rs` | Logger harian `data/logs/rotator-YYYY-MM-DD.log`, `STEP` breadcrumbs | `log_info_quiet()`, `log_step()`, `append_exit_line()` |
| `src/sysproxy.rs` | Pembersih sekali jalan sisa proxy sistem WinINET versi lama | `cleanup_stale_sysproxy()` |

---

## 3. Katalog Lengkap API & Header

### 3.1 ZCode API (`https://zcode.z.ai`)

| Method & Endpoint | Pemanggil | Fungsi & Catatan Kritis |
|---|---|---|
| `GET /api/v1/zcode-plan/billing/balance?app_version={ver}` | `net.rs`, `cmds_klaim.rs`, `flows.rs`, `cmds_basic.rs`, `cmds_buat.rs` | Ambil kuota (`data.plans[]`, `data.balances[]`). **PENTING:** Panggilan pertama akun dengan `app_version` terbaru **sekaligus memicu auto-grant Start Plan** di server! |
| `GET /api/v1/zcode-plan/billing/preview?app_version={ver}&platform=win32-x64` | `cmds_klaim.rs` | Daftar plan yang bisa diklaim manual (`data.plans[]`). |
| `POST /api/v1/zcode-plan/billing/claim` | `cmds_klaim.rs` | Klaim manual plan. Body: `{"plan_id": "..."}`. Wajib header `X-Aliyun-Captcha-Verify-Param` (+ `X-Aliyun-Captcha-Verify-Region`). |
| `GET /api/v1/client/configs?app_version={ver}&platform=win32-x64` | `cmds_klaim.rs` | Konfigurasi client server-driven: `data.configs.captcha` (`sceneId`, `prefix`, `region`), `startPlanPreview`, `forceUpdate`. |
| `POST /api/v1/oauth/cli/init` | `flows.rs` | Inisiasi OAuth CLI. Body: `{"provider":"zai"}`. Return `flow_id`, `poll_token`, `authorize_url`. |
| `GET /api/v1/oauth/cli/poll/{flow_id}` | `flows.rs` | Polling hasil OAuth CLI. Return `data.token` (`zcodejwttoken`), `data.zai.access_token`, `data.user`. |
| `GET /api/v1/incentive/referral/inviter-info?invite_code={code}` | `cmds_referral.rs` | Validasi kode referral publik. |
| `GET /api/v1/incentive/referral/summary` | `cmds_referral.rs` | Status tugas onboarding referral akun. |
| `POST /zcode-api/incentive/referral/bind-code` | `cmds_referral.rs` | Bind kode referral (wajib `X-Aliyun-Captcha-Verify-Param`). |

#### Header Wajib ZCode Billing (`balance_headers_spec_with_mid` di `src/net.rs`)
Seluruh panggilan billing ZCode meniru `buildZCodeSourceHeadersFromContext` dari `zcode.cjs`:
```http
User-Agent: ZCode/{ver}
HTTP-Referer: https://zcode.z.ai
X-Title: Z Code@electron
X-ZCode-App-Version: {ver}
X-ZCode-Agent: glm
X-Platform: win32-x64
X-Release-Channel: stable
X-Client-Language: id-ID
X-Client-Timezone: Asia/Jakarta
X-Os-Category: windows
X-Os-Version: <OS release>
Accept: application/json
X-Device-Mid: <UUID v4 milik akun, TIDAK BOLEH KOSONG>
Authorization: Bearer <zcodejwttoken>
```

#### Mekanisme Auto-Detect `app_version` (`src/net.rs`)
Server `zcode.z.ai` secara berkala menaikkan ambang minimal `app_version` untuk auto-grant Start Plan (histori terukur: `3.16.0 → 3.16.3` pada 2026-10-26, `3.16.3 → 3.17.1` pada 2026-11-05, `3.17.1 → 3.18.2` pada 2026-11-21).
`net::zcode_app_version()` menyelesaikan versi secara dinamis dengan prioritas:
1. Env `ZCODE_APP_VERSION` (jika valid `X.Y.Z` — untuk uji/override manual).
2. PE version resource `ZCode.exe` via Win32 `version.dll` (`GetFileVersionInfoW` + `VerQueryValueW`, `kind = "raw-dylib"`).
3. Fallback baca root `package.json` di `resources/app.asar` (scanner depth-2 tanpa parse DOM penuh).
4. Ambil `max(terdeteksi, ZCODE_APP_VERSION_FALLBACK)` (saat ini `"4.0.0"`).
5. Cache 30 detik + cek `mtime` `ZCode.exe` (jika ZCode auto-update saat `zr` berjalan, versi ikut naik otomatis dan tercatat 1x di `data\logs\rotator-*.log`).

---

### 3.2 Auth & Model API (`chat.z.ai` & `api.z.ai`)

| Method & Endpoint | Pemanggil | Fungsi |
|---|---|---|
| `POST https://chat.z.ai/api/v1/auths/signup` | `flows.rs` | Daftar akun baru. Body menyertakan `captcha_verify_param`. Error domain: `EMAIL_DOMAIN_BLOCKED`. |
| `POST https://chat.z.ai/api/v1/auths/signin` | `flows.rs` | Login akun dengan `captcha_verify_param`. Return `token` (JWT sesi chat ES256). |
| `POST https://chat.z.ai/api/v1/auths/resend_email` | `flows.rs` | Kirim ulang email verifikasi (mengganti token verifikasi sebelumnya!). |
| `POST https://chat.z.ai/api/v1/auths/verify_email` | `flows.rs` | Validasi token dari link email verifikasi. |
| `POST https://chat.z.ai/api/v1/auths/finish_signup` | `flows.rs` | Finalisasi password & pendaftaran → return `user.token` (JWT sesi chat). |
| `GET https://chat.z.ai/api/v1/auths/` | `flows.rs` | Whoami (validasi sesi chat, tolak `@guest.com` / role `guest`). |
| `POST/GET https://chat.z.ai/api/oauth/authorize` | `flows.rs` | Otorisasi OAuth CLI/web tanpa browser memakai JWT sesi chat → return `code`. |
| `POST https://api.z.ai/api/auth/z/login` | `flows.rs` | Tukar `data.zai.access_token` (token chat ber-exp ±1 jam) → **token bisnis HS512 tanpa `exp`** untuk `oauth:zai:access_token`. |
| `POST https://api.z.ai/api/coding/paas/v4/chat/completions` | `cmds_referral.rs` | Kirim pesan uji untuk menyelesaikan task reward `send_message`. |

### 3.3 Temp Mail API (`https://www.tmail.pk`)

| Method & Endpoint | Fungsi |
|---|---|
| `GET /api/domains/list` | Ambil domain aktif (`is_verified == true && admin_approval == "approved"`), cache 10 menit. |
| `POST /api/auth/signup` | Buat mailbox acak (`{"email", "password"}`) → return `token`. |
| `GET /api/emails/list?recipient={email}` | Daftar email masuk (header `x-mailbox-token` & `Authorization: Bearer`). |
| `GET /api/emails/detail?recipient={email}&id={id}` | Isi email untuk mengekstrak link verifikasi `chat.z.ai/auth/verify?...`. |

Domain yang ditolak `chat.z.ai` (`EMAIL_DOMAIN_BLOCKED`) dicatat di `data\state.json` (`zaiBlockedMailDomains` + `zaiBlockedMailDomainsAt`) dengan TTL 12 jam, dan auto-reset bila semua domain terblokir.

### 3.4 Aliyun Captcha Scenes (Jangan Tertukar!)
- **Auth (`chat.z.ai` signup/signin):** `SceneId = "36qgs6xb"`, `prefix = "no8xfe"`, `region = "sgp"`, mode `embed` (konstanta `CHAT_CAPTCHA_SCENE` di `src/cmds_referral.rs`). **JANGAN** pakai scene chat (`didk33e0` / `xswyjefn`), pasti ditolak `"The captcha verification failed"`.
- **ZCode (`billing/claim` & referral `bind-code`):** Diambil dinamis dari `GET /api/v1/client/configs` → `data.configs.captcha` (fallback `sceneId: "11xygtvd"`, `prefix: "no8xfe"`, `region: "sgp"`).

---

## 4. Skema Kredensial, Kripto & Penyimpanan

### Kunci Wajib di `credentials.json` (Live & Snapshot)
Semua nilai dienkripsi memakai prefix `enc:v1:` (AES-256-GCM):
1. `oauth:zai:access_token` — **JWT HS512 bisnis** hasil `api.z.ai/api/auth/z/login` (**tanpa `exp`**). Jangan isi token OAuth `chat.z.ai`!
2. `zcodejwttoken` — JWT ZCode (`data.token` dari OAuth CLI poll). Dipakai `billing/balance`, `billing/preview`, `billing/claim`, dan `zr-hook.cjs`.
3. `oauth:zai:refresh_token` — Refresh token (opsional bila ada).
4. `oauth:zai:user_info` — JSON string profil user.
5. `oauth:active_provider` — Nilai terenkripsi `"zai"`. **HARUS `oauth:active_provider`**, BUKAN `oauth:zai:active_provider` (kalau salah, ZCode menampilkan tombol Connect).

### Derivasi Kunci Enkripsi (`src/crypt.rs`)
- **`enc:v1:`** (format native ZCode Windows):
  - Secret: env `ZCODE_CREDENTIAL_SECRET` atau `zcode-credential-fallback:win32:{USERPROFILE}:{USERNAME}`
  - Key: `SHA-256(secret)` (32 byte) → AES-256-GCM → `enc:v1:{b64url(nonce)}.{b64url(tag)}.{b64url(cipher)}`
  - Karena terikat `USERPROFILE` + `USERNAME`, snapshot mentah **tidak bisa disalin langsung ke PC lain** — gunakan `zr export` → `zr import` (`pwe:v1:`, scrypt + AES-256-GCM).
- **`meta.json`** (per akun di `data\accounts\<nama>\meta.json`): menyimpan `deviceProfile` (termasuk `deviceMid` permanen akun), `chatSessionToken` (`enc:v1:` JWT ES256 untuk `zr refresh` tanpa browser), `tmailMailbox`, `zaiPassword`, `lastPercent`, `lastBuckets`, `lastModels`, `lastBalanceAt`.

---

## 5. Failover & Hot-Switch (`hosthook.rs` + `hotsw.rs` + `rotasi.rs`)

1. **In-Flight 0ms Failover & Sanitasi Payload (`zr-hook.cjs` v6):**
   - `hosthook::pasang_ke_zcode_cjs()` menyuntik `require(process.env.ZR_HOOK || ...)` ke baris awal `%LOCALAPPDATA%\Programs\ZCode\resources\glm\zcode.cjs` dan mengubah `globalThis.fetch.bind(globalThis)` menjadi wrapper dinamis `(...r)=>globalThis.fetch(...r)`.
   - Saat ZCode diluncurkan `zr.exe`, env `ZR_HOOK` dan `ZR_DATA_DIR` diteruskan ke proses (dan `hotsw::pasang_failover_host()` juga dapat meng-upgrade live proses `app-server` yang sudah berjalan lewat inspector Node ke `HOOK_VERSION` terbaru).
   - **Sanitasi anti-`[1210]` (`__sanitizeToolResultImages`):** Sebelum request dikirim ke gateway Anthropic Z.ai (`zcode.z.ai/api/v1/zcode-plan/anthropic`), hook memeriksa apakah ada blok `{"type":"image"}` di dalam `tool_result.content[]` (biasanya dari tool `Read` membaca PNG/JPG). Blok gambar dipindahkan keluar menjadi sibling block (`text` label + `image`) di pesan `user` yang sama tepat setelah `tool_result` terakhir, sementara `tool_result.content` dijadikan string polos, dan header `content-length` dihapus agar Undici menghitung ulang panjang body. Aman terhadap `ClientRequestSigningV4Signer` (`X-Client-Sig` / `X-Client-Pow` tidak menandatangani body).
   - **Failover 0ms:** Bila request model mengembalikan error kuota (`1005`, `1113`, `1302–1309`, `3012` — **bukan `1210`**) atau `401/403` (JSON maupun SSE), hook menahan error, mengganti header `Authorization` lewat objek `Headers` (case-insensitive, cegah duplikat `authorization` + `Authorization`) dengan token dari `data\spare-pool.json` / `spare-token.txt`, mengulang request yang sama (dengan body tersanitasi), dan menulis `data\hook-swapped.json` agar watcher `rotasi.rs` menyinkronkan UI & `credentials.json`.
2. **Hot-Switch Tanpa Restart (`hotsw.rs`):**
   - `zproc::start_zcode()` menyalakan ZCode dengan `--remote-debugging-port=0`.
   - Port DevTools ditemukan langsung dari tabel TCP Windows (`GetExtendedTcpTable`), diverifikasi via `/json/version`.
   - `fast_apply_account_ui()` memutasi objek profil React `{id, username, displayName, avatarUrl}` di tempat + `seed_and_patch_quota()` menyemai data kuota segar ke panel renderer tanpa `Page.reload` (fallback `Page.reload` bila UI transien).

---

## 6. Playbook Diagnosa Cepat (Gejala → Penyebab → Cara Cek & Fix)

| Gejala | Akar Masalah Paling Umum | Cara Cek & Lokasi Fix |
|---|---|---|
| **`Plan : Start Plan — belum aktif, dipantau otomatis`** pada semua akun baru | Server `zcode.z.ai` menaikkan ambang `app_version` (atau ZCode di PC baru auto-update melebihi fallback, atau header billing berubah) | 1. Cek log `data\logs\rotator-*.log` baris `app_version ZCode: ...`.<br>2. Cek versi terpasang: `(Get-Item "$env:LOCALAPPDATA\Programs\ZCode\ZCode.exe").VersionInfo.ProductVersion`.<br>3. Jika `ZCode.exe` lebih baru dari yang terdeteksi atau header baru ditambahkan di `zcode.cjs`, scan `resources\glm\zcode.cjs` (`buildZCodeSourceHeaders`) & `resources\app.asar` (`zcode-plan/billing/balance`).<br>4. Edit `src/net.rs` (`ZCODE_APP_VERSION_FALLBACK` / `balance_static_headers()`). |
| **`billing/balance` HTTP 400 `parameter error`** | Header `X-Device-Mid` kosong | Cek `net::zcode_device_mid()` dan `device::ensure_for_account()` di `src/device.rs`. |
| **`EMAIL_DOMAIN_BLOCKED` terus-menerus saat `zr buat`** | Domain tmail.pk diblokir sementara oleh `chat.z.ai` | Otomatis masuk `zaiBlockedMailDomains` di `data\state.json` (TTL 12 jam) dan auto-ganti domain di jendela captcha yang sama (`src/cmds_buat.rs`). |
| **Signup selalu ditolak `"The captcha verification failed"`** | `CHAT_CAPTCHA_SCENE` (`36qgs6xb`) berubah di frontend `chat.z.ai` | Cek komentar `src/cmds_referral.rs:28-45`, ekstrak ulang nilai scene mode `embed` dari bundle frontend `chat.z.ai`. |
| **ZCode menampilkan `Connect` setelah `zr switch` / `zr import`** | 1. Kunci salah (harus `oauth:active_provider`)<br>2. Token bisnis HS512 salah<br>3. Env `HOME` beda dari `USERPROFILE`<br>4. Snapshot disalin mentah dari PC lain | Cek `%USERPROFILE%\.zcode\v2\logs\*.log` cari `[oauthService] restoreCachedSession`. Lihat `flows::build_credentials_from_oauth()` dan `cfg::zcode_data_home()`. |
| **401 `"Provider authentication failed"` saat failover** | Header `Authorization` terduplikasi atau token cadangan basi | Cek `src/hosthook.rs` (`HOOK_CJS` v6) dan pastikan `zcode.cjs` terbaru tidak mengubah pola `target_bind` (`let t=e.fetch??globalThis.fetch.bind(globalThis);`). |
| **`[1210][API 调用参数有误，请检查文档。]` (`Turn execution failed`)** | ZCode mengirim blok `{"type":"image"}` di dalam `tool_result.content[]` (saat agent memakai tool `Read` pada file gambar), yang ditolak gateway Z.ai/GLM (`invalid_request_error`), lalu menempel di riwayat sesi sehingga semua prompt lanjutan ikut gagal | 1. Cek `%USERPROFILE%\.zcode\cli\rollout\model-io-<sessionId>.jsonl` cari request gagal & cek `request.body.messages[*].content[*].type == "tool_result"` yang punya `content` array berisi `image`.<br>2. Pastikan `data\zr-hook.cjs` sudah versi **v6** (`HOOK_VERSION = 6` di `src/hosthook.rs`), `zcode.cjs` ter-patch, dan `data\hook-alive-<pid>.flag` berawalan `v6:` (bila masih `v5:`, restart ZCode / biarkan watcher hot-inject).<br>3. Kode `1210` sengaja **tidak** masuk `__QUOTA_RE` agar akun sehat tidak salah ditandai habis kuota. |
| **Hot-switch tidak mengubah UI / model tidak terkunci** | Selector DOM atau bentuk state React berubah di versi ZCode baru | Scan `resources\app.asar` untuk `useUsageEntitlement`, `v4-composer-input`, `role="option"`, lalu sesuaikan JS di `src/hotsw.rs`. |
| **Error jaringan / DNS / TLS (`HTTP 0`)** | DNS ISP meracuni host `z.ai` / `tmail.pk` atau IP DoH pin stale | Jalankan `.\zr.exe netcek \| Out-String`; logika DoH pin ada di `src/net.rs`. |
| **`Copy-Item zr.exe` gagal `"being used by another process"`** | Jendela `zr.exe` atau daemon sedang berjalan | Pindahkan dulu `Move-Item zr.exe zr.exe.old`, salin `zr.exe` baru, lalu tutup & buka ulang jendela `zr.exe` (hapus `zr.exe.old` sesudahnya). |
| **Ukuran folder membengkak lagi** | Penumpukan `data\logs\rotator-*.log` harian dan `data\hook-alive-*.flag` PID lama | Hapus log tanggal lama (sisakan hari ini + `rotasi.jsonl`) dan flag `hook-alive-*.flag` lama. **Jangan hapus `data\.migrated`.** |

---

## 7. Build, Test & Verifikasi (Windows)

### Toolchain di Mesin Ini (`C:\Users\agung`)
Konfigurasi sudah tertulis di `.cargo/config.toml` dan `zr-net/.cargo/config.toml`:
- **Rust:** `C:\Users\agung\.cargo\bin\cargo.exe` (`stable-x86_64-pc-windows-gnu`)
- **MinGW-w64 (MSVCRT, WinLibs 16.2.0):** `C:\Users\agung\.zr-tools\mingw64\bin\` (`gcc.exe`, `ar.exe`, `dlltool.exe`, `windres.exe`)
- **Target Build (path tanpa spasi):** `C:\Users\agung\.zr-build\target` (wajib tanpa spasi karena `dlltool`/`windres` bermasalah pada folder `ZCode Rotator` yang mengandung spasi)

### Perintah Build & Uji
```powershell
# 1. Jalankan unit test (cepat, offline)
C:\Users\agung\.cargo\bin\cargo.exe test --bin zr net::tests --offline

# 2. Build release binary (opt-level="s", lto="fat", strip="symbols")
C:\Users\agung\.cargo\bin\cargo.exe build --release --bin zr --offline

# 3. Pasang hasil build ke folder project
Copy-Item -Force "C:\Users\agung\.zr-build\target\release\zr.exe" ".\zr.exe"

# 4. Uji CLI — WAJIB pipe ke Out-String karena zr.exe memakai windows_subsystem="windows"
.\zr.exe list | Out-String
```

### Gotcha Build Penting
- **`#![windows_subsystem = "windows"]`:** Menjalankan `.\zr.exe list` langsung di PowerShell non-interaktif akan langsung return tanpa menampilkan stdout. Selalu pipe (`.\zr.exe list | Out-String`) saat verifikasi dari skrip/agent.
- **Win32 DLL di `x86_64-pc-windows-gnu`:** Rust self-contained libs tidak menyertakan semua `.a` import library (mis. `libversion.a`). Untuk FFI DLL Windows tambahan, gunakan `#[link(name = "version", kind = "raw-dylib")]` atau pakai crate `windows` yang sudah terdaftar di `Cargo.toml`.
- **Bump versi:** Jika menaikkan `ZCODE_APP_VERSION_FALLBACK` di `src/net.rs`, sinkronkan juga `version` di `Cargo.toml` (ditampilkan di sudut menu).

---

## 8. Referensi Perintah CLI Ringkas

```text
zr.exe                     Buka aplikasi desktop modern Slint (klik-dua-kali)
zr.exe cli                 Buka menu interaktif console klasik (fallback terminal)
zr.exe list                Segarkan & tampilkan kuota seluruh akun
zr.exe buat [--count N]    Buat N akun baru otomatis (tmail.pk + captcha)
zr.exe login <email>       Login terbantu (CDP + captcha sekali)
zr.exe switch [nama]       Ganti akun (--no-restart untuk hot-switch)
zr.exe klaim [--semua]     Klaim plan manual via API + captcha
zr.exe refresh [--semua]   Pulihkan sesi token ditolak tanpa browser
zr.exe aktifasi [nama]     Reset deviceMid lokal ZCode + buka ulang (aktivasi ala PC baru)
zr.exe export / import     Pindah seluruh akun ke PC Windows lain dengan re-encrypt
zr.exe start / stop        Jalankan / hentikan daemon rotator background
zr.exe netcek              Diagnostik DNS/DoH/TLS ke host z.ai
zr.exe setup               Pasang / perbaiki shortcut Desktop ber-logo ZCode
```
