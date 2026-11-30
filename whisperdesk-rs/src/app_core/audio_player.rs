//! Player de áudio para reprodução sincronizada com a transcrição (play/pause/seek/velocidade).
//!
//! Uma thread decodifica a trilha (FFmpeg quando disponível — preserva o tom na velocidade alterada —
//! ou decodificação nativa) para um buffer; o callback do cpal consome dele. A interface consulta
//! `position()`/`state()` periodicamente (equivalente aos sinais do QMediaPlayer).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use parking_lot::{Condvar, Mutex};

use crate::pipeline::media::{self, PcmSpec};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayState {
    Playing,
    Paused,
    Stopped,
}

impl PlayState {
    pub fn as_str(&self) -> &'static str {
        match self {
            PlayState::Playing => "playing",
            PlayState::Paused => "paused",
            PlayState::Stopped => "stopped",
        }
    }
}

const BUF_SECONDS: f64 = 2.0;

struct Shared {
    buf: Mutex<VecDeque<f32>>,
    space: Condvar,
    playing: AtomicBool,
    /// quadros (por canal) consumidos desde `origin_s`
    consumed: AtomicU64,
    eof: AtomicBool,
    finished: AtomicBool,
    volume: Mutex<f32>,
}

struct Decoder {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub struct AudioPlayer {
    shared: Arc<Shared>,
    stream: Option<cpal::Stream>,
    rate: u32,
    channels: usize,
    filepath: String,
    stream_index: Option<i64>,
    duration_s: f64,
    origin_s: f64,
    speed: f64,
    state: PlayState,
    decoder: Option<Decoder>,
    error: Option<String>,
    /// nome do dispositivo aberto e sinal de falha vindo do callback de erro do cpal
    device: String,
    broken: Arc<AtomicBool>,
}

impl Default for AudioPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioPlayer {
    pub fn new() -> Self {
        let shared = Arc::new(Shared {
            buf: Mutex::new(VecDeque::new()),
            space: Condvar::new(),
            playing: AtomicBool::new(false),
            consumed: AtomicU64::new(0),
            eof: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            volume: Mutex::new(0.8),
        });
        let mut p = Self {
            shared,
            stream: None,
            rate: 48_000,
            channels: 2,
            filepath: String::new(),
            stream_index: None,
            duration_s: 0.0,
            origin_s: 0.0,
            speed: 1.0,
            state: PlayState::Stopped,
            decoder: None,
            error: None,
            device: String::new(),
            broken: Arc::new(AtomicBool::new(false)),
        };
        if let Err(e) = p.open_output() {
            log::warn!(target: "whisperdesk", "Saída de áudio indisponível: {e}");
            p.error = Some(format!("Audio error: {e}"));
        }
        p
    }

    /// Abre (ou reabre) a saída no dispositivo padrão atual. Aceita qualquer formato de amostra que o
    /// driver anuncie (alguns drivers Intel/Realtek misturam em PCM de 32 bits, não em float).
    fn open_output(&mut self) -> anyhow::Result<()> {
        self.stream = None;
        let host = cpal::default_host();
        let dev = host.default_output_device().ok_or_else(|| anyhow::anyhow!("nenhum dispositivo de saída"))?;
        let name = dev.name().unwrap_or_default();
        let cfg = dev.default_output_config()?;
        self.rate = cfg.sample_rate().0;
        let dev_ch = cfg.channels() as usize;
        self.channels = 2;
        let stream_cfg: cpal::StreamConfig = cfg.clone().into();
        let broken = Arc::new(AtomicBool::new(false));
        use cpal::SampleFormat as F;
        let stream = match cfg.sample_format() {
            F::F32 => build::<f32>(&dev, &stream_cfg, &self.shared, dev_ch, &broken)?,
            F::F64 => build::<f64>(&dev, &stream_cfg, &self.shared, dev_ch, &broken)?,
            F::I8 => build::<i8>(&dev, &stream_cfg, &self.shared, dev_ch, &broken)?,
            F::I16 => build::<i16>(&dev, &stream_cfg, &self.shared, dev_ch, &broken)?,
            F::I32 => build::<i32>(&dev, &stream_cfg, &self.shared, dev_ch, &broken)?,
            F::I64 => build::<i64>(&dev, &stream_cfg, &self.shared, dev_ch, &broken)?,
            F::U8 => build::<u8>(&dev, &stream_cfg, &self.shared, dev_ch, &broken)?,
            F::U16 => build::<u16>(&dev, &stream_cfg, &self.shared, dev_ch, &broken)?,
            F::U32 => build::<u32>(&dev, &stream_cfg, &self.shared, dev_ch, &broken)?,
            F::U64 => build::<u64>(&dev, &stream_cfg, &self.shared, dev_ch, &broken)?,
            f => anyhow::bail!("formato de saída não suportado: {f:?}"),
        };
        stream.play()?;
        log::info!(
            target: "whisperdesk",
            "Saída de áudio: {name} · {} Hz · {dev_ch} canais · {:?}",
            self.rate,
            cfg.sample_format()
        );
        self.stream = Some(stream);
        self.device = name;
        self.broken = broken;
        Ok(())
    }

