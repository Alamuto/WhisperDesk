//! Ações sobre a transcrição que precisam da janela: copiar, buscar, editar, sugestões, falantes,
//! desfazer e exportar, mais os menus que as oferecem.

use super::*;

// ====================================================================== ações (precisam da janela)
pub(super) fn toast(this: &mut MainWindow, msg: impl Into<String>, kind: &str, ms: u64, cx: &mut Cx) {
    this.show_toast(msg.into(), kind, ms, cx);
}

pub fn copy_text(this: &mut MainWindow, cx: &mut Cx) {
    let rv = &this.result;
    let sel = rv.selected_rows();
    let segs: Vec<Segment> = if sel.len() > 1 || (sel.len() == 1 && rv.list_focused) {
        sel.iter().map(|&r| rv.segs[r].raw.clone()).collect()
    } else {
        rv.segments()
    };
    if segs.is_empty() {
        return;
    }
    let text = to_txt(&segs, false);
    let n = text.trim_end().chars().count();
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    toast(this, tr!("copied", count = n), "success", 2500, cx);
}

pub fn focus_search(this: &mut MainWindow, window: &mut Window, cx: &mut Cx) {
    let s = this.result.search.clone();
    window.focus(&s.focus_handle(cx));
    s.update(cx, |i, cx| i.select_all_text(cx));
    this.result.list_focused = false;
}

/// Põe `q` na busca da transcrição aberta (destaca e vai à primeira ocorrência).
pub fn set_search(this: &mut MainWindow, q: &str, cx: &mut Cx) {
    let s = this.result.search.clone();
    s.update(cx, |i, cx| i.set_text(q.to_string(), cx));
    // abrir a transcrição pede para limpar a busca no próximo render; aqui ela é intencional
    this.result.search_clear_pending = false;
    this.result.on_search_changed(q);
    cx.notify();
}

pub(super) fn clear_search(this: &mut MainWindow, cx: &mut Cx) {
    let s = this.result.search.clone();
    s.update(cx, |i, cx| i.set_text("", cx));
    this.result.on_search_changed("");
    cx.notify();
}

pub fn edit_current(this: &mut MainWindow, window: &mut Window, cx: &mut Cx) {
    let row = this.result.current.unwrap_or_else(|| this.result.list.logical_scroll_top().item_ix);
    if row < this.result.segs.len() {
        edit_row(this, row, window, cx);
    }
}

pub(super) fn edit_row(this: &mut MainWindow, row: usize, window: &mut Window, cx: &mut Cx) {
    if !this.result.editable || row >= this.result.segs.len() {
        return;
    }
    // fecha um editor aberto antes (salvando)
    commit_edit(this, cx);
    let body = this.result.segs[row].body().to_string();
    let input = cx.new(|cx| {
        let mut i = TextInput::new(cx, "").multiline();
        i.set_text(body.clone(), cx);
        i.select_all_text(cx);
        i
    });
    cx.subscribe_in(&input, window, move |this: &mut MainWindow, _inp, ev: &InputEvent, _w, cx| match ev {
        InputEvent::Submit | InputEvent::Blur => {
            commit_edit(this, cx);
            cx.notify();
        }
        InputEvent::Cancel => {
            cancel_edit(this);
            cx.notify();
        }
        _ => {}
    })
    .detach();
    window.focus(&input.focus_handle(cx));
    this.result.list.scroll_to_reveal_item(row);
    this.result.set_current(row);
    this.result.editing = Some((row, input));
    this.result.list.splice(row..row + 1, 1);
    this.ui.restart("rv#edit", 0.0, 1.0, 140., Ease::OutCubic);
    cx.notify();
}

pub(super) fn cancel_edit(this: &mut MainWindow) {
    if let Some((row, _)) = this.result.editing.take() {
        if row < this.result.segs.len() {
            this.result.list.splice(row..row + 1, 1);
        }
    }
}

