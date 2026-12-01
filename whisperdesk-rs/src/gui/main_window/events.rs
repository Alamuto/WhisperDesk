//! Laço que recolhe eventos dos processos, fechamento da janela e atalhos.

use super::*;

impl MainWindow {
    // ================================================================ laço de eventos
    pub(super) fn pump(&mut self, window: &mut Window, cx: &mut Cx) {
        let mut changed = false;

        for o in self.controller.pump() {
            changed = true;
            match o {
                JobOut::Event(k, p) => self.on_job_event(&k, p, cx),
                JobOut::Finished(j, o, p) => self.on_job_finished(j, o, p, cx),
            }
        }
        let live_running = self.live.is_running();
        for o in self.live.pump() {
            changed = true;
            self.on_live_out(o, cx);
        }
        for ev in self.dropzone.pump() {
            changed = true;
            match ev {
                DzEvent::FileSelected(p, info) => self.on_file_selected(p, info, cx),
                DzEvent::StreamChanged(_) => {}
                DzEvent::PeaksChanged(p) => self.on_drop_peaks(p),
                DzEvent::PeaksFailed(m) => self.log.append(&format!("waveform: {m}")),
                DzEvent::LoadFailed(p, m) => self.on_load_failed(&p, &m, cx),
                DzEvent::Toast(m) => self.show_toast(m, "error", 5000, cx),
            }
        }
        for m in self.gpu_task.pump() {
            changed = true;
            self.on_gpu_msg(m, cx);
        }
        if let Some((manual, r)) = self.update_task.pump() {
            changed = true;
            self.on_update_result(manual, r, cx);
        }
        if self.pending_update.is_some() && self.dialogs.is_empty() && self.menu.is_none() {
            if let Some(rel) = self.pending_update.take() {
                changed = true;
                self.offer_update(rel, false, cx);
            }
        }
        if let Some((src, w)) = &self.hist_wave {
            let src = src.clone();
            let mut evs = Vec::new();
            while let Ok(ev) = w.rx.try_recv() {
                evs.push(ev);
            }
            for ev in evs {
                changed = true;
                match ev {
                    WaveEvent::Peaks(p) => {
                        if same_path(&src, &self.doc_src) {
                            self.player.set_peaks(Some(p));
                        }
                        self.hist_wave = None;
                    }
                    WaveEvent::Error(m) => self.log.append(&format!("waveform: {m}")),
                }
            }
        }
        // arquivos vindos de outra instância ("Abrir com")
        // (com um diálogo aberto ficam na fila: trocar o arquivo por baixo dele deixaria as
        // ações do diálogo apontando para o arquivo anterior)
        if let Some(rx) = crate::app_core::single_instance::EXTERNAL.get().filter(|_| self.dialogs.is_empty()) {
            while let Ok(p) = rx.try_recv() {
                changed = true;
                self.open_external_file(&p, window, cx);
            }
        }
        self.progress.tick();

        // player → transcrição
        if self.player.has_file() {
            let playing = self.player.audio.state() == PlayState::Playing;
            if playing != self.was_playing {
                self.was_playing = playing;
                self.result.set_follow_playback(playing);
                changed = true;
            }
            if playing {
                let pos = self.player.audio.position();
                self.result.highlight_segment(pos);
                changed = true;
            }
        } else if self.was_playing {
            self.was_playing = false;
            self.result.set_follow_playback(false);
        }
        if let Some(m) = self.player.audio.take_error() {
            self.log.append(&format!("{}: {m}", tr("player")));
            changed = true;
        }

        // arrasto que saiu da janela
        if self.dropzone.drag_active && !cx.has_active_drag() {
            self.end_drag(cx);
        }

        // tarefas adiadas
        let now = Instant::now();
        let mut due = Vec::new();
        self.later.retain(|(t, w)| {
            if *t <= now {
                due.push(w.clone());
                false
            } else {
                true
            }
        });
        for w in due {
            changed = true;
            match w {
                Later::Startup => self.startup_tasks(cx),
                Later::MaybeOfferGpu => {
                    if app_config::is_fresh() && !app_config::get_bool("hw_setup_done", false) && self.offer_hw_setup(cx) {
                        // a recomendação já fala do pacote GPU, se for o caso
                    } else if gpu_pack_needed() && !app_config::get_bool("gpu_pack_declined", false) {
                        self.offer_gpu_pack(false, cx);
                    }
                }
                Later::CheckUpdates => self.maybe_check_updates(),
                Later::RestoreAction => {
                    if !self.is_busy() {
                        self.action_page = "idle";
                    }
                }
                Later::AdvanceQueue => self.advance_queue(cx),
                Later::StartQueued => {
                    let cfg = self.config.get_config_dict();
                    self.on_start_transcription(cfg, window, cx);
                }
            }
        }
        if self.tick_toasts(cx) {
            changed = true;
        }
        if changed || live_running || self.controller.is_running() {
            cx.notify();
        }
    }

    // ================================================================ fechamento
    pub(super) fn should_close(&mut self, window: &mut Window, cx: &mut Cx) -> bool {
        if self.closing_confirmed {
            return true;
        }
        if self.controller.is_running() {
            let yes = act(|this, w, cx| {
                this.quitting = true;
                this.status = tr("pausing");
                this.controller.shutdown();
                this.final_cleanup(w);
                this.closing_confirmed = true;
                cx.notify();
                w.remove_window();
            });
            self.confirm(&tr("quit_title"), &tr("quit_running_msg"), yes, cx);
            // padrão do original: "Não"
            if let Some(d) = self.dialogs.last_mut() {
                for b in d.buttons.iter_mut() {
                    b.default = b.role == DlgRole::Reject;
                }
            }
            return false;
        }
        self.final_cleanup(window);
        true
    }

    pub(super) fn final_cleanup(&mut self, window: &mut Window) {
        if self.live.is_running() {
            self.quitting = true;
            self.live.shutdown();
        }
        if !window.is_maximized() {
            let s = window.bounds().size;
            app_config::set_value("window_width", json!(f32::from(s.width).round() as i64));
            app_config::set_value("window_height", json!(f32::from(s.height).round() as i64));
        }
        self.player.audio.stop();
        self.dropzone.shutdown();
        self.retire_wave();
        self.gpu_task.shutdown();
        service::close();
    }

    // ================================================================ atalhos
    pub(super) fn input_focused(&self, window: &Window, cx: &App) -> bool {
        match window.focused(cx) {
            Some(f) => f != self.focus,
            None => false,
        }
    }

    pub(super) fn player_shortcut(&mut self, window: &mut Window, cx: &mut Cx, f: impl FnOnce(&mut Player)) {
        if self.input_focused(window, cx) || !self.dialogs.is_empty() {
            cx.propagate();
            return;
        }
        if self.player.has_file() {
            f(&mut self.player);
            cx.notify();
        }
    }

    pub(super) fn on_escape(&mut self, cx: &mut Cx) {
        if self.menu.is_some() {
            self.menu = None;
        } else if !self.dialogs.is_empty() {
            self.close_dialog(cx);
        } else if self.history_open {
            self.set_history_open(false, cx);
        } else if self.log_open {
            self.set_log_open(false, cx);
        }
        cx.notify();
    }
}
