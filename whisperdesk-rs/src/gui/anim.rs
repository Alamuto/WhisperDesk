//! Animações declarativas: cada valor animado tem uma chave; `Ui::v` devolve o valor atual e
//! redireciona a interpolação quando o alvo muda (equivalente às QPropertyAnimation do original).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Instant;

use gpui::{Bounds, Pixels, Window};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ease {
    OutCubic,
    InOutCubic,
    InCubic,
    Linear,
}

impl Ease {
    pub fn apply(self, x: f32) -> f32 {
        let x = x.clamp(0.0, 1.0);
        match self {
            Ease::Linear => x,
            Ease::OutCubic => 1.0 - (1.0 - x).powi(3),
            Ease::InCubic => x * x * x,
            Ease::InOutCubic => {
                if x < 0.5 {
                    4.0 * x * x * x
                } else {
                    1.0 - (-2.0 * x + 2.0).powi(3) / 2.0
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
struct Tween {
    from: f32,
    to: f32,
    start: Instant,
    dur: f32,
    ease: Ease,
}

impl Tween {
    fn value(&self, now: Instant) -> f32 {
        if self.dur <= 0.0 {
            return self.to;
        }
        let p = now.duration_since(self.start).as_secs_f32() * 1000.0 / self.dur;
        if p >= 1.0 {
            return self.to;
        }
        self.from + (self.to - self.from) * self.ease.apply(p)
    }
    fn running(&self, now: Instant) -> bool {
        self.dur > 0.0 && now.duration_since(self.start).as_secs_f32() * 1000.0 < self.dur
    }
}

pub type BoundsMap = Rc<RefCell<HashMap<String, Bounds<Pixels>>>>;

pub struct Ui {
    tweens: HashMap<String, Tween>,
    hovered: HashSet<String>,
    pub bounds: BoundsMap,
    animating: bool,
    epoch: Instant,
    now: Instant,
}

impl Default for Ui {
    fn default() -> Self {
        Self::new()
    }
}

impl Ui {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            tweens: HashMap::new(),
            hovered: HashSet::new(),
            bounds: Rc::new(RefCell::new(HashMap::new())),
            animating: false,
            epoch: now,
            now,
        }
    }

    /// Início de quadro: fixa o relógio usado por todas as animações deste quadro.
    pub fn begin_frame(&mut self) {
        self.now = Instant::now();
        self.animating = false;
    }

    /// Fim de quadro: pede outro quadro se algo ainda está animando.
    pub fn end_frame(&mut self, window: &mut Window) {
        if self.animating {
            window.request_animation_frame();
        }
    }

    /// Valor animado para `key` rumo a `target`. Na primeira vez já começa no alvo.
    pub fn v(&mut self, key: &str, target: f32, dur_ms: f32, ease: Ease) -> f32 {
        let now = self.now;
        match self.tweens.get_mut(key) {
            None => {
                self.tweens.insert(key.to_string(), Tween { from: target, to: target, start: now, dur: 0.0, ease });
                target
            }
            Some(tw) => {
                if (tw.to - target).abs() > 1e-6 {
                    let cur = tw.value(now);
                    *tw = Tween { from: cur, to: target, start: now, dur: dur_ms, ease };
                }
                let v = tw.value(now);
                if tw.running(now) {
                    self.animating = true;
                }
                v
            }
        }
    }

    /// Como `v`, mas começando de `from` quando a chave ainda não existe (animação de entrada).
    pub fn v_from(&mut self, key: &str, from: f32, target: f32, dur_ms: f32, ease: Ease) -> f32 {
        if !self.tweens.contains_key(key) {
            self.tweens.insert(key.to_string(), Tween { from, to: target, start: self.now, dur: dur_ms, ease });
        }
        self.v(key, target, dur_ms, ease)
    }

    /// Fixa o valor sem animar.
    pub fn set(&mut self, key: &str, value: f32) {
        self.tweens.insert(key.to_string(), Tween { from: value, to: value, start: self.now, dur: 0.0, ease: Ease::Linear });
    }

    /// Reinicia uma animação de `from` até `to`.
    pub fn restart(&mut self, key: &str, from: f32, to: f32, dur_ms: f32, ease: Ease) {
        self.tweens.insert(key.to_string(), Tween { from, to, start: Instant::now(), dur: dur_ms, ease });
    }

    pub fn forget(&mut self, key: &str) {
        self.tweens.remove(key);
    }

    pub fn forget_prefix(&mut self, prefix: &str) {
        self.tweens.retain(|k, _| !k.starts_with(prefix));
        self.hovered.retain(|k| !k.starts_with(prefix));
    }

    pub fn current(&self, key: &str) -> Option<f32> {
        self.tweens.get(key).map(|t| t.value(self.now))
    }

    pub fn target(&self, key: &str) -> Option<f32> {
        self.tweens.get(key).map(|t| t.to)
    }

    // ------------------------------------------------------------------ hover
    pub fn set_hover(&mut self, key: &str, on: bool) -> bool {
        if on {
            self.hovered.insert(key.to_string())
        } else {
            self.hovered.remove(key)
        }
    }

    pub fn hovered(&self, key: &str) -> bool {
        self.hovered.contains(key)
    }

    /// Hover animado 0..1 (padrão do original: 140 ms OutCubic).
    pub fn hv(&mut self, key: &str, dur_ms: f32) -> f32 {
        let on = self.hovered(key);
        self.v(&format!("{key}#hv"), if on { 1.0 } else { 0.0 }, dur_ms, Ease::OutCubic)
    }

    // ------------------------------------------------------------------ tempo contínuo
    /// Segundos desde o início (para animações em laço) e mantém os quadros rodando.
    pub fn time(&mut self) -> f32 {
        self.animating = true;
        self.now.duration_since(self.epoch).as_secs_f32()
    }

    pub fn keep_animating(&mut self) {
        self.animating = true;
    }

    pub fn bounds_of(&self, key: &str) -> Option<Bounds<Pixels>> {
        self.bounds.borrow().get(key).copied()
    }
}
