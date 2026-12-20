// gui/handlers_system.rs — Callback kontrol jendela, katalog MCP/CLI/Skills, subagents & prompt
use super::*;

pub(super) fn wire_system_callbacks(
    app: &AppWindow,
    state: &Arc<Mutex<SharedState>>,
    rt: &tokio::runtime::Handle,
) {
    {
        let weak = app.as_weak();
        app.on_drag_window(move || {
            if let Some(a) = weak.upgrade() {
                a.window().with_winit_window(|w| {
                    let _ = w.drag_window();
                });
            }
        });
    }
    {
        let weak = app.as_weak();
        app.on_resize_window(move |dir| {
            let rd = match dir.as_str() {
                "n" => Some(ResizeDirection::North),
                "s" => Some(ResizeDirection::South),
                "e" => Some(ResizeDirection::East),
                "w" => Some(ResizeDirection::West),
                "nw" => Some(ResizeDirection::NorthWest),
                "ne" => Some(ResizeDirection::NorthEast),
                "sw" => Some(ResizeDirection::SouthWest),
                "se" => Some(ResizeDirection::SouthEast),
                _ => None,
            };
            if let (Some(rd), Some(a)) = (rd, weak.upgrade()) {
                a.window().with_winit_window(|w| {
                    let _ = w.drag_resize_window(rd);
                });
            }
        });
    }
    {
        let weak = app.as_weak();
        app.on_minimize_window(move || {
            if let Some(a) = weak.upgrade() {
                a.window().with_winit_window(|w| {
                    w.set_minimized(true);
                });
            }
        });
    }
    {
        let weak = app.as_weak();
        app.on_toggle_maximize(move || {
            if let Some(a) = weak.upgrade() {
                let mut next_max = false;
                a.window().with_winit_window(|w| {
                    next_max = !w.is_maximized();
                    w.set_maximized(next_max);
                });
                a.set_is_maximized(next_max);
            }
        });
    }
    {
        let weak = app.as_weak();
        app.on_close_window(move || {
            if let Some(a) = weak.upgrade() {
                let _ = a.hide();
            }
        });
    }

    // ---- Katalog MCP / CLI / Skills ----
    {
        refresh_katalog(app.as_weak(), state.clone(), true);
        {
            let weak = app.as_weak();
            let state = state.clone();
            app.on_catalog_search_changed(move |q| {
                state.lock().unwrap().catalog_search = q.to_string();
                if let Some(app) = weak.upgrade() {
                    apply_catalog_to_ui(&app, &state);
                }
            });
        }
        {
            let weak = app.as_weak();
            let state = state.clone();
            app.on_catalog_set_filter(move |mode| {
                state.lock().unwrap().catalog_filter = mode;
                if let Some(app) = weak.upgrade() {
                    app.set_catalog_filter(mode);
                    apply_catalog_to_ui(&app, &state);
                }
            });
        }
        {
            let weak = app.as_weak();
            let state = state.clone();
            app.on_catalog_open_detail(move |id| {
                let found = {
                    let st = state.lock().unwrap();
                    st.all_catalog.iter().find(|r| r.id == id.as_str()).map(to_catalog_item)
                };
                if let (Some(item), Some(app)) = (found, weak.upgrade()) {
                    app.set_catalog_detail_item(item);
                    app.set_catalog_detail_open(true);
                }
            });
        }
        {
            let weak = app.as_weak();
            let state = state.clone();
            let rt = rt.clone();
            app.on_catalog_install(move |id| {
                katalog_job(weak.clone(), state.clone(), rt.clone(), id.to_string(), true);
            });
        }
        {
            let weak = app.as_weak();
            let state = state.clone();
            let rt = rt.clone();
            app.on_catalog_uninstall(move |id| {
                katalog_job(weak.clone(), state.clone(), rt.clone(), id.to_string(), false);
            });
        }
        app.on_catalog_open_repo(move |id| integrasi::buka_repo(&id));
        app.on_catalog_open_folder(move |tab| integrasi::buka_folder(tab));
        {
            let weak = app.as_weak();
            let state = state.clone();
            app.on_catalog_reload(move || refresh_katalog(weak.clone(), state.clone(), true));
        }
    }

    // ---- Subagents ZCode (Built-in) ----
    {
        apply_subagents_to_ui(&app);
        {
            let weak = app.as_weak();
            let state = state.clone();
            let rt = rt.clone();
            app.on_subagents_reload(move || {
                if let Some(app) = weak.upgrade() {
                    apply_subagents_to_ui(&app);
                    show_toast(weak.clone(), state.clone(), rt.clone(), String::from("Built-in subagents dimuat ulang."), 0);
                }
            });
        }
        app.on_subagents_open_folder(move || subagents::open_state_folder());
        {
            let weak = app.as_weak();
            let state = state.clone();
            let rt = rt.clone();
            app.on_subagents_set_builtin_model(move |name, mode, reas| {
                match subagents::set_builtin_model(&name, &mode, &reas) {
                    Ok(msg) => {
                        if let Some(app) = weak.upgrade() {
                            apply_subagents_to_ui(&app);
                        }
                        show_toast(weak.clone(), state.clone(), rt.clone(), msg, 1);
                    }
                    Err(e) => show_toast(weak.clone(), state.clone(), rt.clone(), e, 3),
                }
            });
        }
        {
            let weak = app.as_weak();
            let state = state.clone();
            let rt = rt.clone();
            app.on_subagents_set_count(move |name, count| {
                match subagents::set_agent_count(&name, count) {
                    Ok(msg) => {
                        if let Some(app) = weak.upgrade() {
                            apply_subagents_to_ui(&app);
                        }
                        show_toast(weak.clone(), state.clone(), rt.clone(), msg, 1);
                    }
                    Err(e) => show_toast(weak.clone(), state.clone(), rt.clone(), e, 3),
                }
            });
        }
    }

    // Cek IP tiap kali masuk tab Tambah Akun (perbarui status IP tanpa auto-popup;
    // popup batas 5 akun hanya muncul saat user mengklik tombol Buat Akun)
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_tab_changed(move |tab| {
            let switched = {
                let mut st = state.lock().unwrap();
                let changed = st.last_tab != tab;
                st.last_tab = tab;
                if changed && (3..=5).contains(&tab) {
                    st.catalog_search.clear();
                    st.catalog_filter = 0;
                }
                changed
            };
            if switched {
                if let Some(app) = weak.upgrade() {
                    app.set_catalog_detail_open(false);
                    if (3..=5).contains(&tab) {
                        app.set_catalog_search(SharedString::new());
                        app.set_catalog_filter(0);
                        apply_catalog_to_ui(&app, &state);
                    }
                }
            }
            if (3..=5).contains(&tab) {
                refresh_katalog(weak.clone(), state.clone(), false);
            }
            if tab == 6 {
                if let Some(app) = weak.upgrade() {
                    apply_subagents_to_ui(&app);
                }
            }
            if tab == TAB_TAMBAH_AKUN {
                if let Some(app) = weak.upgrade() {
                    apply_domains_to_ui(&app);
                }
                spawn_check_ip(weak.clone(), state.clone(), rt.clone(), false);
            } else {
                let mut st = state.lock().unwrap();
                if st.ip_limit_popup_open {
                    st.ip_limit_popup_open = false;
                    if let Some(app) = weak.upgrade() {
                        app.set_prompt_open(false);
                    }
                }
            }
        });
    }

    // Prompt response (mendukung prompt Buat Akun maupun popup batas 5 akun IP)
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_prompt_respond(move |accepted, input| {
            let (pending, is_ip_popup) = {
                let mut st = state.lock().unwrap();
                if let Some(p) = st.pending_prompt.take() {
                    (Some(p), false)
                } else if st.ip_limit_popup_open {
                    if !accepted {
                        st.ip_limit_popup_open = false;
                    }
                    (None, true)
                } else {
                    (None, false)
                }
            };

            if let Some(p) = pending {
                if let Some(app) = weak.upgrade() {
                    app.set_prompt_open(false);
                }
                let ans = match p.kind {
                    PromptKind::IpRetry => if accepted { String::new() } else { String::from("b") },
                    PromptKind::YesNo => if accepted { String::from("y") } else { String::from("n") },
                    PromptKind::Text => if accepted { input.to_string() } else { String::new() },
                };
                let _ = p.tx.send(ans);
            } else if is_ip_popup {
                if accepted {
                    spawn_check_ip(weak.clone(), state.clone(), rt.clone(), true);
                } else if let Some(app) = weak.upgrade() {
                    app.set_prompt_open(false);
                }
            } else if let Some(app) = weak.upgrade() {
                app.set_prompt_open(false);
            }
        });
    }

    {
        let weak = app.as_weak();
        app.on_dismiss_toast(move || {
            if let Some(app) = weak.upgrade() {
                app.set_toast_visible(false);
            }
        });
    }

    {
        let weak = app.as_weak();
        app.on_clear_logs(move || {
            if let Some(app) = weak.upgrade() {
                let model = app.get_live_logs();
                if let Some(vec_model) = model.as_any().downcast_ref::<VecModel<LogLineItem>>() {
                    vec_model.clear();
                }
            }
        });
    }

}
