//! DropZone — cartão de arquivo da barra lateral: escolher/arrastar, análise (ffprobe), metadados,
//! escolha de trilha de áudio e cálculo da forma de onda (fora da thread da interface).
//! O arrastar-e-soltar é tratado pela janela inteira, que chama `load_file`.

use std::path::Path;

use crossbeam_channel::{unbounded, Receiver};
use gpui::{div, prelude::*, px, AnyElement, PathPromptOptions, SharedString};

use super::main_window::MainWindow;
use super::menu::{combo_menu, MenuItem};
use super::theme::t;
use super::widgets::*;
use crate::pipeline::media::{self, AudioError, ProbeInfo};
use crate::tr;
use crate::utils::i18n::tr;
use crate::utils::waveform::{WaveEvent, WaveformJob};

pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    ".mp3", ".wav", ".flac", ".ogg", ".oga", ".opus", ".m4a", ".m4b", ".aac", ".wma", ".aiff", ".aif", ".amr", ".ac3",
    ".eac3", ".dts", ".mka", ".caf", ".alac", ".ape", ".wv", ".mp4", ".m4v", ".mkv", ".webm", ".avi", ".mov", ".wmv",
    ".flv", ".ts", ".mts", ".m2ts", ".mpg", ".mpeg", ".vob", ".3gp", ".3g2", ".ogv", ".mxf", ".asf", ".divx",
];
pub const WAVEFORM_BINS: usize = 1600;

pub fn ext_of(path: &str) -> String {
    Path::new(path).extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default()
}

pub fn is_supported(path: &str) -> bool {
    Path::new(path).is_file() && SUPPORTED_EXTENSIONS.contains(&ext_of(path).as_str())
}

pub fn basename(path: &str) -> String {
    Path::new(path).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string())
}

pub fn norm_path(path: &str) -> String {
    let p = path.replace('/', std::path::MAIN_SEPARATOR_STR);
    p.trim_end_matches(std::path::MAIN_SEPARATOR).to_string()
}

