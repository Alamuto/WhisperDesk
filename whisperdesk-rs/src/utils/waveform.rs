//! Pré-visualização de forma de onda: envelope em streaming (memória O(largura)), numa thread de trabalho.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::pipeline::media;

pub enum WaveEvent {
    /// envelope normalizado 0..1 (com sqrt para realçar fala baixa)
    Peaks(Vec<f32>),
    Error(String),
}

pub struct WaveformJob {
    cancel: Arc<AtomicBool>,
    pub rx: crossbeam_channel::Receiver<WaveEvent>,
}

impl WaveformJob {
    pub fn start(filepath: &str, stream_index: Option<i64>, duration: f64, width: usize) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = crossbeam_channel::bounded(1);
        let c = cancel.clone();
        let path = filepath.to_string();
        let duration = duration.max(0.1);
        std::thread::spawn(move || {
            // Para arquivos muito longos, uma taxa menor mantém o custo de decodificação baixo.
            let rate = if duration < 3600.0 { 4000 } else { 1000 };
            match media::decode_peaks(&path, stream_index, width, duration, Some(&c), rate) {
                Ok(peaks) => {
                    if c.load(Ordering::Relaxed) {
                        return;
                    }
                    let mx = peaks.iter().cloned().fold(0f32, f32::max).max(1e-4);
                    let norm: Vec<f32> = peaks.iter().map(|p| (p / mx).sqrt()).collect();
                    let _ = tx.send(WaveEvent::Peaks(norm));
                }
                Err(e) => {
                    if !c.load(Ordering::Relaxed) {
                        let s: String = e.to_string().chars().take(200).collect();
                        let _ = tx.send(WaveEvent::Error(s));
                    }
                }
            }
        });
        Self { cancel, rx }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for WaveformJob {
    fn drop(&mut self) {
        self.cancel();
    }
}
