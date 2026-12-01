//! Arquivo aberto, transcrição, fila e ações sob demanda (falantes, revisão).

use super::*;

impl MainWindow {
    // ================================================================ arquivo
    pub(super) fn on_file_selected(&mut self, path: String, info: ProbeInfo, cx: &mut Cx) {
        self.current_filepath = path.clone();
        self.current_info = Some(info.clone());
        self.config.file_loaded = true;
        self.status = tr!("loaded", name = basename(&path));
        app_config::set_value("last_filepath", json!(path));
        self.retire_wave();
        let s = self.dropzone.selected_stream();
        self.player.load(&path, if s >= 0 { Some(s) } else { None }, info.duration);
        let meta = DropZone::meta_text(&path, &info);
        self.set_document(&path, &basename(&path), &meta);
        self.apply_drop_peaks_if_match();

        if let Some((jid, p)) = self.pending_resume.take() {
            if same_path(&p, &path) {
                self.start_job(&jid, true, cx);
                return;
            }
        }
        self.result.clear();
        if let Some(q) = self.pending_queue_start.clone() {
            if same_path(&q, &path) {
                self.pending_queue_start = None;
                self.after(150, Later::StartQueued);
            }
        }
    }

    pub(super) fn on_file_selected_view_only(&mut self) {
        let fp = self.current_filepath.clone();
        let Some(info) = self.current_info.clone() else { return };
        self.retire_wave();
        let s = self.dropzone.selected_stream();
        self.player.load(&fp, if s >= 0 { Some(s) } else { None }, info.duration);
        self.set_document(&fp, &basename(&fp), &DropZone::meta_text(&fp, &info));
        self.apply_drop_peaks_if_match();
    }

    pub(super) fn on_load_failed(&mut self, path: &str, msg: &str, cx: &mut Cx) {
        if let Some(q) = self.pending_queue_start.clone() {
            if same_path(&q, path) {
                self.pending_queue_start = None;
                self.queue_item_failed(&basename(path), msg, cx);
            }
        }
    }

    // ================================================================ transcrição
    pub fn on_start_clicked(&mut self, window: &mut Window, cx: &mut Cx) {
        if !self.config.start_state().1 {
            return;
        }
        let cfg = self.config.get_config_dict();
        app_config::save(&{
            let mut c = app_config::load();
            for (k, v) in cfg.iter() {
                c.insert(k.clone(), v.clone());
            }
            c
        });
        self.on_start_transcription(cfg, window, cx);
    }

    pub(super) fn fix_cfg(cfg: &mut Map<String, Value>) {
        service::fix_job_config(cfg, is_cuda_available());
    }

    pub(super) fn on_start_transcription(&mut self, mut cfg: Map<String, Value>, _window: &mut Window, cx: &mut Cx) {
        if self.is_busy() {
            return;
        }
        if !self.queue.is_empty() && !self.queue_active {
            self.queue_active = true;
            self.queue_stats = QueueStats::default();
            if self.current_filepath.is_empty() || self.current_info.is_none() {
                self.advance_queue(cx);
                return;
            }
        }
        if self.current_filepath.is_empty() || self.current_info.is_none() {
            self.show_toast(tr("no_file_msg"), "warning", 4000, cx);
            return;
        }
        if !is_file(&self.current_filepath) {
            let m = tr!("file_not_found", path = self.current_filepath);
            self.show_message(&tr("file_error"), &m, cx);
            return;
        }
        Self::fix_cfg(&mut cfg);
        let stream = self.dropzone.selected_stream();
        app_config::set_value("last_audio_stream", json!(stream));
        let dur = self.current_info.as_ref().map(|i| i.duration);
        let (jid, state) = match service::create_or_resume_job(&self.current_filepath, &cfg, stream, dur) {
            Ok(r) => r,
            Err(e) => {
                if self.queue_active {
                    let name = basename(&self.current_filepath);
                    self.queue_item_failed(&name, &e.to_string(), cx);
                    return;
                }
                self.show_error(&tr("file_error"), &e.to_string(), cx);
                return;
            }
        };
        let flag = |k: &str| cfg.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
        if state == "DONE"
            && ((flag("diarize") && !service::is_diarized(&jid)) || (flag("refine") && !service::is_refined(&jid)))
        {
            self.start_job(&jid, true, cx);
            return;
        }
        if state == "DONE" && self.queue_active {
            self.queue_stats.skipped += 1;
            self.show_toast(tr!("queue_skipped_done", name = basename(&self.current_filepath)), "info", 4000, cx);
            self.after(600, Later::AdvanceQueue);
            return;
        }
        if state == "DONE" {
            let (j1, j2) = (jid.clone(), jid.clone());
            let show = act(move |this, _w, cx| {
                this.show_job(&j1, false);
                cx.notify();
            });
            let again = act(move |this, _w, cx| {
                let _ = service::journal().reset_for_rerun(&j2);
                this.start_job(&j2, false, cx);
            });
            let d = Dialog::new(&tr("already_done_title"), &tr("already_done_msg"), DlgIcon::Info)
                .button(&tr("show_result"), DlgRole::Accept, true, Some(show))
                .button(&tr("transcribe_again"), DlgRole::Destructive, false, Some(again))
                .button(&tr("cancel"), DlgRole::Reject, false, None);
            self.open_dialog(d, cx);
            return;
        }
        self.start_job(&jid, state != "CREATED", cx);
    }

