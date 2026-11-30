//! Transcrição ao vivo do microfone, num processo separado (`--live <job_id>`).
//!
//! A GUI captura o áudio (16 kHz mono), grava o WAV da sessão e envia blocos int16 pelo stdin
//! (quadros `u32 LE tamanho` + bytes; tamanho 0 = fim do áudio, 0xFFFF_FFFF = parar).
//! Aqui, um detector de voz por energia (com piso de ruído adaptativo) separa falas:
//! - durante a fala, a cada ~1 s sai um texto provisório (beam 1, sem timestamps);
//! - ao fim da fala (~0,7 s de silêncio) ou a cada 15 s, o trecho é transcrito com a qualidade
//!   configurada, com timestamps por palavra, e gravado no journal como um chunk.

use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossbeam_channel::{Receiver, RecvTimeoutError};
use rusqlite::types::Value as SqlValue;
use serde_json::{json, Map, Value};

use super::hallucination::{clean_segments, norm};
use super::journal::{ChunkMeta, Journal};
use super::models;
use super::planner::SR;
use super::segmenter::resegment;
use super::types::WorkSegment;
use super::whisper::TranscribeOptions;
use super::worker::{owned_segments, Emit, Engine};

pub const FRAME: i64 = 480; // 30 ms
pub const START_FRAMES: u32 = 3;
pub const END_SILENCE_MS: i64 = 700;
pub const LONG_SILENCE_MS: i64 = 1500;
pub const MIN_CONTEXT_S: f64 = 2.5;
pub const PREROLL_S: f64 = 0.35;
pub const MAX_UTTER_S: f64 = 15.0;
pub const PARTIAL_EVERY_S: f64 = 1.0;
pub const MIN_PARTIAL_S: f64 = 0.6;
pub const MIN_FINAL_S: f64 = 0.35;
pub const ABS_MIN_RMS: f64 = 0.006;

pub const FRAME_EOF: u32 = 0;
pub const FRAME_STOP: u32 = 0xFFFF_FFFF;

/// Detector de fala por energia com piso de ruído adaptativo.
pub struct VoiceGate {
    pub noise: f64,
    pub run: u32,
}

impl Default for VoiceGate {
    fn default() -> Self {
        Self { noise: 0.004, run: 0 }
    }
}

impl VoiceGate {
    pub fn threshold(&self) -> f64 {
        (self.noise * 3.2).max(ABS_MIN_RMS)
    }

    pub fn frame(&mut self, x: &[f32]) -> (bool, f64) {
        let ms = x.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / x.len().max(1) as f64;
        let rms = (ms + 1e-12).sqrt();
        let speech = rms > self.threshold();
        if !speech {
            // o piso desce rápido e sobe devagar (ruído de fundo, não a voz)
            let a = if rms < self.noise { 0.10 } else { 0.004 };
            self.noise = (1.0 - a) * self.noise + a * rms;
        }
        (speech, rms)
    }
}

/// Descarta falas de até 3 palavras com confiança baixa e o eco do texto anterior (prompt).
pub fn live_filter(segments: Vec<WorkSegment>, prompt: Option<&str>) -> Vec<WorkSegment> {
    let t = norm(prompt.unwrap_or(""));
    let tc: Vec<char> = t.chars().collect();
    let tail: String = tc[tc.len().saturating_sub(120)..].iter().collect();
    segments
        .into_iter()
        .filter(|s| {
            let probs: Vec<f64> = s.words.iter().map(|w| w.prob).collect();
            let key = norm(&s.text);
            if s.words.len() <= 3 && !probs.is_empty() && probs.iter().sum::<f64>() / (probs.len() as f64) < 0.5 {
                return false;
            }
            if !tail.is_empty() && key.chars().count() >= 6 && tail.contains(&key) {
                return false;
            }
            true
        })
        .collect()
}

enum Msg {
    Audio(Vec<u8>),
    Eof,
}