pub fn format_duration(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as i64;
    let (h, rem) = (total / 3600, total % 3600);
    let (m, s) = (rem / 60, rem % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn format_size(n: u64) -> String {
    let mut size = n as f64;
    for unit in ["B", "KB", "MB", "GB", "TB"] {
        if size < 1024.0 || unit == "TB" {
            return if unit == "B" || unit == "KB" { format!("{size:.0} {unit}") } else { format!("{size:.1} {unit}") };
        }
        size /= 1024.0;
    }
    format!("{size:.1} TB")
}

pub enum DzEvent {
    FileSelected(String, ProbeInfo),
    StreamChanged(i64),
    /// None enquanto calcula
    PeaksChanged(Option<Vec<f32>>),
    PeaksFailed(String),
    LoadFailed(String, String),
    Toast(String),
}

pub struct DropZone {
    pub filepath: String,
    pub info: Option<ProbeInfo>,
    probe_rx: Option<Receiver<(String, Result<ProbeInfo, AudioError>)>>,
    wave: Option<WaveformJob>,
    pub busy: bool,
    preferred_stream: Option<i64>,
    stream: Option<i64>,
    page: &'static str,
    analyzing_name: String,
    pub drag_active: bool,
    shown_page: &'static str,
    pending: Vec<DzEvent>,
}

impl DropZone {
    pub fn new() -> Self {
        Self {
            filepath: String::new(),
            info: None,
            probe_rx: None,
            wave: None,
            busy: false,
            preferred_stream: None,
            stream: None,
            page: "empty",
            analyzing_name: String::new(),
            drag_active: false,
            shown_page: "empty",
            pending: Vec::new(),
        }
    }

    pub fn set_busy(&mut self, busy: bool) {
        self.busy = busy;
    }

    pub fn selected_stream(&self) -> i64 {
        match (self.stream, &self.info) {
            (Some(s), _) => s,
            (None, Some(i)) if !i.audio_streams.is_empty() => i.default_stream().index,
            _ => -1,
        }
    }

    pub fn load_file(&mut self, filepath: &str, preferred_stream: Option<i64>) {
        if self.busy {
            return;
        }
        let fp = norm_path(filepath);
        if !Path::new(&fp).is_file() {
            let m = tr!("file_not_found", path = fp);
            self.pending.push(DzEvent::Toast(m.clone()));
            self.pending.push(DzEvent::LoadFailed(fp, m));
            return;
        }
        self.preferred_stream = preferred_stream;
        self.analyzing_name = basename(&fp);
        self.page = "analyzing";
        let (tx, rx) = unbounded();
        self.probe_rx = Some(rx);
        std::thread::spawn(move || {
            let r = media::probe(&fp);
            let _ = tx.send((fp, r));
        });
    }

    fn restore_page(&mut self) {
        self.page = if self.info.is_some() { "loaded" } else { "empty" };
    }

    pub fn meta_text(path: &str, info: &ProbeInfo) -> String {
        let kind = if info.has_video { tr("video") } else { tr("audio") };
        let first = info.format_name.split(',').next().unwrap_or("").to_string();
        let fmt = if first.is_empty() { ext_of(path).trim_start_matches('.').to_string() } else { first }.to_uppercase();
        format!("{}  ·  {} {}  ·  {}", format_duration(info.duration), kind, fmt, format_size(info.size_bytes))
    }

    fn start_waveform(&mut self) {
        if let Some(w) = self.wave.take() {
            w.cancel();
        }
        self.pending.push(DzEvent::PeaksChanged(None));
        let dur = self.info.as_ref().map(|i| i.duration).unwrap_or(0.0);
        let s = self.selected_stream();
        self.wave = Some(WaveformJob::start(&self.filepath, if s >= 0 { Some(s) } else { None }, dur, WAVEFORM_BINS));
    }

    fn set_stream(&mut self, idx: i64) {
        if self.info.is_none() || self.stream == Some(idx) {
            return;
        }
        self.stream = Some(idx);
        self.start_waveform();
        self.pending.push(DzEvent::StreamChanged(idx));
    }

    /// Recolhe resultados dos threads de análise/forma de onda.
    pub fn pump(&mut self) -> Vec<DzEvent> {
        if let Some(rx) = &self.probe_rx {
            if let Ok((path, r)) = rx.try_recv() {
                self.probe_rx = None;
                match r {
                    Ok(info) => {
                        self.filepath = path.clone();
                        let pref = self.preferred_stream.take();
                        self.stream = pref
                            .filter(|p| info.audio_streams.iter().any(|s| s.index == *p))
                            .or_else(|| info.audio_streams.first().map(|s| s.index));
                        self.info = Some(info.clone());
                        self.page = "loaded";
                        self.start_waveform();
                        self.pending.push(DzEvent::FileSelected(path, info));
                    }
                    Err(e) => {
                        self.restore_page();
                        let msg = e.message.clone();
                        let t: String = format!("{}: {}", basename(&path), msg).chars().take(220).collect();
                        self.pending.push(DzEvent::Toast(t));
                        self.pending.push(DzEvent::LoadFailed(path, msg));
                    }
                }
            }
        }
        if let Some(w) = &self.wave {
            while let Ok(ev) = w.rx.try_recv() {
                match ev {
                    WaveEvent::Peaks(p) => self.pending.push(DzEvent::PeaksChanged(Some(p))),
                    WaveEvent::Error(m) => self.pending.push(DzEvent::PeaksFailed(m)),
                }
            }
        }
        std::mem::take(&mut self.pending)
    }

    pub fn shutdown(&mut self) {
        if let Some(w) = self.wave.take() {
            w.cancel();
        }
    }
}

/// Diálogo de abertura com seleção múltipla: um arquivo carrega; vários vão para a fila.
pub fn choose_files(this: &mut MainWindow, allow_busy: bool, cx: &mut Cx) {
    if this.dropzone.busy && !allow_busy {
        return;
    }
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: Some(SharedString::from(tr("select_file_dialog"))),
    });
    cx.spawn(async move |weak, cx| {
        let Ok(Ok(Some(paths))) = rx.await else { return };
        let files: Vec<String> = paths.iter().map(|p| norm_path(&p.to_string_lossy())).collect();
        let _ = weak.update(cx, |this, cx| {
            if files.len() > 1 || (!files.is_empty() && this.dropzone.busy) {
                this.on_files_chosen(files, cx);
            } else if let Some(f) = files.first() {
                this.dropzone.load_file(f, None);
            }
            cx.notify();
        });
    })
    .detach();
}

