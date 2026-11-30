//! Histórico: transcrições concluídas, lidas do journal.
//! A gaveta lateral (busca + lista completa) e a lista compacta de recentes da tela inicial usam a
//! mesma linha desenhada.

use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use chrono::{Datelike, Local, TimeZone};
use gpui::{div, prelude::*, px, AnyElement, Entity, FontWeight, MouseButton, SharedString, Window};

use super::main_window::MainWindow;
use super::menu::{MenuItem, MenuState};
use super::text_input::{InputEvent, TextInput};
use super::theme::{alpha, is_dark, t};
use super::widgets::*;
use crate::pipeline::journal::JobRow;
use crate::pipeline::search::{self, TextHit};
use crate::pipeline::service;
use crate::tr;
use crate::utils::i18n::tr;

const VIDEO_EXT: &[&str] = &["mp4", "mkv", "mov", "avi", "webm", "m4v", "wmv", "flv", "ts", "mpg", "mpeg", "3gp"];

pub fn fmt_dur(seconds: Option<f64>) -> String {
    let total = seconds.unwrap_or(0.0) as i64;
    if total <= 0 {
        return "--".into();
    }
    let (h, rem) = (total / 3600, total % 3600);
    let (m, s) = (rem / 60, rem % 60);
    if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

pub fn fmt_when(ts: f64) -> String {
    if ts <= 0.0 {
        return String::new();
    }
    let Some(lt) = Local.timestamp_opt(ts as i64, 0).single() else { return String::new() };
    let now = Local::now();
    let hm = lt.format("%H:%M").to_string();
    let diff = (now.date_naive() - lt.date_naive()).num_days();
    if diff == 0 {
        return format!("{} {hm}", tr("today"));
    }
    if diff == 1 {
        return format!("{} {hm}", tr("yesterday"));
    }
    if lt.year() == now.year() {
        return format!("{} {hm}", lt.format("%d/%m"));
    }
    lt.format("%d/%m/%Y").to_string()
}

/// Metadados de um job ("hoje 14:02 · 3m 10s · large-v3 · PT").
pub fn job_meta(r: &JobRow) -> String {
    let cfg = r.config();
    let lang = cfg
        .get("language")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| r.detected_language.clone())
        .unwrap_or_default()
        .to_uppercase();
    let parts = [
        fmt_when(r.finished_at.unwrap_or(r.updated_at)),
        fmt_dur(r.media_duration),
        cfg.get("model_size").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        lang,
    ];
    parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("  ·  ")
}

#[derive(Clone)]
pub struct HistRow {
    pub id: String,
    pub src: String,
    pub name: String,
    pub meta: String,
    pub exists: bool,
    pub video: bool,
}

pub fn load_rows(limit: i64) -> Vec<HistRow> {
    service::history(limit)
        .into_iter()
        .map(|r| {
            let src = r.src_path.clone();
            let name = if r.display_name.is_empty() { super::dropzone::basename(&src) } else { r.display_name.clone() };
            let ext = super::dropzone::ext_of(&src);
            HistRow {
                id: r.id.clone(),
                meta: job_meta(&r),
                exists: !src.is_empty() && Path::new(&src).is_file(),
                video: VIDEO_EXT.contains(&ext.trim_start_matches('.')),
                src,
                name,
            }
        })
        .collect()
}

pub struct HistoryPanel {
    pub rows: Vec<HistRow>,
    pub filter: Entity<TextInput>,
    pub selected: Option<String>,
    pub enabled: bool,
    /// Transcrições cujo texto tem a busca (`hits_query`), vindas da busca em segundo plano.
    pub text_hits: Rc<HashMap<String, TextHit>>,
    hits_query: String,
    search_gen: u64,
}

/// Espera depois da última tecla antes de varrer o texto das transcrições.
const TEXT_SEARCH_DEBOUNCE: Duration = Duration::from_millis(250);
/// Busca no texto só a partir de 2 caracteres (1 casaria com quase tudo).
const TEXT_SEARCH_MIN_CHARS: usize = 2;