/// Ponto de entrada do processo (`--live <job_id>`).
pub fn main_live(job_id: &str) -> i32 {
    crate::runtime::prepare();
    let short: String = job_id.chars().take(17).collect();
    crate::logging::init_file(&crate::paths::logs_dir().join(format!("live-{short}.log")));
    let emit = super::worker::stdout_emitter();
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = crossbeam_channel::unbounded::<Msg>();
    {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut hdr = [0u8; 4];
            loop {
                if stdin.read_exact(&mut hdr).is_err() {
                    stop.store(true, Ordering::Relaxed);
                    let _ = tx.send(Msg::Eof);
                    break;
                }
                let n = u32::from_le_bytes(hdr);
                if n == FRAME_STOP {
                    stop.store(true, Ordering::Relaxed);
                    continue;
                }
                if n == FRAME_EOF {
                    let _ = tx.send(Msg::Eof);
                    continue;
                }
                let mut buf = vec![0u8; n as usize];
                if stdin.read_exact(&mut buf).is_err() {
                    stop.store(true, Ordering::Relaxed);
                    let _ = tx.send(Msg::Eof);
                    break;
                }
                let _ = tx.send(Msg::Audio(buf));
            }
        });
    }
    let j = match Journal::open(&crate::paths::journal_path()) {
        Ok(j) => j,
        Err(e) => {
            emit("error", json!({"code": "JOURNAL", "message": e.to_string()}));
            return 1;
        }
    };
    let r = LiveSession::new(&j, job_id, crate::paths::models_dir(), emit.clone(), rx, stop).and_then(|mut s| s.run());
    if let Err(e) = r {
        log::error!("Falha na sessão ao vivo:\n{e:?}");
        let _ = finish(&j, job_id, None);
        emit("error", json!({"code": "RuntimeError", "message": e.to_string()}));
    }
    0
}

fn finish(j: &Journal, job_id: &str, total_samples: Option<i64>) -> Result<()> {
    let fields: Vec<(&str, SqlValue)> = match total_samples {
        Some(t) => vec![("total_samples", SqlValue::Integer(t)), ("media_duration", SqlValue::Real(t as f64 / SR as f64))],
        None => vec![],
    };
    j.set_state(job_id, "DONE", None, &fields)
}

struct LiveSession<'a> {
    j: &'a Journal,
    job_id: String,
    models_dir: PathBuf,
    emit: Emit,
    rx: Receiver<Msg>,
    stop: Arc<AtomicBool>,
    cfg: Map<String, Value>,
    language: Option<String>,
    task: String,
    gate: VoiceGate,
    base: i64,
    buf: Vec<f32>,
    total: i64,
    pos: i64,
    utt_start: Option<i64>,
    silence: i64,
    rms: Vec<(i64, f64)>,
    last_partial: Instant,
    partial_every: f64,
    chunk_idx: i64,
    prompt: Option<String>,
    engine: Option<Engine>,
    got_eof: bool,
}

impl<'a> LiveSession<'a> {
    fn new(j: &'a Journal, job_id: &str, models_dir: PathBuf, emit: Emit, rx: Receiver<Msg>, stop: Arc<AtomicBool>) -> Result<Self> {
        let job = j.job(job_id)?.ok_or_else(|| anyhow::anyhow!("job {job_id} não encontrado"))?;
        let cfg = job.config();
        Ok(Self {
            j,
            job_id: job_id.to_string(),
            models_dir,
            emit,
            rx,
            stop,
            language: cfg.get("language").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(String::from),
            task: cfg.get("task").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or("transcribe").to_string(),
            cfg,
            gate: VoiceGate::default(),
            base: 0,
            buf: Vec::new(),
            total: 0,
            pos: 0,
            utt_start: None,
            silence: 0,
            rms: Vec::new(),
            last_partial: Instant::now(),
            partial_every: PARTIAL_EVERY_S,
            chunk_idx: 0,
            prompt: None,
            engine: None,
            got_eof: false,
        })
    }

