//! Sistema de tema: tokens de cor definidos uma única vez por tema (idênticos ao app Qt original).
//! Nenhum widget usa cores literais: tudo vem de `t()`.

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{rgb, Hsla, Rgba};
use once_cell::sync::Lazy;

#[derive(Clone, Debug)]
pub struct Theme {
    pub dark: bool,
    pub bg: Hsla,
    pub surface: Hsla,
    pub surface2: Hsla,
    pub surface3: Hsla,
    pub border: Hsla,
    pub border_strong: Hsla,
    pub text: Hsla,
    pub text2: Hsla,
    pub text3: Hsla,
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub accent_pressed: Hsla,
    pub accent2: Hsla,
    pub accent_text: Hsla,
    pub accent_fg: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
    pub danger: Hsla,
    pub shadow: Hsla,
    pub low: Hsla,
    pub mid: Hsla,
    pub match_bg: Hsla,
    pub word_bg: Hsla,
    pub word_fg: Hsla,
    // derivados (QSS)
    pub accent_soft: Hsla,
    pub accent_soft_strong: Hsla,
    pub success_soft: Hsla,
    pub danger_soft: Hsla,
    pub danger_border: Hsla,
    pub scroll: Hsla,
    pub scroll_hover: Hsla,
    // delegates
    pub hover: Hsla,
    pub active_bg: Hsla,
    pub selected_bg: Hsla,
    pub edited: Hsla,
    pub partial: Hsla,
    pub speakers: [Hsla; 6],
}

pub fn hex(v: u32) -> Hsla {
    rgb(v).into()
}

pub fn alpha(c: Hsla, a: f32) -> Hsla {
    let mut c = c;
    c.a = a.clamp(0.0, 1.0);
    c
}

/// Interpolação linear em RGB (t=0 → a, t=1 → b), como `theme.mix` do original.
pub fn mix(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    let ca: Rgba = a.into();
    let cb: Rgba = b.into();
    Rgba {
        r: ca.r + (cb.r - ca.r) * t,
        g: ca.g + (cb.g - ca.g) * t,
        b: ca.b + (cb.b - ca.b) * t,
        a: ca.a + (cb.a - ca.a) * t,
    }
    .into()
}

