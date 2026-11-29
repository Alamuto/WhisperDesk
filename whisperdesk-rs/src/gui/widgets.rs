//! Componentes visuais reutilizáveis (mesma aparência e animações do app Qt original).
//! São funções que montam elementos para a `MainWindow`; o estado animado vive em `Ui`.

use std::rc::Rc;

use gpui::{
    canvas, div, linear_color_stop, linear_gradient, point, prelude::*, px, relative, size, svg, AnyElement, AnyView,
    App, BoxShadow, Context, Div, ElementId, FontWeight, Hsla, MouseButton, PathBuilder, Pixels, SharedString,
    Stateful, Window,
};

use super::anim::{Ease, Ui};
use super::icons;
use super::main_window::MainWindow;
use super::theme::{alpha, hex, is_dark, mix, mono_font, t};

pub type Cx<'a> = Context<'a, MainWindow>;
pub type Act = Rc<dyn Fn(&mut MainWindow, &mut Window, &mut Context<MainWindow>)>;

pub fn act(f: impl Fn(&mut MainWindow, &mut Window, &mut Context<MainWindow>) + 'static) -> Act {
    Rc::new(f)
}

// ====================================================================== tipografia
pub fn label(text: impl Into<SharedString>) -> Div {
    div().child(text.into())
}
pub fn overline(text: &str) -> Div {
    div()
        .text_color(t().text3)
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(SharedString::from(text.to_uppercase()))
}
pub fn field_label(text: impl Into<SharedString>) -> Div {
    div().text_color(t().text2).text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).child(text.into())
}
pub fn title_label(text: impl Into<SharedString>) -> Div {
    div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child(text.into())
}
pub fn hero_title(text: impl Into<SharedString>) -> Div {
    div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).child(text.into())
}
pub fn card_title(text: impl Into<SharedString>) -> Div {
    div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(text.into())
}
pub fn muted(text: impl Into<SharedString>) -> Div {
    div().text_color(t().text2).child(text.into())
}
pub fn faint(text: impl Into<SharedString>) -> Div {
    div().text_color(t().text3).text_size(px(12.)).child(text.into())
}
pub fn hint(text: impl Into<SharedString>) -> Div {
    faint(text)
}
pub fn mono(text: impl Into<SharedString>) -> Div {
    div().font_family(mono_font()).text_size(px(12.)).text_color(t().text2).child(text.into())
}
pub fn big_number(text: impl Into<SharedString>) -> Div {
    div().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).child(text.into())
}

#[derive(Clone, Copy, PartialEq)]
pub enum ChipKind {
    Plain,
    Accent,
    Success,
}

pub fn chip(text: impl Into<SharedString>, kind: ChipKind) -> Div {
    let th = t();
    let d = div()
        .flex()
        .items_center()
        .flex_none()
        .h(px(18.))
        .px(px(9.))
        .rounded(px(9.))
        .text_size(px(11.))
        .line_height(px(14.))
        .whitespace_nowrap();
    match kind {
        ChipKind::Plain => d.text_color(th.text2).bg(th.surface2).border_1().border_color(th.border),
        ChipKind::Accent => d.text_color(th.accent_fg).bg(th.accent_soft).font_weight(FontWeight::SEMIBOLD),
        ChipKind::Success => d.text_color(th.success).bg(th.success_soft).font_weight(FontWeight::SEMIBOLD),
    }
    .child(text.into())
}

pub fn icon(name: &str, size: f32, color: Hsla) -> gpui::Svg {
    icon_s(name, size, color, 1.8)
}

pub fn icon_s(name: &str, size: f32, color: Hsla, stroke: f32) -> gpui::Svg {
    svg().path(icons::path(name, stroke)).size(px(size)).flex_none().text_color(color)
}

// ====================================================================== dicas
/// Contador de cliques: a dica some quando houve clique depois de aparecer (como no Qt).
static PRESSES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

static LAST_PRESS: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

pub fn bump_press() {
    PRESSES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if let Ok(mut g) = LAST_PRESS.lock() {
        *g = Some(std::time::Instant::now());
    }
}

/// Um clique logo antes do tooltip aparecer (o atraso do hover começou antes dele): no Qt o
/// clique esconde a dica até o mouse se mover, então ela não deve surgir.
fn pressed_recently() -> bool {
    LAST_PRESS.lock().ok().and_then(|g| *g).map(|t| t.elapsed().as_millis() < 520).unwrap_or(false)
}

pub struct TipView(pub SharedString, u64);

impl Render for TipView {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let th = t();
        if PRESSES.load(std::sync::atomic::Ordering::Relaxed) != self.1 {
            return div();
        }
        div()
            .font_family(super::theme::ui_font())
            .bg(th.surface3)
            .text_color(th.text)
            .border_1()
            .border_color(th.border_strong)
            .rounded(px(6.))
            .px(px(8.))
            .py(px(5.))
            .text_size(px(12.))
            .line_height(px(16.))
            .max_w(px(420.))
            .child(self.0.clone())
    }
}

pub fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let s: SharedString = text.into();
    move |_w, cx| {
        // u64::MAX nunca coincide com o contador: a dica nasce oculta
        let n = if pressed_recently() { u64::MAX } else { PRESSES.load(std::sync::atomic::Ordering::Relaxed) };
        cx.new(|_| TipView(s.clone(), n)).into()
    }
}

/// Aplica dica somente se o texto não for vazio.
pub fn with_tip(el: Stateful<Div>, text: impl Into<SharedString>) -> Stateful<Div> {
    let s: SharedString = text.into();
    if s.is_empty() {
        el
    } else {
        el.tooltip(tip(s))
    }
}

// ====================================================================== hover/bounds
/// Registra hover numa chave do `Ui` (para animações de hover).
pub fn hoverable(el: Stateful<Div>, key: &str, cx: &mut Cx) -> Stateful<Div> {
    let k = key.to_string();
    el.on_hover(cx.listener(move |this, h: &bool, _w, cx| {
        if this.ui.set_hover(&k, *h) {
            cx.notify();
        }
    }))
}