impl HistoryPanel {
    pub fn new(window: &mut Window, cx: &mut Cx) -> Self {
        let filter = cx.new(|cx| TextInput::new(cx, tr("filter_history")));
        cx.subscribe_in(&filter, window, |this: &mut MainWindow, _e, ev: &InputEvent, _w, cx| {
            if matches!(ev, InputEvent::Changed) {
                schedule_text_search(this, cx);
                cx.notify();
            }
        })
        .detach();
        Self {
            rows: Vec::new(),
            filter,
            selected: None,
            enabled: true,
            text_hits: Rc::new(HashMap::new()),
            hits_query: String::new(),
            search_gen: 0,
        }
    }

    /// O resultado da busca no texto, se ele corresponde ao que está no campo agora.
    fn hit(&self, q: &str, id: &str) -> Option<&TextHit> {
        (!q.is_empty() && self.hits_query == q).then(|| self.text_hits.get(id)).flatten()
    }

    pub fn refresh(&mut self) {
        self.rows = load_rows(500);
    }

    pub fn select_job(&mut self, job_id: Option<&str>) {
        self.selected = job_id.map(|s| s.to_string());
    }
}

/// Varre o texto das transcrições em segundo plano, um pouco depois da última tecla; uma busca mais nova
/// descarta o resultado de uma anterior.
pub fn schedule_text_search(this: &mut MainWindow, cx: &mut Cx) {
    let q = this.history.filter.read(cx).content.to_string().trim().to_lowercase();
    this.history.search_gen += 1;
    let gen = this.history.search_gen;
    if search::fold(&q).chars().count() < TEXT_SEARCH_MIN_CHARS {
        this.history.text_hits = Rc::new(HashMap::new());
        this.history.hits_query.clear();
        return;
    }
    let db = crate::paths::journal_path();
    cx.spawn(async move |weak, cx| {
        cx.background_executor().timer(TEXT_SEARCH_DEBOUNCE).await;
        if weak.read_with(cx, |this, _| this.history.search_gen != gen).unwrap_or(true) {
            return;
        }
        let q2 = q.clone();
        let res = cx.background_executor().spawn(async move { search::search_history(&db, &q2) }).await;
        let _ = weak.update(cx, |this, cx| {
            if this.history.search_gen != gen {
                return;
            }
            match res {
                Ok(hits) => {
                    this.history.text_hits = Rc::new(hits);
                    this.history.hits_query = q;
                }
                Err(e) => log::warn!("Busca no histórico: {e:#}"),
            }
            cx.notify();
        });
    })
    .detach();
}

fn context_menu(row: &HistRow, pos: gpui::Point<gpui::Pixels>) -> MenuState {
    let (id1, id2, src, name) = (row.id.clone(), row.id.clone(), row.src.clone(), row.name.clone());
    let exists = Path::new(&src).is_file();
    let items = vec![
        MenuItem::new(tr("load"), act(move |this, w, cx| this.on_history_entry_selected(&id1, w, cx))).icon("play"),
        MenuItem::new(
            tr("show_in_folder"),
            act(move |_this, _w, _cx| {
                crate::utils::desktop::reveal_file(Path::new(&src));
            }),
        )
        .icon("folder")
        .enabled(exists),
        MenuItem::sep(),
        MenuItem::new(
            tr("delete"),
            act(move |this, _w, cx| {
                let jid = id2.clone();
                this.confirm(
                    &tr("delete"),
                    &tr!("delete_entry_msg", name = name),
                    std::rc::Rc::new(move |this: &mut MainWindow, _w: &mut Window, cx: &mut Cx| {
                        let _ = service::delete_job(&jid);
                        this.on_history_entry_deleted(&jid, cx);
                        this.history.refresh();
                        cx.notify();
                    }),
                    cx,
                );
            }),
        )
        .icon("trash"),
    ];
    MenuState::at(items, pos)
}