    fn beam(&self) -> usize {
        self.cfg.get("beam_size").and_then(|v| v.as_i64()).filter(|&b| b > 0).unwrap_or(5).max(1) as usize
    }

    fn run(&mut self) -> Result<()> {
        (self.emit)("state", json!("LOADING_MODEL"));
        let size = self.cfg.get("model_size").and_then(|v| v.as_str()).unwrap_or("large-v3-turbo").to_string();
        let emit = self.emit.clone();
        let path = models::ensure_model(&size, &self.models_dir, |d, t| emit("download_progress", json!({"done": d, "total": t})), Some(&self.stop))?;
        let mut cfg = self.cfg.clone();
        cfg.insert("vad_filter".into(), json!(false));
        let prefer_gpu = self.cfg.get("device").and_then(|v| v.as_str()) == Some("cuda");
        self.engine = Some(Engine::new(path, &size, &cfg, prefer_gpu, self.emit.clone()));
        // aquece (CUDA/cuDNN)
        let warm = vec![0f32; (SR / 2) as usize];
        let wo = TranscribeOptions {
            language: Some("en".into()),
            beam_size: 1,
            without_timestamps: true,
            ..Default::default()
        };
        self.engine.as_mut().unwrap().call(|m| m.transcribe_sequential(&warm, &wo, &mut |_| Ok(())))?;
        (self.emit)("state", json!("LIVE"));
        let r: Result<()> = (|| {
            loop {
                self.pull(Duration::from_millis(100));
                self.process()?;
                if self.stop.load(Ordering::Relaxed) {
                    self.drain_until_eof();
                    self.process()?;
                    if let Some(u) = self.utt_start {
                        if (self.total - u) as f64 >= MIN_FINAL_S * SR as f64 {
                            self.finalize(self.total)?;
                        }
                    }
                    break;
                }
                if self.utt_start.is_some() && self.rx.is_empty() {
                    self.maybe_partial()?;
                }
            }
            Ok(())
        })();
        if let Some(mut e) = self.engine.take() {
            e.close();
        }
        r?;
        finish(self.j, &self.job_id, Some(self.total))?;
        let st = self.j.stats(&self.job_id);
        (self.emit)(
            "done",
            json!({"language": self.language, "audio_s": st.audio_s, "elapsed_s": st.elapsed_s, "segments": st.segments, "words": st.words}),
        );
        Ok(())
    }

    fn push(&mut self, bytes: &[u8]) {
        let n = bytes.len() / 2;
        self.buf.reserve(n);
        for c in bytes.chunks_exact(2) {
            self.buf.push(i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0);
        }
        self.total += n as i64;
    }

