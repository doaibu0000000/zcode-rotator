// custom_mail/cli.rs — CLI `zr domain` (lihat/tambah/hapus domain, mode, IMAP, cek MX & jeda)
use super::{
    add_domains, check_domain_mx, is_custom_domain, load_config, remove_domain,
    save_imap_settings, set_mode, test_imap_connection, DomainMode,
};
use crate::logging;

/// CLI `zr domain` — lihat/tambah/hapus domain sendiri, atur mode & IMAP, cek MX & jeda blokir 1 minggu.
pub async fn cmd_domain(args: &[String]) {
    let sub = args
        .first()
        .map(|s| s.to_lowercase())
        .unwrap_or_else(|| String::from("list"));
    match sub.as_str() {
        "tambah" | "add" => {
            let joined = args[1..].join(" ");
            match add_domains(&joined) {
                Ok((added, existing, invalid)) => {
                    if !added.is_empty() {
                        logging::outln(&format!("[OK] Domain ditambahkan: {}", added.join(", ")));
                    }
                    if !existing.is_empty() {
                        logging::outln(&format!("[i] Sudah ada: {}", existing.join(", ")));
                    }
                    if !invalid.is_empty() {
                        logging::outln(&format!("[!] Tidak valid: {}", invalid.join(", ")));
                    }
                }
                Err(e) => {
                    logging::errln(&format!("[x] {}", e));
                    logging::set_exit_code(1);
                }
            }
        }
        "hapus" | "rm" | "remove" => {
            let target = args.get(1).map(|s| s.as_str()).unwrap_or("");
            if target.is_empty() {
                logging::outln("Pemakaian: zr domain hapus <nama-domain>");
                return;
            }
            match remove_domain(target) {
                Ok(true) => logging::outln(&format!("[OK] Domain \"{}\" dihapus.", target)),
                Ok(false) => logging::outln(&format!("[i] Domain \"{}\" tidak ada di daftar.", target)),
                Err(e) => logging::errln(&format!("[x] {}", e)),
            }
        }
        "mode" => {
            let Some(m) = args.get(1) else {
                logging::outln(
                    "Pemakaian: zr domain mode <custom_first|custom_only|combined|tmail_only>",
                );
                return;
            };
            let mode = DomainMode::from_str(m);
            match set_mode(mode) {
                Ok(()) => logging::outln(&format!("[OK] Mode domain diatur ke: {}", mode.label_id())),
                Err(e) => logging::errln(&format!("[x] {}", e)),
            }
        }
        "imap" => {
            if args.len() < 5 {
                logging::outln("Pemakaian: zr domain imap <host> <port> <email> <app_password>");
                logging::outln(
                    "Contoh   : zr domain imap imap.gmail.com 993 nama@gmail.com abcdefghijklmnop",
                );
                return;
            }
            let port = args[2].parse::<u16>().unwrap_or(993);
            match save_imap_settings(&args[1], port, &args[3], &args[4]) {
                Ok(()) => logging::outln("[OK] Pengaturan IMAP tersimpan (password terenkripsi)."),
                Err(e) => logging::errln(&format!("[x] {}", e)),
            }
        }
        "tes-imap" | "test-imap" => {
            let cfg = load_config();
            match test_imap_connection(&cfg).await {
                Ok(msg) => logging::outln(&format!("[OK] {}", msg)),
                Err(e) => {
                    logging::errln(&format!("[x] {}", e));
                    logging::set_exit_code(1);
                }
            }
        }
        "cek-mx" | "mx" => {
            let cfg = load_config();
            if cfg.domains.is_empty() {
                logging::outln("[i] Belum ada domain sendiri.");
                return;
            }
            for d in &cfg.domains {
                let r = check_domain_mx(d).await;
                logging::outln(&format!("  {:<28} -> {}", d, r.summary));
            }
        }
        "blokir" | "blocked" => {
            let blocked = crate::cmds_buat::blocked_mail_domains_info();
            if blocked.is_empty() {
                logging::outln("[OK] Tidak ada domain yang sedang dalam masa jeda 1 minggu.");
            } else {
                logging::outln(&format!(
                    "Domain dalam masa jeda blokir 1 minggu ({}):",
                    blocked.len()
                ));
                for (d, _, rem) in blocked {
                    let src = if is_custom_domain(&d) {
                        "Domain Sendiri"
                    } else {
                        "tmailgo"
                    };
                    logging::outln(&format!(
                        "  {:<26} [{}] sisa {}",
                        d,
                        src,
                        crate::cmds_buat::fmt_cooldown_remaining(rem)
                    ));
                }
            }
        }
        _ => {
            let cfg = load_config();
            let blocked = crate::cmds_buat::blocked_mail_domains_info();
            logging::outln(&format!("Mode domain : {}", cfg.mode.label_id()));
            logging::outln(&format!(
                "Inbox IMAP  : {}:{} ({}) [{}]",
                cfg.imap_host,
                cfg.imap_port,
                if cfg.imap_user.is_empty() {
                    "-"
                } else {
                    &cfg.imap_user
                },
                if cfg.imap_ready() {
                    "siap"
                } else {
                    "belum diatur"
                }
            ));
            logging::outln(&format!("Domain sendiri ({}):", cfg.domains.len()));
            if cfg.domains.is_empty() {
                logging::outln("  (kosong — tambah: zr domain tambah alamsari.my.id lapakumah.com)");
            } else {
                for d in &cfg.domains {
                    let st = blocked
                        .iter()
                        .find(|(bd, _, _)| bd.eq_ignore_ascii_case(d))
                        .map(|(_, _, rem)| {
                            format!("JEDA {}", crate::cmds_buat::fmt_cooldown_remaining(*rem))
                        })
                        .unwrap_or_else(|| String::from("AKTIF"));
                    logging::outln(&format!("  - {:<28} [{}]", d, st));
                }
            }
            logging::outln(&format!("Domain jeda 1 minggu ({}):", blocked.len()));
            for (d, _, rem) in &blocked {
                logging::outln(&format!(
                    "  - {:<28} sisa {}",
                    d,
                    crate::cmds_buat::fmt_cooldown_remaining(*rem)
                ));
            }
        }
    }
}