pub(super) fn commit_edit(this: &mut MainWindow, cx: &mut Cx) {
    let Some((row, input)) = this.result.editing.take() else { return };
    if row >= this.result.segs.len() {
        return;
    }
    this.result.list.splice(row..row + 1, 1);
    let text = norm_ws(&input.read(cx).text());
    let seg = &this.result.segs[row];
    if text.is_empty() || text == norm_ws(seg.body()) {
        return;
    }
    let Some(jid) = this.result.job_id.clone() else { return };
    let before = this.result.before(&[seg.raw.key]);
    match service::edit_segment(&jid, seg.raw.key, &text) {
        Ok(new) => {
            this.result.record(before);
            this.result.replace_row(row, new);
            relayout(this);
            toast(this, tr("segment_saved"), "success", 2500, cx);
        }
        Err(e) => toast(this, format!("{}: {e}", tr("edit_failed")), "error", 5000, cx),
    }
}

pub(super) fn relayout(this: &mut MainWindow) {
    if !this.result.query.is_empty() {
        this.result.recompute_matches();
    }
    this.result.update_state();
}

pub(super) fn restore_row(this: &mut MainWindow, row: usize, cx: &mut Cx) {
    let Some(jid) = this.result.job_id.clone() else { return };
    let key = this.result.segs[row].raw.key;
    let before = this.result.before(&[key]);
    if let Ok(Some(new)) = service::restore_segment(&jid, key) {
        this.result.record(before);
        this.result.replace_row(row, new);
        relayout(this);
        toast(this, tr("segment_restored"), "info", 2500, cx);
    }
}

pub(super) fn resolve_row(this: &mut MainWindow, row: usize, accept: bool, cx: &mut Cx) {
    let Some(jid) = this.result.job_id.clone() else { return };
    if row >= this.result.segs.len() || this.result.segs[row].sugg_text.is_none() {
        return;
    }
    let key = this.result.segs[row].raw.key;
    let before = this.result.before(&[key]);
    let r = if accept { service::accept_suggestion(&jid, key) } else { service::reject_suggestion(&jid, key) };
    match r {
        Ok(Some(new)) => {
            this.result.record(before);
            this.result.replace_row(row, new);
            relayout(this);
            if accept {
                toast(this, tr("suggestion_accepted"), "success", 2500, cx);
            }
        }
        Ok(None) => {}
        Err(e) => toast(this, format!("{}: {e}", tr("edit_failed")), "error", 5000, cx),
    }
    cx.notify();
}

pub fn accept_all_suggestions(this: &mut MainWindow, cx: &mut Cx) {
    let Some(jid) = this.result.job_id.clone() else { return };
    let before = this.result.before(&service::pending_suggestion_keys(&jid));
    let n = service::accept_all_suggestions(&jid);
    this.result.record(before);
    this.result.reload_rows();
    if n > 0 {
        toast(this, tr!("suggestions_accepted_all", count = n), "success", 2500, cx);
    }
}

pub fn reject_all_suggestions(this: &mut MainWindow, cx: &mut Cx) {
    let Some(jid) = this.result.job_id.clone() else { return };
    let before = this.result.before(&service::pending_suggestion_keys(&jid));
    let n = service::reject_all_suggestions(&jid);
    this.result.record(before);
    this.result.reload_rows();
    if n > 0 {
        toast(this, tr!("suggestions_kept_all", count = n), "info", 2500, cx);
    }
}

pub(super) fn rename_speaker(this: &mut MainWindow, old: String, window: &mut Window, cx: &mut Cx) {
    if this.result.job_id.is_none() {
        return;
    }
    let label = tr!("rename_speaker_label", name = old);
    let old2 = old.clone();
    this.ask_text(
        &tr("rename_speaker_title"),
        &label,
        &old,
        Rc::new(move |this: &mut MainWindow, new: String, _w: &mut Window, cx: &mut Cx| {
            let new = norm_ws(&new);
            if new.is_empty() || new == old2 {
                return;
            }
            let Some(jid) = this.result.job_id.clone() else { return };
            let before = this.result.before(&service::speaker_keys(&jid, &old2));
            service::rename_speaker(&jid, &old2, &new);
            this.result.record(before);
            let segs = Rc::make_mut(&mut this.result.segs);
            for s in segs.iter_mut() {
                if s.speaker.as_deref() == Some(old2.as_str()) {
                    let mut raw = s.raw.clone();
                    raw.speaker = Some(new.clone());
                    *s = Seg::new(raw);
                }
            }
            this.result.rebuild_speakers();
            let n = this.result.segs.len();
            this.result.list.reset(n);
            relayout(this);
            toast(this, tr!("speaker_renamed", name = new), "success", 2500, cx);
        }),
        window,
        cx,
    );
}

