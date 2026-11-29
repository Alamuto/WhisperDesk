//! Cartão de progresso (etapa, %, ETA, velocidade, motor, VRAM, pausar) e painel de log técnico.

use std::time::Instant;

use gpui::{div, list, prelude::*, px, AnyElement, ClipboardItem, ListAlignment, ListState, SharedString};

use super::main_window::MainWindow;
use super::theme::t;
use super::widgets::*;
use crate::app_core::gpu_monitor::get_gpu_info;
use crate::tr;
use crate::utils::i18n::tr;

const MAX_LOG_LINES: usize = 2000;

pub fn format_duration(seconds: f64) -> String {
    let total = seconds.max(0.0) as i64;
    if total < 60 {
        return format!("{total}s");
    }
    let (m, s) = (total / 60, total % 60);
    if m < 60 {
        return format!("{m}m {s:02}s");
    }
    format!("{}h {:02}m", m / 60, m % 60)
}

// ====================================================================== log
pub struct LogPanel {
    pub lines: Vec<SharedString>,
    pub list: ListState,
}

impl Default for LogPanel {
    fn default() -> Self {
        Self { lines: Vec::new(), list: ListState::new(0, ListAlignment::Top, px(400.)) }
    }
}

impl LogPanel {
    pub fn append(&mut self, message: &str) {
        let at_bottom = {
            let max = f32::from(self.list.max_offset_for_scrollbar().height);
            let off = -f32::from(self.list.scroll_px_offset_for_scrollbar().y);
            off >= max - 4.0
        };
        let ts = chrono::Local::now().format("%H:%M:%S");
        let old = self.lines.len();
        self.lines.push(SharedString::from(format!("{ts}  {message}")));
        self.list.splice(old..old, 1);
        if self.lines.len() > MAX_LOG_LINES {
            let drop = self.lines.len() - MAX_LOG_LINES;
            self.lines.drain(0..drop);
            self.list.splice(0..drop, 0);
        }
        if at_bottom {
            self.list.scroll_to_reveal_item(self.lines.len().saturating_sub(1));
        }
    }

    pub fn clear(&mut self) {
        self.lines.clear();
        self.list.reset(0);
    }

    pub fn text(&self) -> String {
        self.lines.iter().map(|s| s.as_ref()).collect::<Vec<_>>().join("\n")
    }
}

pub fn render_log(this: &mut MainWindow, cx: &mut Cx) -> AnyElement {
    let th = t();
    let n = this.log.lines.len();
    let copy = icon_button(
        &mut this.ui,
        cx,
        "log#copy",
        "copy",
        28.,
        15.,
        false,
        true,
        &tr("copy_all"),
        Some(act(|this, _w, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(this.log.text()));
            this.show_toast(tr("log_copied"), "success", 2500, cx);
        })),
    );
    let close = icon_button(
        &mut this.ui,
        cx,
        "log#close",
        "close",
        28.,
        15.,
        false,
        true,
        &tr("close"),
        Some(act(|this, _w, cx| this.set_log_open(false, cx))),
    );
    let head = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .child(card_title(tr("tech_log")))
        .child(faint(if n > 0 { n.to_string() } else { String::new() }))
        .child(div().flex_1())
        .child(copy)
        .child(close);
    let lines = this.log.lines.clone();
    let body: AnyElement = if lines.is_empty() {
        div().p(px(10.)).child(faint(tr("status_log"))).into_any_element()
    } else {
        let mono = super::theme::mono_font();
        let text2 = th.text2;
        list(this.log.list.clone(), move |i, _w, _cx| {
            div()
                .px(px(10.))
                .py(px(1.))
                .font_family(mono)
                .text_size(px(12.))
                .text_color(text2)
                .child(lines.get(i).cloned().unwrap_or_default())
                .into_any_element()
        })
        .size_full()
        .into_any_element()
    };
    let sb = list_scrollbar(&mut this.ui, cx, "log#list", &this.log.list.clone());
    div()
        .size_full()
        .flex()
        .flex_col()
        .gap(px(8.))
        .pl(px(16.))
        .pr(px(12.))
        .pt(px(10.))
        .pb(px(12.))
        .child(head)
        .child(
            div()
                .flex_1()
                .min_h(px(0.))
                .relative()
                .rounded(px(10.))
                .border_1()
                .border_color(th.border)
                .bg(th.surface2)
                .py(px(6.))
                .child(body)
                .child(sb),
        )
        .into_any_element()
}

// ====================================================================== progresso
pub struct ProgressArea {
    t0: Option<Instant>,
    f0: f64,
    pub active: bool,
    speed: String,
    eta: String,
    stage: String,
    pct: String,
    value: f32,
    indeterminate: bool,
    engine: String,
    vram: String,
    pausing: bool,
    last_vram: Option<Instant>,
}

impl Default for ProgressArea {
    fn default() -> Self {
        let mut p = Self {
            t0: None,
            f0: 0.0,
            active: false,
            speed: String::new(),
            eta: String::new(),
            stage: String::new(),
            pct: "0%".into(),
            value: 0.0,
            indeterminate: false,
            engine: String::new(),
            vram: String::new(),
            pausing: false,
            last_vram: None,
        };
        p.reset();
        p
    }
}

