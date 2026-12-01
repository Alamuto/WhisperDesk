//! Sessão ao vivo: captura do microfone na GUI + transcrição num processo separado (`--live`).
//! A GUI é dona do áudio: grava o WAV da sessão (para o player e o histórico) e envia blocos int16
//! 16 kHz mono ao processo. Parar = enviar EOF + STOP; o processo fecha a última fala, marca o job
//! como DONE e responde "done".
//!
//! Fonte (`live_source`): só o microfone, microfone + áudio do computador (loopback WASAPI da saída
//! padrão, somado ao microfone) ou só o áudio do computador. O loopback não entrega nada enquanto
//! nada toca, então quem marca o tempo é o microfone ou, sem microfone, o relógio.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::time::Instant;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::{unbounded, Receiver};
use gpui::{canvas, div, fill, point, prelude::*, px, size, AnyElement, Bounds};
use serde_json::{json, Map, Value};

use super::anim::Ui;
use super::controllers::{spawn_worker, WorkerProc};
use super::main_window::MainWindow;
use super::theme::{alpha, t};
use super::widgets::*;
use crate::pipeline::live_worker::{new_recording_path, FRAME_EOF, FRAME_STOP};
use crate::pipeline::service;
use crate::utils::i18n::tr;

const SR: u32 = 16000;
/// tempo para o processo fechar a última fala
const STOP_GRACE_S: f64 = 25.0;
/// sem nenhuma amostra acima disto = microfone mudo/bloqueado
const NO_SIGNAL_S: f64 = 4.0;
const SILENT_PEAK: f32 = 0.0008;
/// áudio do computador guardado à espera do microfone; acima disto (deriva entre os relógios) o mais
/// antigo é descartado
const SYS_MAX_LAG: usize = SR as usize / 2;
/// só o áudio do computador: folga para os blocos do loopback chegarem antes de completar com silêncio
const SYS_ONLY_LATENCY: f64 = 0.15;

/// De onde vem o áudio do ao vivo (`live_source` na configuração).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Mic,
    MicAndSystem,
    System,
}

impl Source {
    pub const ALL: [Source; 3] = [Source::Mic, Source::MicAndSystem, Source::System];

    pub fn key(self) -> &'static str {
        match self {
            Source::Mic => "mic",
            Source::MicAndSystem => "mix",
            Source::System => "system",
        }
    }

    pub fn from_key(k: &str) -> Self {
        Self::ALL.into_iter().find(|s| s.key() == k).unwrap_or(Source::Mic)
    }

    pub fn configured() -> Self {
        Self::from_key(&crate::config::get_str("live_source").unwrap_or_default())
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Source::Mic => "live_src_mic",
            Source::MicAndSystem => "live_src_mix",
            Source::System => "live_src_system",
        }
    }

    pub fn uses_mic(self) -> bool {
        self != Source::System
    }

    pub fn uses_system(self) -> bool {
        self != Source::Mic
    }
}

/// Nome da saída de áudio padrão (o que o loopback grava); None = nenhuma.
pub fn system_device_name() -> Option<String> {
    cpal::default_host().default_output_device().map(|d| d.name().unwrap_or_else(|_| tr("live_src_system")))
}

pub fn input_device_names() -> Vec<String> {
    let host = cpal::default_host();
    host.input_devices().map(|it| it.filter_map(|d| d.name().ok()).collect()).unwrap_or_default()
}

fn find_device(key: Option<&str>) -> Option<cpal::Device> {
    let host = cpal::default_host();
    if let Some(k) = key.filter(|k| !k.is_empty()) {
        if let Ok(mut it) = host.input_devices() {
            if let Some(d) = it.find(|d| d.name().map(|n| n == k).unwrap_or(false)) {
                return Some(d);
            }
        }
    }
    host.default_input_device().or_else(|| host.input_devices().ok().and_then(|mut i| i.next()))
}

/// Nome do dispositivo que será usado para `key` (None = nenhum microfone).
pub fn device_name(key: Option<&str>) -> Option<String> {
    find_device(key).map(|d| d.name().unwrap_or_else(|_| tr("mic_default")))
}