pub fn render(this: &mut MainWindow, cx: &mut Cx) -> AnyElement {
    let th = t();
    let page = this.dropzone.page;
    if page != this.dropzone.shown_page {
        reset_page(&mut this.ui, "dz", page);
        this.dropzone.shown_page = page;
    }
    let busy = this.dropzone.busy;
    let body: AnyElement = match page {
        "analyzing" => subtle_card()
            .h(px(112.))
            .flex_row()
            .items_center()
            .px(px(18.))
            .gap(px(12.))
            .child(spinner(&mut this.ui, 20.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(card_title(tr("analyzing_file")))
                    .child(
                        hint(this.dropzone.analyzing_name.clone()).overflow_hidden().line_clamp(1).text_ellipsis(),
                    ),
            )
            .into_any_element(),
        "loaded" => {
            let dz = &this.dropzone;
            let info = dz.info.clone();
            let name = basename(&dz.filepath);
            let meta = info.as_ref().map(|i| DropZone::meta_text(&dz.filepath, i)).unwrap_or_default();
            let video = info.as_ref().map(|i| i.has_video).unwrap_or(false);
            let streams = info.as_ref().map(|i| i.audio_streams.clone()).unwrap_or_default();
            let cur_stream = dz.selected_stream();
            let swap = icon_button(
                &mut this.ui,
                cx,
                "dz#change",
                "swap",
                30.,
                16.,
                false,
                !busy,
                &tr("change_file"),
                Some(act(|this, _w, cx| choose_files(this, false, cx))),
            );
            let mut card = subtle_card()
                .pt(px(14.))
                .pl(px(14.))
                .pr(px(10.))
                .pb(px(14.))
                .gap(px(12.))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(12.))
                        .child(icon_tile(if video { "file-video" } else { "file-audio" }, 40., 20., th.accent_fg, th.accent_soft))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .child(card_title(name).overflow_hidden().line_clamp(1).text_ellipsis())
                                .child(hint(meta).overflow_hidden().line_clamp(1).text_ellipsis()),
                        )
                        .child(swap),
                );
            if streams.len() > 1 {
                let label = streams.iter().find(|s| s.index == cur_stream).map(|s| s.describe()).unwrap_or_default();
                let combo = combo_box(
                    &mut this.ui,
                    cx,
                    "dz#stream",
                    &label,
                    !busy,
                    "",
                    act(move |this, _w, cx| {
                        let cur = this.dropzone.selected_stream();
                        let items: Vec<MenuItem> = streams
                            .iter()
                            .map(|s| {
                                let idx = s.index;
                                MenuItem::new(
                                    s.describe(),
                                    act(move |this, _w, cx| {
                                        this.dropzone.set_stream(idx);
                                        cx.notify();
                                    }),
                                )
                                .checked(idx == cur)
                            })
                            .collect();
                        this.menu = combo_menu(&this.ui, "dz#stream", items, 10);
                        cx.notify();
                    }),
                );
                card = card.child(
                    div().flex().flex_col().gap(px(6.)).pr(px(4.)).child(field_label(tr("audio_track"))).child(combo),
                );
            }
            card.into_any_element()
        }
        _ => {
            let h = this.ui.hv("dz#empty", 160.).max(if this.dropzone.drag_active { 1.0 } else { 0.0 });
            let mut el = div()
                .id("dz#empty")
                .relative()
                .h(px(112.))
                .flex()
                .flex_row()
                .items_center()
                .px(px(18.))
                .gap(px(14.))
                .children(drop_target_bg(h, 14.))
                .child(icon_tile("upload", 40., 20., th.accent_fg, th.accent_soft))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(card_title(tr("choose_file")))
                        .child(hint(tr("or_drag_here"))),
                );
            if !busy {
                el = hoverable(el, "dz#empty", cx)
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _e, _w, cx| choose_files(this, false, cx)));
            }
            el.into_any_element()
        }
    };
    fade_page(&mut this.ui, "dz", page, 6., body).h_auto().into_any_element()
}
