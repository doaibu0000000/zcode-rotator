<div align="center">
  <img src="ui/assets/zcode.png" width="88" alt="ZCode Rotator Logo" />
  <h1>ZCode Rotator</h1>
  <p><strong>Aplikasi desktop Windows native untuk kelola akun ZCode / Z.ai & rotasi kuota otomatis tanpa tutup-buka aplikasi.</strong></p>

  <p>
    <a href="https://github.com/doaibu0000000/zcode-rotator/releases/latest">
      <img src="https://img.shields.io/github/v/release/doaibu0000000/zcode-rotator?label=Download%20zr.exe&style=for-the-badge&color=00C1CD" alt="Download Latest Release" />
    </a>
    <img src="https://img.shields.io/badge/Platform-Windows%2010%2F11-1C1C1C?style=for-the-badge" alt="Windows 10/11" />
    <img src="https://img.shields.io/badge/Built%20with-Rust%20%2B%20Slint-1C1C1C?style=for-the-badge" alt="Rust + Slint" />
  </p>
</div>

---

## Apa itu ZCode Rotator?

**ZCode Rotator (`zr.exe`)** adalah satu file aplikasi ringan (tanpa install Node.js atau runtime tambahan) untuk menyimpan banyak akun ZCode/Z.ai, memantau sisa kuota, dan berpindah akun secara otomatis saat kuota hampir habis — **tanpa perlu menutup ZCode dan tanpa memutus chat yang sedang berjalan**.

## Fitur Utama

- **Rotasi Kuota Otomatis (0ms Failover)** — Memantau sisa kuota model (`GLM-5.4` / `GLM-5.3-Flash`) dan langsung mengganti akun saat mencapai ambang batas.
- **Hot-Switch Tanpa Restart** — Pindah akun langsung di aplikasi ZCode yang sedang terbuka, riwayat chat tetap utuh.
- **Buat Akun Otomatis & Email OTP Domain Sendiri** — Dukung `tmailgo.com` maupun **domain sendiri** dengan **Auto-Setup Cloudflare 1-Klik** (cukup masukkan Cloudflare API Token sekali — otomatis deploy Worker, buat KV, daftarkan domain, nyalakan Email Routing & Catch-All tanpa buka dashboard) serta tab **Email & OTP** (ekstrak kode OTP & link verifikasi otomatis 1-klik) dan fallback IMAP TLS 993.
- **Pemulihan Sesi & Klaim Plan** — Pulihkan token sesi yang kedaluwarsa lewat API tanpa login ulang dan pantau/klaim Start Plan otomatis.
- **Export / Import Terenkripsi** — Pindahkan seluruh daftar akun ke PC Windows lain dengan satu file terenkripsi.
- **Katalog MCP, CLI, Skills & Subagents** — Kelola integrasi developer ZCode langsung dari antarmuka aplikasi.

## Cara Menggunakan

1. Buka halaman [**Releases**](https://github.com/doaibu0000000/zcode-rotator/releases/latest) lalu unduh **`zr.exe`**.
2. Simpan `zr.exe` di folder khusus (misalnya `C:\ZCode Rotator\`), lalu **klik 2x** untuk membuka aplikasi desktop.
3. Simpan akun ZCode yang sedang aktif, tambahkan akun lain, lalu aktifkan tab **Rotasi**.

> **Catatan:** Data akun dan konfigurasi disimpan lokal di folder `data/` di sebelah `zr.exe` dan dienkripsi khusus untuk perangkat Anda.

## Perintah CLI (Opsional)

Selain antarmuka desktop, `zr.exe` juga bisa dijalankan dari terminal (`cmd` / PowerShell):

| Perintah | Fungsi |
|---|---|
| `zr.exe` | Buka aplikasi desktop GUI |
| `zr.exe list` | Lihat daftar akun dan sisa kuota terbaru |
| `zr.exe buat --count 3` | Buat akun baru otomatis |
| `zr.exe domain` | Kelola domain sendiri, Auto-Setup Cloudflare (`cf-token`, `cf-deploy`, `cf-setup`), Worker (`worker`, `tes-worker`), buat email (`buat-email`), & baca OTP (`inbox`) |
| `zr.exe switch` | Ganti akun aktif (`--no-restart` untuk hot-switch) |
| `zr.exe export` / `import` | Pindahkan semua akun ke PC Windows lain |
| `zr.exe netcek` | Cek koneksi DNS / DoH / TLS ke server Z.ai |

## Build dari Source

Pastikan **Rust** (`x86_64-pc-windows-gnu` + MinGW-w64) sudah terpasang, lalu jalankan:

```powershell
cargo test --bin zr
cargo build --release --bin zr
```

## Dokumentasi Developer

Untuk arsitektur modul, alur API (`chat.z.ai`, `zcode.z.ai`, `tmailgo.com`), skema enkripsi, dan panduan diagnosa teknis, lihat [**`docs/ARCHITECTURE.md`**](docs/ARCHITECTURE.md).
