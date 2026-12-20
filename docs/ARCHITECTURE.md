# ZCode Rotator (`zr.exe`) — Panduan Arsitektur, API & Diagnosa

Dokumentasi teknis untuk developer & contributor agar dapat langsung memahami struktur modul, katalog endpoint API, skema enkripsi kredensial, mekanisme hot-switch/failover, dan cara build/test di Windows.

---

## 1. Struktur Folder (Windows-Only, Ringan)

```text
ZCode Rotator/
├── zr.exe                # Binary utama Windows (GUI-subsystem, ikon tertanam)
├── zcode.ico             # Ikon sumber aplikasi (16–256px) untuk build.rs & fallback
├── config.json           # Konfigurasi runtime (autoRotate, model, ambang, dll.)
├── proxy.json            # Daftar proxy Webshare (khusus zr buat)
├── data/                 # Store lokal milik folder ini (JANGAN hapus .migrated!)
│   ├── .migrated         # Penanda migrasi 1x dari %USERPROFILE%\.zcode-rotator
│   ├── accounts/<nama>/  # Snapshot per akun: credentials.json + meta.json
│   ├── backups/          # Cadangan credentials.json sebelum switch (maks 30)
│   ├── logs/             # rotator-YYYY-MM-DD.log + rotasi.jsonl
│   ├── state.json        # Akun aktif, riwayat rotasi, lastSignupIp, domain blokir
│   ├── zr-hook.cjs       # Hook failover & sanitasi v7 yang disuntik ke ZCode host
│   ├── active-token.json # Token aktif pasca-switch (dibaca zr-hook.cjs)
│   ├── spare-token.txt   # Token cadangan utama 0ms failover
│   ├── spare-pool.json   # Kolam token cadangan untuk zr-hook.cjs
│   └── proxy-usage.json  # Jejak cooldown 24 jam proxy Webshare
├── docs/                 # Dokumentasi teknis (ARCHITECTURE.md)
├── src/                  # Source code Rust modular
├── ui/                   # Antarmuka desktop Slint (.slint + assets/zcode.png)
├── zr-net/               # Crate HTTP client lokal (hyper 1.x + rustls + DoH/proxy)
└── Cargo.toml / Cargo.lock / build.rs / .cargo/config.toml
```

> **Kritis:** Jangan hapus `data\.migrated`. Jika hilang, `cfg::migrate_store_once()` akan menyalin ulang seluruh isi lama dari `%USERPROFILE%\.zcode-rotator` saat `zr.exe` dibuka.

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

## 2. Peta Modul `src/` & `ui/` (Modular)