    fn pull(&mut self, timeout: Duration) {
        match self.rx.recv_timeout(timeout) {
            Ok(Msg::Audio(b)) => self.push(&b),
            Ok(Msg::Eof) => {
                self.got_eof = true;
                return;
            }
            Err(RecvTimeoutError::Timeout) => return,
            Err(RecvTimeoutError::Disconnected) => {
                self.got_eof = true;
                return;
            }
        }
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Audio(b) => self.push(&b),
                Msg::Eof => {
                    self.got_eof = true;
                    break;
                }
            }
        }
    }

    fn drain_until_eof(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !self.got_eof && Instant::now() < deadline {
            self.pull(Duration::from_millis(200));
        }
    }

    fn process(&mut self) -> Result<()> {
        let sr = SR as f64;
        while self.pos + FRAME <= self.total {
            let a = (self.pos - self.base) as usize;
            let (speech, rms) = self.gate.frame(&self.buf[a..a + FRAME as usize]);
            self.pos += FRAME;
            let Some(us) = self.utt_start else {
                self.gate.run = if speech { self.gate.run + 1 } else { 0 };
                if self.gate.run >= START_FRAMES {
                    let start = self.pos - START_FRAMES as i64 * FRAME - (PREROLL_S * sr) as i64;
                    self.utt_start = Some(self.base.max(start));
                    self.silence = 0;
                    self.rms.clear();
                    self.last_partial = Instant::now();
                    self.gate.run = 0;
                }
                continue;
            };
            self.rms.push((self.pos, rms));
            self.silence = if speech { 0 } else { self.silence + 1 };
            let quiet_ms = self.silence * FRAME * 1000 / SR;
            let long_enough = (self.pos - us) as f64 >= MIN_CONTEXT_S * sr;
            if quiet_ms >= LONG_SILENCE_MS || (long_enough && quiet_ms >= END_SILENCE_MS) {
                let end = self.pos - self.silence * FRAME + (0.2 * sr) as i64;
                self.finalize(end.min(self.pos))?;
            } else if (self.pos - us) as f64 >= MAX_UTTER_S * sr {
                let cut = self.quiet_cut();
                self.finalize(cut)?;
            }
        }
        if self.utt_start.is_none() {
            let keep = ((PREROLL_S * sr) as i64 + FRAME * START_FRAMES as i64) as usize;
            if self.buf.len() > keep * 4 {
                let drop = self.buf.len() - keep;
                self.buf.drain(..drop);
                self.base += drop as i64;
            }
        }
        Ok(())
    }

    /// Corte de fala longa: o ponto mais silencioso dos últimos 3 s.
    fn quiet_cut(&self) -> i64 {
        let lo = self.pos - 3 * SR;
        let mut best: Option<(i64, f64)> = None;
        for &(p, r) in self.rms.iter().filter(|(p, _)| *p >= lo) {
            if best.map(|b| r < b.1).unwrap_or(true) {
                best = Some((p, r));
            }
        }
        best.map(|b| b.0).unwrap_or(self.pos)
    }

    fn slice(&self, a: i64, b: i64) -> Vec<f32> {
        let s = (a - self.base).max(0) as usize;
        let e = ((b - self.base).max(0) as usize).min(self.buf.len());
        if s >= e {
            return Vec::new();
        }
        self.buf[s..e].to_vec()
    }

    fn maybe_partial(&mut self) -> Result<()> {
        if self.last_partial.elapsed().as_secs_f64() < self.partial_every {
            return Ok(());
        }
        let (Some(a), b) = (self.utt_start, self.pos) else { return Ok(()) };
        if ((b - a) as f64) < MIN_PARTIAL_S * SR as f64 {
            return Ok(());
        }
        let audio = self.slice(a.max(b - (MAX_UTTER_S * SR as f64) as i64), b);
        let o = TranscribeOptions {
            language: self.language.clone(),
            task: self.task.clone(),
            beam_size: 1,
            temperatures: vec![0.0],
            without_timestamps: true,
            condition_on_previous_text: false,
            hotwords: super::vocabulary::hotwords(&self.cfg),
            vad: None,
            ..Default::default()
        };
        let t0 = Instant::now();
        let (segs, _) = self.engine.as_mut().unwrap().call(|m| m.transcribe_sequential(&audio, &o, &mut |_| Ok(())))?;
        let took = t0.elapsed().as_secs_f64();
        // Em máquinas lentas, os provisórios ficam mais espaçados para não atrasar o texto final.
        self.partial_every = PARTIAL_EVERY_S.max(took * 1.6);
        self.last_partial = Instant::now();
        let text: String = segs.iter().map(|s| s.text.as_str()).collect::<String>().trim().to_string();
        if !text.is_empty() && self.utt_start.is_some() {
            (self.emit)("partial", json!({"text": text, "start_ms": a * 1000 / SR}));
        }
        Ok(())
    }

    fn finalize(&mut self, end: i64) -> Result<()> {
        let Some(a) = self.utt_start.take() else { return Ok(()) };
        self.silence = 0;
        if ((end - a) as f64) < MIN_FINAL_S * SR as f64 {
            (self.emit)("partial", json!({"text": ""}));
            return Ok(());
        }
        let audio = self.slice(a, end);
        let o = TranscribeOptions {
            language: self.language.clone(),
            task: self.task.clone(),
            beam_size: self.beam(),
            word_timestamps: true,
            temperatures: vec![0.0, 0.2, 0.4, 0.6],
            condition_on_previous_text: false,
            compression_ratio_threshold: Some(2.4),
            log_prob_threshold: Some(-1.0),
            no_speech_threshold: Some(0.6),
            hotwords: super::vocabulary::hotwords(&self.cfg),
            vad: None,
            ..Default::default()
        };
        let t0 = Instant::now();
        let (raw, info) = self.engine.as_mut().unwrap().call(|m| m.transcribe_sequential(&audio, &o, &mut |_| Ok(())))?;
        let elapsed = t0.elapsed().as_secs_f64();
        if self.language.is_none() && info.language_probability >= 0.7 && !info.language.is_empty() {
            self.language = Some(info.language.clone());
            self.j.update_fields(&self.job_id, &[("detected_language", SqlValue::Text(info.language.clone()))])?;
            (self.emit)("language", json!({"code": info.language, "prob": (info.language_probability * 1000.0).round() / 1000.0}));
        }
        let segments = live_filter(
            resegment(clean_segments(owned_segments(&raw, a, end, a), self.language.as_deref())),
            self.prompt.as_deref(),
        );
        // Fala longa cortada no meio: a próxima começa exatamente onde esta terminou.
        if end < self.pos {
            self.utt_start = Some(end);
            self.last_partial = Instant::now();
        }
        (self.emit)("partial", json!({"text": ""}));
        if segments.is_empty() {
            return Ok(());
        }
        let idx = self.chunk_idx;
        self.chunk_idx += 1;
        self.j.add_chunk(&self.job_id, idx, a, end)?;
        let last = segments.last().unwrap();
        let st = self.engine.as_ref().unwrap().step().clone();
        let lc: Vec<char> = last.text.chars().collect();
        self.j.commit_chunk(
            &self.job_id,
            idx,
            &segments,
            &ChunkMeta {
                device: st.device.into(),
                compute_type: st.compute.into(),
                batch_size: st.batch as i64,
                audio_s: (end - a) as f64 / SR as f64,
                elapsed_s: elapsed,
                tail_text: Some(lc[lc.len().saturating_sub(200)..].iter().collect()),
                tail_logprob: last.avg_logprob,
            },
        )?;
        let joined = segments.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join(" ");
        let jc: Vec<char> = joined.chars().collect();
        self.prompt = Some(jc[jc.len().saturating_sub(200)..].iter().collect());
        let segs_json: Vec<Value> = segments
            .iter()
            .enumerate()
            .map(|(n, s)| {
                json!({"start_ms": s.start_ms, "end_ms": s.end_ms, "text": s.text, "avg_logprob": s.avg_logprob,
                       "no_speech_prob": s.no_speech_prob, "compression_ratio": s.compression_ratio,
                       "speaker": s.speaker, "key": [idx, n],
                       "words": s.words.iter().map(|w| json!([w.start_ms, w.end_ms, w.word, w.prob])).collect::<Vec<_>>()})
            })
            .collect();
        (self.emit)("chunk_done", json!({"idx": idx, "segments": segs_json}));
        Ok(())
    }
}

pub fn recordings_dir() -> PathBuf {
    let d = crate::paths::local_dir().join("recordings");
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn new_recording_path(prefix: &str) -> PathBuf {
    let stamp = chrono::Local::now().format("%Y-%m-%d %H-%M-%S").to_string();
    let dir = recordings_dir();
    let mut p = dir.join(format!("{prefix} {stamp}.wav"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{prefix} {stamp} ({n}).wav"));
        n += 1;
    }
    p
}
