//! Menus suspensos (QMenu arredondado) e listas de combobox, desenhados sobre a janela.

use gpui::{anchored, deferred, div, point, prelude::*, px, AnyElement, Corner, FontWeight, Pixels, Point, SharedString, Window};

use super::anim::Ui;
use super::main_window::MainWindow;
use super::theme::t;
use super::widgets::{icon, icon_s, tip, track, Act, Cx};

#[derive(Clone, Default)]
pub struct MenuItem {
    pub label: String,
    pub icon: Option<&'static str>,
    /// Some(..) = item marcável
    pub checked: Option<bool>,
    pub enabled: bool,
    pub tip: String,
    pub shortcut: String,
    pub submenu: Option<Vec<MenuItem>>,
    pub action: Option<Act>,
    pub separator: bool,
}

impl MenuItem {
    pub fn new(label: impl Into<String>, action: Act) -> Self {
        Self { label: label.into(), enabled: true, action: Some(action), ..Default::default() }
    }
    pub fn sep() -> Self {
        Self { separator: true, ..Default::default() }
    }
    pub fn sub(label: impl Into<String>, items: Vec<MenuItem>) -> Self {
        Self { label: label.into(), enabled: true, submenu: Some(items), ..Default::default() }
    }
    pub fn icon(mut self, name: &'static str) -> Self {
        self.icon = Some(name);
        self
    }
    pub fn checked(mut self, on: bool) -> Self {
        self.checked = Some(on);
        self
    }
    pub fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
        self
    }
    pub fn tip(mut self, t: impl Into<String>) -> Self {
        self.tip = t.into();
        self
    }
    pub fn shortcut(mut self, s: impl Into<String>) -> Self {
        self.shortcut = s.into();
        self
    }
}

pub struct MenuState {
    pub items: Vec<MenuItem>,
    pub pos: Point<Pixels>,
    /// alinhar a borda direita do menu em `pos`
    pub anchor_right: bool,
    pub min_w: f32,
    pub combo: bool,
    pub max_visible: usize,
    pub sub: Option<usize>,
}

impl MenuState {
    pub fn at(items: Vec<MenuItem>, pos: Point<Pixels>) -> Self {
        Self { items, pos, anchor_right: false, min_w: 0.0, combo: false, max_visible: 0, sub: None }
    }
}

fn item_row(cx: &mut Cx, ui: &Ui, id: String, it: &MenuItem, combo: bool, sub_index: Option<usize>, parent_open: bool) -> AnyElement {
    let th = t();
    if it.separator {
        return div().h(px(1.)).mx(px(8.)).my(px(5.)).bg(th.border).into_any_element();
    }
    let checked = it.checked.unwrap_or(false);
    let col = if !it.enabled {
        th.text3
    } else if checked && !combo {
        th.accent_fg
    } else {
        th.text
    };
    let mut row = div()
        .id(SharedString::from(id.clone()))
        .relative()
        .flex()
        .items_center()
        .gap(px(8.))
        .rounded(px(6.))
        .text_color(col)
        .whitespace_nowrap();
    row = if combo {
        row.min_h(px(30.)).px(px(8.)).when(checked, |d| d.bg(th.accent_soft))
    } else {
        row.pl(px(12.)).pr(px(26.)).py(px(7.)).when(checked, |d| d.font_weight(FontWeight::SEMIBOLD))
    };
    if parent_open {
        row = row.bg(th.surface3);
    }
    row = row.child(track(ui, &id));
    if let Some(i) = it.icon {
        row = row.child(icon(i, 16., if !it.enabled { th.text3 } else if i == "trash" { th.danger } else { th.text2 }));
    }
    row = row.child(div().flex_1().child(it.label.clone()));
    if !it.shortcut.is_empty() {
        row = row.child(div().pl(px(18.)).text_color(th.text3).text_size(px(12.)).child(it.shortcut.clone()));
    }
    if checked && !combo && it.submenu.is_none() {
        row = row.child(
            div().absolute().right(px(8.)).top_0().bottom_0().flex().items_center().child(icon_s("check", 13., th.accent_fg, 2.0)),
        );
    }
    if it.submenu.is_some() {
        row = row.child(div().absolute().right(px(6.)).top_0().bottom_0().flex().items_center().child(icon_s(
            "chevron-right",
            12.,
            th.text2,
            2.0,
        )));
    }
    if it.enabled {
        row = row.cursor_pointer().hover(|s| if combo { s.bg(t().surface3) } else { s.bg(t().surface3) });
        if let Some(si) = sub_index {
            row = row.on_hover(cx.listener(move |this, h: &bool, _w, cx| {
                if *h {
                    if let Some(m) = this.menu.as_mut() {
                        if m.sub != Some(si) {
                            m.sub = Some(si);
                            cx.notify();
                        }
                    }
                }
            }));
        } else {
            row = row.on_hover(cx.listener(move |this, h: &bool, _w, cx| {
                if *h {
                    if let Some(m) = this.menu.as_mut() {
                        if m.sub.is_some() && !id.starts_with("menu#s#") {
                            m.sub = None;
                            cx.notify();
                        }
                    }
                }
            }));
        }
        if let Some(a) = it.action.clone() {
            row = row.on_click(cx.listener(move |this, _e: &gpui::ClickEvent, w, cx| {
                this.menu = None;
                a(this, w, cx);
                cx.notify();
            }));
        }
    }
    if !it.tip.is_empty() {
        row = row.tooltip(tip(it.tip.clone()));
    }
    row.into_any_element()
}