| Modul / Folder | Submodul | Fokus Utama |
|---|---|---|
| `src/main.rs` | — | Entry GUI Slint & CLI, dispatch subcommand, `#![windows_subsystem = "windows"]` |
| `src/gui/` | `mod.rs`, `window.rs`, `state_sync.rs`, `handlers_system.rs`, `handlers_accounts.rs`, `handlers_create.rs`, `handlers_domain.rs` | Controller aplikasi desktop Slint + Rust (7 tab, DPI/Win32 icon, state sync, callback handlers) |
| `src/flows/` | `mod.rs`, `chat_auth.rs`, `oauth.rs`, `tmail.rs` | OAuth CLI (`zcode.z.ai`), Auth API (`chat.z.ai`, `token_v2`), token bisnis (`api.z.ai`), `tmailgo.com` |
| `src/net/` | `mod.rs`, `version.rs`, `proxy_relay.rs`, `doh.rs`, `balance.rs` | HTTP client (`zr-net`), auto-detect `app_version`, header billing, DoH pinning, proxy relay, `netcek` |
| `src/rotasi/` | `mod.rs`, `policy.rs`, `standby.rs`, `watcher.rs`, `verif.rs` | Watcher rotasi otomatis per model (`GLM-5.4` / `GLM-5.3-Flash`), ranking/hysteresis, `spare-pool.json` |
| `src/hotsw/` | `mod.rs`, `ui_patch.rs`, `host_failover.rs`, `composer.rs` | Hot-switch via CDP: suntik profil React, patch kuota, live inspector failover, switch model & auto-continue |
| `src/zproc/` | `mod.rs`, `switch.rs`, `daemon.rs` | Manajemen proses ZCode, switch (`WriteOnly`/`Hot`/`Restart`), `aktifasi` ala PC baru, daemon |
| `src/integrasi/` | `mod.rs`, `catalog.rs`, `sys.rs`, `toolchains.rs`, `installer.rs`, `updates.rs` | Katalog MCP Server/CLI/Skills (termasuk **Rust Anything** `erkamyaman/rust-anything`, REA, Chrome DevTools, Camofox, rust-analyzer, Dart/Flutter), provisioning runtime portabel (Node/Rust+rustfmt+clippy/uv/Java/Dart), cek update |
| `src/cmds_basic/` | `mod.rs`, `list.rs`, `bundle.rs` | `capture`, `hapus`, `switch`, `diag`, burst balance refresh (`list`), export/import bundel terenkripsi |
| `src/cmds_buat/` | `mod.rs`, `domain_block.rs`, `pipeline.rs` | Buat akun otomatis paralel, kuota 5 akun/IP, jeda blokir domain 1 minggu, cek Start Plan |
| `src/cmds_klaim.rs` | — | Klaim Start Plan via API + jendela Aliyun captcha lokal + background watcher |
| `src/cmds_login.rs` | — | `login` terbantu (CDP), `add`, `addmail`, `refresh` |
| `src/cmds_referral.rs` | — | Referral bind-code, `--daftar`, `--status`, scene captcha auth (`CHAT_CAPTCHA_SCENE`) |
| `src/cmds_proxy.rs` | — | Pool proxy Webshare (`proxy.json`), cooldown 24 jam (`proxy-usage.json`) |
| `src/custom_mail/` | `mod.rs`, `dns.rs`, `otp.rs`, `worker_api.rs`, `cf_api.rs`, `cf_worker_template.rs`, `mailboxes.rs`, `imap.rs`, `cli.rs` | Multi-domain sendiri setara `tmailgo.com`: inspeksi DNS MX & Nameserver langsung (`dns.rs`), Auto-Provisioner Cloudflare API v4 1-klik (`cf_api.rs`: KV, deploy Worker, Zone, Email Routing Catch-All), Worker API, ekstraktor OTP/link, vault mailbox lokal, dan fallback IMAP TLS 993 |
| `src/subagents.rs` | — | Sinkronisasi konfigurasi subagents ZCode (`AGENTS.md` & builtin overrides) |
| `src/menu.rs` | — | Menu interaktif console klasik (`zr cli` / `zr menu-cli`) |
| `src/cfg.rs` | — | Load `config.json` (tahan BOM), path `data/`, migrasi 1x |
| `src/device.rs` | — | Fingerprint per akun (UA, GPU, layar, font cloak, `deviceMid` UUID v4) |
| `src/crypt.rs` | — | Enkripsi `enc:v1:` / `enc:v2:` (identik ZCode) & bundle portabel `pwe:v1:` |
| `src/store.rs` | — | CRUD snapshot akun, deteksi akun aktif (`DeteksiAktif`), urutan kuota 3-grup, atomic write |
| `src/hosthook.rs` | — | Injeksi `zr-hook.cjs` v7 ke `resources/glm/zcode.cjs` (0ms in-flight failover + anti-`[1210]`) |
| `src/taillog.rs` | — | Parse JSON `billing/balance` → bucket kuota & baca log live ZCode |
| `src/browser.rs` | — | Peluncur Chrome/Edge CDP untuk login/captcha + watchdog cleanup |
| `src/winutil.rs` | — | Win32 console VT, ikon taskbar (`WM_SETICON`, menjaga pengelompokan pin taskbar native tanpa menimpa AUMID GUI), guard single-instance GUI, shortcut `.lnk`, non-elevated launch |
| `src/logging.rs` | — | Logger harian `data/logs/rotator-YYYY-MM-DD.log`, `STEP` breadcrumbs |
| `src/sysproxy.rs` | — | Pembersih sekali jalan sisa proxy sistem WinINET versi lama |
| `ui/` | `app.slint`, `theme.slint`, `components.slint`, `views/*`, `dialogs/*` | Antarmuka desktop Slint modular (mark titlebar transparan 18px `zcode-mark.png`, 7 tab view termasuk ikon resmi `rust-anything.png`, + modal Domain Email studio flat 3 tab: `Domain` dengan panel detail/chip NS salin-cepat `domain_detail_panel.slint`, `Koneksi`, `Diblokir`) |
| `cloudflare-tmail-worker/` | `worker.js`, `wrangler.toml`, `README.md` | Cloudflare Email Routing Catch-All Worker **v3** (SQLite Durable Object `InboxDO` + instant long-poll push `/api/emails/wait`, API 100% identik `tmailgo.com`, tertanam di `zr.exe` untuk auto-upgrade 1-klik) |

