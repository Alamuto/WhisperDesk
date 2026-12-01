//! Pacote de GPU (oferta, download, instalação), ajuste de hardware na primeira execução e atualizações.

use super::*;

impl MainWindow {
    // ================================================================ pacote GPU
    pub(super) fn gpu_chip_text(&self) -> (String, String, bool) {
        if let Some((d, tot)) = self.gpu_dl {
            return (tr!("gpu_pack_downloading", done = d, total = tot), tr("gpu_pack_tip"), false);
        }
        if is_cuda_available() {
            (get_gpu_name(), "CUDA".into(), false)
        } else if gpu_pack_needed() {
            (format!("{} · {}", tr("cpu_mode_short"), tr("gpu_pack_download")), tr("gpu_pack_tip"), true)
        } else {
            (tr("cpu_mode_short"), tr("gpu_cpu_mode"), false)
        }
    }

    pub(super) fn offer_gpu_pack(&mut self, asked: bool, cx: &mut Cx) {
        let size = crate::gpu_pack::download_size_mb();
        let go = act(move |this, _w, cx| {
            app_config::set_value("gpu_pack_declined", json!(false));
            this.gpu_dl = Some((0, size));
            this.gpu_task.start();
            cx.notify();
        });
        let later = act(move |_this, _w, _cx| {
            if !asked {
                app_config::set_value("gpu_pack_declined", json!(true));
            }
        });
        let d = Dialog::new(&tr("gpu_pack"), &tr!("gpu_pack_offer", size = size), DlgIcon::Question)
            .info(&tr("gpu_pack_tip"))
            .button(&tr("gpu_pack_download"), DlgRole::Accept, true, Some(go))
            .button(&tr("gpu_pack_later"), DlgRole::Reject, false, Some(later));
        self.open_dialog(d, cx);
    }

    /// Primeira execução: recomenda modelo e precisão para o hardware. Só abre o diálogo quando a
    /// recomendação muda algo em relação ao padrão; devolve se abriu.
    pub(super) fn offer_hw_setup(&mut self, cx: &mut Cx) -> bool {
        use crate::app_core::hardware;
        let hw = hardware::detect();
        let rec = hardware::recommend(&hw);
        log::info!(target: "whisperdesk", "Primeira execução: {hw:?} -> {rec:?}");
        if self.config.model == rec.model && self.config.compute == rec.compute {
            app_config::set_value("hw_setup_done", json!(true));
            return false;
        }
        let pack = rec.device == "cuda" && gpu_pack_needed();
        let size = crate::gpu_pack::download_size_mb();
        let mut text = match &hw.gpu {
            Some((name, vram)) if rec.device == "cuda" => {
                tr!("hw_setup_gpu", gpu = name, vram = format!("{:.0}", vram / 1024.0), model = rec.model)
            }
            _ => {
                let cpu = match hw.ram_gb {
                    Some(g) => tr!("hw_setup_cpu_desc_ram", cores = hw.physical_cores, ram = format!("{g:.0}")),
                    None => tr!("hw_setup_cpu_desc", cores = hw.physical_cores),
                };
                tr!("hw_setup_cpu", cpu = cpu, model = rec.model)
            }
        };
        if pack {
            text.push(' ');
            text.push_str(&tr!("hw_setup_pack", size = size));
        }
        let apply = act(move |this, _w, cx| {
            app_config::set_value("hw_setup_done", json!(true));
            app_config::set_value("model_size", json!(rec.model));
            app_config::set_value("compute_type", json!(rec.compute));
            app_config::set_value("device", json!(rec.device));
            this.config.model = rec.model.into();
            this.config.compute = rec.compute.into();
            if rec.device == "cpu" || this.config.cuda {
                this.config.device = rec.device.into();
            }
            this.config.on_model_changed();
            if pack && !this.gpu_task.is_running() {
                app_config::set_value("gpu_pack_declined", json!(false));
                this.gpu_dl = Some((0, size));
                this.gpu_task.start();
            }
            this.log.append(&tr!("hw_setup_applied", model = rec.model));
            cx.notify();
        });
        let keep = act(|_this, _w, _cx| app_config::set_value("hw_setup_done", json!(true)));
        let apply_label = if pack { tr("hw_setup_apply_pack") } else { tr("hw_setup_apply") };
        let d = Dialog::new(&tr("hw_setup_title"), &text, DlgIcon::Question)
            .info(&tr("hw_setup_info"))
            .button(&apply_label, DlgRole::Accept, true, Some(apply))
            .button(&tr("hw_setup_keep"), DlgRole::Reject, false, Some(keep));
        self.open_dialog(d, cx);
        true
    }