    pub(super) fn start_job(&mut self, jid: &str, resumed: bool, cx: &mut Cx) {
        if self.is_busy() {
            return;
        }
        let Some(row) = service::job(jid) else { return };
        self.job_id = Some(jid.to_string());
        self.job_started_at = Instant::now();
        let existing = if resumed { service::load_segments(jid) } else { Vec::new() };
        let src = norm_path(&row.src_path);
        if !same_path(&self.doc_src, &src) && same_path(&src, &self.current_filepath) {
            self.on_file_selected_view_only();
        }
        let had_existing = !existing.is_empty();
        self.result.begin_job(jid, existing);
        self.log.clear();
        let cfg = row.config();
        let s = |k: &str| cfg.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        self.log.append(&tr!("job_start", name = row.display_name, model = s("model_size"), device = s("device")));
        if resumed && had_existing {
            self.log.append(&tr!("job_resumed", pct = format!("{:.0}", service::job_progress(jid) * 100.0)));
        }
        self.set_busy(true, false);
        self.progress.start(&mut self.ui);
        self.progress.set_stage(&tr("stage_starting"), true);
        self.status = tr("transcribing");
        if let Err(e) = self.controller.start(jid) {
            self.set_busy(false, false);
            self.progress.stop();
            self.show_error(&tr("transcription_failed"), &e.to_string(), cx);
        }
        cx.notify();
    }

    pub(super) fn set_busy(&mut self, busy: bool, live: bool) {
        self.config.transcribing = busy;
        self.dropzone.set_busy(busy);
        self.history.enabled = !busy;
        self.ui_busy = busy;
        self.dot = if busy { Some(if live { "danger" } else { "accent" }) } else { None };
        if busy {
            self.action_page = if live { "live" } else { "progress" };
        } else {
            self.after(if live { 300 } else { 1400 }, Later::RestoreAction);
        }
    }

    pub fn on_cancel(&mut self, _window: &mut Window, cx: &mut Cx) {
        if self.controller.is_running() {
            self.controller.cancel();
            self.progress.set_pausing();
            self.log.append(&tr("pausing_log"));
            self.status = tr("pausing");
            self.dot = Some("warning");
            cx.notify();
        }
    }