pub(super) fn set_speaker(this: &mut MainWindow, name: Option<String>, cx: &mut Cx) {
    let Some(jid) = this.result.job_id.clone() else { return };
    let mut changed = 0;
    let rows = this.result.target_rows();
    let keys: Vec<_> = rows.iter().filter_map(|&r| this.result.segs.get(r)).map(|s| s.raw.key).collect();
    let before = this.result.before(&keys);
    for row in rows {
        let seg = &this.result.segs[row];
        if seg.speaker == name {
            continue;
        }
        service::set_segment_speaker(&jid, seg.raw.key, name.as_deref());
        let mut raw = seg.raw.clone();
        raw.speaker = name.clone();
        this.result.replace_row(row, raw);
        changed += 1;
    }
    if changed > 0 {
        this.result.record(before);
        let n = this.result.segs.len();
        this.result.list.reset(n);
        relayout(this);
    }
    cx.notify();
}

/// Ctrl+Z (`redo` = false) e Ctrl+Y: volta os trechos ao estado guardado e recarrega a lista.
pub fn undo_redo(this: &mut MainWindow, redo: bool, cx: &mut Cx) {
    if !this.result.editable || this.result.editing.is_some() {
        return;
    }
    let rv = &mut this.result;
    let Some(step) = (if redo { rv.redo.pop() } else { rv.undo.pop() }) else {
        return;
    };
    if rv.job_id.as_deref() != Some(step.job_id.as_str()) {
        rv.clear_undo();
        return;
    }
    let snaps = if redo { &step.after } else { &step.before };
    match service::restore_snapshots(&step.job_id, snaps) {
        Ok(()) => {
            // o trecho afetado fica à vista e marcado
            let first = snaps.iter().map(|s| s.key).collect::<Vec<_>>();
            rv.reload_rows();
            rv.rebuild_speakers();
            if let Some(row) = rv.segs.iter().position(|s| first.contains(&s.raw.key)) {
                rv.scroll_center(row);
                rv.set_current(row);
            }
            if redo {
                rv.undo.push(step);
            } else {
                rv.redo.push(step);
            }
            toast(this, tr(if redo { "edit_redone" } else { "edit_undone" }), "info", 2000, cx);
        }
        Err(e) => {
            rv.clear_undo();
            toast(this, format!("{}: {e}", tr("edit_failed")), "error", 5000, cx);
        }
    }
    cx.notify();
}

pub(super) fn new_speaker(this: &mut MainWindow, window: &mut Window, cx: &mut Cx) {
    let n = this.result.speakers.len() + 1;
    this.ask_text(
        &tr("new_speaker_title"),
        &tr("new_speaker_label"),
        &tr!("speaker_n", n = n),
        Rc::new(|this: &mut MainWindow, name: String, _w: &mut Window, cx: &mut Cx| {
            let name = norm_ws(&name);
            if !name.is_empty() {
                set_speaker(this, Some(name), cx);
            }
        }),
        window,
        cx,
    );
}