fn build(dark: bool) -> Theme {
    let (bg, surface, surface2, surface3, border, border_strong, text, text2, text3) = if dark {
        (0x0D0E13, 0x15161D, 0x1B1D26, 0x242733, 0x23252F, 0x323543, 0xECEDF3, 0xA0A3B8, 0x6C7088)
    } else {
        (0xF3F4F8, 0xFFFFFF, 0xF5F6FA, 0xECEEF4, 0xE2E5EE, 0xCDD2DF, 0x161821, 0x565C73, 0x8C92A8)
    };
    let (accent, accent_hover, accent_pressed, accent2, accent_fg) = if dark {
        (0x7C6CFF, 0x8D7FFF, 0x6A5AF2, 0x4E3FE0, 0xA99FFF)
    } else {
        (0x6253F4, 0x6F61FF, 0x5243E4, 0x4535D6, 0x5242E8)
    };
    let (success, warning, danger, shadow) =
        if dark { (0x3CCB86, 0xF0A93B, 0xF2656F, 0x000000) } else { (0x1E9E5E, 0xC27C14, 0xD8414D, 0x1A1F36) };
    let (low, mid, match_bg, word_bg) =
        if dark { (0xF27A83, 0xE8B259, 0x4A3D14, 0x7C6CFF) } else { (0xCF3442, 0xB4770F, 0xFFF0B3, 0x6253F4) };
    let speakers = if dark {
        [0xA99FFF, 0x5CC8D6, 0x6FD39B, 0xE79AD1, 0x8FB3FF, 0xC9B37A]
    } else {
        [0x5242E8, 0x0E7F90, 0x1F8A55, 0xB1408F, 0x2F5FD0, 0x8A6A1C]
    };
    let a = hex(accent);
    let tx = hex(text);
    Theme {
        dark,
        bg: hex(bg),
        surface: hex(surface),
        surface2: hex(surface2),
        surface3: hex(surface3),
        border: hex(border),
        border_strong: hex(border_strong),
        text: tx,
        text2: hex(text2),
        text3: hex(text3),
        accent: a,
        accent_hover: hex(accent_hover),
        accent_pressed: hex(accent_pressed),
        accent2: hex(accent2),
        accent_text: hex(0xFFFFFF),
        accent_fg: hex(accent_fg),
        success: hex(success),
        warning: hex(warning),
        danger: hex(danger),
        shadow: hex(shadow),
        low: hex(low),
        mid: hex(mid),
        match_bg: hex(match_bg),
        word_bg: hex(word_bg),
        word_fg: hex(0xFFFFFF),
        accent_soft: alpha(a, if dark { 0.16 } else { 0.10 }),
        accent_soft_strong: alpha(a, if dark { 0.26 } else { 0.17 }),
        success_soft: alpha(hex(success), if dark { 0.15 } else { 0.11 }),
        danger_soft: alpha(hex(danger), if dark { 0.12 } else { 0.08 }),
        danger_border: alpha(hex(danger), 0.45),
        scroll: alpha(tx, if dark { 0.16 } else { 0.18 }),
        scroll_hover: alpha(tx, 0.30),
        hover: hex(surface2),
        active_bg: alpha(a, if dark { 0.13 } else { 0.08 }),
        selected_bg: alpha(a, if dark { 0.22 } else { 0.14 }),
        edited: alpha(a, 0.55),
        partial: hex(text3),
        speakers: speakers.map(hex),
    }
}

static DARK: Lazy<Theme> = Lazy::new(|| build(true));
static LIGHT: Lazy<Theme> = Lazy::new(|| build(false));
static IS_DARK: AtomicBool = AtomicBool::new(true);

/// Tokens do tema atual.
pub fn t() -> &'static Theme {
    if IS_DARK.load(Ordering::Relaxed) {
        &DARK
    } else {
        &LIGHT
    }
}

pub fn is_dark() -> bool {
    IS_DARK.load(Ordering::Relaxed)
}

pub fn current() -> &'static str {
    if is_dark() {
        "dark"
    } else {
        "light"
    }
}

pub fn apply(name: &str) {
    IS_DARK.store(name != "light", Ordering::Relaxed);
}

/// Fontes da interface.
pub fn ui_font() -> &'static str {
    if cfg!(windows) {
        "Segoe UI Variable Text"
    } else {
        crate::utils::desktop::ui_font_family()
    }
}

pub fn mono_font() -> &'static str {
    crate::utils::desktop::mono_family()
}

/// Barra de título nativa na cor do cabeçalho (Windows 11) e modo escuro do DWM (Windows 10+).
pub fn style_window_chrome(window: &gpui::Window) {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Ok(h) = HasWindowHandle::window_handle(window) else { return };
        let RawWindowHandle::Win32(h) = h.as_raw() else { return };
        let hwnd = h.hwnd.get() as *mut core::ffi::c_void;
        let th = t();
        let colorref = |c: Hsla| -> u32 {
            let r: Rgba = c.into();
            let to = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
            to(r.r) | (to(r.g) << 8) | (to(r.b) << 16)
        };
        unsafe {
            use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
            let dark: i32 = if th.dark { 1 } else { 0 };
            DwmSetWindowAttribute(hwnd, 20, &dark as *const i32 as *const _, 4);
            for (attr, col) in [(35u32, th.bg), (36, th.text), (34, th.border)] {
                let v = colorref(col);
                DwmSetWindowAttribute(hwnd, attr, &v as *const u32 as *const _, 4);
            }
        }
    }
    #[cfg(not(windows))]
    let _ = window;
}
