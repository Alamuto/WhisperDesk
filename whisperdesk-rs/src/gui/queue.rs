//! Fila de arquivos da barra lateral: o que será transcrito depois do arquivo atual.
//! Cada linha entra e sai deslizando; a fila é persistida em config ("queue").

use gpui::{div, prelude::*, px, AnyElement, SharedString};
use serde_json::Value;

use super::dropzone::{basename, norm_path};
use super::main_window::MainWindow;
use super::theme::{alpha, t};
use super::widgets::*;
use crate::config as app_config;
use crate::utils::i18n::tr;

const VIDEO_EXT: &[&str] = &["mp4", "mkv", "mov", "webm", "avi", "wmv", "m4v", "flv", "ts", "mts", "3gp"];

pub fn is_video(path: &str) -> bool {
    let e = super::dropzone::ext_of(path);
    VIDEO_EXT.contains(&e.trim_start_matches('.'))
}

fn key(p: &str) -> String {
    norm_path(p).to_lowercase()
}

#[derive(Default)]
pub struct QueueList {
    pub paths: Vec<String>,
    /// linhas saindo (animação de recolher)
    leaving: Vec<(String, u64)>,
    seq: u64,
}

impl QueueList {
    pub fn len(&self) -> usize {
        self.paths.len()
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    /// Recarrega a fila salva (arquivos que ainda existem).
    pub fn restore(&mut self) {
        let saved: Vec<String> = match app_config::get("queue") {
            Value::Array(a) => a.into_iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect(),
            _ => vec![],
        };
        let ok: Vec<String> = saved.into_iter().filter(|p| std::path::Path::new(p).is_file()).collect();
        self.add(ok);
    }

    pub fn add(&mut self, paths: Vec<String>) -> usize {
        let mut added = 0;
        for p in paths {
            let p = norm_path(&p);
            let k = key(&p);
            if self.paths.iter().any(|x| key(x) == k) {
                continue;
            }
            self.leaving.retain(|(x, _)| key(x) != k);
            self.paths.push(p);
            added += 1;
        }
        if added > 0 {
            self.persist();
        }
        added
    }

    pub fn remove(&mut self, path: &str) {
        let k = key(path);
        let before = self.paths.len();
        self.paths.retain(|p| key(p) != k);
        if self.paths.len() != before {
            self.seq += 1;
            if !self.paths.is_empty() {
                self.leaving.push((norm_path(path), self.seq));
            }
            self.persist();
        }
    }

    pub fn pop_next(&mut self) -> Option<String> {
        while let Some(p) = self.paths.first().cloned() {
            self.remove(&p);
            if std::path::Path::new(&p).is_file() {
                return Some(p);
            }
        }
        None
    }

    pub fn clear(&mut self) {
        for p in self.paths.clone() {
            self.remove(&p);
        }
    }

    fn persist(&self) {
        app_config::set_value("queue", Value::Array(self.paths.iter().map(|p| Value::String(p.clone())).collect()));
    }
}

fn row(this: &mut MainWindow, cx: &mut Cx, path: &str, first: bool) -> AnyElement {
    let th = t();
    let id = format!("q#row#{}", key(path));
    let h = this.ui.hv(&id, 160.);
    let hovered = this.ui.hovered(&id);
    let video = is_video(path);
    let p2 = path.to_string();
    let remove = icon_button(
        &mut this.ui,
        cx,
        &format!("{id}#rm"),
        "close",
        26.,
        14.,
        false,
        true,
        &tr("queue_remove"),
        Some(act(move |this, _w, cx| {
            this.queue.remove(&p2);
            this.on_queue_changed(cx);
        })),
    );
    let el = div()
        .id(SharedString::from(id.clone()))
        .h(px(44.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.))
        .pl(px(8.))
        .pr(px(4.))
        .py(px(4.))
        .rounded(px(10.))
        .bg(alpha(th.surface2, h))
        .child(icon_tile(if video { "file-video" } else { "file-audio" }, 30., 16., th.accent_fg, th.accent))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .line_clamp(1).text_ellipsis()
                .whitespace_nowrap()
                .child(basename(path)),
        )
        .when(!hovered && first, |d| d.child(faint(tr("queue_next"))))
        .when(hovered, |d| d.child(remove));
    let el = with_tip(hoverable(el, &id, cx), path.to_string());
    let k = format!("q#rev#{}", key(path));
    reveal(&mut this.ui, &k, true, el)
}

pub fn render(this: &mut MainWindow, cx: &mut Cx) -> AnyElement {
    let th = t();
    let n = this.queue.len();
    let add = icon_button(
        &mut this.ui,
        cx,
        "q#add",
        "plus",
        26.,
        15.,
        false,
        true,
        &tr("queue_add"),
        Some(act(|this, _w, cx| super::dropzone::choose_files(this, true, cx))),
    );
    let clear = icon_button(
        &mut this.ui,
        cx,
        "q#clear",
        "trash",
        26.,
        15.,
        false,
        true,
        &tr("queue_clear"),
        Some(act(|this, _w, cx| {
            this.queue.clear();
            this.on_queue_changed(cx);
        })),
    );
    let head = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .pb(px(2.))
        .child(overline(&tr("queue_title")))
        .child(chip(n.to_string(), ChipKind::Plain))
        .child(div().flex_1())
        .child(add)
        .child(clear);
    let mut rows = div().flex().flex_col().gap(px(2.));
    let paths = this.queue.paths.clone();
    for (i, p) in paths.iter().enumerate() {
        rows = rows.child(row(this, cx, p, i == 0));
    }
    // linhas saindo: recolhem e somem
    let leaving = std::mem::take(&mut this.queue.leaving);
    let mut keep = Vec::new();
    for (p, s) in leaving {
        let k = format!("q#rev#{}", key(&p));
        let still = this.ui.current(&format!("{k}#rh")).map(|v| v > 0.001).unwrap_or(false);
        if still {
            let ghost = div()
                .h(px(44.))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.))
                .pl(px(8.))
                .child(icon_tile(if is_video(&p) { "file-video" } else { "file-audio" }, 30., 16., th.accent_fg, th.accent))
                .child(div().flex_1().min_w(px(0.)).overflow_hidden().line_clamp(1).text_ellipsis().child(basename(&p)));
            rows = rows.child(reveal(&mut this.ui, &k, false, ghost));
            keep.push((p, s));
        } else {
            this.ui.forget_prefix(&k);
        }
    }
    this.queue.leaving = keep;
    let body = div().flex().flex_col().gap(px(2.)).pt(px(8.)).pb(px(4.)).child(head).child(rows);
    reveal(&mut this.ui, "q#box", n > 0, body)
}
