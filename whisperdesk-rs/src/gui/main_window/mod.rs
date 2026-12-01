//! Janela principal: cabeçalho, barra lateral (arquivo, fila, configurações, ação), área de
//! trabalho (tela inicial ou player + transcrição), gavetas de histórico e log, rodapé, toasts,
//! diálogos, arrastar-e-soltar, atalhos e o laço que recolhe eventos dos processos de trabalho.

use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{Focusable, 
    actions, div, point, prelude::*, px, relative, AnyElement, App, DragMoveEvent, Entity, ExternalPaths, FocusHandle,
    FontWeight, KeyBinding, MouseButton, ScrollHandle, SharedString, Window,
};
use serde_json::{json, Map, Value};

use super::anim::{Ease, Ui};
use super::config_panel::{self, ConfigPanel};
use super::controllers::{GpuMsg, GpuPackTask, JobController, JobOut};
use super::dialog::{render_dialog, std_label, Dialog, DlgIcon, DlgRole};
use super::dropzone::{self, basename, is_supported, norm_path, DropZone, DzEvent, WAVEFORM_BINS};
use super::history::{self, HistoryPanel};
use super::live::{self, LiveOut, LivePanel, LiveSession};
use super::menu::{render_menu, MenuItem, MenuState};
use super::player::{self, Player};
use super::progress::{self, format_duration, LogPanel, ProgressArea};
use super::queue::{self, QueueList};
use super::result_view::{self, ResultView};
use super::text_input::TextInput;
use super::theme::{self, alpha, t, ui_font};
use super::widgets::*;
use crate::app_core::audio_player::PlayState;
use crate::app_core::updates::{self, Release, UpdateTask};
use crate::app_core::gpu_monitor::{gpu_pack_needed, get_gpu_name, is_cuda_available, refresh_cuda};
use crate::config as app_config;
use crate::paths;
use crate::pipeline::media::ProbeInfo;
use crate::pipeline::service;
use crate::pipeline::types::Segment;
use crate::tr;
use crate::utils::i18n::{get_ui_language, set_ui_language, tr, ui_languages};
use crate::utils::waveform::{WaveEvent, WaveformJob};

mod downloads;
mod events;
mod jobs;
mod live_control;
mod render;

const SIDEBAR_W: f32 = 340.;
const HISTORY_W: f32 = 372.;
const LOG_H: f32 = 230.;

actions!(
    whisperdesk,
    [OpenFiles, ToggleMic, StartJob, ExportMenu, ToggleHistory, ToggleLog, PlayPause, SeekBack, SeekFwd, EscapeKey,
     EditCurrent, CopyText, FindText, UndoEdit, RedoEdit]
);

pub fn bind_keys(cx: &mut App) {
    let c = Some("MainWindow");
    cx.bind_keys([
        KeyBinding::new("secondary-o", OpenFiles, c),
        KeyBinding::new("secondary-r", ToggleMic, c),
        KeyBinding::new("secondary-enter", StartJob, c),
        KeyBinding::new("secondary-e", ExportMenu, c),
        KeyBinding::new("secondary-h", ToggleHistory, c),
        KeyBinding::new("secondary-l", ToggleLog, c),
        KeyBinding::new("space", PlayPause, c),
        KeyBinding::new("left", SeekBack, c),
        KeyBinding::new("right", SeekFwd, c),
        KeyBinding::new("escape", EscapeKey, c),
        KeyBinding::new("f2", EditCurrent, c),
        KeyBinding::new("secondary-c", CopyText, c),
        KeyBinding::new("secondary-f", FindText, c),
        KeyBinding::new("secondary-z", UndoEdit, c),
        KeyBinding::new("secondary-y", RedoEdit, c),
        KeyBinding::new("secondary-shift-z", RedoEdit, c),
    ]);
}

fn stage_of(state: &str) -> Option<(&'static str, bool)> {
    Some(match state {
        "EXTRACTING" => ("stage_extracting", false),
        "PLANNING" => ("stage_planning", false),
        "LOADING_MODEL" => ("stage_loading_model", true),
        "TRANSCRIBING" => ("stage_transcribing", false),
        "REFINING" => ("stage_refining", false),
        "DIARIZING" => ("stage_diarizing", false),
        _ => return None,
    })
}