---

## 3. Katalog Lengkap API & Header

### 3.1 ZCode API (`https://zcode.z.ai`)

| Method & Endpoint | Pemanggil | Fungsi & Catatan Kritis |
|---|---|---|
| `GET /api/v1/zcode-plan/billing/balance?app_version={ver}` | `net`, `cmds_klaim`, `flows`, `cmds_basic`, `cmds_buat` | Ambil kuota (`data.plans[]`, `data.balances[]`). Panggilan pertama akun dengan `app_version` terbaru sekaligus memicu auto-grant Start Plan di server. |
| `GET /api/v1/zcode-plan/billing/preview?app_version={ver}&platform=win32-x64` | `cmds_klaim.rs` | Daftar plan yang bisa diklaim manual (`data.plans[]`). |
| `POST /api/v1/zcode-plan/billing/claim` | `cmds_klaim.rs` | Klaim manual plan. Body: `{"plan_id": "..."}`. Wajib header `X-Aliyun-Captcha-Verify-Param` (+ `X-Aliyun-Captcha-Verify-Region`). |
| `GET /api/v1/client/configs?app_version={ver}&platform=win32-x64` | `cmds_klaim.rs` | Konfigurasi client server-driven: `data.configs.captcha` (`sceneId`, `prefix`, `region`), `startPlanPreview`, `forceUpdate`. |
| `POST /api/v1/oauth/cli/init` | `flows` | Inisiasi OAuth CLI. Body: `{"provider":"zai"}`. Return `flow_id`, `poll_token`, `authorize_url`. |
| `GET /api/v1/oauth/cli/poll/{flow_id}` | `flows` | Polling hasil OAuth CLI. Return `data.token` (`zcodejwttoken`), `data.zai.access_token`, `data.user`. |
| `GET /api/v1/incentive/referral/inviter-info?invite_code={code}` | `cmds_referral.rs` | Validasi kode referral publik. |
| `GET /api/v1/incentive/referral/summary` | `cmds_referral.rs` | Status tugas onboarding referral akun. |
| `POST /zcode-api/incentive/referral/bind-code` | `cmds_referral.rs` | Bind kode referral (wajib `X-Aliyun-Captcha-Verify-Param`). |

#### Header Wajib ZCode Billing (`balance_headers_spec_with_mid`)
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

#### Mekanisme Auto-Detect `app_version`
`net::zcode_app_version()` menyelesaikan versi secara dinamis dengan prioritas:
1. Env `ZCODE_APP_VERSION` (jika valid `X.Y.Z`).
2. PE version resource `ZCode.exe` via Win32 `version.dll` (`GetFileVersionInfoW` + `VerQueryValueW`).
3. Fallback baca root `package.json` di `resources/app.asar`.
4. Ambil `max(terdeteksi, ZCODE_APP_VERSION_FALLBACK)`.
5. Cache 30 detik + cek `mtime` `ZCode.exe`.

### 3.2 Auth & Model API (`chat.z.ai` & `api.z.ai`)