pub fn export(this: &mut MainWindow, fmt: &'static str, cx: &mut Cx) {
    let Some(jid) = this.result.job_id.clone() else { return };
    if this.result.segs.is_empty() {
        return;
    }
    let Some(&(_, _label, ext)) = EXPORT_FORMATS.iter().find(|f| f.0 == fmt) else { return };
    let row = service::job(&jid);
    let base_name = row.as_ref().map(|r| r.display_name.clone()).unwrap_or_else(|| "transcricao".into());
    let mut base = std::path::Path::new(&base_name)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or(base_name.clone());
    if fmt == "txt_ts" {
        base.push_str("_tempos");
    }
    let last_dir = app_config::get_str("last_export_dir")
        .filter(|s| !s.is_empty())
        .or_else(|| {
            row.as_ref()
                .and_then(|r| std::path::Path::new(&r.src_path).parent().map(|p| p.to_string_lossy().to_string()))
        })
        .unwrap_or_default();
    let dir = if last_dir.is_empty() {
        std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).map(PathBuf::from).unwrap_or_default()
    } else {
        PathBuf::from(last_dir)
    };
    let name = format!("{base}{ext}");
    let rx = cx.prompt_for_new_path(&dir, Some(&name));
    cx.spawn(async move |weak, cx| {
        let Ok(Ok(Some(mut path))) = rx.await else { return };
        if !path.to_string_lossy().to_lowercase().ends_with(ext) {
            let mut s = path.into_os_string();
            s.push(ext);
            path = PathBuf::from(s);
        }
        let _ = weak.update(cx, |this, cx| {
            if let Err(e) = service::export(&jid, fmt, &path, None, SubtitleLayout::from_config(&app_config::load())) {
                this.show_message(&tr("export_error"), &format!("{e}"), cx);
                return;
            }
            if let Some(p) = path.parent() {
                app_config::set_value("last_export_dir", serde_json::Value::String(p.to_string_lossy().to_string()));
            }
            let fname = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            this.show_toast(tr!("exported_to", name = fname), "success", 3500, cx);
            cx.notify();
        });
    })
    .detach();
}

pub fn export_items() -> Vec<MenuItem> {
    let mut items: Vec<MenuItem> = EXPORT_FORMATS
        .iter()
        .map(|&(key, label, _)| {
            let k = format!("fmt_{key}");
            let t = tr(&k);
            let text = if t != k { t } else { label.to_string() };
            MenuItem::new(text, act(move |this, _w, cx| export(this, key, cx)))
        })
        .collect();
    items.push(MenuItem::sep());
    items.push(MenuItem::sub(tr("subtitle_layout"), subtitle_layout_items()));
    items
}

/// Predefinições do formato das legendas (SRT/VTT); a escolha fica salva na configuração.
pub(super) fn subtitle_layout_items() -> Vec<MenuItem> {
    let current = SubtitleLayout::from_config(&app_config::load());
    [(SubtitleLayout::default(), "subtitle_standard"), (SubtitleLayout::VERTICAL, "subtitle_vertical")]
        .into_iter()
        .map(|(lay, key)| {
            MenuItem::new(
                tr(key),
                act(move |_this, _w, _cx| {
                    app_config::set_value(SubtitleLayout::KEY_MAX_LINE, serde_json::json!(lay.max_line));
                    app_config::set_value(SubtitleLayout::KEY_LINES, serde_json::json!(lay.max_lines));
                }),
            )
            .checked(current == lay)
            .tip(tr(&format!("{key}_tip")))
        })
        .collect()
}

