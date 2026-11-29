//! Ícones vetoriais (grade de 24 unidades, traço arredondado) — os mesmos desenhos do app original,
//! gerados como SVG e servidos ao gpui por um `AssetSource` em `icons/{nome}@{traço}.svg`.
//! O gpui tinge o SVG com `text_color`.

use std::borrow::Cow;
use std::f32::consts::PI;
use std::fmt::Write;

use gpui::{AssetSource, SharedString};

struct B {
    s: String,
}

impl B {
    fn new() -> Self {
        Self { s: String::new() }
    }
    /// Polilinha aberta com traço.
    fn poly(&mut self, pts: &[(f32, f32)]) {
        let mut d = String::new();
        for (i, (x, y)) in pts.iter().enumerate() {
            let _ = write!(d, "{}{x} {y} ", if i == 0 { "M" } else { "L" });
        }
        self.path(&d);
    }
    fn line(&mut self, a: (f32, f32), b: (f32, f32)) {
        self.poly(&[a, b]);
    }
    fn path(&mut self, d: &str) {
        let _ = write!(self.s, r#"<path d="{d}"/>"#);
    }
    fn fill_path(&mut self, d: &str) {
        let _ = write!(self.s, r##"<path d="{d}" fill="#000" stroke="none"/>"##);
    }
    fn circle(&mut self, cx: f32, cy: f32, r: f32) {
        let _ = write!(self.s, r#"<circle cx="{cx}" cy="{cy}" r="{r}"/>"#);
    }
    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32) {
        let _ = write!(self.s, r##"<circle cx="{cx}" cy="{cy}" r="{r}" fill="#000" stroke="none"/>"##);
    }
    fn ellipse(&mut self, cx: f32, cy: f32, rx: f32, ry: f32) {
        let _ = write!(self.s, r#"<ellipse cx="{cx}" cy="{cy}" rx="{rx}" ry="{ry}"/>"#);
    }
    fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32) {
        let _ = write!(self.s, r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r}" ry="{r}"/>"#);
    }
    fn fill_rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32) {
        let _ = write!(
            self.s,
            r##"<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r}" ry="{r}" fill="#000" stroke="none"/>"##
        );
    }
    /// Arco no estilo Qt (`arcMoveTo` + `arcTo`): ângulos em graus, anti-horário com y para cima.
    fn qarc(&mut self, x: f32, y: f32, w: f32, h: f32, start: f32, sweep: f32) {
        let (rx, ry) = (w / 2.0, h / 2.0);
        let (cx, cy) = (x + rx, y + ry);
        let pt = |a: f32| {
            let r = a * PI / 180.0;
            (cx + rx * r.cos(), cy - ry * r.sin())
        };
        let (x0, y0) = pt(start);
        let (x1, y1) = pt(start + sweep);
        let large = if sweep.abs() > 180.0 { 1 } else { 0 };
        let flag = if sweep > 0.0 { 0 } else { 1 };
        self.path(&format!("M{x0} {y0} A{rx} {ry} 0 {large} {flag} {x1} {y1}"));
    }
}

fn draw(name: &str, b: &mut B) -> bool {
    match name {
        "play" => b.fill_path(
            "M8.2 5.6 C8.2 4.8 9 4.3 9.7 4.7 L19 10.9 C19.7 11.4 19.7 12.6 19 13.1 L9.7 19.3 C9 19.7 8.2 19.2 8.2 18.4 Z",
        ),
        "pause" => {
            b.fill_rrect(6.5, 5.0, 3.8, 14.0, 1.4);
            b.fill_rrect(13.7, 5.0, 3.8, 14.0, 1.4);
        }
        "stop" => b.fill_rrect(6.5, 6.5, 11.0, 11.0, 2.2),
        "upload" => {
            b.line((12.0, 15.0), (12.0, 4.0));
            b.poly(&[(7.5, 8.5), (12.0, 4.0), (16.5, 8.5)]);
            b.poly(&[(4.5, 14.0), (4.5, 18.0), (19.5, 18.0), (19.5, 14.0)]);
        }
        "download" => {
            b.line((12.0, 4.0), (12.0, 14.5));
            b.poly(&[(7.5, 10.0), (12.0, 14.5), (16.5, 10.0)]);
            b.poly(&[(4.5, 15.5), (4.5, 19.0), (19.5, 19.0), (19.5, 15.5)]);
        }
        "file-audio" => {
            b.path("M14 3.5 L7 3.5 Q5.5 3.5 5.5 5 L5.5 19 Q5.5 20.5 7 20.5 L17 20.5 Q18.5 20.5 18.5 19 L18.5 8 Z");
            b.poly(&[(14.0, 3.5), (14.0, 8.0), (18.5, 8.0)]);
            for (x, h) in [(9.0, 2.0), (11.0, 4.0), (13.0, 2.8), (15.0, 1.4)] {
                b.line((x, 14.0 - h), (x, 14.0 + h));
            }
        }
        "file-video" => {
            b.rrect(3.5, 6.0, 12.5, 12.0, 2.5);
            b.poly(&[(16.0, 10.5), (20.5, 7.8), (20.5, 16.2), (16.0, 13.5)]);
        }
        "wave" => {
            for (x, h) in [(4.0, 2.5), (8.0, 6.0), (12.0, 8.5), (16.0, 5.0), (20.0, 2.5)] {
                b.line((x, 12.0 - h), (x, 12.0 + h));
            }
        }
        "history" => {
            b.qarc(4.0, 4.0, 16.0, 16.0, 160.0, -320.0);
            b.poly(&[(3.6, 7.6), (4.5, 10.6), (7.6, 9.8)]);
            b.poly(&[(12.0, 8.0), (12.0, 12.0), (14.8, 13.8)]);
        }
        "sun" => {
            b.circle(12.0, 12.0, 3.8);
            for i in 0..8 {
                let a = i as f32 * PI / 4.0;
                b.line((12.0 + a.cos() * 6.6, 12.0 + a.sin() * 6.6), (12.0 + a.cos() * 8.6, 12.0 + a.sin() * 8.6));
            }
        }
        // círculo (12,12,r8) menos círculo (16.5,8.2,r6.6), contorno calculado numericamente
        "moon" => b.path("M11.39 4.02 A8 8 0 1 0 19.76 13.94 A6.6 6.6 0 0 1 11.39 4.02 Z"),
        "more" => {
            for x in [6.0, 12.0, 18.0] {
                b.fill_circle(x, 12.0, 1.6);
            }
        }
        "folder" => b.path(
            "M3.5 7 Q3.5 5.5 5 5.5 L9.3 5.5 L11.2 7.5 L19 7.5 Q20.5 7.5 20.5 9 L20.5 17.5 Q20.5 19 19 19 L5 19 Q3.5 19 3.5 17.5 Z",
        ),
        "globe" => {
            b.circle(12.0, 12.0, 8.5);
            b.ellipse(12.0, 12.0, 3.6, 8.5);
            b.line((3.8, 9.0), (20.2, 9.0));
            b.line((3.8, 15.0), (20.2, 15.0));
        }
        "copy" => {
            b.rrect(8.5, 8.5, 11.0, 11.0, 2.4);
            b.line((15.5, 8.5), (15.5, 6.5));
            b.path("M15.5 6.5 Q15.5 4.5 13.5 4.5 L6.5 4.5 Q4.5 4.5 4.5 6.5 L4.5 13.5 Q4.5 15.5 6.5 15.5 L8.5 15.5");
        }
        "search" => {
            b.circle(10.5, 10.5, 6.0);
            b.line((15.0, 15.0), (19.5, 19.5));
        }
        "chevron-down" => b.poly(&[(7.0, 9.5), (12.0, 14.5), (17.0, 9.5)]),
        "chevron-up" => b.poly(&[(7.0, 14.5), (12.0, 9.5), (17.0, 14.5)]),
        "chevron-right" => b.poly(&[(9.5, 7.0), (14.5, 12.0), (9.5, 17.0)]),
        "close" => {
            b.line((7.0, 7.0), (17.0, 17.0));
            b.line((17.0, 7.0), (7.0, 17.0));
        }
        "check" => b.poly(&[(5.5, 12.5), (10.0, 17.0), (18.5, 7.5)]),
        "terminal" => {
            b.rrect(3.5, 5.0, 17.0, 14.0, 2.6);
            b.poly(&[(7.5, 9.5), (10.5, 12.0), (7.5, 14.5)]);
            b.line((12.5, 15.0), (16.5, 15.0));
        }
        "sparkle" => {
            b.fill_path("M11 3 C11.6 7.8 13.2 9.4 18 10 C13.2 10.6 11.6 12.2 11 17 C10.4 12.2 8.8 10.6 4 10 C8.8 9.4 10.4 7.8 11 3 Z");
            b.fill_path("M18 14.5 C18.3 16.3 18.9 16.9 20.7 17.2 C18.9 17.5 18.3 18.1 18 19.9 C17.7 18.1 17.1 17.5 15.3 17.2 C17.1 16.9 17.7 16.3 18 14.5 Z");
        }
        "swap" => {
            b.line((4.5, 9.0), (18.5, 9.0));
            b.poly(&[(15.0, 5.5), (18.5, 9.0), (15.0, 12.5)]);
            b.line((19.5, 15.0), (5.5, 15.0));
            b.poly(&[(9.0, 11.5), (5.5, 15.0), (9.0, 18.5)]);
        }
        "info" => {
            b.circle(12.0, 12.0, 8.5);
            b.line((12.0, 11.0), (12.0, 16.0));
            b.fill_circle(12.0, 7.9, 1.1);
        }
        "warning" => {
            b.path("M12 4 L20.5 19 L3.5 19 Z");
            b.line((12.0, 9.5), (12.0, 13.5));
            b.fill_circle(12.0, 16.3, 1.05);
        }
        "success" => {
            b.circle(12.0, 12.0, 8.5);
            b.poly(&[(8.2, 12.3), (10.8, 14.9), (15.9, 9.4)]);
        }
        "error" => {
            b.circle(12.0, 12.0, 8.5);
            b.line((9.2, 9.2), (14.8, 14.8));
            b.line((14.8, 9.2), (9.2, 14.8));
        }
        "trash" => {
            b.line((4.5, 7.0), (19.5, 7.0));
            b.poly(&[(9.5, 7.0), (9.5, 4.5), (14.5, 4.5), (14.5, 7.0)]);
            b.poly(&[(6.5, 7.0), (7.5, 19.5), (16.5, 19.5), (17.5, 7.0)]);
        }
        "chip" => {
            b.rrect(6.5, 6.5, 11.0, 11.0, 2.0);
            for v in [9.5, 14.5] {
                b.line((v, 3.5), (v, 6.5));
                b.line((v, 17.5), (v, 20.5));
                b.line((3.5, v), (6.5, v));
                b.line((17.5, v), (20.5, v));
            }
        }
        "sliders" => {
            for (y, x) in [(7.0, 15.0), (12.0, 8.5), (17.0, 13.0)] {
                b.line((4.0, y), (20.0, y));
                b.fill_circle(x, y, 2.1);
            }
        }
        "speed" => {
            b.qarc(3.5, 5.0, 17.0, 17.0, 200.0, -220.0);
            b.line((12.0, 13.5), (15.5, 9.5));
        }
        "mic" => {
            b.rrect(9.0, 3.5, 6.0, 11.0, 3.0);
            b.qarc(5.5, 5.5, 13.0, 12.0, 180.0, 180.0);
            b.line((12.0, 17.5), (12.0, 20.5));
            b.line((9.0, 20.5), (15.0, 20.5));
        }
        "pencil" => {
            b.poly(&[(15.5, 5.0), (19.0, 8.5), (8.5, 19.0), (4.5, 19.5), (5.0, 15.5), (15.5, 5.0)]);
            b.line((13.5, 7.0), (17.0, 10.5));
        }
        "users" => {
            b.circle(9.5, 8.5, 3.2);
            b.qarc(3.5, 14.5, 12.0, 10.0, 180.0, -180.0);
            b.qarc(13.2, 5.3, 6.4, 6.4, 100.0, -200.0);
            b.poly(&[(17.0, 14.6), (19.2, 15.6), (20.5, 19.0)]);
        }
        "list" => {
            for y in [7.0, 12.0, 17.0] {
                b.line((9.0, y), (20.0, y));
                b.fill_circle(5.0, y, 1.2);
            }
        }
        "plus" => {
            b.line((12.0, 5.0), (12.0, 19.0));
            b.line((5.0, 12.0), (19.0, 12.0));
        }
        "undo" => {
            b.path("M7.5 9 L14 9 C17.6 9 19.5 11.3 19.5 14 C19.5 16.8 17.4 19 14 19 L9 19");
            b.poly(&[(10.5, 5.5), (7.0, 9.0), (10.5, 12.5)]);
        }
        // marca do app: onda branca (o fundo em gradiente é pintado pelo widget)
        _ => return false,
    }
    true
}

pub fn svg_source(name: &str, stroke: f32) -> Option<String> {
    let mut b = B::new();
    if !draw(name, &mut b) {
        return None;
    }
    Some(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="{stroke}" stroke-linecap="round" stroke-linejoin="round">{}</svg>"##,
        b.s
    ))
}

/// Caminho do ícone para `svg().path(..)`.
pub fn path(name: &str, stroke: f32) -> SharedString {
    format!("icons/{name}@{stroke}.svg").into()
}

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if let Some(rest) = path.strip_prefix("icons/").and_then(|r| r.strip_suffix(".svg")) {
            let (name, stroke) = match rest.split_once('@') {
                Some((n, s)) => (n, s.parse::<f32>().unwrap_or(1.8)),
                None => (rest, 1.8),
            };
            return Ok(svg_source(name, stroke).map(|s| Cow::Owned(s.into_bytes())));
        }
        if path == "icon.png" {
            return Ok(Some(Cow::Borrowed(include_bytes!("../../../assets/icon.png"))));
        }
        Ok(None)
    }

    fn list(&self, _path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(vec![])
    }
}