| Method & Endpoint | Fungsi |
|---|---|
| `POST https://chat.z.ai/api/v1/auths/signup` | Daftar akun baru (`captcha_verify_param`). Error domain: `EMAIL_DOMAIN_BLOCKED`. |
| `POST https://chat.z.ai/api/v1/auths/signin` | Login akun dengan `captcha_verify_param`. Mendukung sesi `token_v2` (HTTP-only refresh cookie + short-lived access JWT). |
| `POST https://chat.z.ai/api/v1/auths/refresh` | Perbarui access token `token_v2` memakai `refresh_token` cookie tersimpan (`chat_zai_refresh_token()`). |
| `POST https://chat.z.ai/api/v1/auths/resend_email` | Kirim ulang email verifikasi. |
| `POST https://chat.z.ai/api/v1/auths/verify_email` | Validasi token dari link email verifikasi. |
| `POST https://chat.z.ai/api/v1/auths/finish_signup` | Finalisasi password & pendaftaran → return sesi `token_v2` / JWT sesi chat. |
| `GET https://chat.z.ai/api/v1/auths/` | Whoami (validasi sesi chat, tolak `@guest.com` / role `guest`). |
| `POST/GET https://chat.z.ai/api/oauth/authorize` | Otorisasi OAuth CLI/web tanpa browser memakai JWT sesi chat → return `code`. |
| `POST https://api.z.ai/api/auth/z/login` | Tukar `data.zai.access_token` → token bisnis HS512 tanpa `exp` untuk `oauth:zai:access_token`. |
| `POST https://api.z.ai/api/coding/paas/v4/chat/completions` | Kirim pesan uji untuk menyelesaikan task reward `send_message`. |

### 3.3 Temp Mail API (`https://tmailgo.com` & Self-Hosted Cloudflare Tmail Worker)

Hasil analisis REA terhadap `tmailgo.com` menunjukkan arsitektur penerimaan email berbasis **Cloudflare Email Routing (`route1/2/3.mx.cloudflare.net`) → Catch-All Email Worker → HTTP JSON API**. ZCode Rotator menyediakan bundel `cloudflare-tmail-worker/` tertanam dan client `src/custom_mail/worker_api.rs` dengan kontrak endpoint yang **identik** sehingga domain sendiri dapat membuat mailbox sementara dan membaca OTP/link verifikasi secara otomatis tanpa IMAP/Gmail:

| Method & Endpoint | Fungsi |
|---|---|
| `GET /api/domains/list` (atau `/api/v1/domains`) | Ambil domain aktif (`is_verified == true && admin_approval == "approved"`). |
| `POST /api/domains/custom/add` | Daftarkan / sinkronkan domain sendiri ke KV Worker. |
| `POST /api/mailbox/generate` (atau `/api/v1/mailboxes`) | Protokol 2-fase (`phase: "prepare"` → `capability` → `phase: "commit"`) dengan header `x-generation-request-id` (UUID v4) → return `email`, `password`, `token`. |
| `POST /api/auth/signup` | Buat mailbox dengan `username@domain` + `password` pilihan sendiri (identik `tmailgo.com/login?signup=true`). |
| `POST /api/auth/login` (atau `/api/v1/token`) | Login ulang ke mailbox tersimpan untuk memperbarui session `token`. |
| `GET /api/emails/list?recipient={email}` (atau `/api/v1/messages`) | Daftar email masuk terbaru (header `x-mailbox-token`, `Authorization: Bearer`, dan opsional `X-API-Key`). |
| `GET /api/emails/wait?recipient={email}&wait={sec}` | Long-poll push instan dari SQLite Durable Object (`InboxDO`) — langsung bangun `<150ms` begitu email verifikasi masuk tanpa menunggu replikasi global KV. |
| `GET /api/emails/detail?recipient={email}&id={id}` | Isi lengkap (`body_text` & `body_html`) untuk ekstraksi otomatis kode OTP (4–8 digit) dan link verifikasi (`src/custom_mail/otp.rs`). |

Domain yang ditolak `chat.z.ai` (`EMAIL_DOMAIN_BLOCKED`) dicatat di `data\state.json` dengan masa jeda 1 minggu, sedangkan domain yang berulang kali menghasilkan akun `Tanpa Plan` otomatis diturunkan prioritasnya (`domain_block.rs`). Vault mailbox sementara lokal disimpan terenkripsi di `data\custom-mailboxes.json`.

### 3.4 Aliyun Captcha Scenes
- **Auth (`chat.z.ai` signup/signin):** `SceneId = "36qgs6xb"`, `prefix = "no8xfe"`, `region = "sgp"`, mode `embed` (`CHAT_CAPTCHA_SCENE`).
- **ZCode (`billing/claim` & referral `bind-code`):** Diambil dinamis dari `GET /api/v1/client/configs` → `data.configs.captcha`.

