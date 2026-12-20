# Panduan Kontribusi & Alur Pull Request

Proyek **ZCode Rotator** disusun secara modular agar setiap perubahan fitur, perbaikan bug, atau refactor tetap terisolasi, mudah ditinjau, dan aman diuji.

## Aturan Modularitas

- **1 Modul = 1 Tanggung Jawab:** Letakkan perubahan di submodul yang relevan (`src/flows/`, `src/net/`, `src/rotasi/`, `src/hotsw/`, `src/zproc/`, `src/integrasi/`, `src/gui/`, `src/cmds_basic/`, `src/cmds_buat/`, `ui/views/`, `ui/dialogs/`).
- **Jaga Ukuran File:** Bila suatu file mulai melebihi ~1.000 baris atau memegang dua tanggung jawab berbeda, pecah menjadi submodul baru di dalam foldernya.
- **Jangan Commit Data Runtime / Rahasia:** `data/`, `config.json`, `proxy.json`, `zr.exe`, dan file `.har` wajib tetap diabaikan oleh `.gitignore`.

## Alur Perubahan (Feature Branch → PR → Merge)

Setiap perubahan sebaiknya dikirim lewat **branch terpisah + Pull Request** (bukan push langsung ke `main`):

```powershell
# 1. Buat branch khusus untuk perubahan ini
git checkout main
git pull origin main
git checkout -b feat/nama-perubahan-singkat

# 2. Lakukan perubahan & jalankan unit test
$env:PATH = "C:\Users\agung\.zr-tools\mingw64\bin;" + $env:PATH
$env:CARGO_PROFILE_TEST_DEBUG = "0"
cargo test --bin zr --offline

# 3. Commit, push, lalu buat & merge Pull Request
git add -A
git commit -m "feat: deskripsi singkat perubahan"
git push -u origin feat/nama-perubahan-singkat
gh pr create --fill --base main
gh pr merge --merge --delete-branch
```

## Konvensi Nama Branch & Commit

- `feat/...` — fitur baru atau peningkatan antarmuka
- `fix/...` — perbaikan bug (API, rotasi, UI, Windows integration)
- `refactor/...` — pemecahan modul atau penyederhanaan struktur tanpa mengubah perilaku
- `docs/...` — pembaruan dokumentasi (`README.md`, `docs/ARCHITECTURE.md`)
