//! Renderização: cada linha da transcrição e a lista inteira.

use super::*;

// ====================================================================== linhas
pub(super) struct RowCtx {
    segs: Rc<Vec<Seg>>,
    speakers: Rc<Vec<String>>,
    active_row: Option<usize>,
    active_word: Option<usize>,
    selected: Rc<BTreeSet<usize>>,
    match_rows: Rc<HashSet<usize>>,
    query: String,
    editable: bool,
    show_conf: bool,
    editing: Option<(usize, Entity<TextInput>)>,
    edit_fade: f32,
    sugg_fade: f32,
    weak: WeakEntity<MainWindow>,
    hover_char: Rc<Cell<Option<(usize, usize)>>>,
}

pub(super) fn upd<E: 'static>(
    weak: &WeakEntity<MainWindow>,
    f: impl Fn(&mut MainWindow, &E, &mut Window, &mut Cx) + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    let weak = weak.clone();
    move |e, w, cx| {
        let _ = weak.update(cx, |this, cx| f(this, e, w, cx));
    }
}

/// Faixas de estilo sem sobreposição a partir de várias camadas.
pub(super) fn merge_highlights(len: usize, layers: Vec<(usize, usize, HighlightStyle)>) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    if layers.is_empty() {
        return Vec::new();
    }
    let mut pts: Vec<usize> = vec![0, len];
    for (a, b, _) in &layers {
        pts.push((*a).min(len));
        pts.push((*b).min(len));
    }
    pts.sort_unstable();
    pts.dedup();
    let mut out: Vec<(std::ops::Range<usize>, HighlightStyle)> = Vec::new();
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        if a >= b {
            continue;
        }
        let mut st = HighlightStyle::default();
        let mut any = false;
        for (la, lb, s) in &layers {
            if *la <= a && b <= *lb {
                st = st.highlight(*s);
                any = true;
            }
        }
        if any {
            out.push((a..b, st));
        }
    }
    out
}

pub(super) fn find_all_ci(text: &str, q: &str) -> Vec<(usize, usize)> {
    search::find_all(text, q)
}

pub(super) fn pill_text_w(s: &str) -> f32 {
    // aproximação da largura (fonte 12px semibold) + 22 de respiro
    s.chars().count() as f32 * 6.6 + 22.0
}