fn path_key(p: &str) -> String {
    let n = norm_path(p);
    if cfg!(windows) {
        n.to_lowercase()
    } else {
        n
    }
}

fn same_path(a: &str, b: &str) -> bool {
    !a.is_empty() && !b.is_empty() && path_key(a) == path_key(b)
}

fn is_file(p: &str) -> bool {
    !p.is_empty() && Path::new(p).is_file()
}

fn grow(mut d: gpui::Div, f: f32) -> gpui::Div {
    d.style().flex_grow = Some(f);
    d.style().flex_basis = Some(px(0.).into());
    d
}

fn parse_segments(payload: &Value) -> Vec<Segment> {
    payload
        .get("segments")
        .cloned()
        .and_then(|v| serde_json::from_value::<Vec<Segment>>(v).ok())
        .unwrap_or_default()
}

fn pv_str(p: &Value, k: &str) -> String {
    match p.get(k) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(v) => v.to_string(),
    }
}

fn pv_f(p: &Value, k: &str) -> f64 {
    p.get(k).and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))).unwrap_or(0.0)
}

fn pv_i(p: &Value, k: &str) -> i64 {
    p.get(k).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))).unwrap_or(0)
}

fn payload_text(p: &Value) -> String {
    match p {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Tarefas adiadas (equivalentes aos QTimer.singleShot do original).
#[derive(Clone)]
enum Later {
    Startup,
    MaybeOfferGpu,
    CheckUpdates,
    RestoreAction,
    AdvanceQueue,
    StartQueued,
}

struct ToastSlot {
    toast: Toast,
    dismiss_at: Instant,
    closing_at: Option<Instant>,
}

#[derive(Default)]
struct QueueStats {
    done: usize,
    failed: usize,
    skipped: usize,
}

pub struct MainWindow {
    pub ui: Ui,
    pub menu: Option<MenuState>,
    pub dialogs: Vec<super::dialog::Dialog>,
    pub dialog_seq: u64,
    pub config: ConfigPanel,
    /// Campo do vocabulário no painel de configurações.
    pub vocab: Entity<TextInput>,
    pub player: Player,
    pub result: ResultView,
    pub dropzone: DropZone,
    pub queue: QueueList,
    pub history: HistoryPanel,
    pub progress: ProgressArea,
    pub log: LogPanel,
    pub live: LiveSession,
    pub live_panel: LivePanel,
    controller: JobController,
    gpu_task: GpuPackTask,
    update_task: UpdateTask,
    /// Versão nova encontrada na verificação automática, à espera de não haver diálogo aberto.
    pending_update: Option<Release>,
    /// Toast "procurando nova versão" da verificação manual, fechado quando ela termina.
    update_toast: Option<u64>,
    gpu_dl: Option<(u64, u64)>,
    pub focus: FocusHandle,
    side_scroll: ScrollHandle,

    toasts: Vec<ToastSlot>,
    toast_queue: Vec<(String, String, u64)>,
    toast_seq: u64,
    later: Vec<(Instant, Later)>,

    current_filepath: String,
    current_info: Option<ProbeInfo>,
    job_id: Option<String>,
    job_started_at: Instant,
    pending_resume: Option<(String, String)>,
    pending_queue_start: Option<String>,
    queue_active: bool,
    queue_stats: QueueStats,
    quitting: bool,
    closing_confirmed: bool,

    doc_src: String,
    doc_title: String,
    doc_meta: String,
    page: &'static str,
    shown_page: &'static str,
    action_page: &'static str,
    shown_action: &'static str,
    drop_peaks: (String, Option<Rc<Vec<f32>>>),
    hist_wave: Option<(String, WaveformJob)>,

    history_open: bool,
    log_open: bool,
    status: String,
    dot: Option<&'static str>,
    ui_busy: bool,
    drag_title: String,
    drag_sub: String,
    was_playing: bool,
}

impl MainWindow {
    pub fn new(window: &mut Window, cx: &mut Cx) -> Self {
        let result = ResultView::new(window, cx);
        let mut history = HistoryPanel::new(window, cx);
        history.refresh();
        let focus = cx.focus_handle();
        window.focus(&focus);

        let weak = cx.entity().downgrade();
        window.on_window_should_close(cx, move |w, cx| {
            weak.update(cx, |this, cx| this.should_close(w, cx)).unwrap_or(true)
        });
        cx.spawn_in(window, async move |weak, cx| loop {
            cx.background_executor().timer(Duration::from_millis(60)).await;
            if weak.update_in(cx, |this, w, cx| this.pump(w, cx)).is_err() {
                break;
            }
        })
        .detach();

        let config = ConfigPanel::new();
        let vocab = config_panel::vocabulary_input(window, cx, &config.vocabulary);
        let now = Instant::now();
        Self {
            ui: Ui::new(),
            menu: None,
            dialogs: Vec::new(),
            dialog_seq: 0,
            config,
            vocab,
            player: Player::new(),
            result,
            dropzone: DropZone::new(),
            queue: QueueList::default(),
            history,
            progress: ProgressArea::default(),
            log: LogPanel::default(),
            live: LiveSession::default(),
            live_panel: LivePanel::default(),
            controller: JobController::default(),
            gpu_task: GpuPackTask::default(),
            update_task: UpdateTask::default(),
            pending_update: None,
            update_toast: None,
            gpu_dl: None,
            focus,
            side_scroll: ScrollHandle::new(),
            toasts: Vec::new(),
            toast_queue: Vec::new(),
            toast_seq: 0,
            later: vec![(now + Duration::from_millis(300), Later::Startup)],
            current_filepath: String::new(),
            current_info: None,
            job_id: None,
            job_started_at: now,
            pending_resume: None,
            pending_queue_start: None,
            queue_active: false,
            queue_stats: QueueStats::default(),
            quitting: false,
            closing_confirmed: false,
            doc_src: String::new(),
            doc_title: String::new(),
            doc_meta: String::new(),
            page: "empty",
            shown_page: "empty",
            action_page: "idle",
            shown_action: "idle",
            drop_peaks: (String::new(), None),
            hist_wave: None,
            history_open: false,
            log_open: false,
            status: tr("ready"),
            dot: None,
            ui_busy: false,
            drag_title: String::new(),
            drag_sub: String::new(),
            was_playing: false,
        }
    }

    fn after(&mut self, ms: u64, what: Later) {
        self.later.push((Instant::now() + Duration::from_millis(ms), what));
    }

    fn is_busy(&self) -> bool {
        self.controller.is_running() || self.live.is_running()
    }

    // ================================================================ toasts
    pub fn show_toast(&mut self, msg: String, kind: &str, ms: u64, cx: &mut Cx) {
        let active = self.toasts.iter().filter(|s| s.closing_at.is_none()).count();
        if active >= 3 {
            self.toast_queue.push((msg, kind.to_string(), ms));
            return;
        }
        self.toast_seq += 1;
        self.toasts.push(ToastSlot {
            toast: Toast { id: self.toast_seq, msg, kind: kind.to_string(), closing: false },
            dismiss_at: Instant::now() + Duration::from_millis(ms),
            closing_at: None,
        });
        cx.notify();
    }

    fn dismiss_toast(&mut self, id: u64) {
        if let Some(s) = self.toasts.iter_mut().find(|s| s.toast.id == id) {
            if s.closing_at.is_none() {
                s.closing_at = Some(Instant::now());
                s.toast.closing = true;
            }
        }
    }

    fn tick_toasts(&mut self, cx: &mut Cx) -> bool {
        let now = Instant::now();
        let mut changed = false;
        for s in self.toasts.iter_mut() {
            if s.closing_at.is_none() && now >= s.dismiss_at {
                s.closing_at = Some(now);
                s.toast.closing = true;
                changed = true;
            }
        }
        let before = self.toasts.len();
        let ui = &mut self.ui;
        self.toasts.retain(|s| {
            let keep = s.closing_at.map(|t| t.elapsed().as_millis() < 200).unwrap_or(true);
            if !keep {
                ui.forget_prefix(&format!("toast#{}", s.toast.id));
            }
            keep
        });
        if self.toasts.len() != before {
            changed = true;
            while self.toasts.iter().filter(|s| s.closing_at.is_none()).count() < 3 && !self.toast_queue.is_empty() {
                let (m, k, d) = self.toast_queue.remove(0);
                self.show_toast(m, &k, d, cx);
            }
        }
        changed
    }

    // ================================================================ gavetas / menus
    pub fn set_history_open(&mut self, on: bool, cx: &mut Cx) {
        if on == self.history_open {
            return;
        }
        if on {
            self.history.refresh();
            let jid = self.result.job_id.clone();
            self.history.select_job(jid.as_deref());
        }
        self.history_open = on;
        cx.notify();
    }

    pub fn set_log_open(&mut self, on: bool, cx: &mut Cx) {
        self.log_open = on;
        cx.notify();
    }

    fn toggle_history(&mut self, window: &mut Window, cx: &mut Cx) {
        let on = !self.history_open;
        if on {
            self.open_history(window, cx);
        } else {
            self.set_history_open(false, cx);
        }
    }

    /// Abre a gaveta do histórico com o foco no filtro (como o original).
    pub fn open_history(&mut self, window: &mut Window, cx: &mut Cx) {
        self.set_history_open(true, cx);
        if !self.history.rows.is_empty() {
            let f = self.history.filter.read(cx).focus_handle(cx);
            window.focus(&f);
        }
    }

    fn show_more_menu(&mut self, cx: &mut Cx) {
        let Some(b) = self.ui.bounds_of("hdr#more#b") else { return };
        let cur = get_ui_language();
        let langs: Vec<MenuItem> = ui_languages()
            .iter()
            .map(|(code, name)| {
                let c = code.clone();
                MenuItem::new(name.clone(), act(move |this, _w, cx| this.on_language_changed(&c, cx))).checked(*code == cur)
            })
            .collect();
        let cur_mic = app_config::get_str("mic_device").unwrap_or_default();
        let devices = live::input_device_names();
        let known = devices.iter().any(|d| *d == cur_mic);
        let cur_src = live::Source::configured();
        let mut mics: Vec<MenuItem> = live::Source::ALL
            .into_iter()
            .map(|src| {
                MenuItem::new(tr(src.label_key()), act(move |_this, _w, _cx| app_config::set_value("live_source", json!(src.key()))))
                    .checked(src == cur_src)
            })
            .collect();
        mics.push(MenuItem::sep());
        mics.push(
            MenuItem::new(tr("mic_default"), act(|_this, _w, _cx| app_config::set_value("mic_device", json!(""))))
                .checked(cur_mic.is_empty() || !known)
                .enabled(cur_src.uses_mic()),
        );
        if !devices.is_empty() {
            mics.push(MenuItem::sep());
        }
        for d in devices {
            let k = d.clone();
            mics.push(
                MenuItem::new(d.clone(), act(move |_this, _w, _cx| app_config::set_value("mic_device", json!(k))))
                    .checked(d == cur_mic)
                    .enabled(cur_src.uses_mic()),
            );
        }
        let live_running = self.live.is_running();
        let items = vec![
            MenuItem::sub(tr("ui_language"), langs).icon("globe"),
            MenuItem::sub(tr("live_source_menu"), mics).icon("mic").enabled(!live_running),
            MenuItem::new(
                tr("data_folder"),
                act(|_this, _w, _cx| {
                    crate::utils::desktop::open_folder(&paths::local_dir());
                }),
            )
            .icon("folder"),
            MenuItem::new(tr("tech_log"), act(|this, _w, cx| this.set_log_open(!this.log_open, cx))).icon("terminal"),
            MenuItem::new(
                tr("copy_diagnostics"),
                act(|this, _w, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(crate::app_core::diagnostics::report()));
                    this.show_toast(tr("diagnostics_copied"), "success", 3500, cx);
                }),
            )
            .icon("copy")
            .tip(tr("copy_diagnostics_tip")),
            MenuItem::sep(),
            MenuItem::new(
                tr("check_updates"),
                act(|this, _w, cx| {
                    this.update_task.start(true);
                    this.show_toast(tr("update_checking"), "info", 20000, cx);
                    this.update_toast = Some(this.toast_seq);
                }),
            )
            .icon("download")
            .enabled(!self.update_task.is_running()),
            MenuItem::new(
                tr("auto_check_updates"),
                act(|_this, _w, _cx| {
                    let on = app_config::get_bool("check_updates", true);
                    app_config::set_value("check_updates", json!(!on));
                }),
            )
            .icon("sparkle")
            .checked(app_config::get_bool("check_updates", true)),
            MenuItem::sep(),
            MenuItem::new(
                tr("about"),
                act(|this, _w, cx| {
                    this.show_info(&tr("about"), &tr!("about_text", version = env!("CARGO_PKG_VERSION")), cx)
                }),
            )
            .icon("info"),
        ];
        let mut m = MenuState::at(items, point(b.origin.x + b.size.width, b.origin.y + b.size.height + px(6.)));
        m.anchor_right = true;
        self.menu = Some(m);
        cx.notify();
    }

    fn show_export_menu(&mut self, cx: &mut Cx) {
        let rv = &self.result;
        if self.page != "work" || rv.job_id.is_none() || !rv.has_content() || rv.live {
            return;
        }
        if let Some(b) = self.ui.bounds_of("rv#exportb") {
            self.menu = Some(MenuState::at(result_view::export_items(), point(b.origin.x, b.origin.y + b.size.height + px(4.))));
            cx.notify();
        }
    }

    // ================================================================ tema / idioma
    fn toggle_theme(&mut self, window: &mut Window, cx: &mut Cx) {
        let next = if theme::is_dark() { "light" } else { "dark" };
        theme::apply(next);
        theme::style_window_chrome(window);
        app_config::set_value("theme", json!(next));
        cx.notify();
    }

    fn on_language_changed(&mut self, code: &str, cx: &mut Cx) {
        if code.is_empty() || code == get_ui_language() {
            return;
        }
        set_ui_language(code);
        self.history.filter.update(cx, |i, cx| i.set_placeholder(tr("filter_history"), cx));
        self.result.search.update(cx, |i, cx| i.set_placeholder(tr("search_placeholder"), cx));
        self.history.refresh();
        if !self.is_busy() {
            self.status = tr("ready");
            self.progress.reset();
        }
        if let Some(info) = &self.current_info {
            if same_path(&self.doc_src, &self.current_filepath) {
                self.doc_meta = DropZone::meta_text(&self.current_filepath, info);
            }
        }
        cx.notify();
    }

    // ================================================================ arrastar e soltar
    fn drag_paths(paths: &[std::path::PathBuf]) -> Vec<String> {
        let mut out = Vec::new();
        for p in paths {
            if p.is_dir() {
                let mut names: Vec<std::path::PathBuf> = std::fs::read_dir(p)
                    .map(|it| it.filter_map(|e| e.ok().map(|e| e.path())).collect())
                    .unwrap_or_default();
                names.sort();
                for n in names {
                    if n.is_file() && is_supported(&n.to_string_lossy()) {
                        out.push(norm_path(&n.to_string_lossy()));
                    }
                }
            } else if p.is_file() && is_supported(&p.to_string_lossy()) {
                out.push(norm_path(&p.to_string_lossy()));
            }
        }
        out
    }

    fn on_drag_over(&mut self, paths: &ExternalPaths, cx: &mut Cx) {
        if self.dropzone.drag_active {
            return;
        }
        let paths = Self::drag_paths(paths.paths());
        if paths.is_empty() {
            return;
        }
        let busy = self.is_busy();
        if busy || paths.len() > 1 {
            let n = if busy { paths.len() } else { paths.len() - 1 };
            self.drag_title = tr!("drop_overlay_queue", count = n);
            self.drag_sub = tr("drop_overlay_queue_hint");
        } else {
            self.drag_title = tr("drop_overlay");
            self.drag_sub = tr("drop_overlay_hint");
        }
        self.dropzone.drag_active = true;
        cx.notify();
    }

    fn end_drag(&mut self, cx: &mut Cx) {
        if self.dropzone.drag_active {
            self.dropzone.drag_active = false;
            cx.notify();
        }
    }

    fn on_drop(&mut self, paths: &ExternalPaths, cx: &mut Cx) {
        let paths = Self::drag_paths(paths.paths());
        self.end_drag(cx);
        if !paths.is_empty() {
            self.on_files_chosen(paths, cx);
        }
    }

    // ================================================================ inicialização
    /// Arquivo recebido de outra instância (ex.: "Abrir com").
    fn open_external_file(&mut self, path: &str, window: &mut Window, cx: &mut Cx) {
        window.activate_window();
        if !path.is_empty() && Path::new(path).is_file() {
            self.on_files_chosen(vec![path.to_string()], cx);
        }
    }

    fn startup_tasks(&mut self, cx: &mut Cx) {
        if let Some(p) = crate::app_core::single_instance::INITIAL_FILE.get() {
            self.on_files_chosen(vec![p.clone()], cx);
        }
        // Depuração visual: WD_DEBUG_OPEN=history,log,more,toast
        if let Ok(v) = std::env::var("WD_DEBUG_OPEN") {
            for k in v.split(',') {
                match k.trim() {
                    "history" => self.set_history_open(true, cx),
                    "log" => {
                        self.log.append("debug");
                        self.set_log_open(true, cx)
                    }
                    "more" => self.show_more_menu(cx),
                    "toast" => self.show_toast("Toast de teste".into(), "success", 60000, cx),
                    "empty" => self.show_empty(),
                    _ => {}
                }
            }
        }
        self.queue.restore();
        self.sync_queue();
        let n = service::import_legacy_history();
        if n > 0 {
            self.log.append(&tr!("legacy_imported", count = n));
            self.history.refresh();
        }
        self.after(1500, Later::MaybeOfferGpu);
        self.after(4000, Later::CheckUpdates);
        let jobs = service::resumable_jobs();
        if let Some(first) = jobs.first() {
            self.offer_resume(first.clone(), jobs.len() - 1, cx);
            return;
        }
        let last = app_config::get_str("last_filepath").unwrap_or_default();
        // um arquivo vindo da linha de comando ("Abrir com") carrega de forma assíncrona: o último arquivo
        // não pode passar na frente dele
        let has_initial = crate::app_core::single_instance::INITIAL_FILE.get().is_some();
        if is_file(&last) && self.current_filepath.is_empty() && !has_initial {
            let s = app_config::get("last_audio_stream").as_i64();
            self.dropzone.load_file(&last, s);
        }
    }

    fn offer_resume(&mut self, row: crate::pipeline::journal::JobRow, extra: usize, cx: &mut Cx) {
        let pct = service::job_progress(&row.id) * 100.0;
        let mut text = tr!("resume_msg", name = row.display_name, pct = format!("{pct:.0}"));
        if extra > 0 {
            text += &format!("\n\n{}", tr!("resume_more", count = extra));
        }
        let r1 = row.clone();
        let resume = act(move |this, _w, cx| {
            this.config.apply_config(&r1.config());
            let v = this.config.vocabulary.clone();
            this.vocab.update(cx, |i, cx| i.set_text(v, cx));
            this.pending_resume = Some((r1.id.clone(), norm_path(&r1.src_path)));
            this.dropzone.load_file(&r1.src_path, Some(r1.audio_stream));
            cx.notify();
        });
        let (id2, name2) = (row.id.clone(), row.display_name.clone());
        let discard = act(move |this, _w, cx| {
            let id3 = id2.clone();
            this.confirm(
                &tr("discard"),
                &tr!("discard_confirm", name = name2),
                act(move |_this, _w, _cx| {
                    let _ = service::discard_job(&id3);
                }),
                cx,
            );
        });
        let d = Dialog::new(&tr("resume_title"), &text, DlgIcon::Question)
            .button(&tr("resume_now"), DlgRole::Accept, true, Some(resume))
            .button(&tr("discard"), DlgRole::Destructive, false, Some(discard))
            .button(&tr("later"), DlgRole::Reject, false, None);
        self.open_dialog(d, cx);
    }

    // ================================================================ área de trabalho
    fn set_document(&mut self, src: &str, title: &str, meta: &str) {
        self.doc_src = if src.is_empty() { String::new() } else { norm_path(src) };
        self.doc_title = title.to_string();
        self.doc_meta = meta.to_string();
        self.page = "work";
    }

    fn show_empty(&mut self) {
        self.doc_src.clear();
        self.player.unload();
        self.page = "empty";
    }

    fn on_drop_peaks(&mut self, peaks: Option<Vec<f32>>) {
        let path = norm_path(&self.dropzone.filepath);
        let rc = peaks.map(Rc::new);
        self.drop_peaks = (path.clone(), rc.clone());
        if same_path(&path, &self.doc_src) {
            match rc {
                Some(p) => self.player.set_peaks_rc(p),
                None => self.player.set_peaks(None),
            }
        }
    }

    fn apply_drop_peaks_if_match(&mut self) {
        let (dp, peaks) = self.drop_peaks.clone();
        match peaks {
            Some(p) if same_path(&dp, &self.doc_src) => self.player.set_peaks_rc(p),
            _ => self.player.set_peaks(None),
        }
    }

    fn retire_wave(&mut self) {
        if let Some((_, w)) = self.hist_wave.take() {
            w.cancel();
        }
    }

    fn load_history_peaks(&mut self, src: &str, stream: Option<i64>, duration: f64) {
        self.retire_wave();
        self.player.set_peaks(None);
        let w = WaveformJob::start(src, stream, duration, WAVEFORM_BINS);
        self.hist_wave = Some((src.to_string(), w));
    }

    // ================================================================ histórico / player
    fn show_job(&mut self, jid: &str, fade_suggestions: bool) {
        let Some(row) = service::job(jid) else { return };
        self.job_id = Some(jid.to_string());
        let src = if row.src_path.is_empty() { String::new() } else { norm_path(&row.src_path) };
        let exists = is_file(&src);
        let same = exists && same_path(&src, &self.doc_src) && self.player.has_file();
        self.set_document(&src, &row.display_name, &history::job_meta(&row));
        self.result.show_job(jid, service::load_segments(jid), &mut self.ui, fade_suggestions);
        if !exists {
            self.retire_wave();
            self.player.unload();
            self.player.set_message(&tr("source_missing_player"));
            return;
        }
        if same {
            return;
        }
        let dur = row.media_duration.unwrap_or(0.0);
        let stream = if row.audio_stream >= 0 { Some(row.audio_stream) } else { None };
        self.player.load(&src, stream, dur);
        let (dp, peaks) = self.drop_peaks.clone();
        match peaks {
            Some(pk) if same_path(&dp, &src) => {
                self.retire_wave();
                self.player.set_peaks_rc(pk);
            }
            _ => self.load_history_peaks(&src, stream, dur),
        }
    }

    pub fn on_history_entry_selected(&mut self, jid: &str, _window: &mut Window, cx: &mut Cx) {
        if self.is_busy() {
            self.show_toast(tr("busy_cannot_open"), "warning", 4000, cx);
            return;
        }
        self.menu = None;
        let Some(row) = service::job(jid) else {
            self.show_message(&tr("not_found"), &tr("not_found_msg"), cx);
            self.history.refresh();
            return;
        };
        self.show_job(jid, false);
        self.history.select_job(Some(jid));
        self.status = tr!("loaded", name = row.display_name);
        if !is_file(&row.src_path) {
            self.log.append(&tr!("source_missing_log", path = row.src_path));
        }
        cx.notify();
    }

    pub fn on_history_entry_deleted(&mut self, jid: &str, cx: &mut Cx) {
        if self.result.job_id.as_deref() == Some(jid) {
            self.result.clear();
            if is_file(&self.current_filepath) && self.current_info.is_some() {
                self.on_file_selected_view_only();
            } else {
                self.show_empty();
            }
        }
        self.history.refresh();
        cx.notify();
    }

    pub fn on_timestamp_clicked(&mut self, seconds: f64, _window: &mut Window, cx: &mut Cx) {
        if !self.player.has_file() {
            return;
        }
        self.player.audio.seek(seconds);
        self.player.audio.play();
        self.status = tr!("playing_from", time = format_duration(seconds));
        cx.notify();
    }

}

#[allow(dead_code)]
fn _unused(_: Option<&ProbeInfo>, _: &dyn Fn(&str) -> String) {
    let _ = std_label;
}
