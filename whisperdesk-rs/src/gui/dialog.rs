//! Diálogos modais desenhados sobre a janela (equivalentes aos QMessageBox/QInputDialog).

use std::rc::Rc;

use gpui::{Focusable, deferred, div, point, prelude::*, px, AnyElement, BoxShadow, Entity, FontWeight, SharedString, Window};

use super::anim::Ease;
use super::main_window::MainWindow;
use super::text_input::{InputEvent, TextInput};
use super::theme::{alpha, is_dark, t};
use super::widgets::*;

pub type TextCb = Rc<dyn Fn(&mut MainWindow, String, &mut Window, &mut Cx)>;

#[derive(Clone, Copy, PartialEq)]
pub enum DlgIcon {
    None,
    Question,
    Info,
    Warning,
    Error,
}

#[derive(Clone, Copy, PartialEq)]
pub enum DlgRole {
    Accept,
    Reject,
    Destructive,
}

pub struct DlgButton {
    pub label: String,
    pub role: DlgRole,
    pub default: bool,
    pub action: Option<Act>,
}

pub struct Dialog {
    pub id: u64,
    pub title: String,
    pub text: String,
    pub informative: String,
    pub icon: DlgIcon,
    pub buttons: Vec<DlgButton>,
    pub input: Option<(String, Entity<TextInput>, TextCb)>,
}

impl Dialog {
    pub fn new(title: &str, text: &str, icon: DlgIcon) -> Self {
        Self {
            id: 0,
            title: title.to_string(),
            text: text.to_string(),
            informative: String::new(),
            icon,
            buttons: Vec::new(),
            input: None,
        }
    }
    pub fn info(mut self, s: &str) -> Self {
        self.informative = s.to_string();
        self
    }
    pub fn button(mut self, label: &str, role: DlgRole, default: bool, action: Option<Act>) -> Self {
        self.buttons.push(DlgButton { label: label.to_string(), role, default, action });
        self
    }
}

impl MainWindow {
    pub fn open_dialog(&mut self, mut d: Dialog, cx: &mut Cx) {
        self.dialog_seq += 1;
        d.id = self.dialog_seq;
        self.dialogs.push(d);
        cx.notify();
    }

    pub fn close_dialog(&mut self, cx: &mut Cx) {
        self.dialogs.pop();
        cx.notify();
    }

    pub fn show_message(&mut self, title: &str, msg: &str, cx: &mut Cx) {
        let d = Dialog::new(title, msg, DlgIcon::Warning).button(&std_label("ok"), DlgRole::Accept, true, None);
        self.open_dialog(d, cx);
    }

    pub fn show_error(&mut self, title: &str, msg: &str, cx: &mut Cx) {
        let d = Dialog::new(title, msg, DlgIcon::Error).button(&std_label("ok"), DlgRole::Accept, true, None);
        self.open_dialog(d, cx);
    }

    pub fn show_info(&mut self, title: &str, msg: &str, cx: &mut Cx) {
        let d = Dialog::new(title, msg, DlgIcon::Info).button(&std_label("ok"), DlgRole::Accept, true, None);
        self.open_dialog(d, cx);
    }

    /// Pergunta Sim/Não; `on_yes` roda ao confirmar.
    pub fn confirm(&mut self, title: &str, msg: &str, on_yes: Act, cx: &mut Cx) {
        let d = Dialog::new(title, msg, DlgIcon::Question)
            .button(&std_label("yes"), DlgRole::Accept, false, Some(on_yes))
            .button(&std_label("no"), DlgRole::Reject, true, None);
        self.open_dialog(d, cx);
    }

    /// Pede um texto (QInputDialog::getText).
    pub fn ask_text(&mut self, title: &str, label: &str, default: &str, on_ok: TextCb, window: &mut Window, cx: &mut Cx) {
        use crate::utils::i18n::tr;
        let input = cx.new(|cx| {
            let mut i = TextInput::new(cx, "");
            i.set_text(default.to_string(), cx);
            i.select_all_text(cx);
            i
        });
        cx.subscribe_in(&input, window, |this: &mut MainWindow, _e, ev: &InputEvent, w, cx| match ev {
            InputEvent::Submit => submit_input(this, w, cx),
            InputEvent::Cancel => this.close_dialog(cx),
            _ => {}
        })
        .detach();
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus);
        let ok = act(|this, w, cx| submit_input(this, w, cx));
        let mut d = Dialog::new(title, "", DlgIcon::None)
            .button(&std_label("ok"), DlgRole::Accept, true, Some(ok))
            .button(&tr("cancel"), DlgRole::Reject, false, None);
        d.input = Some((label.to_string(), input, on_ok));
        self.open_dialog(d, cx);
    }
}

fn submit_input(this: &mut MainWindow, w: &mut Window, cx: &mut Cx) {
    let Some(d) = this.dialogs.pop() else { return };
    if let Some((_, input, cb)) = d.input {
        let text = input.read(cx).text();
        cb(this, text, w, cx);
    }
    cx.notify();
}

