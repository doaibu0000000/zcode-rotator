// custom_mail/cli.rs — CLI `zr domain` (domain sendiri, Server Tmail Worker, IMAP, email/OTP & jeda)
use super::{
    add_domains, cf_api, cf_worker_template, check_domain_mx, is_custom_domain, load_config,
    mailboxes, remove_domain, save_cf_settings, save_imap_settings, save_worker_settings,
    set_mode, set_receiver_backend, test_imap_connection, worker_api, DomainMode, ReceiverBackend,
};
use crate::logging;
use std::path::PathBuf;

/// CLI `zr domain` — lihat/tambah/hapus domain sendiri, atur Server Tmail Worker & IMAP,
/// buat email sementara, baca OTP inbox, cek MX & jeda blokir 1 minggu.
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
                        if load_config().cf_ready() {
                            for d in &added {
                                match cf_api::provision_single_domain_auto(d).await {
                                    Ok(res) => {
                                        logging::outln(&format!(
                                            "  [CF] {} ({}) -> {}",
                                            res.domain, res.zone_status, res.note
                                        ));
                                    }
                                    Err(e) => {
                                        logging::outln(&format!("  [CF!] {}: {}", d, e));
                                    }
                                }
                            }
                        }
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
                Ok(false) => {
                    logging::outln(&format!("[i] Domain \"{}\" tidak ada di daftar.", target))
                }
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
        "backend" => {
            let Some(b) = args.get(1) else {
                logging::outln("Pemakaian: zr domain backend <auto|worker|imap>");
                return;
            };
            let backend = ReceiverBackend::from_str(b);
            match set_receiver_backend(backend) {
                Ok(()) => logging::outln(&format!(
                    "[OK] Penerima email diatur ke: {}",
                    backend.label_id()
                )),
                Err(e) => logging::errln(&format!("[x] {}", e)),
            }
        }
        "worker" => {
            let Some(url) = args.get(1) else {
                logging::outln("Pemakaian: zr domain worker <https://worker-anda.workers.dev> [api_key]");
                return;
            };
            let key = args.get(2).map(|s| s.as_str()).unwrap_or("");
            match save_worker_settings(url, key) {
                Ok(()) => logging::outln("[OK] Pengaturan Server Tmail Worker tersimpan."),
                Err(e) => logging::errln(&format!("[x] {}", e)),
            }
        }
        "tes-worker" | "test-worker" => {
            let cfg = load_config();
            match worker_api::test_and_list_domains(&cfg.worker_url, &cfg.worker_api_key).await {
                Ok((doms, msg)) => {
                    logging::outln(&format!("[OK] {}", msg));
                    if !doms.is_empty() {
                        let _ = add_domains(&doms.join(","));
                    }
                    if !cfg.domains.is_empty() {
                        if let Ok(n) = worker_api::sync_domains_to_worker(
                            &cfg.worker_url,
                            &cfg.worker_api_key,
                            &cfg.domains,
                        )
                        .await
                        {
                            if n > 0 {
                                logging::outln(&format!(
                                    "[OK] {} domain lokal tersinkron ke Worker.",
                                    n
                                ));
                            }
                        }
                    }
                }
                Err(e) => {
                    logging::errln(&format!("[x] {}", e));
                    logging::set_exit_code(1);
                }
            }
        }
        "worker-export" | "export-worker" => {
            let cfg = load_config();
            let dest = args
                .get(1)
                .map(PathBuf::from)
                .unwrap_or_else(cf_worker_template::default_export_dir);
            match cf_worker_template::export_worker_bundle(&dest, &cfg.domains) {
                Ok(p) => logging::outln(&format!(
                    "[OK] Bundel Cloudflare Tmail Worker diekspor ke: {}",
                    p.display()
                )),
                Err(e) => {
                    logging::errln(&format!("[x] {}", e));
                    logging::set_exit_code(1);
                }
            }
        }
        "cf-token" => {
            let Some(tok) = args.get(1) else {
                logging::outln("Pemakaian: zr domain cf-token <CLOUDFLARE_API_TOKEN> [nama_worker]");
                logging::outln(&format!("Buat token di: {}", cf_api::CF_TOKEN_CREATE_URL));
                return;
            };
            let wname = args.get(2).map(|s| s.as_str());
            match cf_api::verify_and_get_account(tok).await {
                Ok(acc) => {
                    if let Err(e) = save_cf_settings(tok, Some(&acc.account_id), wname, None) {
                        logging::errln(&format!("[x] {}", e));
                        logging::set_exit_code(1);
                        return;
                    }
                    logging::outln(&format!(
                        "[OK] Cloudflare terhubung: {} (Account ID: {})",
                        acc.account_name, acc.account_id
                    ));
                    if !acc.workers_subdomain.is_empty() {
                        logging::outln(&format!(
                            "  Subdomain Workers: {}.workers.dev",
                            acc.workers_subdomain
                        ));
                    }
                    logging::outln("  Lanjut: zr domain cf-setup");
                }
                Err(e) => {
                    logging::errln(&format!("[x] {}", e));
                    logging::set_exit_code(1);
                }
            }
        }
        "cf-deploy" | "cf-worker" => {
            let cfg = load_config();
            if !cfg.cf_ready() {
                logging::errln("[x] Cloudflare API Token belum diatur. Jalankan: zr domain cf-token <TOKEN>");
                logging::set_exit_code(1);
                return;
            }
            let wname = cfg.cf_worker_name_or_default();
            match cf_api::provision_worker_one_click(
                &cfg.cf_api_token,
                &wname,
                &cfg.domains,
                &cfg.worker_api_key,
            )
            .await
            {
                Ok(r) => {
                    logging::outln(&format!(
                        "[OK] Worker '{}' terdeploy ({}) · KV {} ({})",
                        r.worker_name,
                        r.worker_url,
                        r.kv_id,
                        if r.kv_created { "baru dibuat" } else { "terhubung" }
                    ));
                }
                Err(e) => {
                    logging::errln(&format!("[x] {}", e));
                    logging::set_exit_code(1);
                }
            }
        }
        "cf-setup" | "auto-cf" => {
            if args.len() > 1 {
                let joined = args[1..].join(" ");
                let _ = add_domains(&joined);
            }
            let cfg = load_config();
            if !cfg.cf_ready() {
                logging::errln("[x] Cloudflare API Token belum diatur. Jalankan: zr domain cf-token <TOKEN>");
                logging::set_exit_code(1);
                return;
            }
            let wname = cfg.cf_worker_name_or_default();
            match cf_api::provision_all_domains_one_click(
                &cfg.cf_api_token,
                &wname,
                &cfg.domains,
                &cfg.worker_api_key,
            )
            .await
            {
                Ok(res) => {
                    logging::outln(&format!("[OK] {}", res.summary()));
                    for d in &res.domains {
                        logging::outln(&format!(
                            "  - {:<24} [{}] {}",
                            d.domain, d.zone_status, d.note
                        ));
                    }
                    if !res.nameservers.is_empty() {
                        logging::outln(&format!(
                            "  Nameserver Cloudflare (tempel di Rumahweb): {}",
                            res.nameservers.join(" , ")
                        ));
                    }
                }
                Err(e) => {
                    logging::errln(&format!("[x] {}", e));
                    logging::set_exit_code(1);
                }
            }
        }
        "buat-email" | "signup" | "generate" => {
            let username = args.get(1).map(|s| s.as_str()).unwrap_or("");
            let domain = args.get(2).map(|s| s.as_str()).unwrap_or("");
            let password = args.get(3).map(|s| s.as_str()).unwrap_or("");
            let res = if username.is_empty() && domain.is_empty() {
                mailboxes::generate_quick_mailbox(None).await
            } else {
                mailboxes::create_interactive_mailbox(username, domain, password).await
            };
            match res {
                Ok(mb) => {
                    logging::outln(&format!("[OK] Email sementara siap ({}):", mb.source));
                    logging::outln(&format!("  Email    : {}", mb.email));
                    logging::outln(&format!("  Password : {}", mb.password));
                }
                Err(e) => {
                    logging::errln(&format!("[x] {}", e));
                    logging::set_exit_code(1);
                }
            }
        }
        "inbox" | "otp" => {
            let Some(email) = args.get(1) else {
                logging::outln("Pemakaian: zr domain inbox <alamat@domain-anda.com>");
                return;
            };
            let mb = mailboxes::find_mailbox(email).unwrap_or(mailboxes::SavedMailbox {
                email: email.trim().to_lowercase(),
                password: String::new(),
                token: String::new(),
                source: if load_config().worker_ready() {
                    String::from("worker")
                } else {
                    String::from("imap")
                },
                created_at: String::new(),
            });
            match mailboxes::fetch_mailbox_inbox(&mb).await {
                Ok(msgs) if msgs.is_empty() => {
                    logging::outln(&format!("[i] Belum ada email masuk untuk {}.", mb.email));
                }
                Ok(msgs) => {
                    logging::outln(&format!("Inbox {} ({} pesan):", mb.email, msgs.len()));
                    for m in msgs {
                        logging::outln(&format!("  - [{}] {} | {}", m.received_at, m.sender, m.subject));
                        if let Some(otp) = &m.otp_code {
                            logging::outln(&format!("      OTP  : {}", otp));
                        }
                        if let Some(link) = &m.verify_link {
                            logging::outln(&format!("      Link : {}", link));
                        }
                    }
                }
                Err(e) => {
                    logging::errln(&format!("[x] {}", e));
                    logging::set_exit_code(1);
                }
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
            logging::outln(&format!("Penerima    : {}", cfg.receiver_backend.label_id()));
            logging::outln(&format!(
                "Worker API  : {} [{}]",
                if cfg.worker_url.is_empty() {
                    "-"
                } else {
                    &cfg.worker_url
                },
                if cfg.worker_ready() {
                    "siap"
                } else {
                    "belum diatur"
                }
            ));
            logging::outln(&format!(
                "Auto-CF API : {} [{}]",
                if cfg.cf_nameservers.is_empty() {
                    cfg.cf_worker_name_or_default()
                } else {
                    format!("NS: {}", cfg.cf_nameservers.join(", "))
                },
                if cfg.cf_ready() {
                    "siap 1-klik"
                } else {
                    "belum diatur"
                }
            ));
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
