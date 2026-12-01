//! Renderização da janela principal.

use super::*;

impl MainWindow {
    pub(super) fn render_header(&mut self, cx: &mut Cx) -> AnyElement {
        let th = t();
        let dark = theme::is_dark();
        let hist = icon_button(
            &mut self.ui,
            cx,
            "hdr#hist",
            "history",
            36.,
            19.,
            self.history_open,
            true,
            &format!("{}  (Ctrl+H)", tr("history")),
            Some(act(|this, w, cx| this.toggle_history(w, cx))),
        );
        let theme_btn = icon_button(
            &mut self.ui,
            cx,
            "hdr#theme",
            if dark { "sun" } else { "moon" },
            36.,
            19.,
            false,
            true,
            &if dark { tr("light_mode") } else { tr("dark_mode") },
            Some(act(|this, w, cx| this.toggle_theme(w, cx))),
        );
        let more = icon_button(
            &mut self.ui,
            cx,
            "hdr#more",
            "more",
            36.,
            19.,
            false,
            true,
            &tr("more_options"),
            Some(act(|this, _w, cx| this.show_more_menu(cx))),
        )
        .relative()
        .child(track(&self.ui, "hdr#more#b"));
        div()
            .flex_none()
            .h(px(54.))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.))
            .pl(px(18.))
            .pr(px(12.))
            .bg(th.bg)
            .border_b_1()
            .border_color(th.border)
            .child(logo_mark(26.))
            .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child("WhisperDesk"))
            .child(div().flex_1())
            .child(hist)
            .child(theme_btn)
            .child(more)
            .into_any_element()
    }

    pub(super) fn mic_button(&mut self, cx: &mut Cx, id: &str, with_shortcut: bool) -> gpui::Stateful<gpui::Div> {
        let tipt = if with_shortcut { format!("{}  (Ctrl+R)", tr("record_mic_tip")) } else { tr("record_mic_tip") };
        button(
            cx,
            id,
            BtnKind::Ghost,
            &tr("record_mic"),
            Some(("mic", 15., 2.0)),
            false,
            !self.ui_busy,
            &tipt,
            Some(act(|this, w, cx| this.on_mic_clicked(w, cx))),
        )
    }

    pub(super) fn render_sidebar(&mut self, window: &Window, cx: &mut Cx) -> AnyElement {
        let th = t();
        let dz = dropzone::render(self, cx);
        let q = queue::render(self, cx);
        let cfgp = config_panel::render(self, window, cx);
        let inner = div()
            .w(px(SIDEBAR_W - 1.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .pl(px(18.))
            .pr(px(18.))
            .pt(px(18.))
            .pb(px(12.))
            .child(overline(&tr("section_file")))
            .child(dz)
            .child(q)
            .child(div().h(px(2.)))
            .child(overline(&tr("section_settings")))
            .child(cfgp);
        let sb = scrollbar(&mut self.ui, cx, "side#scroll", &self.side_scroll.clone());
        // esmaecimento nas bordas quando há conteúdo escondido (em vez de um corte seco)
        let (off, max) = (-f32::from(self.side_scroll.offset().y), f32::from(self.side_scroll.max_offset().height));
        let fade = |top: bool| {
            let (a, b) = if top { (th.surface, alpha(th.surface, 0.)) } else { (alpha(th.surface, 0.), th.surface) };
            let d = div().absolute().left_0().right(px(8.)).h(px(26.)).bg(gpui::linear_gradient(
                180.,
                gpui::linear_color_stop(a, 0.),
                gpui::linear_color_stop(b, 1.),
            ));
            if top { d.top_0() } else { d.bottom_0() }
        };
        let scroll = div()
            .flex_1()
            .min_h(px(0.))
            .relative()
            .child(
                div()
                    .id("side#scrollarea")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.side_scroll)
                    .child(inner),
            )
            .when(off > 1., |d| d.child(fade(true)))
            .when(max - off > 1., |d| d.child(fade(false)))
            .child(sb);

        // área de ação fixa
        let page = self.action_page;
        if page != self.shown_action {
            reset_page(&mut self.ui, "act", page);
            self.shown_action = page;
        }
        let body: AnyElement = match page {
            "progress" => progress::render_progress(self, cx),
            "live" => live::render(self, cx),
            _ => {
                let start = config_panel::start_button(self, cx);
                let mic = self.mic_button(cx, "side#mic", true);
                div().flex().flex_col().gap(px(4.)).child(start).child(mic).into_any_element()
            }
        };
        let action = div()
            .flex_none()
            .pl(px(18.))
            .pr(px(18.))
            .pt(px(10.))
            .pb(px(18.))
            .child(fade_page(&mut self.ui, "act", page, 8., body).h_auto());
        div()
            .flex_none()
            .w(px(SIDEBAR_W))
            .h_full()
            .flex()
            .flex_col()
            .bg(th.surface)
            .border_r_1()
            .border_color(th.border)
            .child(scroll)
            .child(action)
            .into_any_element()
    }

    pub(super) fn render_empty_page(&mut self, cx: &mut Cx) -> AnyElement {
        let th = t();
        let enabled = !self.ui_busy;
        let hov = self.ui.hv("hero", 180.);
        let drag = self.ui.v("hero#drag", if self.dropzone.drag_active { 1.0 } else { 0.0 }, 160., Ease::OutCubic);
        let h = if enabled { hov.max(drag) } else { 0.0 };
        let mut hero = div()
            .id("hero")
            .relative()
            .w_full()
            .min_h(px(250.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .p(px(32.))
            .gap(px(8.))
            .children(drop_target_bg(h, 20.))
            .child(icon_tile("upload", 64., 28., th.accent_fg, th.accent))
            .child(div().h(px(10.)))
            .child(hero_title(tr("drop_title")).text_center())
            .child(muted(tr("drop_subtitle")).text_center())
            .child(div().h(px(6.)))
            .child(faint("MP3 · WAV · M4A · FLAC · OGG · MP4 · MKV · MOV · WEBM").text_center());
        if enabled {
            hero = hoverable(hero, "hero", cx)
                .cursor_pointer()
                .on_click(cx.listener(|this, _e: &gpui::ClickEvent, _w, cx| dropzone::choose_files(this, false, cx)));
        } else {
            hero = hero.opacity(0.55);
        }
        let mic = self.mic_button(cx, "hero#mic", false);
        let recent = history::render_recent(self, cx);
        let col = div()
            .w_full()
            .max_w(px(620.))
            .flex()
            .flex_col()
            .gap(px(22.))
            .child(hero)
            .child(div().flex().flex_row().justify_center().child(mic))
            .children(recent);
        div()
            .size_full()
            .flex()
            .flex_col()
            .px(px(40.))
            .py(px(32.))
            .child(grow(div(), 2.))
            .child(div().w_full().flex().flex_row().justify_center().child(col))
            .child(grow(div(), 3.))
            .into_any_element()
    }

    pub(super) fn render_work_page(&mut self, window: &mut Window, cx: &mut Cx) -> AnyElement {
        let pl = player::render(self, cx);
        let rv = result_view::render(self, window, cx);
        let titles = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .w_full()
            .min_w(px(0.))
            .child(
                title_label(self.doc_title.clone())
                    .w_full()
                    .overflow_hidden()
                    .line_clamp(1).text_ellipsis(),
            )
            .child(hint(self.doc_meta.clone()));
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(14.))
            .px(px(24.))
            .py(px(20.))
            .child(titles)
            .child(card().pl(px(16.)).pt(px(12.)).pr(px(18.)).pb(px(12.)).child(pl))
            .child(
                card()
                    .flex_1()
                    .min_h(px(0.))
                    .pl(px(18.))
                    .pt(px(16.))
                    .pr(px(12.))
                    .pb(px(10.))
                    .child(rv),
            )
            .into_any_element()
    }

    pub(super) fn render_footer(&mut self, cx: &mut Cx) -> AnyElement {
        let th = t();
        let dot = self.dot.map(|k| {
            let c = match k {
                "danger" => th.danger,
                "warning" => th.warning,
                _ => th.accent,
            };
            pulse_dot(&mut self.ui, c, 10.)
        });
        let (chip_text, chip_tip, clickable) = self.gpu_chip_text();
        let mut gpu = with_tip(div().id("ftr#gpu").flex_none().child(chip(chip_text, ChipKind::Plain)), chip_tip);
        if clickable && !self.gpu_task.is_running() {
            gpu = gpu.cursor_pointer().on_click(cx.listener(|this, _e: &gpui::ClickEvent, _w, cx| {
                if !this.gpu_task.is_running() && gpu_pack_needed() {
                    this.offer_gpu_pack(true, cx);
                }
            }));
        }
        let log_btn = button(
            cx,
            "ftr#log",
            BtnKind::Ghost,
            &tr("tech_log"),
            Some(("terminal", 14., 2.0)),
            self.log_open,
            true,
            "Ctrl+L",
            Some(act(|this, _w, cx| this.set_log_open(!this.log_open, cx))),
        );
        div()
            .flex_none()
            .h(px(32.))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .pl(px(16.))
            .pr(px(10.))
            .bg(th.bg)
            .border_t_1()
            .border_color(th.border)
            .children(dot)
            .child(faint(self.status.clone()).flex_1().min_w(px(0.)).overflow_hidden().line_clamp(1).text_ellipsis())
            .child(gpu)
            .child(log_btn)
            .into_any_element()
    }

    pub(super) fn render_toasts(&mut self, window: &Window, cx: &mut Cx) -> Option<AnyElement> {
        if self.toasts.is_empty() {
            return None;
        }
        let host_w = f32::from(window.viewport_size().width);
        let mut col = div().flex().flex_col_reverse().items_center().gap(px(10.));
        let items: Vec<Toast> = self.toasts.iter().map(|s| s.toast.clone()).collect();
        for tst in items {
            let k = format!("toast#{}", tst.id);
            let (o, y) = if tst.closing {
                (self.ui.v(&format!("{k}#o"), 0.0, 180., Ease::InCubic), self.ui.v(&format!("{k}#y"), 8.0, 180., Ease::InCubic))
            } else {
                (
                    self.ui.v_from(&format!("{k}#o"), 0.0, 1.0, 220., Ease::OutCubic),
                    self.ui.v_from(&format!("{k}#y"), 16.0, 0.0, 300., Ease::OutCubic),
                )
            };
            let id = tst.id;
            let card = toast_card(&tst, host_w)
                .id(SharedString::from(k))
                .relative()
                .top(px(y))
                .opacity(o)
                .cursor_pointer()
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _e: &gpui::MouseUpEvent, _w, cx| {
                        this.dismiss_toast(id);
                        cx.notify();
                    }),
                );
            col = col.child(card);
        }
        let root = div().absolute().left_0().right_0().bottom(px(62.)).flex().flex_row().justify_center().child(col);
        Some(gpui::deferred(root).with_priority(1).into_any_element())
    }

    pub(super) fn render_overlay(&mut self) -> Option<AnyElement> {
        let th = t();
        let o = self.ui.v("ovl#o", if self.dropzone.drag_active { 1.0 } else { 0.0 }, 160., Ease::OutCubic);
        if o <= 0.01 {
            return None;
        }
        let grow_f = 0.9 + 0.1 * o;
        let d = 80.0 * grow_f;
        let inner = div()
            .absolute()
            .top(px(18.))
            .left(px(18.))
            .right(px(18.))
            .bottom(px(18.))
            .rounded(px(20.))
            .bg(alpha(th.accent, 0.05))
            .child(dashed_frame(1.0, 20., (12., 10.), 2., th.accent, th.accent))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .size(px(80.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .size(px(d))
                                    .rounded_full()
                                    .bg(alpha(th.accent, 0.16))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon_s("upload", 36., th.accent_fg, 2.0)),
                            ),
                    )
                    .child(
                        div()
                            .mt(px(12.))
                            .h(px(30.))
                            .flex()
                            .items_center()
                            .text_size(px(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(th.text)
                            .child(self.drag_title.clone()),
                    )
                    .child(
                        div()
                            .mt(px(2.))
                            .h(px(22.))
                            .flex()
                            .items_center()
                            .text_size(px(13.))
                            .text_color(th.text2)
                            .child(self.drag_sub.clone()),
                    ),
            );
        let root = div().absolute().top_0().left_0().size_full().opacity(o).bg(alpha(th.bg, 0.86)).child(inner);
        Some(gpui::deferred(root).with_priority(4).into_any_element())
    }
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Cx) -> impl IntoElement {
        self.ui.begin_frame();
        let th = t();

        // Atalhos só chegam pelo caminho do foco: se o foco sumiu (ou ficou num campo que saiu
        // da tela, como o filtro da gaveta fechada), devolve à raiz.
        // (o filtro também fica desabilitado, como no original, quando o histórico está vazio)
        let filter_off = !self.history_open || self.history.rows.is_empty();
        let filter_hidden = filter_off && self.history.filter.read(cx).focus_handle(cx).is_focused(window);
        if filter_hidden || window.focused(cx).is_none() {
            window.focus(&self.focus);
        }

        let header = self.render_header(cx);
        let sidebar = self.render_sidebar(window, cx);

        // área de conteúdo
        let page = self.page;
        if page != self.shown_page {
            reset_page(&mut self.ui, "content", page);
            self.shown_page = page;
        }
        let page_el = if page == "work" { self.render_work_page(window, cx) } else { self.render_empty_page(cx) };
        let content = div()
            .flex_1()
            .min_h(px(0.))
            .relative()
            .overflow_hidden()
            .child(fade_page(&mut self.ui, "content", page, 12., page_el));

        // gaveta do log (rodapé)
        let lh = self.ui.v(
            "log#h",
            if self.log_open { LOG_H } else { 0.0 },
            if self.log_open { 300. } else { 240. },
            if self.log_open { Ease::OutCubic } else { Ease::InOutCubic },
        );
        let log_drawer = if lh > 0.5 {
            let body = progress::render_log(self, cx);
            Some(
                div()
                    .flex_none()
                    .h(px(lh))
                    .w_full()
                    .relative()
                    .overflow_hidden()
                    .bg(th.surface)
                    .border_t_1()
                    .border_color(th.border)
                    .child(div().absolute().top_0().left_0().right_0().h(px(LOG_H)).child(body)),
            )
        } else {
            None
        };
        let column = div().flex_1().min_w(px(0.)).h_full().flex().flex_col().child(content).children(log_drawer);

        // gaveta do histórico (direita)
        let hw = self.ui.v(
            "hist#w",
            if self.history_open { HISTORY_W } else { 0.0 },
            if self.history_open { 300. } else { 240. },
            if self.history_open { Ease::OutCubic } else { Ease::InOutCubic },
        );
        let hist_drawer = if hw > 0.5 {
            let body = history::render_panel(self, window, cx);
            Some(
                div()
                    .flex_none()
                    .w(px(hw))
                    .h_full()
                    .relative()
                    .overflow_hidden()
                    .bg(th.surface)
                    .border_l_1()
                    .border_color(th.border)
                    .child(div().absolute().top_0().bottom_0().left_0().w(px(HISTORY_W)).child(body)),
            )
        } else {
            None
        };

        let body = div().flex_1().min_h(px(0.)).flex().flex_row().child(sidebar).child(column).children(hist_drawer);
        let footer = self.render_footer(cx);

        let toasts = self.render_toasts(window, cx);
        let overlay = self.render_overlay();
        let menu = render_menu(self, window, cx);
        let dialog = render_dialog(self, window, cx);

        let root = div()
            .id("root")
            .key_context("MainWindow")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(th.bg)
            .text_color(th.text)
            .font_family(ui_font())
            .text_size(px(13.))
            .line_height(relative(1.35))
            .capture_any_mouse_down(|_e, _w, _cx| bump_press())
            .on_action(cx.listener(|this, _: &OpenFiles, _w, cx| dropzone::choose_files(this, true, cx)))
            .on_action(cx.listener(|this, _: &ToggleMic, w, cx| this.on_mic_clicked(w, cx)))
            .on_action(cx.listener(|this, _: &StartJob, w, cx| this.on_start_clicked(w, cx)))
            .on_action(cx.listener(|this, _: &ExportMenu, _w, cx| this.show_export_menu(cx)))
            .on_action(cx.listener(|this, _: &ToggleHistory, w, cx| this.toggle_history(w, cx)))
            .on_action(cx.listener(|this, _: &ToggleLog, _w, cx| this.set_log_open(!this.log_open, cx)))
            .on_action(cx.listener(|this, _: &PlayPause, w, cx| this.player_shortcut(w, cx, |p| p.audio.toggle_play_pause())))
            .on_action(cx.listener(|this, _: &SeekBack, w, cx| this.player_shortcut(w, cx, |p| p.audio.seek_relative(-5.0))))
            .on_action(cx.listener(|this, _: &SeekFwd, w, cx| this.player_shortcut(w, cx, |p| p.audio.seek_relative(5.0))))
            .on_action(cx.listener(|this, _: &EscapeKey, _w, cx| this.on_escape(cx)))
            .on_action(cx.listener(|this, _: &EditCurrent, w, cx| {
                if this.input_focused(w, cx) || this.page != "work" {
                    cx.propagate();
                    return;
                }
                result_view::edit_current(this, w, cx);
            }))
            .on_action(cx.listener(|this, _: &CopyText, w, cx| {
                if this.input_focused(w, cx) || this.page != "work" {
                    cx.propagate();
                    return;
                }
                result_view::copy_text(this, cx);
            }))
            .on_action(cx.listener(|this, _: &UndoEdit, w, cx| {
                if this.input_focused(w, cx) || this.page != "work" {
                    cx.propagate();
                    return;
                }
                result_view::undo_redo(this, false, cx);
            }))
            .on_action(cx.listener(|this, _: &RedoEdit, w, cx| {
                if this.input_focused(w, cx) || this.page != "work" {
                    cx.propagate();
                    return;
                }
                result_view::undo_redo(this, true, cx);
            }))
            .on_action(cx.listener(|this, _: &FindText, w, cx| {
                if this.page == "work" {
                    result_view::focus_search(this, w, cx);
                }
            }))
            .on_drag_move(cx.listener(|this, e: &DragMoveEvent<ExternalPaths>, _w, cx| {
                let paths = e.drag(cx).clone();
                this.on_drag_over(&paths, cx);
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _w, cx| this.on_drop(paths, cx)))
            .child(header)
            .child(body)
            .child(footer)
            .children(toasts)
            .children(overlay)
            .children(menu)
            .children(dialog);
        self.ui.end_frame(window);
        root
    }
}
