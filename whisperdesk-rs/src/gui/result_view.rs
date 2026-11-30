//! Visualização da transcrição: lista virtual de trechos com tempo clicável, destaque da palavra em
//! reprodução, confiança por palavra, busca, edição inline, falantes e sugestões da revisão contextual.

use std::cell::Cell;
use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use gpui::{Focusable, 
    div, list, point, prelude::*, px, AnyElement, App, ClickEvent, ClipboardItem, Entity, FontWeight, HighlightStyle,
    Hsla, InteractiveText, ListAlignment, ListOffset, ListState, MouseButton, MouseDownEvent, SharedString,
    StyledText, UnderlineStyle, WeakEntity, Window,
};

use super::anim::Ease;
use super::main_window::MainWindow;
use super::menu::{MenuItem, MenuState};
use super::text_input::{InputEvent, TextInput};
use super::theme::{alpha, mono_font, t};
use super::widgets::*;
use crate::config as app_config;
use crate::pipeline::exporters::{fmt_short, to_txt, SubtitleLayout, EXPORT_FORMATS};
use crate::pipeline::search;
use crate::pipeline::refine::changed_tokens;
use crate::pipeline::service;
use crate::pipeline::types::Segment;
use crate::tr;
use crate::utils::i18n::tr;

const PAD_V: f32 = 8.;
const PAD_H: f32 = 14.;
const GAP: f32 = 14.;
const EDIT_W: f32 = 22.;
const LOW_CONF: f64 = 0.50;
const MID_CONF: f64 = 0.75;
const SUGG_GAP: f32 = 6.;
const SUGG_PAD: f32 = 7.;
const PILL_H: f32 = 22.;
const PILL_GAP: f32 = 6.;
const SUGG_ICON_W: f32 = 22.;
/// largura de "00:00:00" em mono 12px + PAD_H
const TS_W: f32 = 58. + PAD_H;

// ====================================================================== trecho pronto para exibição
#[derive(Clone)]
pub struct Seg {
    pub raw: Segment,
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    pub speaker: Option<String>,
    /// faixas (bytes) de cada palavra em `text`
    pub spans: Vec<(usize, usize)>,
    pub word_starts: Vec<i64>,
    /// tamanho de "Nome:" (sem o espaço) — 0 sem falante
    pub prefix_len: usize,
    pub sugg_text: Option<String>,
    pub sugg_spans: Vec<(usize, usize)>,
}

fn changed_spans(original: &str, suggestion: &str) -> Vec<(usize, usize)> {
    let idx: HashSet<usize> = changed_tokens(original, suggestion).into_iter().collect();
    let mut out = Vec::new();
    let mut pos = 0;
    for (k, tok) in suggestion.split(' ').enumerate() {
        if idx.contains(&k) {
            out.push((pos, pos + tok.len()));
        }
        pos += tok.len() + 1;
    }
    out
}

impl Seg {
    pub fn new(d: Segment) -> Self {
        let prefix = d.speaker.as_ref().map(|s| format!("{s}: ")).unwrap_or_default();
        let prefix_len = if prefix.is_empty() { 0 } else { prefix.len() - 1 };
        let mut spans = Vec::new();
        let text = if !d.words.is_empty() {
            let mut s = prefix.clone();
            let mut first = true;
            for w in &d.words {
                let mut ws: &str = &w.2;
                if first {
                    ws = ws.trim_start();
                    first = false;
                }
                let lead = ws.len() - ws.trim_start().len();
                let pos = s.len();
                let end = pos + ws.trim_end().len();
                spans.push(((pos + lead).min(end), end));
                s.push_str(ws);
            }
            s.trim_end().to_string()
        } else {
            format!("{prefix}{}", d.text.trim())
        };
        let n = text.len();
        for sp in spans.iter_mut() {
            sp.1 = sp.1.min(n);
            sp.0 = sp.0.min(sp.1);
        }
        let word_starts = d.words.iter().map(|w| w.0).collect();
        let mut seg = Seg {
            start_ms: d.start_ms,
            end_ms: d.end_ms,
            speaker: d.speaker.clone(),
            text,
            spans,
            word_starts,
            prefix_len,
            sugg_text: None,
            sugg_spans: Vec::new(),
            raw: d,
        };
        if let Some(sg) = &seg.raw.suggestion {
            let st = sg.text.split_whitespace().collect::<Vec<_>>().join(" ");
            if !st.is_empty() {
                seg.sugg_spans = changed_spans(seg.body(), &st);
                seg.sugg_text = Some(st);
            }
        }
        seg
    }