pub enum LiveOut {
    Event(String, Value),
    Level(f32),
    /// (job_id, done|failed|cancelled, payload)
    Finished(String, String, Value),
    NoSignal,
}

/// Um dispositivo capturado, já em mono; `take` devolve o que chegou, reamostrado para 16 kHz.
struct Capture {
    _stream: cpal::Stream,
    rx: Receiver<Vec<f32>>,
    rs: Resampler,
}

impl Capture {
    /// `loopback`: grava o que a saída `device` está tocando (WASAPI liga o loopback sozinho quando se
    /// abre captura num dispositivo de saída).
    fn open(device: &cpal::Device, loopback: bool) -> anyhow::Result<Self> {
        let config = if loopback { device.default_output_config()? } else { device.default_input_config()? };
        let fmt = config.sample_format();
        let channels = config.channels().max(1) as usize;
        let rate = config.sample_rate().0;
        let (tx, rx) = unbounded::<Vec<f32>>();
        let what = if loopback { "áudio do computador" } else { "microfone" };
        let err_fn = move |e| log::warn!("Erro na captura do {what}: {e}");
        let stream_cfg: cpal::StreamConfig = config.into();
        fn mono<T: Copy>(data: &[T], ch: usize, conv: impl Fn(T) -> f32) -> Vec<f32> {
            if ch <= 1 {
                return data.iter().map(|&x| conv(x)).collect();
            }
            data.chunks_exact(ch).map(|f| f.iter().map(|&x| conv(x)).sum::<f32>() / ch as f32).collect()
        }
        let stream = match fmt {
            cpal::SampleFormat::F32 => {
                device.build_input_stream(&stream_cfg, move |d: &[f32], _| { let _ = tx.send(mono(d, channels, |x| x)); }, err_fn, None)?
            }
            cpal::SampleFormat::I16 => device.build_input_stream(
                &stream_cfg,
                move |d: &[i16], _| {
                    let _ = tx.send(mono(d, channels, |x| x as f32 / 32768.0));
                },
                err_fn,
                None,
            )?,
            cpal::SampleFormat::I32 => device.build_input_stream(
                &stream_cfg,
                move |d: &[i32], _| {
                    let _ = tx.send(mono(d, channels, |x| x as f32 / 2147483648.0));
                },
                err_fn,
                None,
            )?,
            cpal::SampleFormat::U16 => device.build_input_stream(
                &stream_cfg,
                move |d: &[u16], _| {
                    let _ = tx.send(mono(d, channels, |x| (x as f32 - 32768.0) / 32768.0));
                },
                err_fn,
                None,
            )?,
            cpal::SampleFormat::U8 => device.build_input_stream(
                &stream_cfg,
                move |d: &[u8], _| {
                    let _ = tx.send(mono(d, channels, |x| (x as f32 - 128.0) / 128.0));
                },
                err_fn,
                None,
            )?,
            other => anyhow::bail!("Formato de amostra não suportado: {other:?}"),
        };
        stream.play()?;
        log::info!("Ao vivo ({what}): {}, {rate} Hz × {channels} canais ({fmt:?})", device.name().unwrap_or_default());
        Ok(Self { _stream: stream, rx, rs: Resampler::new(rate) })
    }

    fn take(&mut self) -> Vec<f32> {
        let mut buf: Vec<f32> = Vec::new();
        while let Ok(b) = self.rx.try_recv() {
            buf.extend(b);
        }
        self.rs.run(buf)
    }
}

/// Reamostragem linear para 16 kHz, com estado entre blocos.
struct Resampler {
    rate: u32,
    pos: f64,
    prev: Option<f32>,
}

impl Resampler {
    fn new(rate: u32) -> Self {
        Self { rate, pos: 0.0, prev: None }
    }

    fn run(&mut self, x: Vec<f32>) -> Vec<f32> {
        if self.rate == SR || x.is_empty() {
            return x;
        }
        let mut src = Vec::with_capacity(x.len() + 1);
        if let Some(p) = self.prev {
            src.push(p);
        }
        src.extend_from_slice(&x);
        let step = self.rate as f64 / SR as f64;
        let last = (src.len() - 1) as f64;
        let mut out = Vec::new();
        let mut pos = self.pos;
        while pos < last {
            let i = pos.floor() as usize;
            let f = (pos - i as f64) as f32;
            out.push(src[i] * (1.0 - f) + src[i + 1] * f);
            pos += step;
        }
        self.pos = pos - last;
        self.prev = src.last().copied();
        out
    }
}