pub(super) fn more_items(this: &MainWindow) -> Vec<MenuItem> {
    let rv = &this.result;
    let n = rv.segs.len();
    let has_job = rv.has_job();
    let mut items = vec![
        MenuItem::new(
            tr("show_confidence"),
            act(|this, _w, cx| {
                this.result.show_conf = !this.result.show_conf;
                app_config::set_value("show_confidence", serde_json::Value::Bool(this.result.show_conf));
                cx.notify();
            }),
        )
        .checked(rv.show_conf)
        .tip(tr("show_confidence_tip")),
        MenuItem::sep(),
    ];
    if has_job && !rv.live && !rv.is_legacy() {
        let diar = !rv.speakers.is_empty();
        items.push(
            MenuItem::new(
                if diar { tr("redo_speakers") } else { tr("identify_speakers") },
                act(|this, w, cx| {
                    if let Some(j) = this.result.job_id.clone() {
                        this.on_diarize_requested(&j, w, cx);
                    }
                }),
            )
            .tip(tr("identify_speakers_tip")),
        );
        if !rv.translated {
        items.push(
            MenuItem::new(
                if rv.refined { tr("review_again") } else { tr("review_doubtful") },
                act(|this, w, cx| {
                    if let Some(j) = this.result.job_id.clone() {
                        this.on_refine_requested(&j, w, cx);
                    }
                }),
            )
            .tip(tr("review_doubtful_tip")),
        );
        }
    }
    items.push(
        MenuItem::new(tr("edit_segment"), act(|this, w, cx| edit_current(this, w, cx)))
            .shortcut("F2")
            .enabled(rv.editable),
    );
    items.push(
        MenuItem::new(tr("undo_edit"), act(|this, _w, cx| undo_redo(this, false, cx)))
            .icon("undo")
            .shortcut("Ctrl+Z")
            .enabled(rv.can_undo()),
    );
    items.push(
        MenuItem::new(tr("redo_edit"), act(|this, _w, cx| undo_redo(this, true, cx)))
            .shortcut("Ctrl+Y")
            .enabled(rv.can_redo()),
    );
    items.push(MenuItem::sep());
    items.push(
        MenuItem::new(
            tr("clear"),
            act(|this, _w, cx| {
                this.result.clear();
                cx.notify();
            }),
        )
        .enabled(n > 0 && !rv.live),
    );
    items
}

pub(super) fn context_items(this: &MainWindow, row: Option<usize>) -> Vec<MenuItem> {
    let rv = &this.result;
    let th = t();
    let _ = th;
    let mut items = Vec::new();
    if let Some(row) = row {
        let seg = &rv.segs[row];
        let start = seg.start_ms as f64 / 1000.0;
        items.push(MenuItem::new(tr("play_from_here"), act(move |this, w, cx| this.on_timestamp_clicked(start, w, cx))));
        items.push(MenuItem::new(tr("copy_selection"), act(|this, _w, cx| copy_text(this, cx))));
        if rv.editable && seg.sugg_text.is_some() {
            items.push(MenuItem::sep());
            items.push(
                MenuItem::new(tr("accept_suggestion"), act(move |this, _w, cx| resolve_row(this, row, true, cx)))
                    .icon("check"),
            );
            items.push(
                MenuItem::new(tr("keep_original"), act(move |this, _w, cx| resolve_row(this, row, false, cx)))
                    .icon("close"),
            );
        }
        if rv.editable {
            items.push(MenuItem::sep());
            items.push(MenuItem::new(tr("edit_segment"), act(move |this, w, cx| edit_row(this, row, w, cx))).icon("pencil"));
            if seg.raw.edited {
                items.push(
                    MenuItem::new(tr("restore_original"), act(move |this, _w, cx| restore_row(this, row, cx))).icon("undo"),
                );
            }
            if let Some(sp) = seg.speaker.clone() {
                let sp2 = sp.clone();
                items.push(
                    MenuItem::new(tr!("rename_speaker", name = sp), act(move |this, w, cx| rename_speaker(this, sp2.clone(), w, cx)))
                        .icon("users"),
                );
            }
            if !rv.speakers.is_empty() {
                let mut sub: Vec<MenuItem> = rv
                    .speakers
                    .iter()
                    .map(|name| {
                        let n2 = name.clone();
                        MenuItem::new(name.clone(), act(move |this, _w, cx| set_speaker(this, Some(n2.clone()), cx)))
                            .checked(seg.speaker.as_deref() == Some(name.as_str()))
                    })
                    .collect();
                sub.push(MenuItem::sep());
                sub.push(MenuItem::new(tr("new_speaker"), act(|this, w, cx| new_speaker(this, w, cx))));
                items.push(MenuItem::sub(tr("change_speaker"), sub));
            }
        }
        items.push(MenuItem::sep());
    }
    items.push(MenuItem::new(
        tr("copy_all"),
        act(|this, _w, cx| {
            let segs = this.result.segments();
            cx.write_to_clipboard(ClipboardItem::new_string(to_txt(&segs, false)));
        }),
    ));
    if rv.job_id.is_some() && !rv.segs.is_empty() && !rv.live {
        items.push(MenuItem::sub(tr("export"), export_items()));
    }
    items
}
