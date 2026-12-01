//! Início e fim da gravação ao vivo e o que chega dela.

use super::*;

impl MainWindow {
    // ================================================================ ao vivo
    pub(super) fn on_mic_clicked(&mut self, window: &mut Window, cx: &mut Cx) {
        if self.live.is_running() {
            self.on_live_stop(window, cx);
            return;
        }
        if self.controller.is_running() {
            self.show_toast(tr("live_busy"), "warning", 4000, cx);
            return;
        }
        let key = app_config::get_str("mic_device");
        let source = live::Source::configured();
        let mic_name = if source.uses_mic() {
            let Some(n) = live::device_name(key.as_deref()) else {
                self.show_toast(tr("live_no_mics"), "warning", 4000, cx);
                return;
            };
            Some(n)
        } else {
            None
        };
        let sys_name = if source.uses_system() {
            let Some(n) = live::system_device_name() else {
                self.show_toast(tr("live_no_output"), "warning", 4000, cx);
                return;
            };
            Some(tr!("live_sys_device", device = n))
        } else {
            None
        };
        let dev_name = [mic_name, sys_name].into_iter().flatten().collect::<Vec<_>>().join(" + ");
        let mut cfg = self.config.get_config_dict();
        Self::fix_cfg(&mut cfg);
        cfg.insert("diarize".into(), json!(false));
        let mut saved = app_config::load();
        for (k, v) in self.config.get_config_dict() {
            saved.insert(k, v);
        }
        app_config::save(&saved);
        let jid = match self.live.start(&cfg, key.as_deref(), source, &tr("recording_prefix")) {
            Ok(j) => j,
            Err(e) => {
                let es: String = e.to_string().chars().take(120).collect();
                log::error!("Falha ao iniciar a gravação ({}): {e:#}", source.key());
                let msg = if source == live::Source::Mic { "live_mic_error" } else { "live_capture_error" };
                self.show_toast(tr!(msg, error = es), "error", 7000, cx);
                return;
            }
        };
        self.job_id = Some(jid.clone());
        self.job_started_at = Instant::now();
        self.retire_wave();
        self.player.unload();
        self.player.set_message(&tr("live_player_msg"));
        let wav = self.live.wav_path.clone();
        self.set_document(&wav, &basename(&wav), &dev_name);
        self.result.begin_job(&jid, Vec::new());
        self.log.clear();
        let model = cfg.get("model_size").and_then(|v| v.as_str()).unwrap_or("").to_string();
        self.log.append(&tr!("live_start_log", device = dev_name, model = model));
        self.set_busy(true, true);
        self.live_panel.start();
        self.status = tr("live_recording");
        cx.notify();
    }

    pub fn on_live_stop(&mut self, _window: &mut Window, cx: &mut Cx) {
        if self.live.is_running() && !self.live.is_stopping() {
            let out = self.live.stop();
            self.live_panel.set_stopping();
            self.status = tr("live_finishing");
            for o in out {
                self.on_live_out(o, cx);
            }
            cx.notify();
        }
    }

    pub(super) fn on_live_out(&mut self, o: LiveOut, cx: &mut Cx) {
        match o {
            LiveOut::Event(kind, p) => self.on_live_event(&kind, p),
            LiveOut::Level(v) => self.live_panel.meter.set_level(v),
            LiveOut::NoSignal => self.show_toast(tr("live_no_signal"), "warning", 9000, cx),
            LiveOut::Finished(jid, outcome, p) => self.on_live_finished(jid, outcome, p, cx),
        }
    }

    pub(super) fn on_live_event(&mut self, kind: &str, p: Value) {
        match kind {
            "log" => self.log.append(&payload_text(&p)),
            "state" => match p.as_str().unwrap_or("") {
                "LOADING_MODEL" => self.live_panel.status = tr("stage_loading_model"),
                "LIVE" => {
                    self.live_panel.status = tr("live_listening");
                    self.log.append(&tr("live_listening"));
                }
                _ => {}
            },
            "download_progress" => {
                let done = pv_i(&p, "done").max(0) as u64;
                let total = (pv_i(&p, "total").max(0) as u64).max(1);
                self.live_panel.status = tr!("stage_downloading", done = done >> 20, total = total >> 20);
            }
            "partial" => {
                let text = pv_str(&p, "text");
                if !self.live.is_stopping() || text.is_empty() {
                    self.result.set_partial(&text);
                }
            }
            "chunk_done" => {
                self.result.set_partial("");
                self.result.append_segments(parse_segments(&p));
            }
            "language" => {
                let prob = format!("{:.0}", pv_f(&p, "prob") * 100.0);
                self.log.append(&tr!("language_detected", code = pv_str(&p, "code"), prob = prob));
            }
            "engine" | "degraded" => self.log.append(&pv_str(&p, "label")),
            "warning" => self.log.append(&format!("⚠ {}", payload_text(&p))),
            "error" => self.log.append(&format!("✖ {}: {}", pv_str(&p, "code"), pv_str(&p, "message"))),
            _ => {}
        }
    }

    pub(super) fn on_live_finished(&mut self, jid: String, outcome: String, p: Value, cx: &mut Cx) {
        let wav = self.live.wav_path.clone();
        self.live_panel.stop();
        self.set_busy(false, true);
        self.result.end_live();
        if self.quitting {
            return;
        }
        if (outcome == "done" || outcome == "cancelled") && live::discard_empty(&jid, &wav) {
            self.show_toast(tr("live_empty"), "info", 4000, cx);
            self.result.clear();
            if is_file(&self.current_filepath) {
                self.on_file_selected_view_only();
            } else {
                self.show_empty();
            }
            self.status = tr("ready");
            cx.notify();
            return;
        }
        if outcome == "failed" {
            let e: String = format!("{}: {}", pv_str(&p, "code"), pv_str(&p, "message")).chars().take(140).collect();
            self.show_toast(tr!("live_failed", error = e), "error", 8000, cx);
        } else {
            self.show_toast(tr!("live_saved", time = format_duration(self.live.elapsed())), "success", 4000, cx);
        }
        self.show_job(&jid, false);
        self.history.refresh();
        self.status = tr("transcription_complete");
        cx.notify();
    }
}
