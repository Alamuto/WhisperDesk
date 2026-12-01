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

    // ================================================================ pacote GPU
    fn gpu_chip_text(&self) -> (String, String, bool) {
        if let Some((d, tot)) = self.gpu_dl {
            return (tr!("gpu_pack_downloading", done = d, total = tot), tr("gpu_pack_tip"), false);
        }
        if is_cuda_available() {
            (get_gpu_name(), "CUDA".into(), false)
        } else if gpu_pack_needed() {
            (format!("{} · {}", tr("cpu_mode_short"), tr("gpu_pack_download")), tr("gpu_pack_tip"), true)
        } else {
            (tr("cpu_mode_short"), tr("gpu_cpu_mode"), false)
        }
    }

    fn offer_gpu_pack(&mut self, asked: bool, cx: &mut Cx) {
        let size = crate::gpu_pack::download_size_mb();
        let go = act(move |this, _w, cx| {
            app_config::set_value("gpu_pack_declined", json!(false));
            this.gpu_dl = Some((0, size));
            this.gpu_task.start();
            cx.notify();
        });
        let later = act(move |_this, _w, _cx| {
            if !asked {
                app_config::set_value("gpu_pack_declined", json!(true));
            }
        });
        let d = Dialog::new(&tr("gpu_pack"), &tr!("gpu_pack_offer", size = size), DlgIcon::Question)
            .info(&tr("gpu_pack_tip"))
            .button(&tr("gpu_pack_download"), DlgRole::Accept, true, Some(go))
            .button(&tr("gpu_pack_later"), DlgRole::Reject, false, Some(later));
        self.open_dialog(d, cx);
    }

    /// Primeira execução: recomenda modelo e precisão para o hardware. Só abre o diálogo quando a
    /// recomendação muda algo em relação ao padrão; devolve se abriu.
    fn offer_hw_setup(&mut self, cx: &mut Cx) -> bool {
        use crate::app_core::hardware;
        let hw = hardware::detect();
        let rec = hardware::recommend(&hw);
        log::info!(target: "whisperdesk", "Primeira execução: {hw:?} -> {rec:?}");
        if self.config.model == rec.model && self.config.compute == rec.compute {
            app_config::set_value("hw_setup_done", json!(true));
            return false;
        }
        let pack = rec.device == "cuda" && gpu_pack_needed();
        let size = crate::gpu_pack::download_size_mb();
        let mut text = match &hw.gpu {
            Some((name, vram)) if rec.device == "cuda" => {
                tr!("hw_setup_gpu", gpu = name, vram = format!("{:.0}", vram / 1024.0), model = rec.model)
            }
            _ => {
                let cpu = match hw.ram_gb {
                    Some(g) => tr!("hw_setup_cpu_desc_ram", cores = hw.physical_cores, ram = format!("{g:.0}")),
                    None => tr!("hw_setup_cpu_desc", cores = hw.physical_cores),
                };
                tr!("hw_setup_cpu", cpu = cpu, model = rec.model)
            }
        };
        if pack {
            text.push(' ');
            text.push_str(&tr!("hw_setup_pack", size = size));
        }
        let apply = act(move |this, _w, cx| {
            app_config::set_value("hw_setup_done", json!(true));
            app_config::set_value("model_size", json!(rec.model));
            app_config::set_value("compute_type", json!(rec.compute));
            app_config::set_value("device", json!(rec.device));
            this.config.model = rec.model.into();
            this.config.compute = rec.compute.into();
            if rec.device == "cpu" || this.config.cuda {
                this.config.device = rec.device.into();
            }
            this.config.on_model_changed();
            if pack && !this.gpu_task.is_running() {
                app_config::set_value("gpu_pack_declined", json!(false));
                this.gpu_dl = Some((0, size));
                this.gpu_task.start();
            }
            this.log.append(&tr!("hw_setup_applied", model = rec.model));
            cx.notify();
        });
        let keep = act(|_this, _w, _cx| app_config::set_value("hw_setup_done", json!(true)));
        let apply_label = if pack { tr("hw_setup_apply_pack") } else { tr("hw_setup_apply") };
        let d = Dialog::new(&tr("hw_setup_title"), &text, DlgIcon::Question)
            .info(&tr("hw_setup_info"))
            .button(&apply_label, DlgRole::Accept, true, Some(apply))
            .button(&tr("hw_setup_keep"), DlgRole::Reject, false, Some(keep));
        self.open_dialog(d, cx);
        true
    }

    fn on_gpu_msg(&mut self, m: GpuMsg, cx: &mut Cx) {
        match m {
            GpuMsg::Progress(d, tot) => self.gpu_dl = Some((d, tot)),
            GpuMsg::Ready => {
                self.gpu_dl = None;
                refresh_cuda();
                self.config.set_cuda_available(true);
                self.show_toast(tr("gpu_pack_ready"), "success", 6000, cx);
                self.log.append(&tr("gpu_pack_ready"));
            }
            GpuMsg::Failed(e) => {
                self.gpu_dl = None;
                if !e.is_empty() && !self.quitting {
                    self.show_toast(tr!("gpu_pack_failed", error = e), "error", 8000, cx);
                }
            }
        }
    }

    // ================================================================ atualizações
    fn maybe_check_updates(&mut self) {
        if !app_config::get_bool("check_updates", true) || std::env::var_os("WD_NO_UPDATE_CHECK").is_some() {
            return;
        }
        let last = app_config::get("update_checked_at").as_f64().unwrap_or(0.0);
        let now = chrono::Utc::now().timestamp() as f64;
        if now - last >= updates::AUTO_INTERVAL_S || now < last {
            self.update_task.start(false);
        }
    }

    fn on_update_result(&mut self, manual: bool, r: Result<Option<Release>, String>, cx: &mut Cx) {
        if let Some(id) = self.update_toast.take() {
            self.dismiss_toast(id);
        }
        if r.is_ok() {
            app_config::set_value("update_checked_at", json!(chrono::Utc::now().timestamp()));
        }
        match r {
            Ok(Some(rel)) => {
                if manual {
                    self.offer_update(rel, true, cx);
                } else if app_config::get_str("update_skipped").as_deref() != Some(rel.version.as_str()) {
                    self.log.append(&tr!("update_available_log", version = rel.version));
                    self.pending_update = Some(rel);
                }
            }
            Ok(None) => {
                if manual {
                    self.show_toast(tr!("update_none", version = updates::current_version()), "success", 4000, cx);
                }
            }
            Err(e) => {
                if manual {
                    self.show_toast(tr!("update_failed", error = e), "error", 6000, cx);
                }
            }
        }
    }

    fn offer_update(&mut self, rel: Release, manual: bool, cx: &mut Cx) {
        let url = rel.url.clone();
        let go = act(move |_this, _w, _cx| {
            crate::utils::desktop::open_url(&url);
        });
        let ver = rel.version.clone();
        let skip = act(move |_this, _w, _cx| app_config::set_value("update_skipped", json!(ver)));
        let mut d = Dialog::new(
            &tr("update_title"),
            &tr!("update_available", version = rel.version, current = updates::current_version()),
            DlgIcon::Info,
        )
        .info(&tr("update_info"))
        .button(&tr("update_download"), DlgRole::Accept, true, Some(go));
        if !manual {
            d = d.button(&tr("update_skip"), DlgRole::Reject, false, Some(skip));
        }
        d = d.button(&tr("gpu_pack_later"), DlgRole::Reject, false, None);
        self.open_dialog(d, cx);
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

    // ================================================================ arquivo
    fn on_file_selected(&mut self, path: String, info: ProbeInfo, cx: &mut Cx) {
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

    fn on_file_selected_view_only(&mut self) {
        let fp = self.current_filepath.clone();
        let Some(info) = self.current_info.clone() else { return };
        self.retire_wave();
        let s = self.dropzone.selected_stream();
        self.player.load(&fp, if s >= 0 { Some(s) } else { None }, info.duration);
        self.set_document(&fp, &basename(&fp), &DropZone::meta_text(&fp, &info));
        self.apply_drop_peaks_if_match();
    }

    fn on_load_failed(&mut self, path: &str, msg: &str, cx: &mut Cx) {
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

    fn fix_cfg(cfg: &mut Map<String, Value>) {
        service::fix_job_config(cfg, is_cuda_available());
    }

    fn on_start_transcription(&mut self, mut cfg: Map<String, Value>, _window: &mut Window, cx: &mut Cx) {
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

    fn start_job(&mut self, jid: &str, resumed: bool, cx: &mut Cx) {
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

    fn set_busy(&mut self, busy: bool, live: bool) {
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

    fn on_job_event(&mut self, kind: &str, p: Value, cx: &mut Cx) {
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

    fn on_job_finished(&mut self, jid: String, outcome: String, p: Value, cx: &mut Cx) {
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
    fn sync_queue(&mut self) {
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

    fn advance_queue(&mut self, cx: &mut Cx) {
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

    fn queue_item_failed(&mut self, name: &str, message: &str, cx: &mut Cx) {
        self.queue_stats.failed += 1;
        self.log.append(&format!("✖ {name}: {message}"));
        self.show_toast(tr!("queue_item_failed", name = name), "error", 5000, cx);
        self.after(900, Later::AdvanceQueue);
    }

    // ================================================================ falantes / revisão sob demanda
    fn rerun_with(&mut self, jid: &str, need_key: &str, edit: impl Fn(&mut Map<String, Value>), reset_col: &str, cx: &mut Cx) {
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

    // ================================================================ ao vivo
    fn on_mic_clicked(&mut self, window: &mut Window, cx: &mut Cx) {
        if self.live.is_running() {
            self.on_live_stop(window, cx);
            return;
        }
        if self.controller.is_running() {
            self.show_toast(tr("live_busy"), "warning", 4000, cx);
            return;
        }
        let key = app_config::get_str("mic_device");
        let source = live::Source::configured();
        let mic_name = if source.uses_mic() {
            let Some(n) = live::device_name(key.as_deref()) else {
                self.show_toast(tr("live_no_mics"), "warning", 4000, cx);
                return;
            };
            Some(n)
        } else {
            None
        };
        let sys_name = if source.uses_system() {
            let Some(n) = live::system_device_name() else {
                self.show_toast(tr("live_no_output"), "warning", 4000, cx);
                return;
            };
            Some(tr!("live_sys_device", device = n))
        } else {
            None
        };
        let dev_name = [mic_name, sys_name].into_iter().flatten().collect::<Vec<_>>().join(" + ");
        let mut cfg = self.config.get_config_dict();
        Self::fix_cfg(&mut cfg);
        cfg.insert("diarize".into(), json!(false));
        let mut saved = app_config::load();
        for (k, v) in self.config.get_config_dict() {
            saved.insert(k, v);
        }
        app_config::save(&saved);
        let jid = match self.live.start(&cfg, key.as_deref(), source, &tr("recording_prefix")) {
            Ok(j) => j,
            Err(e) => {
                let es: String = e.to_string().chars().take(120).collect();
                log::error!("Falha ao iniciar a gravação ({}): {e:#}", source.key());
                let msg = if source == live::Source::Mic { "live_mic_error" } else { "live_capture_error" };
                self.show_toast(tr!(msg, error = es), "error", 7000, cx);
                return;
            }
        };
        self.job_id = Some(jid.clone());
        self.job_started_at = Instant::now();
        self.retire_wave();
        self.player.unload();
        self.player.set_message(&tr("live_player_msg"));
        let wav = self.live.wav_path.clone();
        self.set_document(&wav, &basename(&wav), &dev_name);
        self.result.begin_job(&jid, Vec::new());
        self.log.clear();
        let model = cfg.get("model_size").and_then(|v| v.as_str()).unwrap_or("").to_string();
        self.log.append(&tr!("live_start_log", device = dev_name, model = model));
        self.set_busy(true, true);
        self.live_panel.start();
        self.status = tr("live_recording");
        cx.notify();
    }

    pub fn on_live_stop(&mut self, _window: &mut Window, cx: &mut Cx) {
        if self.live.is_running() && !self.live.is_stopping() {
            let out = self.live.stop();
            self.live_panel.set_stopping();
            self.status = tr("live_finishing");
            for o in out {
                self.on_live_out(o, cx);
            }
            cx.notify();
        }
    }

    fn on_live_out(&mut self, o: LiveOut, cx: &mut Cx) {
        match o {
            LiveOut::Event(kind, p) => self.on_live_event(&kind, p),
            LiveOut::Level(v) => self.live_panel.meter.set_level(v),
            LiveOut::NoSignal => self.show_toast(tr("live_no_signal"), "warning", 9000, cx),
            LiveOut::Finished(jid, outcome, p) => self.on_live_finished(jid, outcome, p, cx),
        }
    }

    fn on_live_event(&mut self, kind: &str, p: Value) {
        match kind {
            "log" => self.log.append(&payload_text(&p)),
            "state" => match p.as_str().unwrap_or("") {
                "LOADING_MODEL" => self.live_panel.status = tr("stage_loading_model"),
                "LIVE" => {
                    self.live_panel.status = tr("live_listening");
                    self.log.append(&tr("live_listening"));
                }
                _ => {}
            },
            "download_progress" => {
                let done = pv_i(&p, "done").max(0) as u64;
                let total = (pv_i(&p, "total").max(0) as u64).max(1);
                self.live_panel.status = tr!("stage_downloading", done = done >> 20, total = total >> 20);
            }
            "partial" => {
                let text = pv_str(&p, "text");
                if !self.live.is_stopping() || text.is_empty() {
                    self.result.set_partial(&text);
                }
            }
            "chunk_done" => {
                self.result.set_partial("");
                self.result.append_segments(parse_segments(&p));
            }
            "language" => {
                let prob = format!("{:.0}", pv_f(&p, "prob") * 100.0);
                self.log.append(&tr!("language_detected", code = pv_str(&p, "code"), prob = prob));
            }
            "engine" | "degraded" => self.log.append(&pv_str(&p, "label")),
            "warning" => self.log.append(&format!("⚠ {}", payload_text(&p))),
            "error" => self.log.append(&format!("✖ {}: {}", pv_str(&p, "code"), pv_str(&p, "message"))),
            _ => {}
        }
    }

    fn on_live_finished(&mut self, jid: String, outcome: String, p: Value, cx: &mut Cx) {
        let wav = self.live.wav_path.clone();
        self.live_panel.stop();
        self.set_busy(false, true);
        self.result.end_live();
        if self.quitting {
            return;
        }
        if (outcome == "done" || outcome == "cancelled") && live::discard_empty(&jid, &wav) {
            self.show_toast(tr("live_empty"), "info", 4000, cx);
            self.result.clear();
            if is_file(&self.current_filepath) {
                self.on_file_selected_view_only();
            } else {
                self.show_empty();
            }
            self.status = tr("ready");
            cx.notify();
            return;
        }
        if outcome == "failed" {
            let e: String = format!("{}: {}", pv_str(&p, "code"), pv_str(&p, "message")).chars().take(140).collect();
            self.show_toast(tr!("live_failed", error = e), "error", 8000, cx);
        } else {
            self.show_toast(tr!("live_saved", time = format_duration(self.live.elapsed())), "success", 4000, cx);
        }
        self.show_job(&jid, false);
        self.history.refresh();
        self.status = tr("transcription_complete");
        cx.notify();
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

    // ================================================================ laço de eventos
    fn pump(&mut self, window: &mut Window, cx: &mut Cx) {
        let mut changed = false;

        for o in self.controller.pump() {
            changed = true;
            match o {
                JobOut::Event(k, p) => self.on_job_event(&k, p, cx),
                JobOut::Finished(j, o, p) => self.on_job_finished(j, o, p, cx),
            }
        }
        let live_running = self.live.is_running();
        for o in self.live.pump() {
            changed = true;
            self.on_live_out(o, cx);
        }
        for ev in self.dropzone.pump() {
            changed = true;
            match ev {
                DzEvent::FileSelected(p, info) => self.on_file_selected(p, info, cx),
                DzEvent::StreamChanged(_) => {}
                DzEvent::PeaksChanged(p) => self.on_drop_peaks(p),
                DzEvent::PeaksFailed(m) => self.log.append(&format!("waveform: {m}")),
                DzEvent::LoadFailed(p, m) => self.on_load_failed(&p, &m, cx),
                DzEvent::Toast(m) => self.show_toast(m, "error", 5000, cx),
            }
        }
        for m in self.gpu_task.pump() {
            changed = true;
            self.on_gpu_msg(m, cx);
        }
        if let Some((manual, r)) = self.update_task.pump() {
            changed = true;
            self.on_update_result(manual, r, cx);
        }
        if self.pending_update.is_some() && self.dialogs.is_empty() && self.menu.is_none() {
            if let Some(rel) = self.pending_update.take() {
                changed = true;
                self.offer_update(rel, false, cx);
            }
        }
        if let Some((src, w)) = &self.hist_wave {
            let src = src.clone();
            let mut evs = Vec::new();
            while let Ok(ev) = w.rx.try_recv() {
                evs.push(ev);
            }
            for ev in evs {
                changed = true;
                match ev {
                    WaveEvent::Peaks(p) => {
                        if same_path(&src, &self.doc_src) {
                            self.player.set_peaks(Some(p));
                        }
                        self.hist_wave = None;
                    }
                    WaveEvent::Error(m) => self.log.append(&format!("waveform: {m}")),
                }
            }
        }
        // arquivos vindos de outra instância ("Abrir com")
        // (com um diálogo aberto ficam na fila: trocar o arquivo por baixo dele deixaria as
        // ações do diálogo apontando para o arquivo anterior)
        if let Some(rx) = crate::app_core::single_instance::EXTERNAL.get().filter(|_| self.dialogs.is_empty()) {
            while let Ok(p) = rx.try_recv() {
                changed = true;
                self.open_external_file(&p, window, cx);
            }
        }
        self.progress.tick();

        // player → transcrição
        if self.player.has_file() {
            let playing = self.player.audio.state() == PlayState::Playing;
            if playing != self.was_playing {
                self.was_playing = playing;
                self.result.set_follow_playback(playing);
                changed = true;
            }
            if playing {
                let pos = self.player.audio.position();
                self.result.highlight_segment(pos);
                changed = true;
            }
        } else if self.was_playing {
            self.was_playing = false;
            self.result.set_follow_playback(false);
        }
        if let Some(m) = self.player.audio.take_error() {
            self.log.append(&format!("{}: {m}", tr("player")));
            changed = true;
        }

        // arrasto que saiu da janela
        if self.dropzone.drag_active && !cx.has_active_drag() {
            self.end_drag(cx);
        }

        // tarefas adiadas
        let now = Instant::now();
        let mut due = Vec::new();
        self.later.retain(|(t, w)| {
            if *t <= now {
                due.push(w.clone());
                false
            } else {
                true
            }
        });
        for w in due {
            changed = true;
            match w {
                Later::Startup => self.startup_tasks(cx),
                Later::MaybeOfferGpu => {
                    if app_config::is_fresh() && !app_config::get_bool("hw_setup_done", false) && self.offer_hw_setup(cx) {
                        // a recomendação já fala do pacote GPU, se for o caso
                    } else if gpu_pack_needed() && !app_config::get_bool("gpu_pack_declined", false) {
                        self.offer_gpu_pack(false, cx);
                    }
                }
                Later::CheckUpdates => self.maybe_check_updates(),
                Later::RestoreAction => {
                    if !self.is_busy() {
                        self.action_page = "idle";
                    }
                }
                Later::AdvanceQueue => self.advance_queue(cx),
                Later::StartQueued => {
                    let cfg = self.config.get_config_dict();
                    self.on_start_transcription(cfg, window, cx);
                }
            }
        }
        if self.tick_toasts(cx) {
            changed = true;
        }
        if changed || live_running || self.controller.is_running() {
            cx.notify();
        }
    }

    // ================================================================ fechamento
    fn should_close(&mut self, window: &mut Window, cx: &mut Cx) -> bool {
        if self.closing_confirmed {
            return true;
        }
        if self.controller.is_running() {
            let yes = act(|this, w, cx| {
                this.quitting = true;
                this.status = tr("pausing");
                this.controller.shutdown();
                this.final_cleanup(w);
                this.closing_confirmed = true;
                cx.notify();
                w.remove_window();
            });
            self.confirm(&tr("quit_title"), &tr("quit_running_msg"), yes, cx);
            // padrão do original: "Não"
            if let Some(d) = self.dialogs.last_mut() {
                for b in d.buttons.iter_mut() {
                    b.default = b.role == DlgRole::Reject;
                }
            }
            return false;
        }
        self.final_cleanup(window);
        true
    }

    fn final_cleanup(&mut self, window: &mut Window) {
        if self.live.is_running() {
            self.quitting = true;
            self.live.shutdown();
        }
        if !window.is_maximized() {
            let s = window.bounds().size;
            app_config::set_value("window_width", json!(f32::from(s.width).round() as i64));
            app_config::set_value("window_height", json!(f32::from(s.height).round() as i64));
        }
        self.player.audio.stop();
        self.dropzone.shutdown();
        self.retire_wave();
        self.gpu_task.shutdown();
        service::close();
    }

    // ================================================================ atalhos
    fn input_focused(&self, window: &Window, cx: &App) -> bool {
        match window.focused(cx) {
            Some(f) => f != self.focus,
            None => false,
        }
    }

    fn player_shortcut(&mut self, window: &mut Window, cx: &mut Cx, f: impl FnOnce(&mut Player)) {
        if self.input_focused(window, cx) || !self.dialogs.is_empty() {
            cx.propagate();
            return;
        }
        if self.player.has_file() {
            f(&mut self.player);
            cx.notify();
        }
    }

    fn on_escape(&mut self, cx: &mut Cx) {
        if self.menu.is_some() {
            self.menu = None;
        } else if !self.dialogs.is_empty() {
            self.close_dialog(cx);
        } else if self.history_open {
            self.set_history_open(false, cx);
        } else if self.log_open {
            self.set_log_open(false, cx);
        }
        cx.notify();
    }
}

// ====================================================================== renderização
impl MainWindow {
    fn render_header(&mut self, cx: &mut Cx) -> AnyElement {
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

    fn mic_button(&mut self, cx: &mut Cx, id: &str, with_shortcut: bool) -> gpui::Stateful<gpui::Div> {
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

    fn render_sidebar(&mut self, window: &Window, cx: &mut Cx) -> AnyElement {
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

    fn render_empty_page(&mut self, cx: &mut Cx) -> AnyElement {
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

    fn render_work_page(&mut self, window: &mut Window, cx: &mut Cx) -> AnyElement {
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

    fn render_footer(&mut self, cx: &mut Cx) -> AnyElement {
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

    fn render_toasts(&mut self, window: &Window, cx: &mut Cx) -> Option<AnyElement> {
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

    fn render_overlay(&mut self) -> Option<AnyElement> {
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

#[allow(dead_code)]
fn _unused(_: Option<&ProbeInfo>, _: &dyn Fn(&str) -> String) {
    let _ = std_label;
}