    pub(super) fn on_job_event(&mut self, kind: &str, p: Value, cx: &mut Cx) {
        match kind {
            "log" => self.log.append(&payload_text(&p)),
            "state" => {
                let st = p.as_str().unwrap_or("");
                if let Some((key, indet)) = stage_of(st) {
                    self.progress.set_stage(&tr(key), indet);
                    self.status = tr(key);
                }
                if st == "TRANSCRIBING" {
                    if let Some(j) = self.job_id.clone() {
                        self.progress.begin_transcription(service::job_progress(&j), &mut self.ui);
                    }
                }
            }
            "extract_progress" | "plan_progress" | "diarize_progress" | "refine_progress" => {
                self.progress.set_stage_fraction(p.as_f64().unwrap_or(0.0));
            }
            "suggestions" => {
                let n = pv_i(&p, "count");
                self.log.append(&if n > 0 { tr!("suggestions_found", count = n) } else { tr("suggestions_none") });
            }
            "speakers" => {
                let n = pv_i(&p, "count");
                self.log.append(&tr!("speakers_found", count = n));
            }
            "download_progress" => {
                let done = pv_i(&p, "done").max(0) as u64;
                let total = (pv_i(&p, "total").max(0) as u64).max(1);
                self.progress.set_stage(&tr!("stage_downloading", done = done >> 20, total = total >> 20), false);
                self.progress.set_stage_fraction(done as f64 / total as f64);
            }
            "engine" => self.progress.set_engine(&pv_str(&p, "label")),
            "degraded" => {
                let label = pv_str(&p, "label");
                self.progress.set_engine(&label);
                self.log.append(&tr!("degraded", label = label, reason = pv_str(&p, "reason")));
                self.show_toast(tr!("degraded_short", label = label), "warning", 4000, cx);
            }
            "progress" => {
                self.progress.update_progress(pv_f(&p, "fraction"));
                self.progress.update_speed(pv_f(&p, "rtf"));
            }
            "chunk_done" => {
                self.progress.update_progress(pv_f(&p, "fraction"));
                self.progress.update_speed(pv_f(&p, "rtf"));
                self.result.append_segments(parse_segments(&p));
                self.log.append(&tr!("chunk_done", done = pv_str(&p, "done"), total = pv_str(&p, "total")));
            }
            "language" => {
                let prob = format!("{:.0}", pv_f(&p, "prob") * 100.0);
                self.log.append(&tr!("language_detected", code = pv_str(&p, "code"), prob = prob));
            }
            "warning" => {
                let s = payload_text(&p);
                self.log.append(&format!("⚠ {s}"));
                self.show_toast(s.chars().take(110).collect(), "warning", 6000, cx);
            }
            "error" => self.log.append(&format!("✖ {}: {}", pv_str(&p, "code"), pv_str(&p, "message"))),
            _ => {}
        }
    }

    pub(super) fn on_job_finished(&mut self, jid: String, outcome: String, p: Value, cx: &mut Cx) {
        self.set_busy(false, false);
        self.progress.stop();
        self.result.end_live();
        let elapsed = self.job_started_at.elapsed().as_secs_f64();
        let in_queue = self.queue_active && !self.quitting;
        match outcome.as_str() {
            "done" => {
                self.progress.set_stage(&tr("stage_done"), false);
                self.progress.update_progress(1.0);
                self.show_job(&jid, true);
                let n_sugg = service::suggestion_count(&jid);
                let audio_s = pv_f(&p, "audio_s");
                let speed = if audio_s > 0.0 && elapsed > 0.0 { format!(" · {:.1}x", audio_s / elapsed) } else { String::new() };
                let segs = p.get("segments").map(|v| v.to_string()).unwrap_or_else(|| "?".into());
                let words = p.get("words").map(|v| v.to_string()).unwrap_or_else(|| "?".into());
                self.log.append(
                    &(tr!("done_log", elapsed = format_duration(elapsed), segments = segs, words = words) + &speed),
                );
                let failed = pv_i(&p, "failed_chunks");
                if failed > 0 && !in_queue {
                    self.show_message(&tr("partial_title"), &tr!("partial_msg", count = failed), cx);
                } else if failed > 0 {
                    let m: String = tr!("partial_msg", count = failed).chars().take(140).collect();
                    self.show_toast(m, "warning", 6000, cx);
                }
                let name = service::job(&jid).map(|r| r.display_name).unwrap_or_default();
                if in_queue {
                    self.queue_stats.done += 1;
                    self.show_toast(tr!("queue_item_done", name = name), "success", 2600, cx);
                } else if n_sugg > 0 {
                    self.show_toast(
                        tr!("done_toast_suggestions", elapsed = format_duration(elapsed), count = n_sugg),
                        "success",
                        5000,
                        cx,
                    );
                } else {
                    self.show_toast(tr!("done_toast", elapsed = format_duration(elapsed)), "success", 4000, cx);
                }
                self.status = tr("transcription_complete");
                self.history.refresh();
                if in_queue {
                    self.after(1300, Later::AdvanceQueue);
                }
            }
            "paused" => {
                self.progress.set_stage(&tr("stage_paused"), false);
                self.log.append(&tr("paused_log"));
                self.status = tr("paused_status");
                self.queue_active = false;
                if !self.quitting {
                    self.show_toast(tr("paused_toast"), "info", 4000, cx);
                }
            }
            _ => {
                self.progress.set_stage(&tr("stage_failed"), false);
                let code = {
                    let c = pv_str(&p, "code");
                    if c.is_empty() {
                        "?".to_string()
                    } else {
                        c
                    }
                };
                let msg = pv_str(&p, "message");
                let short: String = msg.chars().take(800).collect();
                self.status = tr("transcription_failed");
                let jid12: String = jid.chars().take(12).collect();
                let log_path = paths::logs_dir().join(format!("worker-{jid12}.log"));
                let text = tr!("failed_msg", code = code, message = short, log = log_path.display());
                if in_queue {
                    let name = service::job(&jid).map(|r| r.display_name).unwrap_or_else(|| jid.clone());
                    self.log.append(&text);
                    self.queue_item_failed(&name, &format!("{code}: {msg}"), cx);
                    return;
                }
                self.show_error(&tr("transcription_failed"), &text, cx);
            }
        }
        cx.notify();
    }