    /// Texto sem o prefixo do falante (o que o editor mostra).
    pub fn body(&self) -> &str {
        if self.prefix_len > 0 {
            self.text.get(self.prefix_len + 1..).unwrap_or("")
        } else {
            &self.text
        }
    }
}

// ====================================================================== estado
pub struct ResultView {
    pub job_id: Option<String>,
    pub live: bool,
    follow_playback: bool,
    segs: Rc<Vec<Seg>>,
    speakers: Rc<Vec<String>>,
    active_row: Option<usize>,
    active_word: Option<usize>,
    query: String,
    match_rows: Rc<HashSet<usize>>,
    match_list: Vec<usize>,
    match_pos: i64,
    match_label: String,
    /// o campo de busca precisa ser esvaziado no próximo render (reset sem `cx`)
    search_clear_pending: bool,
    pub editable: bool,
    selected: Rc<BTreeSet<usize>>,
    current: Option<usize>,
    anchor: Option<usize>,
    pub list: ListState,
    last_user_scroll: Option<Instant>,
    show_conf: bool,
    partial: String,
    editing: Option<(usize, Entity<TextInput>)>,
    hover_char: Rc<Cell<Option<(usize, usize)>>>,
    sugg_label: String,
    pub search: Entity<TextInput>,
    list_focused: bool,
    refined: bool,
    /// resultado de uma tradução: sem "revisar trechos duvidosos"
    translated: bool,
    /// edições da transcrição aberta, para Ctrl+Z / Ctrl+Y
    undo: Vec<UndoStep>,
    redo: Vec<UndoStep>,
}

/// Uma edição desfazível: o estado dos trechos afetados antes e depois.
struct UndoStep {
    job_id: String,
    before: Vec<service::SegSnapshot>,
    after: Vec<service::SegSnapshot>,
}

/// Edições lembradas por transcrição aberta.
const UNDO_LIMIT: usize = 100;