/// Linha do histórico (58 px na gaveta, 56 nos recentes).
fn row_el(
    this: &mut MainWindow,
    cx: &mut Cx,
    prefix: &str,
    r: &HistRow,
    height: f32,
    enabled: bool,
    hit: Option<(&TextHit, &str)>,
) -> AnyElement {
    let th = t();
    let dark = is_dark();
    let id = format!("{prefix}#{}", r.id);
    let hovered = this.ui.hovered(&id) && enabled;
    let selected = this.history.selected.as_deref() == Some(r.id.as_str()) && prefix == "hist";
    let bg = if selected {
        alpha(th.accent, if dark { 0.16 } else { 0.10 })
    } else if hovered {
        if dark { th.surface3 } else { th.surface2 }
    } else {
        alpha(th.surface2, 0.0)
    };
    let tile_soft = if r.exists { alpha(th.accent, if dark { 0.16 } else { 0.10 }) } else { alpha(th.text3, 0.12) };
    let tile = div()
        .flex_none()
        .size(px(34.))
        .rounded(px(9.))
        .bg(tile_soft)
        .flex()
        .items_center()
        .justify_center()
        .child(icon(if r.video { "file-video" } else { "file-audio" }, 18., if r.exists { th.accent_fg } else { th.text3 }));
    let meta = match hit {
        Some((h, _)) => format!("{}×  ·  “{}”", h.count, h.snippet),
        None if r.exists => r.meta.clone(),
        None => format!("{}  ·  {}", tr("source_missing_short"), r.meta),
    };
    let trailing: Option<AnyElement> = if hovered || selected {
        Some(icon_s("chevron-right", 16., th.text2, 1.8).into_any_element())
    } else if !r.exists {
        Some(icon_s("warning", 16., th.warning, 1.6).into_any_element())
    } else {
        None
    };
    let mut tipt = if r.exists { r.src.clone() } else { format!("{}\n{}", r.src, tr("source_missing")) };
    if let Some((h, _)) = hit {
        tipt = format!("{tipt}\n{}", tr!("text_hits", count = h.count, time = super::player::fmt_clock(h.start_ms as f64 / 1000.0)));
    }
    let mut el = div()
        .id(SharedString::from(id.clone()))
        .h(px(height))
        .px(px(4.))
        .py(px(2.))
        .flex_none()
        .child(
            div()
                .size_full()
                .rounded(px(10.))
                .bg(bg)
                .flex()
                .flex_row()
                .items_center()
                .pl(px(8.))
                .pr(px(8.))
                .gap(px(12.))
                .child(tile)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(th.text)
                                .overflow_hidden()
                                .line_clamp(1).text_ellipsis()
                                .child(r.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(th.text3)
                                .overflow_hidden()
                                .line_clamp(1).text_ellipsis()
                                .child(meta),
                        ),
                )
                .child(div().flex_none().w(px(16.)).children(trailing)),
        );
    if enabled {
        el = el.cursor_pointer();
        el = hoverable(el, &id, cx);
        let jid = r.id.clone();
        let find = hit.map(|(_, q)| q.to_string());
        el = el.on_click(cx.listener(move |this, _e: &gpui::ClickEvent, w, cx| {
            this.on_history_entry_selected(&jid, w, cx);
            // aberta pela busca no texto: a mesma busca já destaca e leva à primeira ocorrência
            if let Some(q) = &find {
                if this.result.job_id.as_deref() == Some(jid.as_str()) {
                    super::result_view::set_search(this, q, cx);
                }
            }
        }));
        let row = r.clone();
        el = el.on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, e: &gpui::MouseDownEvent, _w, cx| {
                this.menu = Some(context_menu(&row, e.position));
                cx.notify();
            }),
        );
    }
    with_tip(el, tipt).into_any_element()
}