impl ProgressArea {
    pub fn reset(&mut self) {
        self.indeterminate = false;
        self.value = 0.0;
        self.pct = "0%".into();
        self.eta.clear();
        self.speed.clear();
        self.engine.clear();
        self.vram.clear();
        self.stage = tr("idle");
        self.pausing = false;
        self.t0 = None;
        self.f0 = 0.0;
    }

    pub fn start(&mut self, ui: &mut super::anim::Ui) {
        self.reset();
        ui.set("pa#bar#pv", 0.0);
        self.active = true;
        self.update_vram();
    }

    pub fn stop(&mut self) {
        self.active = false;
        self.indeterminate = false;
    }

    pub fn set_pausing(&mut self) {
        self.pausing = true;
    }

    pub fn set_stage(&mut self, text: &str, indeterminate: bool) {
        self.stage = text.to_string();
        self.indeterminate = indeterminate;
        if indeterminate {
            self.pct.clear();
        }
    }

    /// Progresso de uma etapa preparatória (extração/planejamento/download), sem ETA global.
    pub fn set_stage_fraction(&mut self, fraction: f64) {
        self.indeterminate = false;
        let f = fraction.clamp(0.0, 1.0);
        self.value = f as f32;
        self.pct = format!("{}%", (f * 100.0) as i64);
    }

    /// Marca a origem da estimativa de ETA (retomadas começam com fração > 0).
    pub fn begin_transcription(&mut self, fraction: f64, ui: &mut super::anim::Ui) {
        self.t0 = Some(Instant::now());
        self.f0 = fraction.clamp(0.0, 1.0);
        self.eta = tr("calculating");
        self.value = 0.0;
        ui.set("pa#bar#pv", 0.0);
        self.update_progress(self.f0);
    }

    pub fn update_progress(&mut self, fraction: f64) {
        self.indeterminate = false;
        let f = fraction.clamp(0.0, 1.0);
        self.value = f as f32;
        self.pct = if f < 0.995 { format!("{}%", (f * 100.0) as i64) } else { "100%".into() };
        let Some(t0) = self.t0 else {
            self.t0 = Some(Instant::now());
            self.f0 = f;
            return;
        };
        let elapsed = t0.elapsed().as_secs_f64();
        let gained = f - self.f0;
        if elapsed > 3.0 && gained > 0.002 {
            let remaining = (1.0 - f) * elapsed / gained;
            self.eta = tr!("eta_remaining", time = format_duration(remaining));
        }
    }

    pub fn update_speed(&mut self, speed_x: f64) {
        if speed_x > 0.0 {
            self.speed = tr!("speed_realtime", speed = format!("{speed_x:.1}"));
        }
    }

    pub fn set_engine(&mut self, label: &str) {
        self.engine = label.to_string();
    }

    fn update_vram(&mut self) {
        self.last_vram = Some(Instant::now());
        self.vram = get_gpu_info().map(|i| format!("VRAM {}", i.display_str())).unwrap_or_default();
    }

    /// Chamado pelo pump da janela (VRAM a cada 2 s).
    pub fn tick(&mut self) {
        if self.active && self.last_vram.map(|t| t.elapsed().as_secs_f64() >= 2.0).unwrap_or(true) {
            self.update_vram();
        }
    }
}

/// Cartão compacto que substitui o botão "Transcrever" enquanto um job roda.
pub fn render_progress(this: &mut MainWindow, cx: &mut Cx) -> AnyElement {
    let th = t();
    let pa = &this.progress;
    let (stage, pct, value, indet, active, pausing) =
        (pa.stage.clone(), pa.pct.clone(), pa.value, pa.indeterminate, pa.active, pa.pausing);
    let eta: Vec<String> = [pa.eta.clone(), pa.speed.clone()].into_iter().filter(|s| !s.is_empty()).collect();
    let engine: Vec<String> = [pa.engine.clone(), pa.vram.clone()].into_iter().filter(|s| !s.is_empty()).collect();
    let dot = pulse_dot(&mut this.ui, if pausing { th.warning } else { th.accent }, 14.);
    let bar = smooth_progress(&mut this.ui, "pa#bar", value, indet, active, 6.);
    let cancel = if active {
        Some(button(
            cx,
            "pa#pause",
            BtnKind::Ghost,
            &if pausing { tr("pausing") } else { tr("pause_job") },
            Some(("pause", 14., 2.0)),
            false,
            !pausing,
            &tr("pause_job_tip"),
            Some(act(|this, w, cx| this.on_cancel(w, cx))),
        ))
    } else {
        None
    };
    subtle_card()
        .px(px(14.))
        .py(px(12.))
        .gap(px(9.))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(9.))
                .child(dot)
                .child(card_title(stage).flex_1())
                .child(big_number(pct)),
        )
        .child(bar)
        .when(!eta.is_empty(), |d| d.child(muted(eta.join("  ·  "))))
        .child(
            div()
                .flex()
                .flex_row()
                .items_end()
                .gap(px(8.))
                .child(faint(engine.join("  ·  ")).flex_1().min_w_0().overflow_hidden().line_clamp(1).text_ellipsis())
                .children(cancel),
        )
        .into_any_element()
}