/// Soma o microfone com o áudio do computador guardado em `sys` (o que faltar vira silêncio). Se a soma
/// passar do limite, o bloco inteiro é atenuado em vez de cortar os picos.
fn mix_into(mic: &[f32], sys: &mut VecDeque<f32>) -> Vec<f32> {
    let mut out: Vec<f32> = mic.iter().map(|&m| m + sys.pop_front().unwrap_or(0.0)).collect();
    let peak = out.iter().fold(0.0f32, |p, v| p.max(v.abs()));
    if peak > 1.0 {
        let g = 1.0 / peak;
        out.iter_mut().for_each(|v| *v *= g);
    }
    out
}

/// Limita o atraso do áudio do computador em relação a quem marca o tempo.
fn trim_lag(sys: &mut VecDeque<f32>, max: usize) {
    if sys.len() > max {
        let extra = sys.len() - max;
        sys.drain(..extra);
    }
}

/// Só o áudio do computador: quantas amostras faltam para o relógio, descontada a folga.
fn due_samples(elapsed_s: f64, written: i64) -> usize {
    let target = ((elapsed_s - SYS_ONLY_LATENCY).max(0.0) * SR as f64).round() as i64;
    (target - written).max(0) as usize
}

#[derive(Default)]
pub struct LiveSession {
    proc: Option<WorkerProc>,
    mic: Option<Capture>,
    sys: Option<Capture>,
    sys_buf: VecDeque<f32>,
    /// início da captura (só o áudio do computador anda pelo relógio)
    started: Option<Instant>,
    source: Option<Source>,
    wav: Option<hound::WavWriter<BufWriter<File>>>,
    pub wav_path: String,
    pub job_id: Option<String>,
    samples: i64,
    peak: f32,
    stop_at: Option<Instant>,
    terminal: Option<(String, Value)>,
    warned_silent: bool,
    last_flush: Option<Instant>,
}

impl LiveSession {
    pub fn is_running(&self) -> bool {
        self.proc.is_some()
    }

    pub fn is_stopping(&self) -> bool {
        self.stop_at.is_some()
    }

    pub fn elapsed(&self) -> f64 {
        self.samples as f64 / SR as f64
    }

    pub fn start(&mut self, cfg: &Map<String, Value>, device_key: Option<&str>, source: Source, prefix: &str) -> anyhow::Result<String> {
        if self.proc.is_some() {
            anyhow::bail!("Sessão ao vivo já em andamento.");
        }
        // os dispositivos abrem antes do job existir: uma falha aqui não deixa nada para trás
        let mic = if source.uses_mic() {
            let device = find_device(device_key).ok_or_else(|| anyhow::anyhow!("Nenhum microfone encontrado."))?;
            Some(Capture::open(&device, false)?)
        } else {
            None
        };
        let sys = if source.uses_system() {
            let out = cpal::default_host()
                .default_output_device()
                .ok_or_else(|| anyhow::anyhow!("Nenhuma saída de áudio encontrada."))?;
            Some(Capture::open(&out, true)?)
        } else {
            None
        };
        let path = new_recording_path(prefix);
        self.wav_path = path.to_string_lossy().to_string();
        let spec = hound::WavSpec { channels: 1, sample_rate: SR, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        self.wav = Some(hound::WavWriter::create(&path, spec)?);
        let jid = service::create_live_job(&self.wav_path, cfg)?;
        self.job_id = Some(jid.clone());
        self.samples = 0;
        self.peak = 0.0;
        self.warned_silent = false;
        self.terminal = None;
        self.stop_at = None;
        self.last_flush = Some(Instant::now());
        self.proc = Some(spawn_worker("--live", &jid)?);
        self.mic = mic;
        self.sys = sys;
        self.sys_buf.clear();
        self.started = Some(Instant::now());
        self.source = Some(source);
        Ok(jid)
    }

    fn send_frame(&mut self, bytes: &[u8]) {
        if let Some(p) = self.proc.as_mut() {
            if let Some(s) = p.stdin.as_mut() {
                let _ = s.write_all(&(bytes.len() as u32).to_le_bytes());
                let _ = s.write_all(bytes);
                let _ = s.flush();
            }
        }
    }

    fn send_ctl(&mut self, code: u32) {
        if let Some(p) = self.proc.as_mut() {
            if let Some(s) = p.stdin.as_mut() {
                let _ = s.write_all(&code.to_le_bytes());
                let _ = s.flush();
            }
        }
    }

    fn capturing(&self) -> bool {
        self.mic.is_some() || self.sys.is_some()
    }

    /// O próximo bloco de 16 kHz: o microfone (somado ao áudio do computador, se for o caso) ou, sem
    /// microfone, o áudio do computador completado com silêncio até o relógio.
    fn next_block(&mut self) -> Vec<f32> {
        if let Some(s) = self.sys.as_mut() {
            let x = s.take();
            self.sys_buf.extend(x);
        }
        match self.mic.as_mut() {
            Some(m) => {
                let x = m.take();
                if self.sys.is_none() {
                    return x;
                }
                trim_lag(&mut self.sys_buf, SYS_MAX_LAG + x.len());
                mix_into(&x, &mut self.sys_buf)
            }
            None => {
                let elapsed = self.started.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0);
                let n = due_samples(elapsed, self.samples);
                trim_lag(&mut self.sys_buf, SYS_MAX_LAG + n);
                (0..n).map(|_| self.sys_buf.pop_front().unwrap_or(0.0)).collect()
            }
        }
    }

