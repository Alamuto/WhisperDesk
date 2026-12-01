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

mod actions;
mod rows;

pub use actions::*;
pub use rows::*;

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
        self.match_label = if rows.is_empty() { tr("no_matches") } else { tr!("matches", count = rows.len()) };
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