pub(super) fn render_row(c: &RowCtx, row: usize) -> AnyElement {
    let th = t();
    let Some(seg) = c.segs.get(row) else { return div().into_any_element() };
    let active = c.active_row == Some(row);
    let selected = c.selected.contains(&row);
    let matched = c.match_rows.contains(&row);
    let bg: Option<Hsla> = if selected {
        Some(th.selected_bg)
    } else if active {
        Some(th.active_bg)
    } else if matched {
        Some(th.match_bg)
    } else {
        None
    };
    let weak = &c.weak;

    // ---- coluna do tempo
    let start = seg.start_ms as f64 / 1000.0;
    let mut ts = div()
        .id(SharedString::from(format!("rv#ts{row}")))
        .flex_none()
        .w(px(TS_W))
        .flex()
        .flex_col()
        .gap(px(3.))
        .pt(px(1.))
        .cursor_pointer()
        .child(
            div()
                .font_family(mono_font())
                .text_size(px(12.))
                .text_color(if active { th.accent_fg } else { th.text3 })
                .child(fmt_short(seg.start_ms)),
        )
        .on_click(upd(weak, move |this, _e: &ClickEvent, w, cx| this.on_timestamp_clicked(start, w, cx)));
    if seg.raw.edited {
        ts = ts.child(div().w(px(14.)).h(px(2.5)).rounded(px(1.25)).bg(th.edited)).tooltip(tip(tr("edited_tip")));
    }

    // ---- texto principal
    let editing = c.editing.as_ref().filter(|(r, _)| *r == row).map(|(_, e)| e.clone());
    let main: AnyElement = if let Some(input) = editing {
        div()
            .w_full()
            .bg(th.surface)
            .border(px(1.5))
            .border_color(th.accent)
            .rounded(px(7.))
            .px(px(6.))
            .py(px(3.))
            .opacity(c.edit_fade)
            .child(input)
            .into_any_element()
    } else {
        let mut layers: Vec<(usize, usize, HighlightStyle)> = Vec::new();
        if seg.prefix_len > 0 {
            let idx = seg.speaker.as_ref().and_then(|s| c.speakers.iter().position(|x| x == s));
            let col = idx.map(|i| th.speakers[i % 6]).unwrap_or(th.text2);
            layers.push((
                0,
                seg.prefix_len,
                HighlightStyle { color: Some(col), font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() },
            ));
        }
        for (wi, (a, b)) in seg.spans.iter().enumerate() {
            let p = seg.raw.words.get(wi).map(|w| w.3).unwrap_or(1.0);
            if c.show_conf && p < MID_CONF {
                let col = if p < LOW_CONF { th.low } else { th.mid };
                layers.push((*a, *b, HighlightStyle { color: Some(col), ..Default::default() }));
            }
            if active && c.active_word == Some(wi) {
                layers.push((
                    *a,
                    *b,
                    HighlightStyle { color: Some(th.word_fg), background_color: Some(th.word_bg), ..Default::default() },
                ));
            }
        }
        if matched {
            for (a, b) in find_all_ci(&seg.text, &c.query) {
                layers.push((
                    a,
                    b,
                    HighlightStyle {
                        font_weight: Some(FontWeight::BOLD),
                        underline: Some(UnderlineStyle { thickness: px(1.), color: None, wavy: false }),
                        ..Default::default()
                    },
                ));
            }
        }
        let hl = merge_highlights(seg.text.len(), layers);
        let styled = StyledText::new(seg.text.clone()).with_highlights(hl);
        let hc = c.hover_char.clone();
        let it = InteractiveText::new(SharedString::from(format!("rv#tx{row}")), styled)
            .on_hover(move |ix, _ev, _w, _cx| hc.set(ix.map(|i| (row, i))));
        div().w_full().text_color(th.text).child(it).into_any_element()
    };

    // ---- lápis
    let pencil = if c.editable && c.editing.is_none() {
        div()
            .id(SharedString::from(format!("rv#ed{row}")))
            .flex_none()
            .w(px(EDIT_W))
            .h(px(18.))
            .ml(px(2.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .cursor_pointer()
            .opacity(0.)
            .group_hover("rvrow", |s| s.opacity(1.))
            .hover(|s| s.bg(th.selected_bg))
            .child(icon("pencil", 14., th.text2))
            .tooltip(tip(tr("edit_segment")))
            .on_mouse_down(
                MouseButton::Left,
                upd(weak, move |this, _e: &MouseDownEvent, w, cx| {
                    cx.stop_propagation();
                    edit_row(this, row, w, cx);
                }),
            )
            .into_any_element()
    } else {
        div().flex_none().w(px(EDIT_W + 2.)).into_any_element()
    };

    let mut right = div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .child(div().flex().flex_row().items_start().child(div().flex_1().min_w(px(0.)).child(main)).child(pencil));

    // ---- bloco de sugestão
    if let Some(st) = &seg.sugg_text {
        let hl: Vec<(std::ops::Range<usize>, HighlightStyle)> = seg
            .sugg_spans
            .iter()
            .filter(|(a, b)| a < b && *b <= st.len())
            .map(|(a, b)| {
                (*a..*b, HighlightStyle { color: Some(th.accent_fg), font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() })
            })
            .collect();
        let sw = seg.raw.suggestion.as_ref().map(|s| s.words.clone()).unwrap_or_default();
        let old = if seg.raw.words.is_empty() {
            0.0
        } else {
            seg.raw.words.iter().map(|w| w.3).sum::<f64>() / seg.raw.words.len() as f64
        };
        let new = if sw.is_empty() { 0.0 } else { sw.iter().map(|w| w.3).sum::<f64>() / sw.len() as f64 };
        let tipt = tr!(
            "suggestion_tip",
            old = (old * 100.0).round() as i64,
            new = (new * 100.0).round() as i64,
            original = seg.body()
        );
        let acc_l = tr("accept");
        let keep_l = tr("keep");
        let acc = div()
            .id(SharedString::from(format!("rv#acc{row}")))
            .flex_none()
            .h(px(PILL_H))
            .w(px(pill_text_w(&acc_l)))
            .rounded(px(PILL_H / 2.))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(gpui::white())
            .bg(alpha(th.accent, 0.88))
            .hover(|s| s.bg(th.accent))
            .cursor_pointer()
            .child(acc_l)
            .on_mouse_down(
                MouseButton::Left,
                upd(weak, move |this, _e: &MouseDownEvent, _w, cx| {
                    cx.stop_propagation();
                    this.result.set_current(row);
                    resolve_row(this, row, true, cx);
                }),
            );
        let keep = div()
            .id(SharedString::from(format!("rv#rej{row}")))
            .flex_none()
            .h(px(PILL_H))
            .w(px(pill_text_w(&keep_l)))
            .rounded(px(PILL_H / 2.))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .border_1()
            .border_color(alpha(th.text2, 0.40))
            .text_color(th.text2)
            .hover(|s| s.bg(th.hover).border_color(gpui::transparent_black()).text_color(th.text))
            .cursor_pointer()
            .child(keep_l)
            .on_mouse_down(
                MouseButton::Left,
                upd(weak, move |this, _e: &MouseDownEvent, _w, cx| {
                    cx.stop_propagation();
                    this.result.set_current(row);
                    resolve_row(this, row, false, cx);
                }),
            );
        let block = div()
            .id(SharedString::from(format!("rv#sg{row}")))
            .mt(px(SUGG_GAP))
            .ml(px(-8.))
            .flex()
            .flex_row()
            .items_start()
            .px(px(8.))
            .py(px(SUGG_PAD))
            .rounded(px(8.))
            .bg(alpha(th.accent, 0.08))
            .border_1()
            .border_color(alpha(th.accent, 0.30))
            .opacity(c.sugg_fade)
            .tooltip(tip(tipt))
            .child(div().flex_none().w(px(SUGG_ICON_W)).pt(px(1.)).child(icon_s("sparkle", 16., th.accent_fg, 1.6)))
            .child(
                div()
                    .flex_1()
                    .min_w(px(60.))
                    .text_color(th.text)
                    .child(StyledText::new(st.clone()).with_highlights(hl)),
            )
            .child(div().flex_none().w(px(12.)))
            .child(div().flex_none().flex().flex_row().gap(px(PILL_GAP)).child(acc).child(keep));
        right = right.child(block);
    }

    let mut el = div()
        .id(SharedString::from(format!("rv#row{row}")))
        .group("rvrow")
        .relative()
        .w_full()
        .rounded(px(8.))
        .flex()
        .flex_row()
        .px(px(PAD_H))
        .py(px(PAD_V))
        .child(ts)
        .child(div().flex_none().w(px(GAP)))
        .child(right);
    el = match bg {
        Some(b) => el.bg(b),
        None => el.hover(|s| s.bg(th.hover)),
    };
    if active {
        el = el.child(div().absolute().left_0().top(px(6.)).bottom(px(6.)).w(px(3.)).rounded(px(1.5)).bg(th.accent));
    }
    let hc = c.hover_char.clone();
    let segs = c.segs.clone();
    el = el
        .on_mouse_down(
            MouseButton::Left,
            upd(weak, move |this, e: &MouseDownEvent, _w, cx| {
                let rv = &mut this.result;
                rv.list_focused = true;
                let m = e.modifiers;
                if m.shift {
                    let a = rv.anchor.unwrap_or(row);
                    let (lo, hi) = if a <= row { (a, row) } else { (row, a) };
                    rv.selected = Rc::new((lo..=hi).collect());
                    rv.current = Some(row);
                } else if m.control {
                    let s = Rc::make_mut(&mut rv.selected);
                    if !s.remove(&row) {
                        s.insert(row);
                    }
                    rv.current = Some(row);
                    rv.anchor = Some(row);
                } else {
                    rv.set_current(row);
                }
                cx.notify();
            }),
        )
        .on_click(upd(weak, move |this, e: &ClickEvent, w, cx| {
            if e.click_count() == 2 {
                let mut ms = segs[row].start_ms;
                if let Some((r, ix)) = hc.get() {
                    if r == row {
                        if let Some(wi) = segs[row].spans.iter().position(|(a, b)| *a <= ix && ix < *b) {
                            ms = segs[row].word_starts.get(wi).copied().unwrap_or(ms);
                        }
                    }
                }
                this.on_timestamp_clicked(ms as f64 / 1000.0, w, cx);
            }
        }))
        .on_mouse_down(
            MouseButton::Right,
            upd(weak, move |this, e: &MouseDownEvent, _w, cx| {
                if !this.result.selected.contains(&row) {
                    this.result.set_current(row);
                }
                let items = context_items(this, Some(row));
                this.menu = Some(MenuState::at(items, e.position));
                cx.stop_propagation();
                cx.notify();
            }),
        );
    div().w_full().px(px(2.)).py(px(1.)).child(el).into_any_element()
}

// ====================================================================== render
pub fn render(this: &mut MainWindow, window: &mut Window, cx: &mut Cx) -> AnyElement {
    if std::mem::take(&mut this.result.search_clear_pending) {
        let s = this.result.search.clone();
        if !s.read(cx).text().is_empty() {
            s.update(cx, |i, cx| i.set_text("", cx));
        }
    }
    let th = t();
    let n = this.result.segs.len();
    let live = this.result.live;
    let has_job = this.result.has_job();
    let editable = this.result.editable;

    // ---------------------------------------------------------------- cabeçalho
    let mut head = div().flex().flex_row().items_center().gap(px(6.)).child(card_title(tr("transcript")));
    if live {
        let dot = pulse_dot(&mut this.ui, th.accent, 10.);
        head = head.child(
            div().flex().flex_row().items_center().gap(px(5.)).pl(px(6.)).pr(px(2.)).child(dot).child(chip(tr("live"), ChipKind::Accent)),
        );
    }
    head = head.child(div().w(px(6.)));
    let stats = if n > 0 {
        let rv = &this.result;
        let words = rv.word_count();
        let last = rv.segs[n - 1].end_ms;
        let spk = rv.speakers.len();
        let extra = if spk > 1 { format!("  ·  {}", tr!("speakers_count", count = spk)) } else { String::new() };
        format!("{}  ·  {} {}{}", fmt_short(last), words, tr("words"), extra)
    } else {
        String::new()
    };
    let stats_el = div()
        .id("rv#stats")
        .flex_1()
        .min_w(px(0.))
        .overflow_hidden()
        .line_clamp(1).text_ellipsis()
        .text_color(th.text3)
        .text_size(px(12.))
        .child(stats);
    head = head.child(if n > 0 { stats_el.tooltip(tip(format!("{n} {}", tr("segments")))) } else { stats_el });
    let search = this.result.search.clone();
    let sf = search_field(&mut this.ui, cx, "rv#search", &search, window, n > 0, act(|this, _w, cx| clear_search(this, cx)))
        .flex_shrink()
        .min_w(px(130.))
        .max_w(px(240.))
        .w(px(240.))
        .h(px(32.));
    head = head.child(sf);
    if !this.result.match_label.is_empty() {
        head = head.child(hint(this.result.match_label.clone()).whitespace_nowrap());
    }
    if !this.result.match_list.is_empty() {
        let p = icon_button(&mut this.ui, cx, "rv#prev", "chevron-up", 30., 16., false, true, &tr("prev_match"), Some(act(|this, _w, cx| {
            this.result.find_prev();
            cx.notify();
        })));
        let nx = icon_button(&mut this.ui, cx, "rv#next", "chevron-down", 30., 16., false, true, &tr("next_match"), Some(act(|this, _w, cx| {
            this.result.find_next();
            cx.notify();
        })));
        head = head.child(p).child(nx);
    }
    head = head.child(div().w(px(4.)));
    let copy = icon_button(&mut this.ui, cx, "rv#copy", "copy", 32., 17., false, n > 0, &tr("copy_all"), Some(act(|this, _w, cx| copy_text(this, cx))));
    head = head.child(copy);
    let export_en = has_job && !live;
    let exp = button(
        cx,
        "rv#export",
        BtnKind::AccentSoft,
        &tr("export"),
        Some(("download", 16., 2.0)),
        false,
        export_en,
        "",
        Some(act(|this, _w, cx| {
            if let Some(b) = this.ui.bounds_of("rv#exportb") {
                this.menu = Some(MenuState::at(export_items(), point(b.origin.x, b.origin.y + b.size.height + px(4.))));
                cx.notify();
            }
        })),
    )
    .relative()
    .child(track(&this.ui, "rv#exportb"));
    head = head.child(exp);
    let more = icon_button(&mut this.ui, cx, "rv#more", "more", 32., 17., false, true, &tr("more_options"), Some(act(|this, _w, cx| {
        if let Some(b) = this.ui.bounds_of("rv#moreb") {
            let items = more_items(this);
            this.menu = Some(MenuState::at(items, point(b.origin.x, b.origin.y + b.size.height)));
            cx.notify();
        }
    })))
    .relative()
    .child(track(&this.ui, "rv#moreb"));
    head = head.child(more);

    // ---------------------------------------------------------------- faixa de sugestões
    let ns = this.result.visible_suggestions();
    let banner = {
        let mut b = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .pl(px(10.))
            .pr(px(6.))
            .py(px(5.))
            .rounded(px(10.))
            .bg(th.accent_soft)
            .child(icon("sparkle", 16., th.accent_fg))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .line_clamp(1).text_ellipsis()
                    .text_color(th.accent_fg)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(this.result.sugg_label.clone()),
            );
        if ns > 1 {
            let p = icon_button(&mut this.ui, cx, "rv#sprev", "chevron-up", 28., 15., false, true, &tr("prev_suggestion"), Some(act(|this, _w, cx| {
                this.result.goto_suggestion(-1);
                cx.notify();
            })));
            let nx = icon_button(&mut this.ui, cx, "rv#snext", "chevron-down", 28., 15., false, true, &tr("next_suggestion"), Some(act(|this, _w, cx| {
                this.result.goto_suggestion(1);
                cx.notify();
            })));
            b = b.child(p).child(nx);
        }
        let keep = button(cx, "rv#keepall", BtnKind::Ghost, &tr("keep_all"), None, false, true, "", Some(act(|this, _w, cx| {
            reject_all_suggestions(this, cx);
            cx.notify();
        })));
        let accept = button(cx, "rv#accall", BtnKind::AccentSoft, &tr("accept_all"), None, false, true, "", Some(act(|this, _w, cx| {
            accept_all_suggestions(this, cx);
            cx.notify();
        })));
        b.child(keep).child(accept)
    };
    let banner = reveal(&mut this.ui, "rv#sugg", ns > 0, banner);

    let mut root = div().size_full().flex().flex_col().gap(px(10.)).child(head).child(banner);

    if n > 0 {
        // ------------------------------------------------------------ lista
        let edit_fade = this.ui.v("rv#edit", 1.0, 140., Ease::OutCubic);
        let sugg_fade = this.ui.v("rv#sfade", 1.0, 420., Ease::OutCubic);
        let rv = &this.result;
        let ctx = Rc::new(RowCtx {
            segs: rv.segs.clone(),
            speakers: rv.speakers.clone(),
            active_row: rv.active_row,
            active_word: rv.active_word,
            selected: rv.selected.clone(),
            match_rows: rv.match_rows.clone(),
            query: rv.query.clone(),
            editable,
            show_conf: rv.show_conf,
            editing: rv.editing.clone(),
            edit_fade,
            sugg_fade,
            weak: cx.entity().downgrade(),
            hover_char: rv.hover_char.clone(),
        });
        let lst = list(rv.list.clone(), move |ix, _w, _cx| render_row(&ctx, ix)).size_full();
        let sb = list_scrollbar(&mut this.ui, cx, "rv#list", &this.result.list.clone());
        let area = div()
            .id("rv#area")
            .relative()
            .flex_1()
            .min_h(px(0.))
            .on_scroll_wheel(cx.listener(|this, _e: &gpui::ScrollWheelEvent, _w, _cx| {
                this.result.last_user_scroll = Some(Instant::now());
            }))
            .child(lst)
            .child(sb);
        root = root.child(area);
        // fala provisória (modo ao vivo)
        let partial = this.result.partial.clone();
        let pv = div()
            .pl(px(PAD_H + 2.))
            .pr(px(PAD_H))
            .pt(px(2.))
            .pb(px(4.))
            .text_color(th.text3)
            .italic()
            .child(partial.clone());
        root = root.child(reveal(&mut this.ui, "rv#partial", !partial.is_empty(), pv));
    } else {
        // ------------------------------------------------------------ espera / vazio
        let waiting = live;
        let mut ph = div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .p(px(24.))
            .gap(px(8.))
            .child(div().flex_1())
            .child(icon_tile(if waiting { "wave" } else { "sparkle" }, 56., 26., th.accent_fg, th.accent_soft))
            .child(div().h(px(6.)))
            .child(card_title(if waiting { tr("waiting_title") } else { tr("ready_title") }).text_center())
            .child(muted(if waiting { tr("waiting_hint") } else { tr("ready_hint") }).text_center().max_w(px(420.)));
        if waiting {
            ph = ph.child(spinner(&mut this.ui, 20.));
        }
        ph = ph.child({ let mut d = div(); d.style().flex_grow = Some(2.0); d.style().flex_basis = Some(px(0.).into()); d });
        root = root.child(ph);
    }
    root.into_any_element()
}
