// build.rs — kompilasi UI Slint (ui/app.slint -> kode Rust native) + tanam
// zcode.ico ke zr.exe di Windows.
#[cfg(windows)]
use std::path::{Path, PathBuf};

fn compile_slint_ui() {
    let config = slint_build::CompilerConfiguration::new()
        .with_style(String::from("fluent-dark"));
    slint_build::compile_with_config("ui/app.slint", config)
        .expect("Gagal mengompilasi UI Slint (ui/app.slint)");
}

#[cfg(not(windows))]
fn main() {
    compile_slint_ui();
}

#[cfg(windows)]
fn main() {
    println!("cargo:rerun-if-changed=zcode.ico");
    println!("cargo:rerun-if-changed=ui/assets/zcode.png");
    println!("cargo:rerun-if-changed=ui/assets/zcode-mark.png");
    println!("cargo:rerun-if-changed=ui/assets/rust-anything.png");
    compile_slint_ui();
    if std::env::var("CARGO_CFG_WINDOWS").is_err() {
        return;
    }
    let ico = Path::new("zcode.ico");
    if !ico.exists() {
        println!("cargo:warning=zcode.ico tidak ditemukan — exe dibangun tanpa ikon tertanam");
        return;
    }
    // windres menjalankan gcc (pra-prosesor .rc); berikan PATH berisi toolchain
    // MinGW lengkap: %USERPROFILE%\.zr-build\w64devkit\w64devkit\bin (w64devkit),
    // atau folder tools\ di project bila berisi toolchain lengkap.
    let mut extra: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(home) = std::env::var("USERPROFILE") {
        let w = Path::new(&home).join(".zr-build").join("w64devkit").join("w64devkit").join("bin");
        if w.join("windres.exe").exists() {
            extra.push(w);
        }
        // toolchain MinGW portabel yang dipakai .cargo/config.toml (gcc/ar)
        // juga membawa windres — daftarkan sebagai kandidat kedua
        let m = Path::new(&home).join(".zr-tools").join("mingw64").join("bin");
        if m.join("windres.exe").exists() {
            extra.push(m);
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let t = cwd.join("tools");
        if t.join("windres.exe").exists() {
            extra.push(t);
        }
    }
    if !extra.is_empty() {
        let cur = std::env::var("PATH").unwrap_or_default();
        let joined = extra
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join(";");
        std::env::set_var("PATH", format!("{};{}", joined, cur));
        // winresource membaca env WINDRES untuk lokasi kompiler sumber daya GNU
        let w = extra
            .iter()
            .map(|p| p.join("windres.exe"))
            .find(|p| p.exists())
            .map(|p| p.to_string_lossy().to_string());
        if let Some(w) = w {
            std::env::set_var("WINDRES", w);
        }
    }
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        // windres meneruskan path -I ke gcc TANPA kutip — path ber-spasi (nama
        // folder project) merusak pra-proses. Salin ikon ke path tanpa spasi.
        let mut icon_src = String::from("zcode.ico");
        if let Ok(home) = std::env::var("USERPROFILE") {
            let staged_dir = Path::new(&home).join(".zr-build").join("icon-stage");
            if std::fs::create_dir_all(&staged_dir).is_ok() {
                let staged = staged_dir.join("zcode.ico");
                if std::fs::copy(ico, &staged).is_ok() {
                    icon_src = staged.to_string_lossy().to_string();
                }
            }
        }
        let mut res = winresource::WindowsResource::new();
        res.set_icon(&icon_src);
        if let Some(toolkit) = extra.first() {
            res.set_toolkit_path(&toolkit.to_string_lossy());
        }
        match res.compile() {
            Ok(()) => {}
            Err(e) => {
                // jalur darurat: bikin object coff berisi ikon langsung via
                // windres, lalu tempel ke exe lewat rustc-link-arg-bins.
                println!("cargo:warning=winresource gagal ({e}) — coba windres manual");
                manual_embed(&icon_src, extra.first().map(|p| p.as_path()));
            }
        }
    }
}

#[cfg(windows)]
fn manual_embed(icon_src: &str, toolkit: Option<&Path>) {
    let windres = toolkit
        .map(|p| p.join("windres.exe"))
        .filter(|p| p.exists())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("WINDRES").map(PathBuf::from));
    let Some(windres) = windres else {
        println!("cargo:warning=windres tidak ketemu — exe dibangun tanpa ikon tertanam");
        return;
    };
    let Ok(out) = std::env::var("OUT_DIR") else { return };
    let out = PathBuf::from(out);
    let rc = out.join("zcode-icon.rc");
    let obj = out.join("zcode-icon.o");
    // ikon + VERSIONINFO: exe dengan metadata versi lengkap (FileDescription,
    // ProductName, OriginalFilename, dst.) punya identitas standar — bukan lagi
    // "exe anonim tanpa keterangan apa pun" yang gampang ditolak pemeriksa
    // keamanan Windows
    let rc_text = format!(
        concat!(
            "1 ICON \"{icon}\"\n",
            "1 VERSIONINFO\n",
            "FILEVERSION 1,0,0,0\n",
            "PRODUCTVERSION 1,0,0,0\n",
            "BEGIN\n",
            "  BLOCK \"StringFileInfo\"\n",
            "  BEGIN\n",
            "    BLOCK \"040904B0\"\n",
            "    BEGIN\n",
            "      VALUE \"FileDescription\", \"ZCode Rotator\"\n",
            "      VALUE \"ProductName\", \"ZCode Rotator\"\n",
            "      VALUE \"OriginalFilename\", \"zr.exe\"\n",
            "      VALUE \"FileVersion\", \"1.0.0\"\n",
            "      VALUE \"ProductVersion\", \"1.0.0\"\n",
            "      VALUE \"LegalCopyright\", \"ZCode Rotator\"\n",
            "    END\n",
            "  END\n",
            "  BLOCK \"VarFileInfo\"\n",
            "  BEGIN\n",
            "    VALUE \"Translation\", 0x409, 1200\n",
            "  END\n",
            "END\n",
        ),
        icon = icon_src.replace('\\', "/")
    );
    if std::fs::write(&rc, rc_text).is_err() {
        println!("cargo:warning=gagal menulis rc ikon — exe dibangun tanpa ikon tertanam");
        return;
    }
    let status = std::process::Command::new(&windres)
        .args(["-O", "coff", "-o"])
        .arg(&obj)
        .arg(&rc)
        .status();
    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg-bins={}", obj.display());
        }
        _ => println!("cargo:warning=windres manual gagal — exe dibangun tanpa ikon tertanam"),
    }
}