---

## 4. Skema Kredensial, Kripto & Penyimpanan

### Kunci Wajib di `credentials.json` (Live & Snapshot)
Semua nilai dienkripsi memakai prefix `enc:v1:` (AES-256-GCM):
1. `oauth:zai:access_token` — JWT HS512 bisnis hasil `api.z.ai/api/auth/z/login` (tanpa `exp`).
2. `zcodejwttoken` — JWT ZCode (`data.token` dari OAuth CLI poll).
3. `oauth:zai:refresh_token` — Refresh token (opsional bila ada).
4. `oauth:zai:user_info` — JSON string profil user.
5. `oauth:active_provider` — Nilai terenkripsi `"zai"` (**harus `oauth:active_provider`**, bukan `oauth:zai:active_provider`).

### Derivasi Kunci Enkripsi (`src/crypt.rs`)
- **`enc:v1:`** (native ZCode Windows): `SHA-256(ZCODE_CREDENTIAL_SECRET || "zcode-credential-fallback:win32:{USERPROFILE}:{USERNAME}")` → AES-256-GCM → `enc:v1:{b64url(nonce)}.{b64url(tag)}.{b64url(cipher)}`.
- **Bundle portabel (`pwe:v1:`):** scrypt + AES-256-GCM lewat `zr export` / `zr import`.
- **`meta.json`:** menyimpan `deviceProfile` (`deviceMid`), `chatSessionToken`, `chatSessionCookies` (`token_v2`), `tmailMailbox`, `zaiPassword`, `lastPercent`, `lastBuckets`, `lastModels`, `lastBalanceAt`.

---

## 5. Failover & Hot-Switch (`hosthook` + `hotsw` + `rotasi`)

1. **In-Flight 0ms Failover & Sanitasi Payload (`zr-hook.cjs` v7):**
   - `hosthook::pasang_ke_zcode_cjs()` menyuntik `require(process.env.ZR_HOOK || ...)` ke `resources/glm/zcode.cjs`.
   - **Sanitasi anti-`[1210]`:** Memindahkan blok `{"type":"image"}` di dalam `tool_result.content[]` menjadi sibling block di pesan `user` yang sama agar gateway Z.ai tidak menolak request.
   - **Failover 0ms:** Saat error kuota (`1005`, `1113`, `1302–1309`, `3012`) atau `401/403`, hook langsung mengganti header `Authorization` dengan token dari `data\spare-pool.json` / `spare-token.txt` dan mengulang request secara transparan.
2. **Hot-Switch Tanpa Restart (`hotsw`):**
   - `zproc::start_zcode()` meluncurkan ZCode dengan `--remote-debugging-port=0`.
   - Port DevTools ditemukan dari tabel TCP Windows (`GetExtendedTcpTable`), diverifikasi via `/json/version`.
   - `fast_apply_account_ui()` + `seed_and_patch_quota()` memperbarui profil React dan tampilan kuota di tempat tanpa `Page.reload`.

---

## 6. Build, Test & Verifikasi (Windows)

```powershell
# 1. Jalankan unit test (cepat, offline; matikan debuginfo agar tidak overflow relokasi COFF MinGW)
$env:PATH = "C:\Users\agung\.zr-tools\mingw64\bin;" + $env:PATH
$env:CARGO_PROFILE_TEST_DEBUG = "0"
cargo test --bin zr --offline

# 2. Build release binary (opt-level="s", lto="fat", strip="symbols")
cargo build --release --bin zr --offline

# 3. Verifikasi CLI — wajib pipe ke Out-String karena windows_subsystem="windows"
.\zr.exe list | Out-String
```

### Gotcha Build Penting
- **`#![windows_subsystem = "windows"]`:** Selalu pipe output CLI (`.\zr.exe netcek | Out-String`) saat verifikasi dari PowerShell/skrip.
- **Target build tanpa spasi:** `.cargo/config.toml` mengarahkan `target-dir` ke path tanpa spasi karena `windres`/`dlltool` bermasalah dengan folder yang mengandung spasi.
- **Swap binary saat `zr.exe` berjalan:** Pindahkan dulu `Move-Item zr.exe zr.exe.old`, salin `zr.exe` baru, lalu buka ulang aplikasi.