    /// Garante uma saída válida: reabre se o stream falhou (dispositivo removido) ou se o dispositivo
    /// padrão do Windows mudou (fone conectado depois de abrir o app). Retorna true se reabriu.
    fn ensure_output(&mut self, check_default: bool) -> bool {
        let mut need = self.stream.is_none() || self.broken.load(Ordering::Relaxed);
        if !need && check_default {
            let cur = cpal::default_host().default_output_device().and_then(|d| d.name().ok());
            need = cur.is_some_and(|n| n != self.device);
        }
        if !need {
            return false;
        }
        match self.open_output() {
            Ok(()) => true,
            Err(e) => {
                log::warn!(target: "whisperdesk", "Saída de áudio indisponível: {e}");
                self.error = Some(format!("Audio error: {e}"));
                false
            }
        }
    }

    /// Carrega um arquivo de áudio/vídeo para reprodução.
    pub fn load(&mut self, filepath: &str, stream_index: Option<i64>, duration_s: f64) {
        if filepath == self.filepath && self.stream_index == stream_index && self.duration_s > 0.0 {
            return;
        }
        self.stop();
        self.filepath = filepath.to_string();
        self.stream_index = stream_index;
        self.duration_s = duration_s;
        if self.duration_s <= 0.0 {
            if let Ok(info) = media::probe(filepath) {
                self.duration_s = info.duration;
            }
        }
        self.origin_s = 0.0;
    }