    fn on_audio(&mut self, out: &mut Vec<LiveOut>) {
        if !self.capturing() {
            return;
        }
        let x: Vec<f32> = self.next_block().into_iter().map(|v| v.clamp(-1.0, 1.0)).collect();
        if x.is_empty() {
            return;
        }
        let pcm: Vec<i16> = x.iter().map(|v| (v * 32767.0) as i16).collect();
        if let Some(w) = self.wav.as_mut() {
            for s in &pcm {
                if w.write_sample(*s).is_err() {
                    break;
                }
            }
        }
        self.samples += pcm.len() as i64;
        let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
        self.send_frame(&bytes);
        let peak = x.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        self.peak = self.peak.max(peak);
        let rms = (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt();
        let db = 20.0 * rms.max(1e-5).log10();
        out.push(LiveOut::Level(((db + 50.0) / 44.0).clamp(0.0, 1.0)));
        if self.last_flush.map(|t| t.elapsed().as_secs_f64() > 2.0).unwrap_or(true) {
            self.last_flush = Some(Instant::now());
            if let Some(w) = self.wav.as_mut() {
                let _ = w.flush();
            }
        }
        // só o áudio do computador: silêncio é normal enquanto nada toca
        let mic = self.source.is_some_and(|s| s.uses_mic());
        if mic && !self.warned_silent && self.elapsed() > NO_SIGNAL_S && self.peak < SILENT_PEAK {
            self.warned_silent = true;
            out.push(LiveOut::NoSignal);
        }
    }

    fn close_capture(&mut self, out: &mut Vec<LiveOut>) {
        if self.capturing() {
            self.on_audio(out); // o que ainda estiver no buffer
            self.drop_capture();
        }
        if let Some(w) = self.wav.take() {
            let _ = w.finalize();
        }
    }

    /// Para a captura; a transcrição termina a última fala e o job vira DONE.
    pub fn stop(&mut self) -> Vec<LiveOut> {
        let mut out = Vec::new();
        if self.proc.is_none() || self.stop_at.is_some() {
            return out;
        }
        self.stop_at = Some(Instant::now());
        self.close_capture(&mut out);
        self.send_ctl(FRAME_EOF);
        self.send_ctl(FRAME_STOP);
        out
    }

    /// Fechamento da janela: para e aguarda (bloqueante, com limite).
    pub fn shutdown(&mut self) {
        if self.proc.is_none() {
            return;
        }
        let _ = self.stop();
        let t0 = Instant::now();
        loop {
            let done = self.proc.as_mut().map(|p| matches!(p.child.try_wait(), Ok(Some(_)))).unwrap_or(true);
            if done {
                break;
            }
            if t0.elapsed().as_secs_f64() > 8.0 {
                if let Some(p) = self.proc.as_mut() {
                    let _ = p.child.kill();
                    let _ = p.child.wait();
                }
                self.force_done(None);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let mut sink = Vec::new();
        self.drain(&mut sink);
        self.cleanup();
    }

    fn drain(&mut self, out: &mut Vec<LiveOut>) {
        let Some(p) = self.proc.as_ref() else { return };
        for _ in 0..300 {
            match p.rx.try_recv() {
                Ok((kind, payload)) => {
                    if kind == "done" || kind == "error" {
                        self.terminal = Some((kind.clone(), payload.clone()));
                    }
                    out.push(LiveOut::Event(kind, payload));
                }
                Err(_) => break,
            }
        }
    }

    pub fn pump(&mut self) -> Vec<LiveOut> {
        let mut out = Vec::new();
        if self.proc.is_none() {
            return out;
        }
        self.on_audio(&mut out);
        self.drain(&mut out);
        let alive = self.proc.as_mut().map(|p| matches!(p.child.try_wait(), Ok(None))).unwrap_or(false);
        if alive {
            if let Some(t0) = self.stop_at {
                if t0.elapsed().as_secs_f64() > STOP_GRACE_S {
                    log::warn!("Processo ao vivo não terminou a tempo; encerrando.");
                    if let Some(p) = self.proc.as_mut() {
                        let _ = p.child.kill();
                        let _ = p.child.wait();
                    }
                    self.force_done(None);
                } else {
                    return out;
                }
            } else {
                if self.terminal.is_some() {
                    self.close_capture(&mut out);
                }
                return out;
            }
        }
        // processo terminou: últimos eventos (a thread leitora pode estar atrasada)
        std::thread::sleep(std::time::Duration::from_millis(30));
        self.drain(&mut out);
        let jid = self.job_id.clone().unwrap_or_default();
        let term = self.terminal.clone();
        let stopping = self.stop_at.is_some();
        self.close_capture(&mut out);
        self.cleanup();
        match term {
            Some((k, p)) if k == "done" => out.push(LiveOut::Finished(jid, "done".into(), p)),
            Some((_, p)) => {
                let code = p.get("code").and_then(|c| c.as_str()).unwrap_or("").to_string();
                let outcome = if stopping && code == "Cancelled" { "cancelled" } else { "failed" };
                out.push(LiveOut::Finished(jid, outcome.into(), p));
            }
            None => {
                self.force_done(Some(&jid));
                if stopping {
                    out.push(LiveOut::Finished(jid, "done".into(), Value::Null));
                } else {
                    out.push(LiveOut::Finished(
                        jid,
                        "failed".into(),
                        json!({"code": "LIVE_CRASH", "message": "processo encerrado"}),
                    ));
                }
            }
        }
        out
    }

    /// O áudio está salvo no WAV: o que já foi transcrito vira um job concluído.
    fn force_done(&mut self, jid: Option<&str>) {
        let Some(jid) = jid.map(|s| s.to_string()).or_else(|| self.job_id.clone()) else { return };
        let j = service::journal();
        if let Ok(Some(row)) = j.job(&jid) {
            if row.state != "DONE" {
                let fields = vec![
                    ("total_samples", rusqlite::types::Value::Integer(self.samples)),
                    ("media_duration", rusqlite::types::Value::Real(self.samples as f64 / SR as f64)),
                ];
                if let Err(e) = j.set_state(&jid, "DONE", None, &fields) {
                    log::error!("Falha ao concluir a sessão ao vivo: {e}");
                }
            }
        }
    }

    fn cleanup(&mut self) {
        self.proc = None;
        self.stop_at = None;
        self.drop_capture();
    }

    fn drop_capture(&mut self) {
        self.mic = None;
        self.sys = None;
        self.sys_buf.clear();
    }
}

/// Sessão sem nenhuma fala: remove o job e a gravação.
pub fn discard_empty(job_id: &str, wav_path: &str) -> bool {
    if !service::load_segments(job_id).is_empty() {
        return false;
    }
    if service::delete_job(job_id).is_err() {
        return false;
    }
    if !wav_path.is_empty() && std::path::Path::new(wav_path).is_file() {
        let _ = std::fs::remove_file(wav_path);
    }
    true
}

// ====================================================================== painel
const BARS: usize = 28;

/// Barras finas que acompanham o nível do microfone: sobem rápido, descem devagar.
pub struct LevelMeter {
    hist: [f32; BARS],
    target: f32,
    value: f32,
    running: bool,
    last_tick: Option<Instant>,
}

impl Default for LevelMeter {
    fn default() -> Self {
        Self { hist: [0.0; BARS], target: 0.0, value: 0.0, running: false, last_tick: None }
    }
}

impl LevelMeter {
    pub fn set_level(&mut self, v: f32) {
        self.target = self.target.max(v);
    }
    pub fn start(&mut self) {
        self.hist = [0.0; BARS];
        self.running = true;
        self.last_tick = Some(Instant::now());
    }
    pub fn stop(&mut self) {
        self.running = false;
        self.hist = [0.0; BARS];
    }
    fn tick(&mut self) {
        let Some(t0) = self.last_tick else { return };
        if !self.running {
            return;
        }
        let n = (t0.elapsed().as_millis() / 40).min(BARS as u128) as usize;
        for _ in 0..n {
            let a = if self.target > self.value { 0.55 } else { 0.18 };
            self.value += (self.target - self.value) * a;
            self.target *= 0.6;
            self.hist.rotate_left(1);
            self.hist[BARS - 1] = self.value;
        }
        if n > 0 {
            self.last_tick = Some(Instant::now());
        }
    }
}

pub struct LivePanel {
    pub meter: LevelMeter,
    pub status: String,
    pub stopping: bool,
    pub active: bool,
}

impl Default for LivePanel {
    fn default() -> Self {
        Self { meter: LevelMeter::default(), status: String::new(), stopping: false, active: false }
    }
}

impl LivePanel {
    pub fn start(&mut self) {
        self.stopping = false;
        self.active = true;
        self.status = tr("live_starting");
        self.meter.start();
    }
    pub fn set_stopping(&mut self) {
        self.stopping = true;
        self.meter.stop();
    }
    pub fn stop(&mut self) {
        self.active = false;
        self.meter.stop();
    }
}

fn fmt_clock(s: f64) -> String {
    let s = s.max(0.0) as i64;
    let (h, m, sec) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{sec:02}")
    } else {
        format!("{m:02}:{sec:02}")
    }
}

fn meter_el(hist: [f32; BARS]) -> impl IntoElement {
    let th = t();
    let (accent, text3) = (th.accent, th.text3);
    canvas(
        |_, _, _| {},
        move |b: Bounds<gpui::Pixels>, _, window, _| {
            let w = f32::from(b.size.width);
            let h = f32::from(b.size.height);
            let gap = 3.0;
            let bw = ((w - gap * (BARS as f32 - 1.0)) / BARS as f32).max(2.0);
            for (i, v) in hist.iter().enumerate() {
                let bh = ((h - 2.0) * v.min(1.0)).max(3.0);
                let age = (i + 1) as f32 / BARS as f32;
                let c = if *v > 0.04 { alpha(accent, 0.25 + 0.65 * age) } else { alpha(text3, 0.25) };
                let x = i as f32 * (bw + gap);
                let r = Bounds::new(
                    point(b.origin.x + px(x), b.origin.y + px((h - bh) / 2.0)),
                    size(px(bw), px(bh)),
                );
                window.paint_quad(fill(r, c).corner_radii(px(bw / 2.0)));
            }
        },
    )
    .w_full()
    .h(px(22.))
}

/// Cartão que substitui o botão de ação durante a gravação ao vivo.
pub fn render(this: &mut MainWindow, cx: &mut Cx) -> AnyElement {
    let th = t();
    let stopping = this.live_panel.stopping;
    let elapsed = this.live.elapsed();
    this.live_panel.meter.tick();
    if this.live_panel.active {
        this.ui.keep_animating();
    }
    let hist = this.live_panel.meter.hist;
    let ui: &mut Ui = &mut this.ui;
    let dot = pulse_dot(ui, if stopping { th.warning } else { th.danger }, 14.);
    let stop_btn = button(
        cx,
        "live#stop",
        BtnKind::Danger,
        &tr("live_stop"),
        Some(("stop", 14., 1.8)),
        false,
        !stopping,
        "",
        Some(act(|this, w, cx| this.on_live_stop(w, cx))),
    );
    subtle_card()
        .px(px(14.))
        .py(px(12.))
        .gap(px(10.))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(9.))
                .child(dot)
                .child(card_title(if stopping { tr("live_finishing") } else { tr("live_recording") }).flex_1())
                .child(big_number(fmt_clock(elapsed))),
        )
        .child(meter_el(hist))
        .child(
            div()
                .flex()
                .flex_row()
                .items_end()
                .gap(px(8.))
                .child(faint(this.live_panel.status.clone()).flex_1())
                .child(stop_btn),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_keys_round_trip_and_default_to_mic() {
        for s in Source::ALL {
            assert_eq!(Source::from_key(s.key()), s);
        }
        assert_eq!(Source::from_key(""), Source::Mic);
        assert_eq!(Source::from_key("bogus"), Source::Mic);
        assert!(Source::MicAndSystem.uses_mic() && Source::MicAndSystem.uses_system());
        assert!(!Source::System.uses_mic() && !Source::Mic.uses_system());
    }

    #[test]
    fn mix_adds_system_audio_and_pads_with_silence() {
        let mut sys: VecDeque<f32> = [0.1, 0.2].into_iter().collect();
        let out = mix_into(&[0.5, 0.5, 0.5], &mut sys);
        assert_eq!(out, vec![0.6, 0.7, 0.5]);
        assert!(sys.is_empty());
        // o que sobra fica para o próximo bloco
        let mut sys: VecDeque<f32> = [0.1, 0.2, 0.3].into_iter().collect();
        assert_eq!(mix_into(&[0.0], &mut sys), vec![0.1]);
        assert_eq!(sys.len(), 2);
    }

    #[test]
    fn mix_attenuates_the_block_instead_of_clipping() {
        let mut sys: VecDeque<f32> = [0.9, -0.2].into_iter().collect();
        let out = mix_into(&[0.9, 0.4], &mut sys);
        assert!((out[0] - 1.0).abs() < 1e-6);
        // a proporção entre as amostras se mantém
        assert!((out[1] - 0.2 / 1.8).abs() < 1e-6);
    }

    #[test]
    fn lag_drops_the_oldest_system_audio() {
        let mut sys: VecDeque<f32> = (0..10).map(|i| i as f32).collect();
        trim_lag(&mut sys, 4);
        assert_eq!(sys.iter().copied().collect::<Vec<_>>(), vec![6.0, 7.0, 8.0, 9.0]);
        trim_lag(&mut sys, 8);
        assert_eq!(sys.len(), 4);
    }

    #[test]
    fn system_only_follows_the_clock() {
        assert_eq!(due_samples(0.1, 0), 0);
        assert_eq!(due_samples(1.15, 0), SR as usize);
        assert_eq!(due_samples(1.15, 8000), 8000);
        assert_eq!(due_samples(1.15, 20000), 0);
    }

    /// Abre o loopback da saída padrão de verdade (precisa de uma placa de som).
    #[test]
    #[ignore]
    fn loopback_opens_on_the_default_output() {
        let out = cpal::default_host().default_output_device().expect("sem saída de áudio");
        let mut c = Capture::open(&out, true).expect("loopback");
        std::thread::sleep(std::time::Duration::from_millis(600));
        let n = c.take().len();
        // sem nada tocando o WASAPI não entrega pacotes; tocando, ~0,6 s a 16 kHz
        assert!(n <= 16000, "{n}");
        eprintln!("loopback: {n} amostras em 0,6 s");
    }

    #[test]
    fn resampler_keeps_the_rate_across_blocks() {
        let mut r = Resampler::new(48000);
        let n: usize = (0..100).map(|_| r.run(vec![0.25; 480]).len()).sum();
        // 1 s a 48 kHz ≈ 16000 amostras (a última pode ficar para o próximo bloco)
        assert!((15990..=16000).contains(&n), "{n}");
        assert_eq!(Resampler::new(16000).run(vec![0.1; 7]).len(), 7);
    }
}
