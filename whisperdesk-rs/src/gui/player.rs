//! Player: botão play/pause animado, forma de onda clicável (barras com cabeça de leitura suave),
//! tempo e velocidade de reprodução. Consulta o AudioPlayer a cada quadro/tique.

use std::rc::Rc;

use gpui::{canvas, div, fill, point, prelude::*, px, size, AnyElement, Bounds, FontWeight, MouseButton, Pixels};

use super::anim::Ease;
use super::main_window::MainWindow;
use super::menu::{MenuItem, MenuState};
use super::theme::{alpha, is_dark, mix, t};
use super::widgets::*;
use crate::app_core::audio_player::{AudioPlayer, PlayState};
use crate::utils::i18n::tr;

const SPEEDS: &[f64] = &[0.75, 1.0, 1.25, 1.5, 2.0];
const BAR: f32 = 3.0;
const GAP: f32 = 2.0;

pub fn fmt_clock(seconds: f64) -> String {
    let total = seconds.max(0.0) as i64;
    let (h, rem) = (total / 3600, total % 3600);
    let (m, s) = (rem / 60, rem % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn speed_label(s: f64) -> String {
    let mut v = format!("{s}");
    if v.ends_with(".0") {
        v.truncate(v.len() - 2);
    }
    format!("{v}×")
}

pub struct Player {
    pub audio: AudioPlayer,
    pub peaks: Option<Rc<Vec<f32>>>,
    pub loading: bool,
    pub message: String,
    pub loaded: bool,
    pub rate: f64,
    pub drag: Option<f32>,
    pub hover_x: Option<f32>,
    reveal_pending: bool,
    pub last_state: PlayState,
}

impl Player {
    pub fn new() -> Self {
        Self {
            audio: AudioPlayer::new(),
            peaks: None,
            loading: false,
            message: String::new(),
            loaded: false,
            rate: 1.0,
            drag: None,
            hover_x: None,
            reveal_pending: false,
            last_state: PlayState::Stopped,
        }
    }

    /// None = calculando (mostra o brilho de carregamento).
    pub fn set_peaks(&mut self, peaks: Option<Vec<f32>>) {
        self.message.clear();
        match peaks {
            None => {
                self.loading = true;
                self.peaks = None;
            }
            Some(p) => {
                self.loading = false;
                self.peaks = Some(Rc::new(p));
                self.reveal_pending = true;
            }
        }
    }

    pub fn set_peaks_rc(&mut self, peaks: Rc<Vec<f32>>) {
        self.message.clear();
        self.loading = false;
        self.peaks = Some(peaks);
        self.reveal_pending = true;
    }

    pub fn set_message(&mut self, text: &str) {
        self.message = text.to_string();
        self.loading = false;
        self.peaks = None;
    }

    pub fn set_file_loaded(&mut self, loaded: bool) {
        self.loaded = loaded;
        if !loaded {
            self.drag = None;
        }
    }

    pub fn load(&mut self, path: &str, stream: Option<i64>, duration: f64) {
        self.audio.load(path, stream, duration);
        self.audio.set_rate(self.rate);
        self.set_file_loaded(true);
    }

    pub fn unload(&mut self) {
        self.audio.unload();
        self.set_file_loaded(false);
    }

    pub fn has_file(&self) -> bool {
        self.loaded && !self.audio.filepath().is_empty()
    }

    fn set_rate(&mut self, r: f64) {
        self.rate = r;
        self.audio.set_rate(r);
    }
}

/// Valores das barras para `n` colunas (máximo e média, como no original).
fn bar_values(p: &[f32], n: usize) -> Vec<f32> {
    if p.is_empty() || n == 0 {
        return vec![0.0; n];
    }
    if p.len() >= n {
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let a = i * p.len() / n;
            let b = ((i + 1) * p.len() / n).max(a + 1).min(p.len());
            let s = &p[a..b];
            let mx = s.iter().cloned().fold(0.0f32, f32::max);
            let mean = s.iter().sum::<f32>() / s.len() as f32;
            out.push(0.65 * mx + 0.35 * mean);
        }
        out
    } else {
        (0..n)
            .map(|i| {
                let x = if n > 1 { i as f32 * (p.len() - 1) as f32 / (n - 1) as f32 } else { 0.0 };
                let a = x.floor() as usize;
                let b = (a + 1).min(p.len() - 1);
                let f = x - a as f32;
                p[a] * (1.0 - f) + p[b] * f
            })
            .collect()
    }
}

fn wave_frac(this: &MainWindow, x: Pixels) -> f32 {
    match this.ui.bounds_of("player#wave") {
        Some(b) => (f32::from(x - b.origin.x) / f32::from(b.size.width).max(1.0)).clamp(0.0, 1.0),
        None => 0.0,
    }
}

pub fn render(this: &mut MainWindow, cx: &mut Cx) -> AnyElement {
    let th = t();
    let dark = is_dark();
    let p = &mut this.player;
    let state = p.audio.state();
    let playing = state == PlayState::Playing;
    let loaded = p.loaded;
    let dur = p.audio.duration();
    let pos = p.audio.position();
    let reveal_now = std::mem::take(&mut p.reveal_pending);
    let peaks = p.peaks.clone();
    let loading = p.loading;
    let message = p.message.clone();
    let drag = p.drag;
    let hover_x = p.hover_x;
    let rate = p.rate;

    let ui = &mut this.ui;
    if reveal_now {
        ui.restart("player#reveal", 0.0, 1.0, 700., Ease::OutCubic);
    }
    let reveal = ui.v("player#reveal", 1.0, 700., Ease::OutCubic);
    let hover_a = ui.hv("player#wave", 140.);
    let phase = if loading { (ui.time() / 1.6) % 1.0 } else { 0.0 };
    if playing {
        ui.keep_animating();
    }

    let play_tip = if playing { tr("pause") } else { tr("play") };
    let play = play_button(ui, cx, "player#play", 44., playing, loaded, &play_tip, act(|this, _w, cx| {
        this.player.audio.toggle_play_pause();
        cx.notify();
    }));

    // ---- forma de onda
    let frac = match drag {
        Some(f) => f,
        None => {
            if dur > 0.0 {
                (pos / dur) as f32
            } else {
                0.0
            }
        }
    };
    let wave_b = ui.bounds_of("player#wave");
    let width = wave_b.map(|b| f32::from(b.size.width)).unwrap_or(400.);
    let interactive = loaded && dur > 0.0;
    let hov_local = if hover_a > 0.0 && loaded { hover_x.map(|x| x - wave_b.map(|b| f32::from(b.origin.x)).unwrap_or(0.0)) } else { None };
    let base = alpha(th.text3, if dark { 0.45 } else { 0.38 });
    let (acc_a, acc_b) = (th.accent, th.accent_hover);
    let hover_col = alpha(th.text2, 0.75);
    let head_col = th.text;
    let glow_col = alpha(th.accent, 0.7);
    let show_head = dur > 0.0 && (frac > 0.0 || playing);
    let msg_empty = message.is_empty();
    let paint_peaks = peaks.clone();
    let wave_canvas = canvas(
        |_, _, _| {},
        move |b: Bounds<Pixels>, _, window, _cx| {
            if !msg_empty {
                return;
            }
            let w = f32::from(b.size.width);
            let h = f32::from(b.size.height);
            let ox = f32::from(b.origin.x);
            let oy = f32::from(b.origin.y);
            let mid = h / 2.0;
            let step = BAR + GAP;
            let n = (((w + GAP) / step) as usize).max(1);
            let x0 = (w - (n as f32 * step - GAP)) / 2.0;
            let rect = |x: f32, y: f32, bw: f32, bh: f32| Bounds::new(point(px(ox + x), px(oy + y)), size(px(bw), px(bh)));
            match paint_peaks.as_ref() {
                None => {
                    for i in 0..n {
                        let x = x0 + i as f32 * step;
                        let d = ((x / w.max(1.0)) - phase).abs();
                        let glow = if loading { (1.0 - d * 5.0).max(0.0) } else { 0.0 };
                        let bh = 3.0 + 5.0 * glow;
                        window.paint_quad(fill(rect(x, mid - bh / 2.0, BAR, bh), mix(base, glow_col, glow * 0.8)).corner_radii(px(1.5)));
                    }
                }
                Some(pk) => {
                    let bars = bar_values(pk, n);
                    let play_x = frac * w;
                    for (i, v) in bars.iter().enumerate() {
                        let x = x0 + i as f32 * step;
                        let rev = (reveal * 1.6 - (i as f32 / n as f32) * 0.6).clamp(0.0, 1.0);
                        let bh = ((h - 6.0) * v * rev).max(3.0);
                        let col = if x + BAR <= play_x {
                            mix(acc_a, acc_b, x / play_x.max(1.0))
                        } else if hov_local.is_some_and(|hx| x <= hx) {
                            mix(base, hover_col, hover_a * 0.6)
                        } else {
                            base
                        };
                        window.paint_quad(fill(rect(x, mid - bh / 2.0, BAR, bh), col).corner_radii(px(1.5)));
                    }
                    if show_head {
                        window.paint_quad(fill(rect(play_x - 1.0, 2.0, 2.0, h - 4.0), head_col).corner_radii(px(1.)));
                    }
                    if let Some(hx) = hov_local {
                        if dur > 0.0 {
                            let lh = 18.0;
                            window.paint_quad(fill(rect(hx - 0.5, lh + 2.0, 1.0, h - lh - 4.0), alpha(hover_col, 0.5 * hover_a)));
                        }
                    }
                }
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full();

    let mut wave = div()
        .id("player#wave")
        .relative()
        .flex_1()
        .min_w_0()
        .h(px(56.))
        .child(track(ui, "player#wave"))
        .child(wave_canvas);
    if !msg_empty {
        wave = wave.child(
            div().absolute().size_full().flex().items_center().justify_center().text_size(px(12.)).text_color(th.text3).child(message.clone()),
        );
    }
    // rótulo de tempo no hover
    if let (Some(hx), true) = (hov_local, dur > 0.0 && peaks.is_some()) {
        let label = fmt_clock((hx / width).clamp(0.0, 1.0) as f64 * dur);
        let bw = label.chars().count() as f32 * 6.6 + 12.0;
        let bx = (hx - bw / 2.0).clamp(0.0, (width - bw).max(0.0));
        wave = wave.child(
            div()
                .absolute()
                .left(px(bx))
                .top_0()
                .w(px(bw))
                .h(px(18.))
                .rounded(px(6.))
                .opacity(hover_a)
                .bg(if dark { th.surface3 } else { th.text })
                .text_color(if dark { th.text } else { th.surface })
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .flex()
                .items_center()
                .justify_center()
                .child(label),
        );
    }
    wave = hoverable(wave, "player#wave", cx);
    if interactive {
        wave = wave
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &gpui::MouseDownEvent, _w, cx| {
                    let f = wave_frac(this, e.position.x);
                    this.player.drag = Some(f);
                    cx.notify();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, e: &gpui::MouseUpEvent, _w, cx| {
                    if this.player.drag.take().is_some() {
                        let f = wave_frac(this, e.position.x);
                        let d = this.player.audio.duration();
                        if d > 0.0 {
                            this.player.audio.seek(f as f64 * d);
                        }
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, e: &gpui::MouseUpEvent, _w, cx| {
                    if this.player.drag.take().is_some() {
                        let f = wave_frac(this, e.position.x);
                        let d = this.player.audio.duration();
                        if d > 0.0 {
                            this.player.audio.seek(f as f64 * d);
                        }
                        cx.notify();
                    }
                }),
            );
    }
    wave = wave.on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _w, cx| {
        this.player.hover_x = Some(f32::from(e.position.x));
        if this.player.drag.is_some() {
            let f = wave_frac(this, e.position.x);
            this.player.drag = Some(f);
        }
        cx.notify();
    }));

    let time_text = if loaded { format!("{} / {}", fmt_clock(pos), fmt_clock(dur)) } else { "0:00 / 0:00".to_string() };
    let time = mono(time_text).min_w(px(128.)).flex().justify_end().flex_none();

    let speed = button(
        cx,
        "player#speed",
        BtnKind::Ghost,
        &speed_label(rate),
        None,
        false,
        loaded,
        &tr("playback_speed"),
        Some(act(|this, _w, cx| {
            let cur = this.player.rate;
            let items: Vec<MenuItem> = SPEEDS
                .iter()
                .map(|s| {
                    let s = *s;
                    MenuItem::new(
                        speed_label(s),
                        act(move |this, _w, cx| {
                            this.player.set_rate(s);
                            cx.notify();
                        }),
                    )
                    .checked((s - cur).abs() < 1e-6)
                })
                .collect();
            if let Some(b) = this.ui.bounds_of("player#speedb") {
                this.menu = Some(MenuState::at(items, point(b.origin.x, b.origin.y + b.size.height + px(4.))));
            }
            cx.notify();
        })),
    )
    .relative()
    .w(px(52.))
    .child(track(&this.ui, "player#speedb"));

    div()
        .flex()
        .items_center()
        .gap(px(14.))
        .child(play)
        .child(wave)
        .child(time)
        .child(speed)
        .into_any_element()
}