    fn restart_decoder(&mut self, start_s: f64) {
        self.decoder = None;
        {
            let mut b = self.shared.buf.lock();
            b.clear();
        }
        self.shared.consumed.store(0, Ordering::Relaxed);
        self.shared.eof.store(false, Ordering::Relaxed);
        self.shared.finished.store(false, Ordering::Relaxed);
        self.origin_s = start_s;
        if self.filepath.is_empty() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let sh = self.shared.clone();
        let src = self.filepath.clone();
        let idx = self.stream_index;
        let spec = PcmSpec { rate: self.rate, channels: self.channels, start_s, tempo: self.speed };
        let cap = (self.rate as f64 * BUF_SECONDS) as usize * self.channels;
        let st = stop.clone();
        let handle = std::thread::Builder::new()
            .name("audio-decoder".into())
            .spawn(move || {
                let mut source = match media::open_pcm(&src, None, idx, spec) {
                    Ok(s) => s,
                    Err(e) => {
                        log::warn!(target: "whisperdesk", "Player: {e}");
                        sh.eof.store(true, Ordering::Relaxed);
                        return;
                    }
                };
                while !st.load(Ordering::Relaxed) {
                    match source.next_block() {
                        Ok(Some(block)) => {
                            let mut off = 0;
                            while off < block.len() && !st.load(Ordering::Relaxed) {
                                let mut b = sh.buf.lock();
                                while b.len() >= cap && !st.load(Ordering::Relaxed) {
                                    sh.space.wait_for(&mut b, std::time::Duration::from_millis(50));
                                }
                                let room = cap.saturating_sub(b.len()).max(1);
                                let take = room.min(block.len() - off);
                                b.extend(&block[off..off + take]);
                                off += take;
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            log::warn!(target: "whisperdesk", "Player: {e}");
                            break;
                        }
                    }
                }
                sh.eof.store(true, Ordering::Relaxed);
            })
            .ok();
        self.decoder = Some(Decoder { stop, handle });
    }

    pub fn play(&mut self) {
        if self.filepath.is_empty() {
            return;
        }
        let pos = self.position();
        if self.ensure_output(true) && self.decoder.is_some() {
            // a taxa do novo dispositivo pode ser outra: recomeça a decodificação no mesmo ponto
            self.restart_decoder(pos);
        }
        let finished = self.shared.finished.load(Ordering::Relaxed);
        if self.decoder.is_none() || finished {
            let start = if self.state == PlayState::Paused && !finished { self.position() } else { 0.0 };
            self.restart_decoder(start);
        }
        self.shared.playing.store(true, Ordering::Relaxed);
        self.state = PlayState::Playing;
    }

    pub fn pause(&mut self) {
        if self.state == PlayState::Playing {
            self.shared.playing.store(false, Ordering::Relaxed);
            self.state = PlayState::Paused;
        }
    }

    pub fn stop(&mut self) {
        self.shared.playing.store(false, Ordering::Relaxed);
        self.decoder = None;
        self.shared.buf.lock().clear();
        self.shared.consumed.store(0, Ordering::Relaxed);
        self.origin_s = 0.0;
        self.state = PlayState::Stopped;
    }

    pub fn seek(&mut self, seconds: f64) {
        let s = seconds.clamp(0.0, self.duration_s.max(0.0));
        if self.filepath.is_empty() {
            return;
        }
        let was_playing = self.state == PlayState::Playing;
        self.restart_decoder(s);
        if self.state == PlayState::Stopped {
            self.state = PlayState::Paused;
        }
        self.shared.playing.store(was_playing, Ordering::Relaxed);
    }

    pub fn toggle_play_pause(&mut self) {
        if self.state == PlayState::Playing {
            self.pause();
        } else {
            self.play();
        }
    }

    pub fn seek_relative(&mut self, delta: f64) {
        let p = (self.position() + delta).clamp(0.0, self.duration_s);
        self.seek(p);
    }

    /// Posição atual em segundos.
    pub fn position(&self) -> f64 {
        if self.state == PlayState::Stopped {
            return 0.0;
        }
        let frames = self.shared.consumed.load(Ordering::Relaxed) as f64;
        (self.origin_s + frames / self.rate as f64 * self.speed).min(self.duration_s.max(0.0))
    }

    pub fn duration(&self) -> f64 {
        self.duration_s
    }

    /// Estado atual; detecta o fim da mídia (vira "stopped", como o QMediaPlayer).
    pub fn state(&mut self) -> PlayState {
        if self.state == PlayState::Playing && self.broken.load(Ordering::Relaxed) {
            let pos = self.position();
            if self.ensure_output(false) {
                self.restart_decoder(pos);
                self.shared.playing.store(true, Ordering::Relaxed);
            } else {
                self.pause();
            }
        }
        if self.state == PlayState::Playing && self.shared.finished.load(Ordering::Relaxed) {
            self.shared.playing.store(false, Ordering::Relaxed);
            self.decoder = None;
            self.state = PlayState::Stopped;
        }
        self.state
    }

    pub fn is_playing(&mut self) -> bool {
        self.state() == PlayState::Playing
    }

    /// Velocidade de reprodução (0.25x–3x).
    pub fn set_rate(&mut self, rate: f64) {
        let r = rate.clamp(0.25, 3.0);
        if (r - self.speed).abs() < 1e-9 {
            return;
        }
        let pos = self.position();
        self.speed = r;
        if self.decoder.is_some() {
            let playing = self.state == PlayState::Playing;
            self.restart_decoder(pos);
            self.shared.playing.store(playing, Ordering::Relaxed);
        }
    }

    pub fn rate(&self) -> f64 {
        self.speed
    }

    pub fn filepath(&self) -> &str {
        &self.filepath
    }

    /// Libera o arquivo atual (ex.: origem de um item do histórico ausente).
    pub fn unload(&mut self) {
        self.stop();
        self.filepath.clear();
        self.stream_index = None;
        self.duration_s = 0.0;
    }

    pub fn volume(&self) -> f32 {
        *self.shared.volume.lock()
    }

    pub fn set_volume(&mut self, v: f32) {
        *self.shared.volume.lock() = v.clamp(0.0, 1.0);
    }

    pub fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }
}

fn build<T: cpal::SizedSample + cpal::FromSample<f32> + Send + 'static>(
    dev: &cpal::Device,
    cfg: &cpal::StreamConfig,
    sh: &Arc<Shared>,
    dev_ch: usize,
    broken: &Arc<AtomicBool>,
) -> anyhow::Result<cpal::Stream> {
    let sh = sh.clone();
    let br = broken.clone();
    Ok(dev.build_output_stream(
        cfg,
        move |out: &mut [T], _| fill(&sh, out, dev_ch, |v| T::from_sample(v.clamp(-1.0, 1.0))),
        move |e| {
            log::warn!(target: "whisperdesk", "cpal: {e}");
            br.store(true, Ordering::Relaxed);
        },
        None,
    )?)
}

fn fill<T: Copy>(sh: &Shared, out: &mut [T], dev_ch: usize, conv: impl Fn(f32) -> T) {
    let silent = conv(0.0);
    if !sh.playing.load(Ordering::Relaxed) {
        out.fill(silent);
        return;
    }
    let vol = *sh.volume.lock();
    let frames = out.len() / dev_ch.max(1);
    let mut b = sh.buf.lock();
    let mut used = 0u64;
    for f in 0..frames {
        if b.len() < 2 {
            for c in 0..dev_ch {
                out[f * dev_ch + c] = silent;
            }
            continue;
        }
        let l = b.pop_front().unwrap() * vol;
        let r = b.pop_front().unwrap() * vol;
        used += 1;
        for c in 0..dev_ch {
            out[f * dev_ch + c] = conv(match (dev_ch, c) {
                (1, _) => 0.5 * (l + r),
                (_, 0) => l,
                (_, 1) => r,
                _ => 0.0,
            });
        }
    }
    let empty = b.is_empty();
    drop(b);
    sh.space.notify_all();
    sh.consumed.fetch_add(used, Ordering::Relaxed);
    if empty && sh.eof.load(Ordering::Relaxed) {
        sh.finished.store(true, Ordering::Relaxed);
    }
}