fn dlg_icon(kind: DlgIcon) -> Option<(&'static str, gpui::Hsla)> {
    let th = t();
    match kind {
        DlgIcon::None => None,
        DlgIcon::Question => Some(("info", th.accent)),
        DlgIcon::Info => Some(("info", th.accent)),
        DlgIcon::Warning => Some(("warning", th.warning)),
        DlgIcon::Error => Some(("error", th.danger)),
    }
}

/// Renderiza o diálogo do topo (se houver), sobre um fundo escurecido.
pub fn render_dialog(this: &mut MainWindow, window: &mut Window, cx: &mut Cx) -> Option<AnyElement> {
    let th = t();
    let dark = is_dark();
    let d = this.dialogs.last()?;
    let key = format!("dlg#{}", d.id);
    let o = this.ui.v_from(&format!("{key}#o"), 0.0, 1.0, 180., Ease::OutCubic);
    let s = this.ui.v_from(&format!("{key}#s"), 0.96, 1.0, 220., Ease::OutCubic);
    let title = d.title.clone();
    let text = d.text.clone();
    let info = d.informative.clone();
    let ic = dlg_icon(d.icon);
    let input = d.input.as_ref().map(|(l, i, _)| (l.clone(), i.clone()));
    let btn_specs: Vec<(String, DlgRole, bool, Option<Act>)> =
        d.buttons.iter().map(|b| (b.label.clone(), b.role, b.default, b.action.clone())).collect();

    let mut buttons = div().flex().flex_row().justify_end().gap(px(8.)).pt(px(6.));
    for (i, (label, role, default, action)) in btn_specs.into_iter().enumerate() {
        let kind = if role == DlgRole::Destructive {
            BtnKind::Danger
        } else if default {
            BtnKind::AccentSoft
        } else {
            BtnKind::Default
        };
        let is_input_ok = input.is_some() && role == DlgRole::Accept;
        let a = act(move |this, w, cx| {
            if is_input_ok {
                if let Some(f) = action.as_ref() {
                    f(this, w, cx);
                }
                return;
            }
            this.dialogs.pop();
            if let Some(f) = action.as_ref() {
                f(this, w, cx);
            }
            cx.notify();
        });
        buttons = buttons.child(button(cx, &format!("{key}#b{i}"), kind, &label, None, false, true, "", Some(a)));
    }

    let mut body = div().flex().flex_col().gap(px(8.)).flex_1().min_w(px(0.));
    if !text.is_empty() {
        body = body.child(div().text_size(px(13.)).text_color(th.text).child(text));
    }
    if !info.is_empty() {
        body = body.child(muted(info));
    }
    if let Some((label, inp)) = input {
        let focused = inp.read(cx).is_focused(window);
        let frame = line_edit_frame(&mut this.ui, cx, &format!("{key}#input"), focused, true)
            .child(div().flex_1().min_w(px(0.)).overflow_hidden().child(inp));
        body = body.child(field_label(label)).child(frame);
    }
    let mut content_row = div().flex().flex_row().gap(px(14.));
    if let Some((name, col)) = ic {
        content_row = content_row.child(div().pt(px(2.)).child(icon_tile(name, 36., 20., col, col)));
    }
    content_row = content_row.child(body);

    let card = div()
        .id(SharedString::from(format!("{key}#card")))
        .w(px(440.))
        .max_w(rel(0.9))
        .flex()
        .flex_col()
        .gap(px(14.))
        .p(px(20.))
        .rounded(px(14.))
        .border_1()
        .border_color(th.border_strong)
        .bg(if dark { th.surface2 } else { th.surface })
        .shadow(vec![BoxShadow {
            color: alpha(th.shadow, if dark { 0.45 } else { 0.22 }),
            offset: point(px(0.), px(12.)),
            blur_radius: px(36.),
            spread_radius: px(0.),
        }])
        .opacity(o)
        .mt(px((1.0 - s) * 80.0))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(th.text).child(title))
        .child(content_row)
        .child(buttons);

    let root = div()
        .id("dlg#backdrop")
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(alpha(gpui::black(), 0.38 * o))
        .occlude()
        .child(card);
    Some(deferred(root).with_priority(3).into_any_element())
}

/// Rótulos dos botões padrão (no Qt vinham das traduções do próprio Qt).
pub fn std_label(key: &str) -> String {
    let lang = crate::utils::i18n::get_ui_language();
    let t: &[(&str, &str, &str)] = &[
        ("en", "OK", "Yes|No"),
        ("pt", "OK", "Sim|Não"),
        ("es", "Aceptar", "Sí|No"),
        ("fr", "OK", "Oui|Non"),
        ("de", "OK", "Ja|Nein"),
        ("ru", "ОК", "Да|Нет"),
        ("tr", "Tamam", "Evet|Hayır"),
        ("zh", "确定", "是|否"),
        ("hi", "ठीक है", "हाँ|नहीं"),
        ("ar", "موافق", "نعم|لا"),
    ];
    let row = t.iter().find(|r| r.0 == lang).unwrap_or(&t[0]);
    let (yes, no) = row.2.split_once('|').unwrap_or(("Yes", "No"));
    match key {
        "ok" => row.1.to_string(),
        "yes" => yes.to_string(),
        "no" => no.to_string(),
        other => crate::utils::i18n::tr(other),
    }
}