fn panel(combo: bool) -> gpui::Div {
    let th = t();
    div()
        .flex()
        .flex_col()
        .bg(th.surface)
        .border_1()
        .border_color(th.border_strong)
        .rounded(px(10.))
        .p(px(if combo { 4. } else { 5. }))
        .text_size(px(13.))
        .text_color(th.text)
        .shadow(vec![gpui::BoxShadow {
            color: super::theme::alpha(th.shadow, if super::theme::is_dark() { 0.35 } else { 0.14 }),
            offset: point(px(0.), px(6.)),
            blur_radius: px(18.),
            spread_radius: px(0.),
        }])
}

/// Renderiza o menu aberto (se houver).
pub fn render_menu(this: &mut MainWindow, window: &mut Window, cx: &mut Cx) -> Option<AnyElement> {
    let m = this.menu.as_ref()?;
    let combo = m.combo;
    let mut list = panel(combo).id("menu#panel").relative().min_w(px(m.min_w.max(if combo { 0. } else { 160. })));
    if combo && m.max_visible > 0 && m.items.len() > m.max_visible {
        list = list.max_h(px(m.max_visible as f32 * 30.0 + 8.0)).overflow_y_scroll();
    }
    let sub_open = m.sub;
    let items = m.items.clone();
    let (pos, anchor_right) = (m.pos, m.anchor_right);
    for (i, it) in items.iter().enumerate() {
        let has_sub = it.submenu.is_some();
        list = list.child(item_row(cx, &this.ui, format!("menu#i#{i}"), it, combo, if has_sub { Some(i) } else { None }, has_sub && sub_open == Some(i)));
    }
    let mut root = div().relative().child(track(&this.ui, "menu#root")).child(list);
    if let Some(si) = sub_open {
        if let Some(sub_items) = items.get(si).and_then(|it| it.submenu.clone()) {
            let root_b = this.ui.bounds_of("menu#root");
            let item_b = this.ui.bounds_of(&format!("menu#i#{si}"));
            if let (Some(rb), Some(ib)) = (root_b, item_b) {
                let win_w = f32::from(window.viewport_size().width);
                let sub_w = this.ui.bounds_of("menu#subroot").map(|b| f32::from(b.size.width)).unwrap_or(220.);
                let right_edge = f32::from(rb.origin.x + rb.size.width);
                let left = if right_edge + sub_w - 4.0 > win_w { -sub_w + 4.0 } else { f32::from(rb.size.width) - 4.0 };
                let top = f32::from(ib.origin.y - rb.origin.y) - 5.0;
                let mut sub = panel(false).id("menu#subpanel").min_w(px(160.));
                for (j, it) in sub_items.iter().enumerate() {
                    sub = sub.child(item_row(cx, &this.ui, format!("menu#s#{j}"), it, false, None, false));
                }
                root = root.child(
                    div().absolute().left(px(left)).top(px(top)).child(track(&this.ui, "menu#subroot")).child(sub),
                );
            }
        }
    }
    let root = root
        .on_mouse_down_out(cx.listener(|this, e: &gpui::MouseDownEvent, _w, cx| {
            // o submenu é filho absoluto fora dos limites da raiz: clique nele não é "fora"
            let in_sub = this.menu.as_ref().map(|m| m.sub.is_some()).unwrap_or(false)
                && this.ui.bounds_of("menu#subroot").map(|b| b.contains(&e.position)).unwrap_or(false);
            if in_sub {
                return;
            }
            this.menu = None;
            cx.notify();
        }))
        .occlude();
    let a = anchored()
        .position(pos)
        .anchor(if anchor_right { Corner::TopRight } else { Corner::TopLeft })
        .snap_to_window_with_margin(px(6.))
        .child(root);
    Some(deferred(a).with_priority(2).into_any_element())
}

/// Abre a lista de um combo logo abaixo do controle `id` (mesma largura).
pub fn combo_menu(ui: &Ui, id: &str, items: Vec<MenuItem>, max_visible: usize) -> Option<MenuState> {
    let b = ui.bounds_of(id)?;
    let mut m = MenuState::at(items, point(b.origin.x, b.origin.y + b.size.height + px(4.)));
    m.combo = true;
    m.min_w = f32::from(b.size.width);
    m.max_visible = max_visible;
    Some(m)
}