    pub(super) fn on_gpu_msg(&mut self, m: GpuMsg, cx: &mut Cx) {
        match m {
            GpuMsg::Progress(d, tot) => self.gpu_dl = Some((d, tot)),
            GpuMsg::Ready => {
                self.gpu_dl = None;
                refresh_cuda();
                self.config.set_cuda_available(true);
                self.show_toast(tr("gpu_pack_ready"), "success", 6000, cx);
                self.log.append(&tr("gpu_pack_ready"));
            }
            GpuMsg::Failed(e) => {
                self.gpu_dl = None;
                if !e.is_empty() && !self.quitting {
                    self.show_toast(tr!("gpu_pack_failed", error = e), "error", 8000, cx);
                }
            }
        }
    }

    // ================================================================ atualizações
    pub(super) fn maybe_check_updates(&mut self) {
        if !app_config::get_bool("check_updates", true) || std::env::var_os("WD_NO_UPDATE_CHECK").is_some() {
            return;
        }
        let last = app_config::get("update_checked_at").as_f64().unwrap_or(0.0);
        let now = chrono::Utc::now().timestamp() as f64;
        if now - last >= updates::AUTO_INTERVAL_S || now < last {
            self.update_task.start(false);
        }
    }

    pub(super) fn on_update_result(&mut self, manual: bool, r: Result<Option<Release>, String>, cx: &mut Cx) {
        if let Some(id) = self.update_toast.take() {
            self.dismiss_toast(id);
        }
        if r.is_ok() {
            app_config::set_value("update_checked_at", json!(chrono::Utc::now().timestamp()));
        }
        match r {
            Ok(Some(rel)) => {
                if manual {
                    self.offer_update(rel, true, cx);
                } else if app_config::get_str("update_skipped").as_deref() != Some(rel.version.as_str()) {
                    self.log.append(&tr!("update_available_log", version = rel.version));
                    self.pending_update = Some(rel);
                }
            }
            Ok(None) => {
                if manual {
                    self.show_toast(tr!("update_none", version = updates::current_version()), "success", 4000, cx);
                }
            }
            Err(e) => {
                if manual {
                    self.show_toast(tr!("update_failed", error = e), "error", 6000, cx);
                }
            }
        }
    }

    pub(super) fn offer_update(&mut self, rel: Release, manual: bool, cx: &mut Cx) {
        let url = rel.url.clone();
        let go = act(move |_this, _w, _cx| {
            crate::utils::desktop::open_url(&url);
        });
        let ver = rel.version.clone();
        let skip = act(move |_this, _w, _cx| app_config::set_value("update_skipped", json!(ver)));
        let mut d = Dialog::new(
            &tr("update_title"),
            &tr!("update_available", version = rel.version, current = updates::current_version()),
            DlgIcon::Info,
        )
        .info(&tr("update_info"))
        .button(&tr("update_download"), DlgRole::Accept, true, Some(go));
        if !manual {
            d = d.button(&tr("update_skip"), DlgRole::Reject, false, Some(skip));
        }
        d = d.button(&tr("gpu_pack_later"), DlgRole::Reject, false, None);
        self.open_dialog(d, cx);
    }
}