    // ================================================================ fila
    pub(super) fn sync_queue(&mut self) {
        self.config.queue_count = self.queue.len();
    }

    pub fn on_queue_changed(&mut self, cx: &mut Cx) {
        self.sync_queue();
        cx.notify();
    }

    pub fn on_files_chosen(&mut self, paths: Vec<String>, cx: &mut Cx) {
        let paths: Vec<String> = paths.into_iter().filter(|p| !p.is_empty()).map(|p| norm_path(&p)).collect();
        if paths.is_empty() {
            return;
        }
        let rest: Vec<String> = if !self.is_busy() && !self.dropzone.busy {
            self.dropzone.load_file(&paths[0], None);
            paths[1..].to_vec()
        } else {
            paths
        };
        if !rest.is_empty() {
            let cur = self.current_filepath.clone();
            let rest: Vec<String> = rest.into_iter().filter(|x| !same_path(x, &cur)).collect();
            let n = self.queue.add(rest);
            self.sync_queue();
            if n > 0 {
                self.show_toast(tr!("queue_added", count = n), "info", 2600, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn advance_queue(&mut self, cx: &mut Cx) {
        if !self.queue_active || self.is_busy() || self.quitting {
            return;
        }
        let next = self.queue.pop_next();
        self.sync_queue();
        let Some(next) = next else {
            self.queue_active = false;
            let (d, f) = (self.queue_stats.done, self.queue_stats.failed);
            let m = tr!("queue_finished", done = d, failed = f);
            self.show_toast(m.clone(), if f == 0 { "success" } else { "warning" }, 6000, cx);
            self.log.append(&m);
            return;
        };
        self.log.append(&tr!("queue_next_log", name = basename(&next)));
        self.pending_queue_start = Some(next.clone());
        self.dropzone.load_file(&next, None);
        cx.notify();
    }

    pub(super) fn queue_item_failed(&mut self, name: &str, message: &str, cx: &mut Cx) {
        self.queue_stats.failed += 1;
        self.log.append(&format!("✖ {name}: {message}"));
        self.show_toast(tr!("queue_item_failed", name = name), "error", 5000, cx);
        self.after(900, Later::AdvanceQueue);
    }

    // ================================================================ falantes / revisão sob demanda
    pub(super) fn rerun_with(&mut self, jid: &str, need_key: &str, edit: impl Fn(&mut Map<String, Value>), reset_col: &str, cx: &mut Cx) {
        if self.is_busy() {
            self.show_toast(tr("busy_cannot_open"), "warning", 4000, cx);
            return;
        }
        let Some(row) = service::job(jid) else { return };
        if !is_file(&row.src_path) {
            self.show_toast(tr(need_key), "warning", 6000, cx);
            return;
        }
        let mut cfg = row.config();
        edit(&mut cfg);
        let txt = Value::Object(cfg).to_string();
        let _ = service::journal().update_fields(
            jid,
            &[("config_json", rusqlite::types::Value::Text(txt)), (reset_col, rusqlite::types::Value::Integer(0))],
        );
        self.start_job(jid, true, cx);
    }

    pub fn on_diarize_requested(&mut self, jid: &str, _window: &mut Window, cx: &mut Cx) {
        let n = self.config.get_config_dict().get("num_speakers").and_then(|v| v.as_i64()).unwrap_or(0);
        let n = if n == 0 { self.config.num_speakers.parse::<i64>().unwrap_or(0) } else { n };
        self.rerun_with(
            jid,
            "speakers_need_source",
            move |cfg| {
                cfg.insert("diarize".into(), json!(true));
                cfg.insert("num_speakers".into(), json!(n));
                cfg.insert("speaker_label".into(), json!(tr("speaker_n")));
            },
            "diarized",
            cx,
        );
    }

    pub fn on_refine_requested(&mut self, jid: &str, _window: &mut Window, cx: &mut Cx) {
        self.rerun_with(
            jid,
            "refine_need_source",
            |cfg| {
                cfg.insert("refine".into(), json!(true));
            },
            "refined",
            cx,
        );
    }
}