/// Gaveta do histórico.
pub fn render_panel(this: &mut MainWindow, window: &mut Window, cx: &mut Cx) -> AnyElement {
    let th = t();
    let enabled = this.history.enabled;
    let n = this.history.rows.len();
    let q = this.history.filter.read(cx).content.to_string().trim().to_lowercase();
    // pelo nome/detalhes primeiro; depois as que só têm a busca no texto, mostrando o trecho
    let by_name = |r: &HistRow| q.is_empty() || search::contains(&r.name, &q) || search::contains(&r.meta, &q);
    let rows: Vec<(HistRow, bool)> = this
        .history
        .rows
        .iter()
        .filter_map(|r| {
            if by_name(r) {
                Some((r.clone(), false))
            } else {
                this.history.hit(&q, &r.id).map(|_| (r.clone(), true))
            }
        })
        .collect();
    let clear_all = button(
        cx,
        "hist#clearall",
        BtnKind::Ghost,
        &tr("clear_all"),
        None,
        false,
        n > 0 && enabled,
        "",
        Some(act(|this, _w, cx| {
            this.confirm(
                &tr("clear_history"),
                &tr("clear_history_msg"),
                std::rc::Rc::new(|this: &mut MainWindow, _w: &mut Window, cx: &mut Cx| {
                    let ids: Vec<String> = this.history.rows.iter().map(|r| r.id.clone()).collect();
                    service::clear_history();
                    for jid in ids {
                        this.on_history_entry_deleted(&jid, cx);
                    }
                    this.history.refresh();
                    cx.notify();
                }),
                cx,
            );
        })),
    );
    let close = icon_button(
        &mut this.ui,
        cx,
        "hist#close",
        "close",
        30.,
        16.,
        false,
        true,
        &tr("close"),
        Some(act(|this, _w, cx| this.set_history_open(false, cx))),
    );
    let head = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .child(title_label(tr("history")))
        .when(n > 0, |d| d.child(chip(n.to_string(), ChipKind::Plain)))
        .child(div().flex_1())
        .child(clear_all)
        .child(close);
    let filter_input = this.history.filter.clone();
    let filter = search_field(
        &mut this.ui,
        cx,
        "hist#filter",
        &filter_input,
        window,
        n > 0,
        act(|this, _w, cx| {
            this.history.filter.update(cx, |i, cx| i.set_text("", cx));
            cx.notify();
        }),
    );
    let mut col = div().flex().flex_col().size_full().pl(px(14.)).pr(px(10.)).pt(px(14.)).pb(px(12.)).gap(px(10.)).child(head).child(filter);
    if n == 0 {
        col = col.child(
            div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .py(px(40.))
                .child(icon_tile("history", 52., 24., th.text3, th.text3))
                .child(muted(tr("no_transcriptions")).text_center()),
        );
    } else {
        if !q.is_empty() && rows.is_empty() {
            // filtro sem resultados: estado vazio centralizado (no original ficava no rodapé)
            col = col.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(10.))
                    .pb(px(40.))
                    .child(icon_tile("search", 44., 20., th.text3, th.text3))
                    .child(hint(tr("no_matches")).text_center()),
            );
        } else {
            let mut list = div().id("hist#list").flex().flex_col().flex_1().min_h(px(0.)).overflow_y_scroll();
            let hits = this.history.text_hits.clone();
            for (r, text_only) in &rows {
                let hit = if *text_only { hits.get(&r.id).map(|h| (h, q.as_str())) } else { None };
                list = list.child(row_el(this, cx, "hist", r, 58., enabled, hit));
            }
            col = col.child(list);
        }
    }
    col.into_any_element()
}

/// Até 4 transcrições recentes, para a tela inicial.
pub fn render_recent(this: &mut MainWindow, cx: &mut Cx) -> Option<AnyElement> {
    const LIMIT: usize = 4;
    let rows: Vec<HistRow> = this.history.rows.iter().take(LIMIT).cloned().collect();
    if rows.is_empty() {
        return None;
    }
    let more = this.history.rows.len() > LIMIT;
    let enabled = this.history.enabled;
    let see_all = button(
        cx,
        "recent#all",
        BtnKind::Link,
        &tr("see_all"),
        None,
        false,
        true,
        "",
        Some(act(|this, w, cx| this.open_history(w, cx))),
    );
    let mut col = div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(div().flex().flex_row().items_center().child(overline(&tr("recent"))).child(div().flex_1()).when(more, |d| d.child(see_all)));
    let mut list = div().flex().flex_col().pb(px(4.));
    for r in &rows {
        list = list.child(row_el(this, cx, "recent", r, 56., enabled, None));
    }
    col = col.child(list);
    Some(col.into_any_element())
}