/// Filho invisível que grava os limites do pai em `ui.bounds[key]`.
pub fn track(ui: &Ui, key: &str) -> impl IntoElement {
    let map = ui.bounds.clone();
    let k = key.to_string();
    canvas(
        move |b, _w, _cx| {
            map.borrow_mut().insert(k.clone(), b);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

fn click(el: Stateful<Div>, on: Option<Act>, cx: &mut Cx) -> Stateful<Div> {
    match on {
        Some(f) => el.on_click(cx.listener(move |this, _e: &gpui::ClickEvent, w, cx| {
            f(this, w, cx);
        })),
        None => el,
    }
}

// ====================================================================== botões
/// Botão só com ícone: fundo aparece suavemente no hover; 'checked' em tom de destaque.
#[allow(clippy::too_many_arguments)]
pub fn icon_button(
    ui: &mut Ui,
    cx: &mut Cx,
    id: &str,
    icon_name: &str,
    size: f32,
    icon_size: f32,
    checked: bool,
    enabled: bool,
    tip_text: &str,
    on: Option<Act>,
) -> Stateful<Div> {
    let th = t();
    let h = ui.hv(id, 140.);
    let bg = if checked {
        alpha(th.accent, 0.16 + 0.06 * h)
    } else {
        alpha(th.surface3, if enabled { h } else { 0.0 })
    };
    let col = if !enabled {
        th.text3
    } else if checked {
        th.accent_fg
    } else {
        mix(th.text2, th.text, h)
    };
    let mut el = div()
        .id(SharedString::from(id.to_string()))
        .flex_none()
        .size(px(size))
        .p(px(1.))
        .child(
            div()
                .size_full()
                .rounded(px(9.))
                .bg(bg)
                .flex()
                .items_center()
                .justify_center()
                .child(icon(icon_name, icon_size, col)),
        );
    if enabled {
        el = el.cursor_pointer();
        el = hoverable(el, id, cx);
        el = click(el, on, cx);
    }
    with_tip(el, tip_text.to_string())
}

/// Botão redondo de reprodução com troca animada entre play e pause.
pub fn play_button(ui: &mut Ui, cx: &mut Cx, id: &str, size: f32, playing: bool, enabled: bool, tip_text: &str, on: Act) -> Stateful<Div> {
    let th = t();
    let h = ui.hv(id, 140.);
    let m = ui.v(&format!("{id}#morph"), if playing { 1.0 } else { 0.0 }, 180., Ease::OutCubic);
    let inner = size - 4.0;
    let s = inner * 0.46;
    let (bg, col): (gpui::Background, Hsla) = if enabled {
        (
            linear_gradient(
                135.,
                linear_color_stop(mix(th.accent, th.accent_hover, h), 0.),
                linear_color_stop(th.accent2, 1.),
            ),
            th.accent_text,
        )
    } else {
        (th.surface3.into(), th.text3)
    };
    let mut glyphs = div().relative().size(px(s));
    if m < 1.0 {
        let k = s * (1.0 - 0.3 * m);
        glyphs = glyphs.child(
            div()
                .absolute()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .pl(px(s * 0.08))
                .opacity(1.0 - m)
                .child(icon("play", k, col)),
        );
    }
    if m > 0.0 {
        let k = s * (0.7 + 0.3 * m);
        glyphs = glyphs.child(
            div().absolute().size_full().flex().items_center().justify_center().opacity(m).child(icon("pause", k, col)),
        );
    }
    let mut el = div()
        .id(SharedString::from(id.to_string()))
        .flex_none()
        .relative()
        .size(px(size))
        .rounded_full()
        .when(enabled && h > 0.0, |d| d.bg(alpha(th.accent, 0.22 * h)))
        .child(
            div()
                .absolute()
                .top(px(2.))
                .left(px(2.))
                .size(px(inner))
                .rounded_full()
                .bg(bg)
                .flex()
                .items_center()
                .justify_center()
                .child(glyphs),
        );
    if enabled {
        el = el.cursor_pointer();
        el = hoverable(el, id, cx);
        el = click(el, Some(on), cx);
    }
    with_tip(el, tip_text.to_string())
}

/// Botão principal: gradiente do acento, brilho que acende no hover.
#[allow(clippy::too_many_arguments)]
pub fn primary_button(
    ui: &mut Ui,
    cx: &mut Cx,
    id: &str,
    text: &str,
    icon_name: Option<&str>,
    hint_text: &str,
    height: f32,
    enabled: bool,
    tip_text: &str,
    on: Act,
) -> Stateful<Div> {
    let th = t();
    let h = ui.hv(id, 180.);
    let width = ui.bounds_of(id).map(|b| f32::from(b.size.width)).unwrap_or(300.) - 10.0;
    let text_w = text.chars().count() as f32 * 7.6 + if icon_name.is_some() { 27.0 } else { 0.0 };
    let fg = if enabled { th.accent_text } else { th.text3 };
    let mut content = div().flex().items_center().justify_center().gap(px(9.)).text_color(fg);
    if let Some(i) = icon_name {
        content = content.child(icon(i, 18., fg));
    }
    content = content.child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(text.to_string()));
    let mut body = div()
        .id(SharedString::from(format!("{id}#body")))
        .relative()
        .size_full()
        .rounded(px(12.))
        .flex()
        .items_center()
        .justify_center();
    if enabled {
        let top = mix(th.accent, th.accent_hover, h);
        let bottom = mix(th.accent2, th.accent, h * 0.35);
        let glow = 0.10 + 0.16 * h;
        body = body
            .bg(linear_gradient(135., linear_color_stop(top, 0.), linear_color_stop(bottom, 1.)))
            .active(|s| s.bg(t().accent_pressed))
            .shadow(vec![BoxShadow {
                color: alpha(th.accent, glow * 0.9),
                offset: point(px(0.), px(2.)),
                blur_radius: px(8.),
                spread_radius: px(0.),
            }])
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .rounded(px(12.))
                    .bg(linear_gradient(
                        180.,
                        linear_color_stop(alpha(hex(0xFFFFFF), 0.16), 0.),
                        linear_color_stop(alpha(hex(0xFFFFFF), 0.0), 0.5),
                    )),
            );
    } else {
        body = body.bg(th.surface3).border_1().border_color(th.border);
    }
    body = body.child(content);
    if !hint_text.is_empty() && enabled && width > text_w + 140.0 {
        body = body.child(
            div()
                .absolute()
                .right(px(14.))
                .top_0()
                .bottom_0()
                .flex()
                .items_center()
                .text_size(px(11.))
                .text_color(alpha(th.accent_text, 0.62))
                .child(hint_text.to_string()),
        );
    }
    let mut el = div()
        .id(SharedString::from(id.to_string()))
        .relative()
        .w_full()
        .flex_none()
        .h(px(height + 10.))
        .p(px(5.))
        .child(track(ui, id))
        .child(body);
    if enabled {
        el = el.cursor_pointer();
        el = hoverable(el, id, cx);
        el = click(el, Some(on), cx);
    }
    with_tip(el, tip_text.to_string())
}

#[derive(Clone, Copy, PartialEq)]
pub enum BtnKind {
    Default,
    Ghost,
    Link,
    Danger,
    AccentSoft,
}

/// Botão de texto (QPushButton com os estilos da QSS original).
#[allow(clippy::too_many_arguments)]
pub fn button(
    cx: &mut Cx,
    id: &str,
    kind: BtnKind,
    text: &str,
    icon_spec: Option<(&str, f32, f32)>,
    checked: bool,
    enabled: bool,
    tip_text: &str,
    on: Option<Act>,
) -> Stateful<Div> {
    let th = t();
    let (bg, fg, border, px_h, py_v, weight) = match kind {
        BtnKind::Default => (th.surface2, th.text, th.border_strong, 14., 7., FontWeight::MEDIUM),
        BtnKind::Ghost => {
            if checked {
                (th.accent_soft, th.accent_fg, alpha(th.accent, 0.0), 10., 6., FontWeight::MEDIUM)
            } else {
                (alpha(th.bg, 0.0), th.text2, alpha(th.bg, 0.0), 10., 6., FontWeight::MEDIUM)
            }
        }
        BtnKind::Link => (alpha(th.bg, 0.0), th.accent_fg, alpha(th.bg, 0.0), 4., 2., FontWeight::SEMIBOLD),
        BtnKind::Danger => (alpha(th.bg, 0.0), th.danger, th.danger_border, 14., 7., FontWeight::MEDIUM),
        BtnKind::AccentSoft => (th.accent_soft, th.accent_fg, alpha(th.bg, 0.0), 14., 7., FontWeight::SEMIBOLD),
    };
    let (fg, border, bg) = if !enabled {
        match kind {
            BtnKind::Default => (th.text3, th.border, th.surface2),
            BtnKind::Danger => (th.text3, th.border, bg),
            _ => (th.text3, border, bg),
        }
    } else {
        (fg, border, bg)
    };
    let mut el = div()
        .id(SharedString::from(id.to_string()))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .px(px(px_h))
        .py(px(py_v))
        .rounded(px(9.))
        .bg(bg)
        .text_color(fg)
        .font_weight(weight)
        .line_height(px(17.))
        .whitespace_nowrap();
    if kind != BtnKind::Link {
        el = el.border_1().border_color(border);
    }
    if let Some((name, size, stroke)) = icon_spec {
        let ic = if enabled { if checked && kind == BtnKind::Ghost { th.accent_fg } else { th.text2 } } else { th.text3 };
        el = el.child(icon_s(name, size, ic, stroke));
    }
    if !text.is_empty() {
        el = el.child(text.to_string());
    }
    if enabled {
        el = el.cursor_pointer();
        el = match kind {
            BtnKind::Default => el.hover(|s| s.bg(t().surface3)).active(|s| s.bg(t().border)),
            BtnKind::Ghost => {
                if checked {
                    el
                } else {
                    el.hover(|s| s.bg(t().surface3).text_color(t().text))
                }
            }
            BtnKind::Link => el.hover(|s| s.text_color(t().accent_hover).underline()),
            BtnKind::Danger => el.hover(|s| s.bg(t().danger_soft)),
            BtnKind::AccentSoft => el.hover(|s| s.bg(t().accent_soft_strong)),
        };
        el = click(el, on, cx);
    }
    with_tip(el, tip_text.to_string())
}

// ====================================================================== seletores
/// Controle segmentado com a pílula de seleção deslizando entre as opções.
#[allow(clippy::too_many_arguments)]
pub fn segmented(
    ui: &mut Ui,
    cx: &mut Cx,
    id: &str,
    options: &[(String, String)],
    current: &str,
    disabled: &[(String, String)],
    enabled: bool,
    on_change: Rc<dyn Fn(&mut MainWindow, &str, &mut Window, &mut Context<MainWindow>)>,
) -> Stateful<Div> {
    let th = t();
    let dark = is_dark();
    let n = options.len().max(1);
    let idx = options.iter().position(|(k, _)| k == current).unwrap_or(0);
    let pos = ui.v(&format!("{id}#pos"), idx as f32, 240., Ease::OutCubic);
    let width = ui.bounds_of(id).map(|b| f32::from(b.size.width)).unwrap_or(304.);
    let sw = (width - 6.0) / n as f32;
    let mut el = div()
        .id(SharedString::from(id.to_string()))
        .relative()
        .w_full()
        .h(px(36.))
        .flex_none()
        .rounded(px(10.))
        .border_1()
        .border_color(th.border)
        .bg(th.surface2)
        .child(track(ui, id));
    // pílula
    let pill = div()
        .absolute()
        .top(px(2.))
        .left(px(2. + pos * sw))
        .w(px(sw))
        .h(px(30.))
        .rounded(px(8.))
        .border_1()
        .border_color(if dark { th.border_strong } else { th.border })
        .bg(if dark { th.surface3 } else { th.surface })
        .when(!dark, |d| {
            d.shadow(vec![BoxShadow {
                color: alpha(th.shadow, 0.08),
                offset: point(px(0.), px(1.)),
                blur_radius: px(0.),
                spread_radius: px(0.),
            }])
        });
    for (i, (key, _)) in options.iter().enumerate() {
        let hk = format!("{id}#{i}");
        let opt_enabled = enabled && !disabled.iter().any(|(k, _)| k == key);
        if i != idx && ui.hovered(&hk) && opt_enabled {
            el = el.child(
                div()
                    .absolute()
                    .top(px(2.))
                    .left(px(2. + i as f32 * sw))
                    .w(px(sw))
                    .h(px(30.))
                    .rounded(px(8.))
                    .bg(alpha(th.surface3, 0.7)),
            );
        }
    }
    el = el.child(pill);
    let mut row = div().absolute().top_0().left(px(2.)).h(px(34.)).w(px(width - 6.)).flex();
    for (i, (key, lbl)) in options.iter().enumerate() {
        let hk = format!("{id}#{i}");
        let tip_txt = disabled.iter().find(|(k, _)| k == key).map(|(_, t)| t.clone()).unwrap_or_default();
        let opt_enabled = enabled && !disabled.iter().any(|(k, _)| k == key);
        let sel = (pos - i as f32).abs() < 0.5;
        let col = if !opt_enabled { th.text3 } else { mix(th.text2, th.text, (1.0 - (pos - i as f32).abs()).max(0.0)) };
        let mut seg = div()
            .id(SharedString::from(hk.clone()))
            .flex_1()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(13.))
            .text_color(col)
            .font_weight(if sel { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
            .overflow_hidden()
            .child(div().overflow_hidden().line_clamp(1).text_ellipsis().px(px(5.)).child(lbl.clone()));
        seg = hoverable(seg, &hk, cx);
        if opt_enabled {
            seg = seg.cursor_pointer();
            let k = key.clone();
            let f = on_change.clone();
            seg = seg.on_click(cx.listener(move |this, _e: &gpui::ClickEvent, w, cx| f(this, &k, w, cx)));
        }
        if !tip_txt.is_empty() {
            seg = seg.tooltip(tip(tip_txt));
        }
        row = row.child(seg);
    }
    el.child(row)
}

/// Interruptor (40×24) com o botão deslizando.
pub fn toggle_switch(ui: &mut Ui, key: &str, on: bool, enabled: bool) -> Div {
    let th = t();
    let v = ui.v(&format!("{key}#sw"), if on { 1.0 } else { 0.0 }, 170., Ease::OutCubic);
    let on_col = if enabled { th.accent } else { th.border_strong };
    let x = 3.0 + 18.0 * v;
    div()
        .relative()
        .flex_none()
        .w(px(40.))
        .h(px(24.))
        .child(div().absolute().left(px(1.)).top(px(2.)).w(px(38.)).h(px(20.)).rounded(px(10.)).bg(mix(th.border_strong, on_col, v)))
        .child(div().absolute().left(px(x)).top(px(4.6)).size(px(16.)).rounded_full().bg(alpha(th.shadow, 0.18)))
        .child(
            div()
                .absolute()
                .left(px(x))
                .top(px(4.))
                .size(px(16.))
                .rounded_full()
                .bg(if enabled { hex(0xFFFFFF) } else { th.surface3 }),
        )
}

/// Linha com título, descrição curta e interruptor; clicar em qualquer lugar alterna.
#[allow(clippy::too_many_arguments)]
pub fn switch_row(
    ui: &mut Ui,
    cx: &mut Cx,
    id: &str,
    title: &str,
    desc: &str,
    on: bool,
    enabled: bool,
    tip_text: &str,
    toggle: Act,
) -> Stateful<Div> {
    let th = t();
    let mut col = div().flex().flex_col().flex_1().min_w_0().gap(px(1.)).child(
        field_label(title.to_string()).when(!enabled, |d| d.text_color(th.text3)),
    );
    if !desc.is_empty() {
        col = col.child(hint(desc.to_string()));
    }
    let mut el = div()
        .id(SharedString::from(id.to_string()))
        .flex()
        .items_center()
        .gap(px(12.))
        .py(px(2.))
        .child(col)
        .child(toggle_switch(ui, id, on, enabled));
    if enabled {
        el = el.cursor_pointer();
        el = click(el, Some(toggle), cx);
    }
    with_tip(el, tip_text.to_string())
}

/// Caixa de seleção com aparência de QComboBox (abre um menu).
pub fn combo_box(ui: &mut Ui, cx: &mut Cx, id: &str, text: &str, enabled: bool, tip_text: &str, on: Act) -> Stateful<Div> {
    let th = t();
    let mut el = div()
        .id(SharedString::from(id.to_string()))
        .relative()
        .w_full()
        .flex()
        .items_center()
        .h(px(34.))
        .pl(px(10.))
        .pr(px(8.))
        .gap(px(6.))
        .rounded(px(9.))
        .border_1()
        .border_color(th.border_strong)
        .bg(th.surface2)
        .text_color(if enabled { th.text } else { th.text3 })
        .child(track(ui, id))
        .child(div().flex_1().min_w_0().overflow_hidden().line_clamp(1).text_ellipsis().child(text.to_string()))
        .child(icon_s("chevron-down", 12., if enabled { th.text2 } else { th.text3 }, 2.0));
    if enabled {
        el = el.cursor_pointer().hover(|s| s.border_color(t().text3));
        el = click(el, Some(on), cx);
    } else {
        el = el.border_color(th.border);
    }
    with_tip(el, tip_text.to_string())
}

/// Campo numérico com setas (QSpinBox / QDoubleSpinBox).
#[allow(clippy::too_many_arguments)]
pub fn spin_box(
    cx: &mut Cx,
    id: &str,
    text: &str,
    enabled: bool,
    tip_text: &str,
    up: Act,
    down: Act,
) -> Stateful<Div> {
    let th = t();
    let arrow = |cx: &mut Cx, sub: &str, name: &str, f: Act| {
        let mut b = div()
            .id(SharedString::from(format!("{id}#{sub}")))
            .w(px(22.))
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .child(icon_s(name, 10., if enabled { th.text2 } else { th.text3 }, 2.0));
        if enabled {
            b = b.cursor_pointer().hover(|s| s.bg(t().surface3));
            b = click(b, Some(f), cx);
        }
        b
    };
    let up_b = arrow(cx, "up", "chevron-up", up.clone());
    let down_b = arrow(cx, "down", "chevron-down", down.clone());
    let mut el = div()
        .id(SharedString::from(id.to_string()))
        .w_full()
        .flex()
        .items_center()
        .h(px(34.))
        .pl(px(10.))
        .rounded(px(9.))
        .border_1()
        .border_color(if enabled { th.border_strong } else { th.border })
        .bg(th.surface2)
        .text_color(if enabled { th.text } else { th.text3 })
        .child(div().flex_1().child(text.to_string()))
        .child(div().flex().flex_col().h_full().py(px(2.)).pr(px(2.)).child(up_b).child(down_b));
    if enabled {
        el = el.hover(|s| s.border_color(t().text3));
        el = el.on_scroll_wheel(cx.listener(move |this, e: &gpui::ScrollWheelEvent, w, cx| {
            let dy = f32::from(e.delta.pixel_delta(px(20.)).y);
            if dy > 0.5 {
                up(this, w, cx);
            } else if dy < -0.5 {
                down(this, w, cx);
            }
        }));
    }
    with_tip(el, tip_text.to_string())
}

// ====================================================================== contêineres
/// Cabeçalho de seção recolhível (seta gira 90°).
pub fn collapse_header(ui: &mut Ui, cx: &mut Cx, id: &str, text: &str, open: bool, on: Act) -> Stateful<Div> {
    let th = t();
    let h = ui.hv(id, 140.);
    let ang = ui.v(&format!("{id}#ang"), if open { 90.0 } else { 0.0 }, 220., Ease::OutCubic);
    let col = mix(th.text2, th.text, h);
    let el = div()
        .id(SharedString::from(id.to_string()))
        .h(px(32.))
        .flex()
        .items_center()
        .cursor_pointer()
        .child(
            div().w(px(24.)).flex().items_center().child(
                icon_s("chevron-right", 16., col, 2.0)
                    .with_transformation(gpui::Transformation::rotate(gpui::radians(ang.to_radians()))),
            ),
        )
        .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(col).child(text.to_string()));
    let el = hoverable(el, id, cx);
    click(el, Some(on), cx)
}

/// Mostra/oculta um conteúdo animando altura + opacidade (entrada 260/320 ms, saída 220/160 ms).
pub fn reveal(ui: &mut Ui, key: &str, shown: bool, child: impl IntoElement) -> AnyElement {
    let hv = ui.v(&format!("{key}#rh"), if shown { 1.0 } else { 0.0 }, if shown { 260. } else { 220. }, if shown { Ease::OutCubic } else { Ease::InOutCubic });
    let ov = ui.v(&format!("{key}#ro"), if shown { 1.0 } else { 0.0 }, if shown { 320. } else { 160. }, Ease::OutCubic);
    if hv <= 0.001 && !shown {
        return div().into_any_element();
    }
    let bkey = format!("{key}#rnat");
    let nat = ui.bounds_of(&bkey).map(|b| f32::from(b.size.height)).unwrap_or(0.0);
    let inner = div().relative().flex_none().w_full().flex().flex_col().child(track(ui, &bkey)).child(child);
    let outer = div().w_full().flex().flex_col().overflow_hidden().opacity(ov.clamp(0.0, 1.0));
    if hv >= 0.999 && shown {
        outer.child(inner).into_any_element()
    } else {
        outer.h(px(nat * hv)).child(inner).into_any_element()
    }
}

/// Seção recolhível (altura animada; abrir 240 ms, fechar 200 ms).
pub fn collapsible_body(ui: &mut Ui, key: &str, open: bool, child: impl IntoElement) -> AnyElement {
    let hv = ui.v(&format!("{key}#ch"), if open { 1.0 } else { 0.0 }, if open { 240. } else { 200. }, if open { Ease::OutCubic } else { Ease::InOutCubic });
    if hv <= 0.001 && !open {
        return div().into_any_element();
    }
    let bkey = format!("{key}#cnat");
    let nat = ui.bounds_of(&bkey).map(|b| f32::from(b.size.height)).unwrap_or(0.0);
    let inner = div()
        .relative()
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .pt(px(8.))
        .pb(px(4.))
        .gap(px(14.))
        .child(track(ui, &bkey))
        .child(child);
    let outer = div().w_full().flex().flex_col().overflow_hidden();
    if hv >= 0.999 && open {
        outer.child(inner).into_any_element()
    } else {
        outer.h(px(nat * hv)).child(inner).into_any_element()
    }
}

/// Transição de página: fade (240 ms) e leve deslize vertical (280 ms).
pub fn fade_page(ui: &mut Ui, key: &str, page: &str, slide: f32, child: impl IntoElement) -> Div {
    let k = format!("{key}#{page}");
    let o = ui.v_from(&format!("{k}#o"), 0.0, 1.0, 240., Ease::OutCubic);
    let y = ui.v_from(&format!("{k}#y"), slide, 0.0, 280., Ease::OutCubic);
    div().relative().size_full().flex().flex_col().opacity(o).top(px(y)).child(child)
}

/// Esquece a animação de entrada de uma página (para que ela anime de novo na próxima vez).
pub fn reset_page(ui: &mut Ui, key: &str, page: &str) {
    ui.forget(&format!("{key}#{page}#o"));
    ui.forget(&format!("{key}#{page}#y"));
}

pub fn card() -> Div {
    let th = t();
    div().flex().flex_col().bg(th.surface).border_1().border_color(th.border).rounded(px(14.))
}

pub fn subtle_card() -> Div {
    let th = t();
    div().flex().flex_col().bg(th.surface2).border_1().border_color(th.border).rounded(px(12.))
}

// ====================================================================== progresso/estado
/// Barra de progresso com valor suavizado, brilho que percorre a parte preenchida e modo indeterminado.
pub fn smooth_progress(ui: &mut Ui, key: &str, value: f32, indeterminate: bool, active: bool, height: f32) -> Div {
    let th = t();
    let target = value.clamp(0.0, 1.0);
    // só anima para frente
    let cur = ui.current(&format!("{key}#pv")).unwrap_or(target);
    let v = if target > cur {
        ui.v(&format!("{key}#pv"), target, 450., Ease::OutCubic)
    } else {
        ui.set(&format!("{key}#pv"), target);
        target
    };
    let width = ui.bounds_of(key).map(|b| f32::from(b.size.width)).unwrap_or(300.);
    let rad = height / 2.0;
    let mut el = div()
        .relative()
        .w_full()
        .h(px(height))
        .flex_none()
        .rounded(px(rad))
        .bg(th.surface3)
        .overflow_hidden()
        .child(track(ui, key));
    let grad = |w: f32| {
        // gradiente fixo relativo à largura total: accent2 → accent_hover
        let _ = w;
        linear_gradient(90., linear_color_stop(th.accent2, 0.), linear_color_stop(th.accent_hover, 1.))
    };
    let phase = if active || indeterminate {
        let tt = ui.time();
        (tt / if indeterminate { 1.5 } else { 2.2 }).fract()
    } else {
        0.0
    };
    if indeterminate {
        let w = width * 0.32;
        let x = (width + w) * phase - w;
        let left = x.max(0.0);
        let right = (x + w).min(width);
        if right - left > 0.5 {
            el = el.child(div().absolute().top_0().left(px(left)).w(px(right - left)).h_full().rounded(px(rad)).bg(grad(width)));
        }
        return el;
    }
    let fw = width * v;
    if fw <= 0.5 {
        return el;
    }
    let mut fill = div().absolute().top_0().left_0().w(px(fw)).h_full().rounded(px(rad)).overflow_hidden().bg(grad(width));
    if active && fw > 20.0 {
        let band = (fw * 0.25).max(40.0);
        let bx = -band + (fw + band) * phase;
        fill = fill.child(
            div().absolute().top_0().left(px(bx)).w(px(band)).h_full().bg(linear_gradient(
                90.,
                linear_color_stop(alpha(hex(0xFFFFFF), 0.0), 0.),
                linear_color_stop(alpha(hex(0xFFFFFF), 0.32), 0.5),
            )).child(
                div().absolute().top_0().left(px(band / 2.0)).w(px(band / 2.0)).h_full().bg(linear_gradient(
                    90.,
                    linear_color_stop(alpha(hex(0xFFFFFF), 0.32), 0.),
                    linear_color_stop(alpha(hex(0xFFFFFF), 0.0), 1.),
                )),
            ),
        );
    }
    el.child(fill)
}

/// Ponto com anel pulsante (indicador "ao vivo"/ocupado). Ciclo de 1400 ms OutCubic.
pub fn pulse_dot(ui: &mut Ui, color: Hsla, size: f32) -> Div {
    let tt = ui.time();
    let ph = Ease::OutCubic.apply((tt / 1.4).fract());
    let maxr = size / 2.0;
    let rr = maxr * (0.35 + 0.65 * ph);
    let dot = maxr * 0.36;
    div()
        .relative()
        .flex_none()
        .size(px(size))
        .child(
            div()
                .absolute()
                .left(px(maxr - rr))
                .top(px(maxr - rr))
                .size(px(rr * 2.0))
                .rounded_full()
                .bg(alpha(color, 0.45 * (1.0 - ph))),
        )
        .child(div().absolute().left(px(maxr - dot)).top(px(maxr - dot)).size(px(dot * 2.0)).rounded_full().bg(color))
}

/// Indicador giratório (arco de 100° sobre um anel, 900 ms por volta).
pub fn spinner(ui: &mut Ui, size: f32) -> impl IntoElement {
    let tt = ui.time();
    let angle = (tt / 0.9).fract() * 360.0;
    let th = t();
    let (ring, accent) = (th.surface3, th.accent);
    canvas(
        |_, _, _| {},
        move |b, _, window, _| {
            let w = (size / 9.0).max(2.0);
            let r = size / 2.0 - w;
            let c = point(b.origin.x + px(size / 2.0), b.origin.y + px(size / 2.0));
            let pt = |deg: f32| {
                let a = deg.to_radians();
                point(c.x + px(r * a.cos()), c.y + px(r * a.sin()))
            };
            let mut p = PathBuilder::stroke(px(w));
            p.move_to(pt(0.0));
            p.arc_to(point(px(r), px(r)), px(0.), false, true, pt(180.0));
            p.arc_to(point(px(r), px(r)), px(0.), false, true, pt(360.0));
            if let Ok(path) = p.build() {
                window.paint_path(path, ring);
            }
            // Qt: drawArc com início -angle (horário), 100° anti-horário na tela
            let start = angle;
            let end = angle - 100.0;
            let mut a = PathBuilder::stroke(px(w));
            a.move_to(pt(start));
            a.arc_to(point(px(r), px(r)), px(0.), false, false, pt(end));
            if let Ok(path) = a.build() {
                window.paint_path(path, accent);
            }
        },
    )
    .flex_none()
    .size(px(size))
}

/// Marca do app: quadrado arredondado em gradiente com a onda branca.
pub fn logo_mark(size: f32) -> Div {
    let s = size * 0.62;
    div()
        .flex_none()
        .size(px(size))
        .rounded(px(size * 0.3))
        .bg(linear_gradient(135., linear_color_stop(hex(0x9384FF), 0.), linear_color_stop(hex(0x4433D6), 1.)))
        .flex()
        .items_center()
        .justify_center()
        .child(icon_s("wave", s, hex(0xFFFFFF), 2.6))
}

/// Ladrilho arredondado com ícone.
pub fn icon_tile(name: &str, size: f32, icon_size: f32, color: Hsla, soft: Hsla) -> Div {
    div()
        .flex_none()
        .size(px(size))
        .rounded(px(size * 0.28))
        .bg(alpha(soft, if is_dark() { 0.16 } else { 0.10 }))
        .flex()
        .items_center()
        .justify_center()
        .child(icon(name, icon_size, color))
}

/// Borda tracejada arredondada (pintada) que acende com `h` (hover/arrasto).
pub fn dashed_frame(h: f32, radius: f32, dash: (f32, f32), width: f32, color_a: Hsla, color_b: Hsla) -> impl IntoElement {
    let col = mix(color_a, color_b, h);
    canvas(
        |_, _, _| {},
        move |b, _, window, _| {
            let x0 = f32::from(b.origin.x) + 1.0;
            let y0 = f32::from(b.origin.y) + 1.0;
            let x1 = f32::from(b.origin.x + b.size.width) - 1.0;
            let y1 = f32::from(b.origin.y + b.size.height) - 1.0;
            let r = radius.min((x1 - x0) / 2.0).min((y1 - y0) / 2.0);
            let mut p = PathBuilder::stroke(px(width)).dash_array(&[px(dash.0), px(dash.1)]);
            let rr = point(px(r), px(r));
            p.move_to(point(px(x0 + r), px(y0)));
            p.line_to(point(px(x1 - r), px(y0)));
            p.arc_to(rr, px(0.), false, true, point(px(x1), px(y0 + r)));
            p.line_to(point(px(x1), px(y1 - r)));
            p.arc_to(rr, px(0.), false, true, point(px(x1 - r), px(y1)));
            p.line_to(point(px(x0 + r), px(y1)));
            p.arc_to(rr, px(0.), false, true, point(px(x0), px(y1 - r)));
            p.line_to(point(px(x0), px(y0 + r)));
            p.arc_to(rr, px(0.), false, true, point(px(x0 + r), px(y0)));
            if let Ok(path) = p.build() {
                window.paint_path(path, col);
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Fundo + borda tracejada de uma área de soltar (DropTarget).
pub fn drop_target_bg(h: f32, radius: f32) -> Vec<AnyElement> {
    let th = t();
    let bg = mix(alpha(th.surface2, 0.6), alpha(th.accent, if is_dark() { 0.07 } else { 0.05 }), h);
    vec![
        div().absolute().top(px(1.)).left(px(1.)).right(px(1.)).bottom(px(1.)).rounded(px(radius)).bg(bg).into_any_element(),
        dashed_frame(h, radius, (7.5, 6.0), 1.5, th.border_strong, th.accent).into_any_element(),
    ]
}

// ====================================================================== barra de rolagem
/// Barra vertical fina (10 px) sobreposta à direita de um `ScrollHandle`.
pub fn scrollbar(ui: &mut Ui, cx: &mut Cx, key: &str, handle: &gpui::ScrollHandle) -> AnyElement {
    let th = t();
    let max = f32::from(handle.max_offset().height);
    if max <= 0.5 {
        return div().into_any_element();
    }
    let bounds = handle.bounds();
    let view_h = f32::from(bounds.size.height);
    let off = -f32::from(handle.offset().y);
    let track_h = view_h - 4.0;
    let thumb_h = (track_h * view_h / (view_h + max)).max(36.0);
    let y = 2.0 + (track_h - thumb_h) * (off / max).clamp(0.0, 1.0);
    let hk = format!("{key}#sb");
    let hov = ui.hovered(&hk);
    let el = div()
        .id(SharedString::from(hk.clone()))
        .absolute()
        .top_0()
        .right_0()
        .w(px(10.))
        .h_full()
        .child(
            div()
                .absolute()
                .top(px(y))
                .left(px(if hov { 3. } else { 4. }))
                .w(px(if hov { 4. } else { 2. }))
                .h(px(thumb_h))
                .rounded(px(3.))
                .bg(if hov { th.scroll_hover } else { th.scroll }),
        );
    let h2 = handle.clone();
    let el = hoverable(el, &hk, cx).on_mouse_down(MouseButton::Left, move |e, _w, cx| {
        let rel = (f32::from(e.position.y) - f32::from(h2.bounds().origin.y) - thumb_h / 2.0) / (track_h - thumb_h).max(1.0);
        let maxo = f32::from(h2.max_offset().height);
        h2.set_offset(point(px(0.), px(-(rel.clamp(0.0, 1.0) * maxo))));
        cx.stop_propagation();
    });
    el.into_any_element()
}

// ====================================================================== toasts
#[derive(Clone)]
pub struct Toast {
    pub id: u64,
    pub msg: String,
    pub kind: String,
    pub closing: bool,
}

pub fn toast_kind_icon(kind: &str) -> (&'static str, Hsla) {
    let th = t();
    match kind {
        "success" => ("success", th.success),
        "warning" => ("warning", th.warning),
        "error" => ("error", th.danger),
        _ => ("info", th.accent),
    }
}

/// Cartão de um toast (sem posicionamento).
pub fn toast_card(item: &Toast, host_w: f32) -> Div {
    let th = t();
    let dark = is_dark();
    let (ic, col) = toast_kind_icon(&item.kind);
    let max_text = (host_w * 0.6).clamp(200.0, 460.0);
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(14.))
        .py(px(12.))
        .rounded(px(12.))
        .border_1()
        .border_color(th.border_strong)
        .bg(if dark { th.surface3 } else { th.surface })
        .shadow(vec![BoxShadow {
            color: alpha(th.shadow, if dark { 0.32 } else { 0.16 }),
            offset: point(px(0.), px(4.)),
            blur_radius: px(14.),
            spread_radius: px(0.),
        }])
        .child(icon_s(ic, 20., col, 1.9))
        .child(
            div()
                .max_w(px(max_text))
                .min_h(px(22.))
                .flex()
                .items_center()
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(th.text)
                .child(item.msg.clone()),
        )
}

// ====================================================================== diversos
pub fn sep_h() -> Div {
    div().h(px(1.)).w_full().bg(t().border)
}

pub fn rel(v: f32) -> gpui::DefiniteLength {
    relative(v)
}

pub fn eid(s: impl Into<SharedString>) -> ElementId {
    ElementId::Name(s.into())
}

pub fn sz(w: f32, h: f32) -> gpui::Size<Pixels> {
    size(px(w), px(h))
}

// ====================================================================== campos de texto
/// Moldura de um QLineEdit (fundo surface2, borda que acende no hover/foco).
pub fn line_edit_frame(ui: &mut Ui, cx: &mut Cx, id: &str, focused: bool, enabled: bool) -> Stateful<Div> {
    let th = t();
    let h = ui.hv(id, 140.);
    let border = if !enabled {
        th.border
    } else if focused {
        th.accent
    } else {
        mix(th.border_strong, th.text3, h)
    };
    let el = div()
        .id(SharedString::from(id.to_string()))
        .h(px(34.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .px(px(9.))
        .rounded(px(9.))
        .border_1()
        .border_color(border)
        .bg(th.surface2)
        .text_color(if enabled { th.text } else { th.text3 });
    hoverable(el, id, cx)
}

/// Campo de busca: lupa à esquerda, campo e botão de limpar (quando há texto).
#[allow(clippy::too_many_arguments)]
pub fn search_field(
    ui: &mut Ui,
    cx: &mut Cx,
    id: &str,
    input: &gpui::Entity<super::text_input::TextInput>,
    window: &Window,
    enabled: bool,
    on_clear: Act,
) -> Stateful<Div> {
    let th = t();
    let (focused, has_text) = {
        let i = input.read(cx);
        (i.is_focused(window), !i.content.is_empty())
    };
    let mut el = line_edit_frame(ui, cx, id, focused, enabled)
        .pl(px(8.))
        .child(icon("search", 16., th.text3))
        .child(div().flex_1().min_w(px(0.)).overflow_hidden().child(input.clone()));
    if has_text && enabled {
        let cid = format!("{id}#clear");
        let h = ui.hv(&cid, 120.);
        let b = div()
            .id(SharedString::from(cid.clone()))
            .flex_none()
            .size(px(20.))
            .rounded(px(10.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .bg(alpha(th.surface3, h))
            .child(icon("close", 12., mix(th.text3, th.text, h)));
        let b = hoverable(b, &cid, cx);
        let on = on_clear.clone();
        el = el.child(b.on_click(cx.listener(move |this, _e, w, cx| {
            cx.stop_propagation();
            on(this, w, cx);
        })));
    }
    el
}

/// Barra de rolagem fina para uma `gpui::ListState` (lista virtual).
pub fn list_scrollbar(ui: &mut Ui, cx: &mut Cx, key: &str, state: &gpui::ListState) -> AnyElement {
    let th = t();
    let max = f32::from(state.max_offset_for_scrollbar().height);
    if max <= 0.5 {
        return div().into_any_element();
    }
    let bounds = state.viewport_bounds();
    let view_h = f32::from(bounds.size.height);
    let off = -f32::from(state.scroll_px_offset_for_scrollbar().y);
    let track_h = view_h - 4.0;
    let thumb_h = (track_h * view_h / (view_h + max)).max(36.0);
    let y = 2.0 + (track_h - thumb_h) * (off / max).clamp(0.0, 1.0);
    let hk = format!("{key}#sb");
    let hov = ui.hovered(&hk) || ui.hovered(&format!("{hk}#drag"));
    let el = div()
        .id(SharedString::from(hk.clone()))
        .absolute()
        .top_0()
        .right_0()
        .w(px(10.))
        .h_full()
        .child(
            div()
                .absolute()
                .top(px(y))
                .left(px(if hov { 3. } else { 4. }))
                .w(px(if hov { 4. } else { 2. }))
                .h(px(thumb_h))
                .rounded(px(3.))
                .bg(if hov { th.scroll_hover } else { th.scroll }),
        );
    let s2 = state.clone();
    let s3 = state.clone();
    let s4 = state.clone();
    let dk = format!("{hk}#drag");
    let dk2 = dk.clone();
    let dk3 = dk.clone();
    let dk4 = dk.clone();
    let s5 = state.clone();
    fn set(s: &gpui::ListState, yy: f32) {
        let b = s.viewport_bounds();
        let vh = f32::from(b.size.height);
        let maxo = f32::from(s.max_offset_for_scrollbar().height);
        let th_ = ((vh - 4.0) * vh / (vh + maxo)).max(36.0);
        let rel = (yy - f32::from(b.origin.y) - th_ / 2.0) / (vh - 4.0 - th_).max(1.0);
        s.set_offset_from_scrollbar(point(px(0.), px(-(rel.clamp(0.0, 1.0) * maxo))));
    }
    let el = hoverable(el, &hk, cx)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, e: &gpui::MouseDownEvent, _w, cx| {
                s2.scrollbar_drag_started();
                set(&s2, f32::from(e.position.y));
                this.ui.set_hover(&dk, true);
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(move |this, _e: &gpui::MouseUpEvent, _w, cx| {
                if this.ui.hovered(&dk2) {
                    s3.scrollbar_drag_ended();
                    this.ui.set_hover(&dk2, false);
                    cx.notify();
                }
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(move |this, _e: &gpui::MouseUpEvent, _w, cx| {
                if this.ui.set_hover(&dk4, false) {
                    s5.scrollbar_drag_ended();
                    cx.notify();
                }
            }),
        );
    // arrastar: acompanha o mouse enquanto o botão estiver pressionado no polegar
    let el = el.on_mouse_move(cx.listener(move |this, e: &gpui::MouseMoveEvent, _w, cx| {
        if this.ui.hovered(&dk3) && e.pressed_button == Some(MouseButton::Left) {
            set(&s4, f32::from(e.position.y));
            cx.notify();
        }
    }));
    el.into_any_element()
}