fn norm_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl ResultView {
    pub fn new(window: &mut Window, cx: &mut Cx) -> Self {
        let search = cx.new(|cx| TextInput::new(cx, tr("search_placeholder")));
        cx.subscribe_in(&search, window, |this: &mut MainWindow, inp, ev: &InputEvent, _w, cx| match ev {
            InputEvent::Changed => {
                let q = inp.read(cx).text();
                this.result.on_search_changed(&q);
                cx.notify();
            }
            InputEvent::Submit => {
                this.result.find_next();
                cx.notify();
            }
            _ => {}
        })
        .detach();
        Self {
            job_id: None,
            live: false,
            follow_playback: false,
            segs: Rc::new(Vec::new()),
            speakers: Rc::new(Vec::new()),
            active_row: None,
            active_word: None,
            query: String::new(),
            match_rows: Rc::new(HashSet::new()),
            match_list: Vec::new(),
            match_pos: -1,
            match_label: String::new(),
            search_clear_pending: false,
            editable: false,
            selected: Rc::new(BTreeSet::new()),
            current: None,
            anchor: None,
            list: ListState::new(0, ListAlignment::Top, px(600.)),
            last_user_scroll: None,
            show_conf: app_config::get_bool("show_confidence", true),
            partial: String::new(),
            editing: None,
            hover_char: Rc::new(Cell::new(None)),
            sugg_label: String::new(),
            search,
            list_focused: false,
            refined: false,
            translated: false,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    // ------------------------------------------------------------------ modelo
    fn rebuild_speakers(&mut self) {
        let mut v: Vec<String> = Vec::new();
        for s in self.segs.iter() {
            if let Some(sp) = &s.speaker {
                if !v.contains(sp) {
                    v.push(sp.clone());
                }
            }
        }
        self.speakers = Rc::new(v);
    }

    fn set_segments(&mut self, segments: Vec<Segment>) {
        let mut v: Vec<Seg> = segments
            .into_iter()
            .filter(|s| !s.text.trim().is_empty() || !s.words.is_empty())
            .map(Seg::new)
            .collect();
        v.sort_by_key(|s| s.start_ms);
        self.segs = Rc::new(v);
        self.rebuild_speakers();
        self.active_row = None;
        self.active_word = None;
        self.selected = Rc::new(BTreeSet::new());
        self.current = None;
        self.anchor = None;
        self.editing = None;
        self.list.reset(self.segs.len());
    }

    fn append(&mut self, segments: Vec<Segment>) {
        let new: Vec<Seg> = segments
            .into_iter()
            .filter(|s| !s.text.trim().is_empty() || !s.words.is_empty())
            .map(Seg::new)
            .collect();
        if new.is_empty() {
            return;
        }
        let last = self.segs.last().map(|s| s.start_ms).unwrap_or(i64::MIN);
        if new.iter().any(|s| s.start_ms < last) {
            let mut all: Vec<Segment> = self.segs.iter().map(|s| s.raw.clone()).collect();
            all.extend(new.into_iter().map(|s| s.raw));
            let sel = self.current;
            self.set_segments(all);
            self.current = sel;
            return;
        }
        let old = self.segs.len();
        let n = new.len();
        Rc::make_mut(&mut self.segs).extend(new);
        self.rebuild_speakers();
        self.list.splice(old..old, n);
    }

    fn row_at_ms(&self, ms: i64) -> Option<usize> {
        let i = self.segs.partition_point(|s| s.start_ms <= ms);
        if i == 0 {
            return None;
        }
        let r = i - 1;
        if ms <= self.segs[r].end_ms + 400 {
            Some(r)
        } else {
            None
        }
    }

    fn word_count(&self) -> usize {
        self.segs
            .iter()
            .map(|s| if s.raw.words.is_empty() { s.body().split_whitespace().count() } else { s.raw.words.len() })
            .sum()
    }

    fn replace_row(&mut self, row: usize, seg: Segment) {
        if row < self.segs.len() {
            Rc::make_mut(&mut self.segs)[row] = Seg::new(seg);
            self.rebuild_speakers();
            self.list.splice(row..row + 1, 1);
        }
    }

    pub fn has_content(&self) -> bool {
        !self.segs.is_empty()
    }

    pub fn segments(&self) -> Vec<Segment> {
        self.segs.iter().map(|s| s.raw.clone()).collect()
    }

    fn at_bottom(&self) -> bool {
        let max = f32::from(self.list.max_offset_for_scrollbar().height);
        let off = -f32::from(self.list.scroll_px_offset_for_scrollbar().y);
        off >= max - 8.0
    }

    fn scroll_to_bottom(&self) {
        let n = self.segs.len();
        if n > 0 {
            self.list.scroll_to(ListOffset { item_ix: n, offset_in_item: px(0.) });
            self.list.scroll_to_reveal_item(n - 1);
        }
    }

    fn scroll_center(&self, row: usize) {
        self.list.scroll_to(ListOffset { item_ix: row.saturating_sub(3), offset_in_item: px(0.) });
    }

    fn set_current(&mut self, row: usize) {
        self.current = Some(row);
        self.anchor = Some(row);
        let mut s = BTreeSet::new();
        s.insert(row);
        self.selected = Rc::new(s);
    }

    // ------------------------------------------------------------------ ciclo de vida
    /// Início/retomada de um job: mostra o que já está no journal e passa a receber ao vivo.
    pub fn begin_job(&mut self, job_id: &str, existing: Vec<Segment>) {
        self.job_id = Some(job_id.to_string());
        self.live = true;
        self.set_segments(existing);
        self.reset_search_state();
        self.update_state();
        self.scroll_to_bottom();
    }

    pub fn end_live(&mut self) {
        self.live = false;
        self.partial.clear();
        self.update_state();
    }

    /// Mostra (ou esconde) o texto provisório da fala em andamento.
    pub fn set_partial(&mut self, text: &str) {
        let t = text.trim();
        let was_bottom = self.at_bottom();
        self.partial = t.to_string();
        if !t.is_empty() && was_bottom {
            self.scroll_to_bottom();
        }
    }

    pub fn show_job(&mut self, job_id: &str, segments: Vec<Segment>, ui: &mut super::anim::Ui, fade_suggestions: bool) {
        self.job_id = Some(job_id.to_string());
        self.clear_undo();
        self.live = false;
        let has_sugg = segments.iter().any(|s| s.suggestion.is_some());
        self.set_segments(segments);
        if fade_suggestions && has_sugg {
            ui.restart("rv#sfade", 0.0, 1.0, 420., Ease::OutCubic);
        }
        self.reset_search_state();
        self.update_state();
        self.list.scroll_to(ListOffset::default());
    }

    pub fn append_segments(&mut self, segments: Vec<Segment>) {
        let at_bottom = self.at_bottom();
        self.append(segments);
        if !self.query.is_empty() {
            self.recompute_matches();
        }
        self.update_state();
        if at_bottom {
            self.scroll_to_bottom();
        }
    }

    pub fn clear(&mut self) {
        self.job_id = None;
        self.clear_undo();
        self.live = false;
        self.partial.clear();
        self.set_segments(Vec::new());
        self.reset_search_state();
        self.update_state();
    }

    fn is_legacy(&self) -> bool {
        self.job_id.as_deref().map(|j| j.starts_with("legacy-")).unwrap_or(false)
    }

    fn has_job(&self) -> bool {
        self.job_id.is_some() && !self.segs.is_empty()
    }

    fn update_state(&mut self) {
        let has_job = self.has_job();
        self.editable = has_job && !self.live && !self.is_legacy();
        self.refined = has_job && self.job_id.as_deref().map(service::is_refined).unwrap_or(false);
        self.translated = has_job
            && self.job_id.as_deref().and_then(service::job).is_some_and(|r| r.config().get("task").and_then(|v| v.as_str()) == Some("translate"));
        self.update_suggestions();
    }

    pub fn set_follow_playback(&mut self, on: bool) {
        self.follow_playback = on;
    }

    /// Destaque do trecho/palavra na posição de reprodução. Retorna true se algo mudou.
    pub fn highlight_segment(&mut self, seconds: f64) -> bool {
        let ms = (seconds * 1000.0) as i64;
        let row = self.row_at_ms(ms);
        let mut word = None;
        if let Some(r) = row {
            let ws = &self.segs[r].word_starts;
            if !ws.is_empty() {
                word = Some(ws.partition_point(|&s| s <= ms).saturating_sub(1));
            }
        }
        let prev = self.active_row;
        let changed = prev != row || self.active_word != word;
        self.active_row = row;
        self.active_word = word;
        if let Some(r) = row {
            let idle = self.last_user_scroll.map(|t| t.elapsed().as_secs_f64() > 3.0).unwrap_or(true);
            if Some(r) != prev && self.follow_playback && idle && self.editing.is_none() {
                self.list.scroll_to_reveal_item(r);
            }
        }
        changed
    }

    // ------------------------------------------------------------------ busca
    fn reset_search_state(&mut self) {
        self.query.clear();
        self.match_rows = Rc::new(HashSet::new());
        self.match_list.clear();
        self.match_pos = -1;
        self.match_label.clear();
        self.search_clear_pending = true;
    }

    fn on_search_changed(&mut self, text: &str) {
        self.query = text.trim().to_lowercase();
        self.recompute_matches();
        self.match_pos = -1;
        if !self.match_list.is_empty() {
            self.find_next();
        }
    }

    fn recompute_matches(&mut self) {
        let q = self.query.clone();
        if q.is_empty() {
            self.match_list.clear();
            self.match_rows = Rc::new(HashSet::new());
            self.match_label.clear();
            return;
        }
        let rows: Vec<usize> =
            (0..self.segs.len()).filter(|&i| search::contains(&self.segs[i].text, &q)).collect();
        self.match_label = if rows.is_empty() { tr("no_matches") } else { format!("{} {}", rows.len(), tr("matches")) };
        self.match_rows = Rc::new(rows.iter().copied().collect());
        self.match_list = rows;
    }

    fn goto_match(&mut self) {
        if self.match_list.is_empty() {
            return;
        }
        let row = self.match_list[self.match_pos as usize];
        self.scroll_center(row);
        self.set_current(row);
        self.match_label = format!("{}/{}", self.match_pos + 1, self.match_list.len());
    }

    pub fn find_next(&mut self) {
        if !self.match_list.is_empty() {
            let n = self.match_list.len() as i64;
            self.match_pos = (self.match_pos + 1).rem_euclid(n);
            self.goto_match();
        }
    }

    pub fn find_prev(&mut self) {
        if !self.match_list.is_empty() {
            let n = self.match_list.len() as i64;
            self.match_pos = (self.match_pos - 1).rem_euclid(n);
            self.goto_match();
        }
    }

    // ------------------------------------------------------------------ sugestões
    fn suggestion_rows(&self) -> Vec<usize> {
        (0..self.segs.len()).filter(|&i| self.segs[i].sugg_text.is_some()).collect()
    }

    pub fn suggestion_total(&self) -> usize {
        self.suggestion_rows().len()
    }

    fn visible_suggestions(&self) -> usize {
        if self.editable && self.job_id.is_some() {
            self.suggestion_total()
        } else {
            0
        }
    }

    fn update_suggestions(&mut self) {
        let n = self.visible_suggestions();
        if n > 0 {
            self.sugg_label = if n == 1 { tr("suggestions_banner_one") } else { tr!("suggestions_banner", count = n) };
        }
    }

    fn goto_suggestion(&mut self, step: i32) {
        let rows = self.suggestion_rows();
        if rows.is_empty() {
            return;
        }
        let cur = self.current.map(|c| c as i64).unwrap_or(-1);
        let nxt = if step > 0 {
            rows.iter().copied().find(|&r| r as i64 > cur).unwrap_or(rows[0])
        } else {
            rows.iter().rev().copied().find(|&r| (r as i64) < cur).unwrap_or(*rows.last().unwrap())
        };
        self.scroll_center(nxt);
        self.set_current(nxt);
        let pos = rows.iter().position(|&r| r == nxt).unwrap_or(0) + 1;
        self.sugg_label = tr!("suggestions_banner_pos", pos = pos, count = rows.len());
    }

    fn reload_rows(&mut self) {
        let Some(jid) = self.job_id.clone() else { return };
        let top = self.list.logical_scroll_top();
        let cur = self.current;
        self.set_segments(service::load_segments(&jid));
        self.current = cur;
        if !self.query.is_empty() {
            self.recompute_matches();
        }
        self.update_state();
        self.list.scroll_to(top);
    }

    // ------------------------------------------------------------------ desfazer
    fn clear_undo(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    pub fn can_undo(&self) -> bool {
        self.editable && !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        self.editable && !self.redo.is_empty()
    }

    /// Estado dos trechos antes de uma edição; passe o resultado para `record` depois dela.
    fn before(&self, keys: &[crate::pipeline::types::SegKey]) -> Option<(String, Vec<service::SegSnapshot>)> {
        let jid = self.job_id.clone()?;
        Some((jid.clone(), service::snapshot(&jid, keys)))
    }

    /// Guarda a edição, se ela mudou alguma coisa; uma edição nova invalida o que dava para refazer.
    fn record(&mut self, before: Option<(String, Vec<service::SegSnapshot>)>) {
        let Some((job_id, before)) = before else { return };
        if before.is_empty() || self.job_id.as_deref() != Some(job_id.as_str()) {
            return;
        }
        let keys: Vec<_> = before.iter().map(|s| s.key).collect();
        let after = service::snapshot(&job_id, &keys);
        if after == before {
            return;
        }
        self.undo.push(UndoStep { job_id, before, after });
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    fn selected_rows(&self) -> Vec<usize> {
        self.selected.iter().copied().collect()
    }

    fn target_rows(&self) -> Vec<usize> {
        let mut rows = self.selected_rows();
        if rows.is_empty() {
            if let Some(c) = self.current {
                rows.push(c);
            }
        }
        rows
    }
}

// ====================================================================== ações (precisam da janela)
fn toast(this: &mut MainWindow, msg: impl Into<String>, kind: &str, ms: u64, cx: &mut Cx) {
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

fn clear_search(this: &mut MainWindow, cx: &mut Cx) {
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

fn edit_row(this: &mut MainWindow, row: usize, window: &mut Window, cx: &mut Cx) {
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

fn cancel_edit(this: &mut MainWindow) {
    if let Some((row, _)) = this.result.editing.take() {
        if row < this.result.segs.len() {
            this.result.list.splice(row..row + 1, 1);
        }
    }
}

fn commit_edit(this: &mut MainWindow, cx: &mut Cx) {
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

fn relayout(this: &mut MainWindow) {
    if !this.result.query.is_empty() {
        this.result.recompute_matches();
    }
    this.result.update_state();
}

fn restore_row(this: &mut MainWindow, row: usize, cx: &mut Cx) {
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

fn resolve_row(this: &mut MainWindow, row: usize, accept: bool, cx: &mut Cx) {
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

fn rename_speaker(this: &mut MainWindow, old: String, window: &mut Window, cx: &mut Cx) {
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

fn set_speaker(this: &mut MainWindow, name: Option<String>, cx: &mut Cx) {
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

fn new_speaker(this: &mut MainWindow, window: &mut Window, cx: &mut Cx) {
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
fn subtitle_layout_items() -> Vec<MenuItem> {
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

fn more_items(this: &MainWindow) -> Vec<MenuItem> {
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

fn context_items(this: &MainWindow, row: Option<usize>) -> Vec<MenuItem> {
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

// ====================================================================== linhas
struct RowCtx {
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

fn upd<E: 'static>(
    weak: &WeakEntity<MainWindow>,
    f: impl Fn(&mut MainWindow, &E, &mut Window, &mut Cx) + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    let weak = weak.clone();
    move |e, w, cx| {
        let _ = weak.update(cx, |this, cx| f(this, e, w, cx));
    }
}

/// Faixas de estilo sem sobreposição a partir de várias camadas.
fn merge_highlights(len: usize, layers: Vec<(usize, usize, HighlightStyle)>) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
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

fn find_all_ci(text: &str, q: &str) -> Vec<(usize, usize)> {
    search::find_all(text, q)
}

fn pill_text_w(s: &str) -> f32 {
    // aproximação da largura (fonte 12px semibold) + 22 de respiro
    s.chars().count() as f32 * 6.6 + 22.0
}

fn render_row(c: &RowCtx, row: usize) -> AnyElement {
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
